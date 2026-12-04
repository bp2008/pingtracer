//! One run of a configuration: a [`MonitoringSession`] and [`RouteMonitor`] per host, plus disk writers and periodic
//! pruning.  Independent of any user interface.
//!
//! A run continues the sessions its [`ConfigDataSet`] already holds (matched by host and mode), so the graphs pick up where
//! the previous run left off, and it saves to and prunes the configuration's data directory.

use crate::clock;
use crate::configs::{PingConfiguration, is_valid_ping_interval_ms, MAX_PING_INTERVAL_MS, MIN_PING_INTERVAL_MS};
use crate::dns;
use crate::logger;
use crate::ping::{self, Pinger, simulated};
use crate::process_net;
use crate::route_monitor::{RouteMonitor, RouteMonitorOptions};
use crate::settings::SharedSettings;
use crate::storage::config_data::{ConfigDataSet, RunLock};
use crate::storage::data_file::Compression;
use crate::storage::records::RouteEventKind;
use crate::storage::session::{MonitoringSession, SessionEvent, SessionListener, SessionMode, SessionState, normalize_host_key};
use crate::storage::writer::PingDataWriter;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use tauri::async_runtime::JoinHandle;
use tokio::sync::watch;

/// How often the host names of a running session are resolved again, to follow DNS changes.
const RERESOLVE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How often hosts that could not be resolved at start are retried.
const RESOLVE_RETRY_SECONDS: u64 = 30;
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);
/// The interval a session is created with while the configuration is paused.
const PAUSED_SESSION_INTERVAL_MS: i32 = 1000;
/// How often a process configuration looks for the process and the hosts it communicates with.
const PROCESS_POLL_INTERVAL: Duration = Duration::from_secs(2);
/// A remote host counts as in use while the process has a TCP connection to it, or has exchanged data with it this
/// recently.
const PROCESS_ACTIVE_WITHIN_MS: u64 = 20_000;
/// A host is pinged this long after the process last used it (so trouble around a disconnection is recorded).
const PROCESS_LINGER: Duration = Duration::from_secs(60);
/// The most hosts of one process pinged at once (the busiest are chosen).
const MAX_PROCESS_TARGETS: usize = 20;
/// The most remote hosts listed in the user interface.
const MAX_LISTED_FLOWS: usize = 50;

/// Host entries of a configuration, split and trimmed.  None for a configuration that monitors a process.
pub fn host_list(config: &PingConfiguration) -> Vec<String> {
	if config.is_process() {
		return Vec::new();
	}
	config
		.hosts
		.iter()
		.flat_map(|h| h.split([',', ' ', '\r', '\n', '\t']))
		.map(str::trim)
		.filter(|h| !h.is_empty())
		.map(str::to_string)
		.collect()
}

/// The mode of every session of a configuration that monitors a process (whose hosts are not known in advance).
pub fn process_session_mode(config: &PingConfiguration) -> Option<SessionMode> {
	config.is_process().then_some(if config.do_trace_route { SessionMode::TraceRoute } else { SessionMode::Direct })
}

/// The (host key, mode) pairs a run of the configuration creates sessions for, in display order.
pub fn session_keys(config: &PingConfiguration) -> Vec<(String, SessionMode)> {
	let hosts = host_list(config);
	let mode = if config.do_trace_route && hosts.len() == 1 { SessionMode::TraceRoute } else { SessionMode::Direct };
	let mut keys: Vec<(String, SessionMode)> = Vec::new();
	for h in &hosts {
		let k = (normalize_host_key(h), mode);
		if !keys.contains(&k) {
			keys.push(k);
		}
	}
	keys
}

/// What a run tells its owner.  `Arc<dyn Fn ...>` is a shared pointer to a callable closure that may be called from any
/// thread.
pub struct PingSessionEvents {
	/// A new session was created (before its monitor starts).  Resumed sessions already exist.
	pub session_created: Box<dyn Fn(&Arc<MonitoringSession>) + Send + Sync>,
	pub log: Arc<dyn Fn(String) + Send + Sync>,
	pub status_changed: Box<dyn Fn(&str) + Send + Sync>,
	/// The run has fully stopped (monitors stopped, files closed).
	pub stopped: Box<dyn Fn() + Send + Sync>,
	/// A configuration that monitors a process: the process and the remote hosts it uses (see `PingSession::flows_json`).
	pub process_flows: Box<dyn Fn(Value) + Send + Sync>,
}

/// A remote host of the monitored process.
struct TrackedHost {
	/// When the process last used it.
	last_active: Instant,
	monitored: bool,
}

/// What a configuration that monitors a process keeps track of.
#[derive(Default)]
struct ProcessWatch {
	hosts: HashMap<IpAddr, TrackedHost>,
	/// Reverse DNS names: None while being looked up, Some("") if there is none.
	names: HashMap<IpAddr, Option<String>>,
	/// Whether the process was running at the last look (None before the first).
	process_running: Option<bool>,
	tracing_note: Option<String>,
	lease: Option<process_net::Lease>,
}

/// Counters and logging shared with the session listeners.
struct RunShared {
	sent: AtomicI64,
	lost: AtomicI64,
	log: Arc<dyn Fn(String) + Send + Sync>,
	log_failures: bool,
	log_successes: bool,
}

#[derive(Default)]
struct RunState {
	is_running: bool,
	interval_ms: i32,
	/// True once start reported "Running" (or "Paused"), so that pausing and resuming may change the status.
	running_status_shown: bool,
	sessions: Vec<Arc<MonitoringSession>>,
	monitors: Vec<Arc<RouteMonitor>>,
	/// The writer saving each session (by session id), while saving is on.  Changed only with `writer_lock` held.
	writers: Vec<(u32, Arc<PingDataWriter>)>,
	/// The host string each monitored session was started from.
	host_sessions: Vec<(String, Arc<MonitoringSession>)>,
	unresolved: Vec<String>,
	/// The listener this run attached to each session (sessions outlive runs).
	listeners: Vec<(Arc<MonitoringSession>, u64, Arc<Mutex<LossTracker>>)>,
	timers: Vec<JoinHandle<()>>,
}

pub struct PingSession {
	pub config: PingConfiguration,
	settings: SharedSettings,
	data: Arc<ConfigDataSet>,
	run_lock: Mutex<Option<RunLock>>,
	trace_route: bool,
	state: Mutex<RunState>,
	/// Held while deciding whether a session gets a writer.  Taken before `state`.
	writer_lock: Mutex<()>,
	retry_lock: Mutex<()>,
	reresolve_lock: Mutex<()>,
	/// For a configuration that monitors a process.  Taken before `state`.
	process: Mutex<ProcessWatch>,
	stop_requested: AtomicBool,
	/// Becomes true when start has finished (successfully or not).  `watch` is a value that tasks can wait to change.
	start_done: watch::Sender<bool>,
	shared: Arc<RunShared>,
	events: PingSessionEvents,
}

impl PingSession {
	pub fn new(config: PingConfiguration, settings: SharedSettings, data: Arc<ConfigDataSet>, run_lock: RunLock, events: PingSessionEvents) -> Arc<PingSession> {
		let hosts = host_list(&config);
		// Each host of a process is traced on its own, so its route can be traced however many there are.
		let trace_route = config.do_trace_route && (hosts.len() == 1 || config.is_process());
		let shared = Arc::new(RunShared {
			sent: AtomicI64::new(0),
			lost: AtomicI64::new(0),
			log: Arc::clone(&events.log),
			log_failures: config.log_failures,
			log_successes: config.log_successes,
		});
		let interval_ms = config.ping_interval_ms;
		Arc::new(PingSession {
			config,
			settings,
			data,
			run_lock: Mutex::new(Some(run_lock)),
			trace_route,
			state: Mutex::new(RunState { interval_ms, ..Default::default() }),
			writer_lock: Mutex::new(()),
			retry_lock: Mutex::new(()),
			reresolve_lock: Mutex::new(()),
			process: Mutex::new(ProcessWatch::default()),
			stop_requested: AtomicBool::new(false),
			start_done: watch::channel(false).0,
			shared,
			events,
		})
	}

	pub fn is_running(&self) -> bool {
		self.state.lock().unwrap().is_running
	}

	pub fn sent_count(&self) -> i64 {
		self.shared.sent.load(Ordering::Relaxed)
	}

	pub fn lost_count(&self) -> i64 {
		self.shared.lost.load(Ordering::Relaxed)
	}

	fn log(&self, message: impl Into<String>) {
		(self.events.log)(message.into())
	}

	fn status(&self, s: &str) {
		(self.events.status_changed)(s)
	}

	/// Monitoring time to keep: the configuration's own, or else the global setting (read every time, so changing the
	/// global setting applies to a run in progress).
	fn retention_ms(&self) -> i64 {
		self.settings.lock().unwrap().retention_seconds_for(self.config.data_retention_override_seconds).max(60) * 1000
	}

	fn save_to_disk(&self) -> bool {
		self.settings.lock().unwrap().save_session_data
	}

	fn running_status(&self, interval_ms: i32) -> &'static str {
		if interval_ms == 0 { "Paused" } else { "Running" }
	}

	fn make_pinger(&self, host: &str) -> Arc<dyn Pinger> {
		if simulated::is_simulated_host(host) {
			return Arc::new(simulated::SimulatedNetwork);
		}
		// Read for every ping, so a change of the setting applies at once.
		let settings = Arc::clone(&self.settings);
		ping::system_pinger(Arc::new(move || settings.lock().unwrap().ping_payload_size_bytes.max(0) as usize))
	}

	/// Resolves hosts and starts monitoring.  Blocks during DNS resolution, so call it on a blocking thread.  Returns false
	/// if nothing could be started.
	pub fn start(self: &Arc<Self>) -> bool {
		{
			let mut st = self.state.lock().unwrap();
			if st.is_running {
				return true;
			}
			st.is_running = true;
		}
		let ok = self.start_internal();
		self.start_done.send_replace(true);
		ok
	}

	fn start_internal(self: &Arc<Self>) -> bool {
		self.status("Starting...");
		if self.config.is_process() {
			return self.start_process_watch();
		}
		let hosts = host_list(&self.config);
		if hosts.is_empty() {
			self.log("Unable to start: the configuration has no hosts.");
			self.fail_start();
			return false;
		}
		let now = clock::now_unix_ms();
		self.data.begin_run(now);
		// Starting is when old data is discarded (never merely loading it): see ConfigDataSet.
		self.prune_saved_data(now);

		let mut unresolved = Vec::new();
		for host in &hosts {
			if self.stop_requested.load(Ordering::Relaxed) {
				break;
			}
			if !self.try_start_host(host, false) {
				unresolved.push(host.clone());
			}
		}
		{
			let mut st = self.state.lock().unwrap();
			if st.monitors.is_empty() {
				drop(st);
				self.log("No hosts could be resolved. Pinging will not start.");
				self.fail_start();
				return false;
			}
			st.unresolved.extend(unresolved.iter().cloned());
		}
		let mut timers = Vec::new();
		if !unresolved.is_empty() {
			self.log(format!("Will keep trying to resolve {} every {} seconds.", unresolved.join(", "), RESOLVE_RETRY_SECONDS));
			timers.push(self.spawn_timer(Duration::from_secs(RESOLVE_RETRY_SECONDS), |run| run.retry_unresolved()));
		}
		timers.push(self.spawn_timer(PRUNE_INTERVAL, |run| {
			run.prune_saved_data(clock::now_unix_ms());
			true
		}));
		timers.push(self.spawn_timer(RERESOLVE_INTERVAL, |run| {
			run.refresh_targets();
			true
		}));
		let interval = {
			let mut st = self.state.lock().unwrap();
			st.timers.extend(timers);
			if !self.stop_requested.load(Ordering::Relaxed) {
				st.running_status_shown = true;
			}
			st.interval_ms
		};
		if !self.stop_requested.load(Ordering::Relaxed) {
			self.status(self.running_status(interval));
		}
		true
	}

	/// Runs `work` on a blocking thread every `period` until it returns false or the run is gone.  The task holds only a
	/// weak reference (`Weak`), which does not keep the run alive.
	fn spawn_timer(self: &Arc<Self>, period: Duration, work: fn(&Arc<PingSession>) -> bool) -> JoinHandle<()> {
		let weak: Weak<PingSession> = Arc::downgrade(self);
		tauri::async_runtime::spawn(async move {
			let mut iv = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
			iv.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
			loop {
				iv.tick().await;
				let Some(run) = weak.upgrade() else { return };
				if run.stop_requested.load(Ordering::Relaxed) {
					return;
				}
				match tokio::task::spawn_blocking(move || work(&run)).await {
					Ok(true) => {}
					_ => return,
				}
			}
		})
	}

	/// Retries hosts whose names could not be resolved, so a DNS failure at start does not drop them for the whole run.
	/// Returns false once none are left.
	fn retry_unresolved(self: &Arc<Self>) -> bool {
		let Ok(_guard) = self.retry_lock.try_lock() else { return true };
		let pending = self.state.lock().unwrap().unresolved.clone();
		for host in pending {
			if self.stop_requested.load(Ordering::Relaxed) {
				return false;
			}
			if self.try_start_host(&host, true) {
				self.state.lock().unwrap().unresolved.retain(|h| *h != host);
			}
		}
		!self.state.lock().unwrap().unresolved.is_empty()
	}

	/// Resolves the host names of the running sessions again and switches each one whose name no longer resolves to the
	/// address being pinged.  Without this, a long run keeps tracing the route to the one server a name such as
	/// www.google.com resolved to at start.  A switch is recorded as a Target route event.
	fn refresh_targets(&self) {
		let Ok(_guard) = self.reresolve_lock.try_lock() else { return };
		let list = self.state.lock().unwrap().host_sessions.clone();
		for (host, session) in list {
			if self.stop_requested.load(Ordering::Relaxed) {
				return;
			}
			if host.trim().trim_start_matches('[').trim_end_matches(']').parse::<IpAddr>().is_ok() {
				continue; // an address, not a name
			}
			let current = session.lock().target;
			let (ip, display_name) = match dns::resolve_host(&host, self.config.prefer_ipv4, Some(current)) {
				Ok(r) => r,
				Err(e) => {
					// Keep pinging the address we have; DNS may be down only briefly.
					logger::debug(&format!("Re-resolving {host}"), e);
					continue;
				}
			};
			if ip == current || self.stop_requested.load(Ordering::Relaxed) {
				continue;
			}
			if session.update_target(ip, &display_name, None) {
				self.log(format!("{host} now resolves to {ip} (was {current}). Pinging the new address."));
			}
		}
	}

	/// Resolves a host and starts monitoring it.  Returns false if the name could not be resolved.
	fn try_start_host(self: &Arc<Self>, host: &str, quiet_failure: bool) -> bool {
		let (timeout_ms, max_hops) = {
			let s = self.settings.lock().unwrap();
			(s.ping_timeout_ms.clamp(200, 30000), s.max_hops_default)
		};
		let mode = if self.trace_route { SessionMode::TraceRoute } else { SessionMode::Direct };
		let host_key = normalize_host_key(host);
		let existing = self.data.find(&host_key, mode);
		// While paused, a session keeps the interval it had (a new one gets a placeholder) until pings resume.
		let configured = self.state.lock().unwrap().interval_ms;
		let paused = configured <= 0;
		let interval_ms = if !paused {
			configured
		} else {
			match &existing {
				Some(s) if s.lock().interval_ms > 0 => s.lock().interval_ms,
				_ => PAUSED_SESSION_INTERVAL_MS,
			}
		};
		// A resumed session keeps the address it pinged before while the name still resolves to it.
		let keep = existing.as_ref().map(|s| s.lock().target);
		let (ip, display_name) = match dns::resolve_host(host, self.config.prefer_ipv4, keep) {
			Ok(r) => r,
			Err(e) => {
				if !quiet_failure {
					self.log(e);
				}
				return false;
			}
		};
		let pinger = self.make_pinger(host);
		{
			let st = self.state.lock().unwrap();
			// The same host listed twice: monitor it once.
			if st.sessions.iter().any(|s| s.host_key == host_key && s.mode == mode) {
				return true;
			}
		}
		let is_new = existing.is_none();
		let session = match existing {
			Some(s) => s,
			None => MonitoringSession::new(ip, &display_name, mode, interval_ms, timeout_ms, 0, false, Some(&host_key)),
		};
		let previous_target = session.lock().target;
		if self.config.reverse_dns_lookup {
			session.set_hostname_resolver(Some(Arc::clone(&pinger)));
		}
		let log = Arc::clone(&self.events.log);
		let monitor = RouteMonitor::new(
			Arc::clone(&session),
			pinger,
			RouteMonitorOptions { trace_route: self.trace_route, interval_ms, paused, timeout_ms, max_hops },
			Box::new(move |m| log(m)),
		);

		// A retry that finishes after stop must not start anything, because stop only stops the monitors it finds in the
		// list.  (While start itself runs, stop waits for it, so start's monitors are always found.)
		if self.stop_requested.load(Ordering::Relaxed) && quiet_failure {
			return true;
		}
		self.wire_session_events(&session);
		{
			// Under writer_lock, so that turning saving on or off (apply_settings) cannot miss this session.
			let _w = self.writer_lock.lock().unwrap();
			let writer = if self.save_to_disk() { self.try_create_writer(&session) } else { None };
			let mut st = self.state.lock().unwrap();
			if self.stop_requested.load(Ordering::Relaxed) && quiet_failure {
				drop(st);
				if let Some(w) = writer {
					w.dispose();
				}
				self.unwire_session_events(&session);
				return true;
			}
			st.sessions.push(Arc::clone(&session));
			st.monitors.push(Arc::clone(&monitor));
			st.host_sessions.push((host.to_string(), Arc::clone(&session)));
			if let Some(w) = writer {
				st.writers.push((session.id, w));
			}
		}
		if is_new {
			self.data.add(Arc::clone(&session));
			(self.events.session_created)(&session);
		} else {
			// After the writer exists, so that a change of address (a route event) is saved.
			session.reset_route_tracking();
			if session.update_target(ip, &display_name, Some(timeout_ms)) {
				self.log(format!("{host} now resolves to {ip} (was {previous_target})."));
			}
		}
		self.log(format!(
			"{}{}{}{}",
			if self.trace_route { "Tracing route to " } else { "Pinging " },
			display_name,
			if paused { " (paused)".to_string() } else { format!(" every {interval_ms} ms") },
			if is_new { "" } else { " (continuing the saved graph)" }
		));
		{
			// The interval may have changed while this host was being resolved; the monitor must not miss that.
			let st = self.state.lock().unwrap();
			if st.interval_ms > 0 {
				monitor.set_interval_ms(st.interval_ms);
			}
			monitor.set_paused(st.interval_ms <= 0);
		}
		monitor.start();
		true
	}

	// ----- Monitoring the remote hosts of a process -----

	fn start_process_watch(self: &Arc<Self>) -> bool {
		let name = self.config.process_name.trim().to_string();
		if !process_net::supported() {
			self.log("Unable to start: monitoring a process is only available on Windows.");
			self.fail_start();
			return false;
		}
		let now = clock::now_unix_ms();
		self.data.begin_run(now);
		self.prune_saved_data(now);
		let lease = process_net::acquire();
		let note = process_net::tracing_status().err();
		{
			let mut p = self.process.lock().unwrap();
			p.lease = Some(lease);
			p.tracing_note = note.clone();
		}
		self.log(format!(
			"Monitoring the hosts {name} communicates with ({}).",
			if self.trace_route { "tracing the route to each" } else { "pinging each directly" }
		));
		if let Some(note) = note {
			self.log(note);
		}
		self.poll_process();
		let timers = vec![
			self.spawn_timer(PROCESS_POLL_INTERVAL, |run| {
				run.poll_process();
				true
			}),
			self.spawn_timer(PRUNE_INTERVAL, |run| {
				run.prune_saved_data(clock::now_unix_ms());
				true
			}),
		];
		let interval = {
			let mut st = self.state.lock().unwrap();
			st.timers.extend(timers);
			if !self.stop_requested.load(Ordering::Relaxed) {
				st.running_status_shown = true;
			}
			st.interval_ms
		};
		if !self.stop_requested.load(Ordering::Relaxed) {
			self.status(self.running_status(interval));
		}
		true
	}

	/// Finds the process and the remote hosts it uses now, starts pinging hosts it has begun to use, stops pinging those
	/// it has not used for a while, and reports all of it to the user interface.  Blocks briefly; runs on a blocking thread.
	fn poll_process(self: &Arc<Self>) {
		if self.stop_requested.load(Ordering::Relaxed) {
			return;
		}
		let Ok(mut p) = self.process.try_lock() else { return };
		let name = self.config.process_name.trim().to_string();
		let pids = process_net::processes_named(&name);
		let running = !pids.is_empty();
		if p.process_running != Some(running) {
			match (p.process_running, running) {
				(_, true) => self.log(format!("{name} is running{}.", if pids.len() > 1 { format!(" ({} instances)", pids.len()) } else { String::new() })),
				(None, false) => self.log(format!("Waiting for {name} to start.")),
				(Some(_), false) => self.log(format!("{name} is no longer running.")),
			}
			p.process_running = Some(running);
		}
		let note = process_net::tracing_status().err();
		if note.is_none() && p.tracing_note.is_some() {
			self.log("Network activity tracing is available now: UDP traffic and traffic rates are found from now on.");
		}
		p.tracing_note = note;

		let flows: Vec<process_net::Flow> = process_net::flows_for(&pids).into_iter().filter(|f| process_net::is_monitorable(f.remote)).collect();
		let now = Instant::now();
		let is_active = |f: &process_net::Flow| f.tcp_connections > 0 || f.idle_ms.is_some_and(|i| i < PROCESS_ACTIVE_WITHIN_MS);
		for f in flows.iter().filter(|f| is_active(f)) {
			p.hosts.entry(f.remote).or_insert(TrackedHost { last_active: now, monitored: false }).last_active = now;
		}
		// Start pinging hosts in use (busiest first, as `flows` is sorted) while there is room.
		let mut monitored = p.hosts.values().filter(|h| h.monitored).count();
		let mut to_start = Vec::new();
		for f in flows.iter().filter(|f| is_active(f)) {
			if monitored >= MAX_PROCESS_TARGETS {
				break;
			}
			if let Some(h) = p.hosts.get_mut(&f.remote).filter(|h| !h.monitored) {
				h.monitored = true;
				monitored += 1;
				to_start.push(f.remote);
			}
		}
		let to_stop: Vec<IpAddr> = p.hosts.iter().filter(|(_, h)| h.monitored && now.duration_since(h.last_active) >= PROCESS_LINGER).map(|(ip, _)| *ip).collect();
		for ip in &to_stop {
			p.hosts.remove(ip);
		}
		p.hosts.retain(|_, h| h.monitored || now.duration_since(h.last_active) < PROCESS_LINGER);

		// Reverse DNS for the hosts listed.
		let listed: Vec<&process_net::Flow> = flows.iter().take(MAX_LISTED_FLOWS).collect();
		if self.config.reverse_dns_lookup {
			for f in &listed {
				if !p.names.contains_key(&f.remote) {
					p.names.insert(f.remote, None);
					self.spawn_reverse_lookup(f.remote);
				}
			}
		}
		drop(p);

		for ip in to_start {
			if self.stop_requested.load(Ordering::Relaxed) {
				return;
			}
			self.try_start_host(&ip.to_string(), true);
			self.apply_host_name(ip);
		}
		for ip in to_stop {
			self.stop_host(ip);
		}
		let json = self.flows_json(running, pids.len(), &listed, flows.len());
		(self.events.process_flows)(json);
	}

	/// The process and its remote hosts, for the user interface: { running, instances, tracing, note, total, flows: [...] }.
	fn flows_json(&self, running: bool, instances: usize, listed: &[&process_net::Flow], total: usize) -> Value {
		let p = self.process.lock().unwrap();
		let mode = if self.trace_route { SessionMode::TraceRoute } else { SessionMode::Direct };
		let items: Vec<Value> = listed
			.iter()
			.map(|f| {
				let monitored = p.hosts.get(&f.remote).is_some_and(|h| h.monitored);
				let session = self.data.find(&normalize_host_key(&f.remote.to_string()), mode);
				json!({
					"ip": f.remote.to_string(),
					"host": p.names.get(&f.remote).cloned().flatten().unwrap_or_default(),
					"tcp": f.tcp,
					"udp": f.udp,
					"ports": f.ports,
					"tcpConnections": f.tcp_connections,
					"sentBps": f.sent_bps.round(),
					"recvBps": f.recv_bps.round(),
					"idleMs": f.idle_ms,
					"monitored": monitored,
					"sessionId": if monitored { session.map(|s| s.id) } else { None },
				})
			})
			.collect();
		json!({
			"active": true,
			"processName": self.config.process_name.trim(),
			"running": running,
			"instances": instances,
			"tracing": p.tracing_note.is_none(),
			"note": p.tracing_note,
			"total": total,
			"monitoredCount": p.hosts.values().filter(|h| h.monitored).count(),
			"flows": items,
		})
	}

	fn spawn_reverse_lookup(self: &Arc<Self>, ip: IpAddr) {
		let weak = Arc::downgrade(self);
		tauri::async_runtime::spawn_blocking(move || {
			let name = dns_lookup::lookup_addr(&ip).ok().filter(|n| *n != ip.to_string()).unwrap_or_default();
			let Some(run) = weak.upgrade() else { return };
			run.process.lock().unwrap().names.insert(ip, Some(name));
			run.apply_host_name(ip);
		});
	}

	/// Names a host's session "name [address]" once its reverse DNS name is known.
	fn apply_host_name(&self, ip: IpAddr) {
		let name = match self.process.lock().unwrap().names.get(&ip) {
			Some(Some(n)) if !n.is_empty() => n.clone(),
			_ => return,
		};
		let mode = if self.trace_route { SessionMode::TraceRoute } else { SessionMode::Direct };
		let Some(session) = self.data.find(&normalize_host_key(&ip.to_string()), mode) else { return };
		let display = format!("{name} [{ip}]");
		if session.lock().display_name != display {
			session.update_target(ip, &display, None);
		}
	}

	/// Stops pinging one host of the process (its graph stays, and continues if the process uses the host again).
	fn stop_host(self: &Arc<Self>, ip: IpAddr) {
		let key = normalize_host_key(&ip.to_string());
		let removed = {
			let _w = self.writer_lock.lock().unwrap();
			let mut st = self.state.lock().unwrap();
			if self.stop_requested.load(Ordering::Relaxed) {
				return;
			}
			let Some(i) = st.host_sessions.iter().position(|(_, s)| s.host_key == key) else { return };
			let (_, session) = st.host_sessions.remove(i);
			st.sessions.retain(|s| !Arc::ptr_eq(s, &session));
			let monitor = st.monitors.iter().position(|m| Arc::ptr_eq(&m.session, &session)).map(|i| st.monitors.remove(i));
			let writer = st.writers.iter().position(|(id, _)| *id == session.id).map(|i| st.writers.remove(i).1);
			(session, monitor, writer)
		};
		let (session, monitor, writer) = removed;
		if let Some(m) = monitor {
			tauri::async_runtime::block_on(m.stop());
		}
		self.flush_loss_summary(&session);
		self.unwire_session_events(&session);
		if let Some(w) = writer {
			w.dispose();
		}
		let name = session.lock().display_name.clone();
		self.log(format!(
			"Stopped pinging {name}: {} has not used it for {} seconds.",
			self.config.process_name.trim(),
			PROCESS_LINGER.as_secs()
		));
	}

	fn fail_start(&self) {
		self.data.cancel_run();
		self.release_run_lock();
		self.state.lock().unwrap().is_running = false;
		self.status("Idle");
		(self.events.stopped)();
	}

	/// Stops all monitors and closes data files.
	pub async fn stop(self: &Arc<Self>) {
		if !self.state.lock().unwrap().is_running {
			return;
		}
		self.stop_requested.store(true, Ordering::Relaxed);
		// If start is still resolving hosts, let it finish so that every monitor it creates gets stopped.
		let mut done = self.start_done.subscribe();
		let _ = done.wait_for(|d| *d).await;
		let (monitors, writers, timers) = {
			let mut st = self.state.lock().unwrap();
			if !st.is_running {
				return; // start gave up on its own
			}
			(std::mem::take(&mut st.monitors), std::mem::take(&mut st.writers), std::mem::take(&mut st.timers))
		};
		self.status("Stopping...");
		for t in timers {
			t.abort();
		}
		for m in &monitors {
			m.stop().await;
		}
		self.flush_loss_summaries();
		// Closing files blocks, so it runs on a thread meant for that.
		let _ = tokio::task::spawn_blocking(move || {
			for (_, w) in writers {
				w.dispose();
			}
		})
		.await;
		let ended = self.state.lock().unwrap().sessions.clone();
		let end = ended.iter().map(|s| s.to_unix_ms(s.lock().last_record_time_ms)).max().unwrap_or(0);
		let now = clock::now_unix_ms();
		self.data.end_run(if end > 0 { end.min(now) } else { now });
		for s in &ended {
			self.unwire_session_events(s);
		}
		self.release_run_lock();
		if self.config.is_process() {
			let mut p = self.process.lock().unwrap();
			p.lease = None;
			p.hosts.clear();
			p.process_running = None;
			drop(p);
			(self.events.process_flows)(json!({ "running": false, "active": false, "flows": [] }));
		}
		self.state.lock().unwrap().is_running = false;
		self.status("Idle");
		self.log("Stopped.");
		(self.events.stopped)();
	}

	/// Changes the interval between pings of the running configuration (and of hosts it starts later), or pauses it with 0:
	/// a paused configuration keeps running but sends no pings until the interval is raised again, when it pings at once.
	pub fn set_ping_interval(&self, interval_ms: i32) -> Result<(), String> {
		if !is_valid_ping_interval_ms(interval_ms as i64) {
			return Err(format!(
				"The ping interval must be 0 (paused) or from {MIN_PING_INTERVAL_MS} to {MAX_PING_INTERVAL_MS} milliseconds."
			));
		}
		let paused = interval_ms == 0;
		let status_changed = {
			let mut st = self.state.lock().unwrap();
			let was_paused = st.interval_ms <= 0;
			st.interval_ms = interval_ms;
			for m in &st.monitors {
				if !paused {
					m.set_interval_ms(interval_ms);
				}
				m.set_paused(paused);
			}
			paused != was_paused && st.running_status_shown && !self.stop_requested.load(Ordering::Relaxed)
		};
		if status_changed {
			self.status(self.running_status(interval_ms));
		}
		Ok(())
	}

	/// Applies changed settings to the run in progress: the ping timeout and maximum hops (for pings sent from now on), and
	/// saving to disk, which starts or stops for every host.  (The payload size is read for every ping, and the retention
	/// every time data is pruned.)  Blocks (it may create files), so call it on a blocking thread.
	pub fn apply_settings(&self) {
		let (timeout_ms, max_hops) = {
			let s = self.settings.lock().unwrap();
			(s.ping_timeout_ms.clamp(200, 30000), s.max_hops_default)
		};
		let monitors = {
			let st = self.state.lock().unwrap();
			if !st.is_running || self.stop_requested.load(Ordering::Relaxed) {
				return;
			}
			st.monitors.clone()
		};
		for m in monitors {
			// The session first: it must know about a longer timeout before any ping is sent with it (see PingDataWriter).
			m.session.set_timeout_ms(timeout_ms);
			m.set_timeout_ms(timeout_ms);
			m.set_max_hops(max_hops);
		}
		self.update_writers();
	}

	/// Starts saving the sessions that are not being saved, or stops saving all of them, as the settings say.
	fn update_writers(&self) {
		let mut stopped = Vec::new();
		let mut started = 0;
		{
			let _w = self.writer_lock.lock().unwrap();
			let list = {
				let mut st = self.state.lock().unwrap();
				if self.stop_requested.load(Ordering::Relaxed) {
					return;
				}
				if !self.save_to_disk() {
					stopped.extend(st.writers.drain(..).map(|(_, w)| w));
					Vec::new()
				} else {
					let st = &*st;
					st.sessions.iter().filter(|s| !st.writers.iter().any(|(id, _)| *id == s.id)).cloned().collect::<Vec<_>>()
				}
			};
			for s in list {
				let Some(w) = self.try_create_writer(&s) else { continue };
				let mut st = self.state.lock().unwrap();
				if self.stop_requested.load(Ordering::Relaxed) {
					stopped.push(w);
					continue;
				}
				st.writers.push((s.id, w));
				started += 1;
			}
		}
		// The monitors keep running, so only the records that can no longer change are written.
		let any_stopped = !stopped.is_empty();
		for w in stopped {
			w.stop_while_running();
		}
		if started > 0 {
			self.log("Saving graph data to disk from now on.");
		} else if any_stopped && !self.stop_requested.load(Ordering::Relaxed) {
			self.log("Stopped saving graph data to disk.");
		}
	}

	fn release_run_lock(&self) {
		self.run_lock.lock().unwrap().take();
	}

	/// Discards data older than the retention (and the files that hold only such data, if saving to disk).
	fn prune_saved_data(&self, now: i64) {
		let log = Arc::clone(&self.events.log);
		let deleted = self.data.apply_retention(self.retention_ms(), now, self.save_to_disk(), &move |m| log(m));
		if deleted > 0 {
			self.log(format!("Deleted {deleted} saved data file{} older than the configuration keeps.", if deleted == 1 { "" } else { "s" }));
		}
	}

	fn try_create_writer(&self, session: &Arc<MonitoringSession>) -> Option<Arc<PingDataWriter>> {
		let flush = self.settings.lock().unwrap().data_flush_interval_seconds;
		let name = session.lock().display_name.clone();
		let log = Arc::clone(&self.events.log);
		let failed_name = name.clone();
		let data = Arc::clone(&self.data);
		match PingDataWriter::new(
			Arc::clone(session),
			&self.data.directory,
			&self.data.config_guid,
			flush,
			Compression::Brotli,
			0,
			Some(Box::new(move |e| log(format!("Saving data for {failed_name} failed and has been disabled: {e}")))),
			Some(Box::new(move |p| data.note_segment_closed(p))),
		) {
			Ok(w) => Some(w),
			Err(e) => {
				self.log(format!("Data for {name} will not be saved (could not create a file): {e}"));
				None
			}
		}
	}

	fn wire_session_events(&self, session: &Arc<MonitoringSession>) {
		let tracker = Arc::new(Mutex::new(LossTracker::default()));
		let id = session.add_listener(Arc::new(RunListener { shared: Arc::clone(&self.shared), tracker: Arc::clone(&tracker) }));
		self.state.lock().unwrap().listeners.push((Arc::clone(session), id, tracker));
	}

	fn unwire_session_events(&self, session: &Arc<MonitoringSession>) {
		let removed = {
			let mut st = self.state.lock().unwrap();
			let pos = st.listeners.iter().position(|(s, _, _)| Arc::ptr_eq(s, session));
			pos.map(|i| st.listeners.remove(i))
		};
		if let Some((s, id, _)) = removed {
			s.remove_listener(id);
		}
	}

	/// Logs one session's loss summary that is still being collected.
	fn flush_loss_summary(&self, session: &Arc<MonitoringSession>) {
		let tracker = self.state.lock().unwrap().listeners.iter().find(|(s, _, _)| Arc::ptr_eq(s, session)).map(|(_, _, t)| Arc::clone(t));
		if let Some(t) = tracker {
			let summary = t.lock().unwrap().flush(&|ms| format_time(session, ms));
			if let Some(summary) = summary {
				let name = session.lock().display_name.clone();
				self.log(format!("{name}: {summary}"));
			}
		}
	}

	/// Logs the loss summaries that are still being collected (when monitoring stops).
	fn flush_loss_summaries(&self) {
		let all: Vec<_> = self.state.lock().unwrap().listeners.iter().map(|(s, _, t)| (Arc::clone(s), Arc::clone(t))).collect();
		for (s, t) in all {
			let summary = t.lock().unwrap().flush(&|ms| format_time(&s, ms));
			if let Some(summary) = summary {
				let name = s.lock().display_name.clone();
				self.log(format!("{name}: {summary}"));
			}
		}
	}
}

fn format_time(s: &MonitoringSession, time_ms: i64) -> String {
	let t = clock::local::from_unix_ms(s.to_unix_ms(time_ms));
	format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
}

/// Counts results and logs route changes for one session of a run.
struct RunListener {
	shared: Arc<RunShared>,
	tracker: Arc<Mutex<LossTracker>>,
}

impl SessionListener for RunListener {
	fn on_event(&self, s: &MonitoringSession, st: &SessionState, event: &SessionEvent) {
		match event {
			SessionEvent::SampleCompleted { ttl, sample } => {
				self.shared.sent.fetch_add(1, Ordering::Relaxed);
				if sample.is_lost() {
					self.shared.lost.fetch_add(1, Ordering::Relaxed);
				}
				let dest = if s.mode == SessionMode::Direct { 0 } else { st.destination_ttl };
				if *ttl == dest && (s.mode == SessionMode::Direct || dest > 0) {
					if self.shared.log_failures {
						let summary = self.tracker.lock().unwrap().add(sample.is_lost(), sample.time_ms, &|ms| format_time(s, ms));
						if let Some(summary) = summary {
							(self.shared.log)(format!("{}: {summary}", st.display_name));
						}
					}
					if !sample.is_lost() && self.shared.log_successes {
						(self.shared.log)(format!("{}: reply in {} ms at {}", st.display_name, sample.rtt, format_time(s, sample.time_ms)));
					}
				}
			}
			SessionEvent::SampleVoided { previous, .. } => {
				self.shared.sent.fetch_sub(1, Ordering::Relaxed);
				if previous.is_lost() {
					self.shared.lost.fetch_sub(1, Ordering::Relaxed);
				}
			}
			SessionEvent::RouteEvent(e) if !e.initial && e.kind == RouteEventKind::HopAddress => {
				let ip = st.addresses.address(e.value).map(|a| a.to_string()).unwrap_or_default();
				let host = match st.addresses.hostname(e.value) {
					Some(h) if !h.is_empty() => format!(" ({h})"),
					_ => String::new(),
				};
				(self.shared.log)(format!("{}: hop {} is now answering from {ip}{host}", st.display_name, e.ttl));
			}
			_ => {}
		}
	}
}

/// Turns the destination's lost pings into log lines: one summary per 10 seconds of results that had any loss, e.g.
/// "12 of 100 pings lost (12%) from 13:58:10 to 13:58:19".  Per-ping lines flood the log at high ping rates, and results do
/// not arrive in order (a lost ping reports at its timeout, after newer replies).
#[derive(Default)]
struct LossTracker {
	window_start: Option<Instant>,
	total: u32,
	lost: u32,
	first_lost_ms: i64,
	last_lost_ms: i64,
}

const LOSS_WINDOW: Duration = Duration::from_secs(10);

impl LossTracker {
	/// Counts one result.  Returns a summary line when this result closes a window that had loss.
	fn add(&mut self, is_lost: bool, time_ms: i64, format_time: &dyn Fn(i64) -> String) -> Option<String> {
		let mut summary = None;
		if self.window_start.is_some_and(|w| w.elapsed() >= LOSS_WINDOW) {
			summary = self.flush(format_time);
		}
		if self.window_start.is_none() {
			self.window_start = Some(Instant::now());
		}
		self.total += 1;
		if is_lost {
			if self.lost == 0 {
				self.first_lost_ms = time_ms;
				self.last_lost_ms = time_ms;
			}
			self.lost += 1;
			self.first_lost_ms = self.first_lost_ms.min(time_ms);
			self.last_lost_ms = self.last_lost_ms.max(time_ms);
		}
		summary
	}

	/// Ends the current window.  Returns its summary, or None if it had no loss.
	fn flush(&mut self, format_time: &dyn Fn(i64) -> String) -> Option<String> {
		let summary = match self.lost {
			0 => None,
			1 => Some(format!("ping lost at {}", format_time(self.first_lost_ms))),
			lost => {
				let range = format!("from {} to {}", format_time(self.first_lost_ms), format_time(self.last_lost_ms));
				if lost == self.total {
					Some(format!("all {lost} pings lost {range}"))
				} else {
					let p = 100.0 * lost as f64 / self.total as f64;
					let pct = if p < 1.0 { "<1%".to_string() } else { format!("{}%", p.round()) };
					Some(format!("{lost} of {} pings lost ({pct}) {range}", self.total))
				}
			}
		};
		*self = LossTracker::default();
		summary
	}
}
