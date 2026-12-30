//! One run of a configuration: a [`MonitoringSession`] and [`RouteMonitor`] per host, plus a disk writer and periodic
//! pruning.  Independent of any user interface.
//!
//! A run continues the sessions its [`ConfigDataSet`] already holds (matched by host and mode), so the graphs pick up where
//! the previous run left off, and it saves to and prunes the configuration's data directory.

use crate::clock;
use crate::configs::{PingConfiguration, is_valid_ping_interval_ms, MAX_PING_INTERVAL_MS, MIN_PING_INTERVAL_MS};
use crate::dns;
use crate::event_log::{self, EventLog};
use crate::logger;
use crate::ping::{self, Pinger, simulated};
use crate::process_net;
use crate::route_monitor::{RouteMonitor, RouteMonitorOptions};
use crate::settings::SharedSettings;
use crate::storage::config_data::{ConfigDataSet, RunLock};
use crate::storage::session::{MonitoringSession, SessionEvent, SessionListener, SessionMode, SessionState, normalize_host_key};
use crate::storage::writer::RunWriter;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};
use crate::rt::JoinHandle;
use tokio::sync::watch;

/// How often the host names of a running session are resolved again, to follow DNS changes.
const RERESOLVE_INTERVAL: Duration = Duration::from_secs(5 * 60);
/// How often hosts that could not be resolved at start are retried.
const RESOLVE_RETRY_SECONDS: u64 = 30;
const PRUNE_INTERVAL: Duration = Duration::from_secs(60);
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

/// The (host key, mode) pairs a run of the configuration creates sessions for, in display order: the nth is in graph
/// slot n.
pub fn session_keys(config: &PingConfiguration) -> Vec<(String, SessionMode)> {
	slot_hosts(config).into_iter().map(|(_, k, m)| (k, m)).collect()
}

/// The hosts a run of the configuration pings, as (host entry, host key, mode): the nth is in graph slot n.  A host
/// listed twice is pinged once.
fn slot_hosts(config: &PingConfiguration) -> Vec<(String, String, SessionMode)> {
	let hosts = host_list(config);
	let mode = if config.do_trace_route && hosts.len() == 1 { SessionMode::TraceRoute } else { SessionMode::Direct };
	let mut out: Vec<(String, String, SessionMode)> = Vec::new();
	for h in &hosts {
		let k = normalize_host_key(h);
		if !out.iter().any(|x| x.1 == k) {
			out.push((h.clone(), k, mode));
		}
	}
	out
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

/// Counters shared with the session listeners.
struct RunShared {
	sent: AtomicI64,
	lost: AtomicI64,
}

/// How often the event log analyzes the results that are in.
const EVENT_LOG_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
struct RunState {
	is_running: bool,
	interval_ms: i32,
	sessions: Vec<Arc<MonitoringSession>>,
	monitors: Vec<Arc<RouteMonitor>>,
	/// The host string each monitored session was started from.
	host_sessions: Vec<(String, Arc<MonitoringSession>)>,
	/// Hosts not resolved yet, with their slots.
	unresolved: Vec<(String, u32)>,
	/// The listeners this run attached to each session (sessions outlive runs): the counting one and the event log's.
	listeners: Vec<(Arc<MonitoringSession>, u64, u64)>,
	timers: Vec<JoinHandle<()>>,
}

pub struct PingSession {
	pub config: PingConfiguration,
	settings: SharedSettings,
	data: Arc<ConfigDataSet>,
	run_lock: Mutex<Option<RunLock>>,
	trace_route: bool,
	state: Mutex<RunState>,
	/// Held while deciding whether sessions are saved (starting or stopping the data set's writer).  Taken before `state`.
	writer_lock: Mutex<()>,
	retry_lock: Mutex<()>,
	reresolve_lock: Mutex<()>,
	/// For a configuration that monitors a process.  Taken before `state`.
	process: Mutex<ProcessWatch>,
	stop_requested: AtomicBool,
	/// Becomes true when start has finished (successfully or not).  `watch` is a value that tasks can wait to change.
	start_done: watch::Sender<bool>,
	shared: Arc<RunShared>,
	event_log: EventLog,
	events: PingSessionEvents,
}

impl PingSession {
	pub fn new(config: PingConfiguration, settings: SharedSettings, data: Arc<ConfigDataSet>, run_lock: RunLock, events: PingSessionEvents) -> Arc<PingSession> {
		let hosts = host_list(&config);
		// Each host of a process is traced on its own, so its route can be traced however many there are.
		let trace_route = config.do_trace_route && (hosts.len() == 1 || config.is_process());
		let shared = Arc::new(RunShared { sent: AtomicI64::new(0), lost: AtomicI64::new(0) });
		let event_log = EventLog::new(&config, Arc::clone(&events.log));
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
			event_log,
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

	fn timeout_ms(&self) -> i32 {
		self.settings.lock().unwrap().ping_timeout_ms.clamp(200, 30000)
	}

	/// Runs the event log's analysis every second.
	fn event_log_timer(self: &Arc<Self>) -> JoinHandle<()> {
		self.spawn_timer(EVENT_LOG_INTERVAL, |run| {
			run.event_log.tick(run.timeout_ms() as i64);
			true
		})
	}

	/// What the event log's START line says of the run.
	fn event_log_start_fields(&self) -> String {
		format!(
			"mode={} interval={} timeout={}ms {}",
			if self.trace_route { "traceroute" } else { "ping" },
			fmt_interval(self.state.lock().unwrap().interval_ms),
			self.timeout_ms(),
			if self.config.is_process() {
				format!("process={}", event_log::quote(self.config.process_name.trim()))
			} else {
				format!("hosts={}", event_log::quote(&host_list(&self.config).join(",")))
			}
		)
	}

	/// Starts or stops writing the event log file, as the settings and the configuration say.
	fn apply_event_logging(&self) {
		// Read with the lock held, so that of two changes at once the last one counts.
		let _w = self.writer_lock.lock().unwrap();
		let on = self.config.event_log_file && self.settings.lock().unwrap().event_logging;
		let sessions: Vec<_> = self.state.lock().unwrap().monitors.iter().map(|m| Arc::clone(&m.session)).collect();
		let hosts: Vec<_> = sessions.iter().map(|s| s.lock()).map(|st| (st.host_key.clone(), st.target)).collect();
		self.event_log.set_writing(on, &self.event_log_start_fields(), &hosts);
	}

	fn save_to_disk(&self) -> bool {
		self.settings.lock().unwrap().save_session_data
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
		self.apply_saving(true);
		// Starting is when old data is discarded (never merely loading it): see ConfigDataSet.
		self.prune_saved_data(now);
		self.apply_event_logging();
		self.event_log.start(&self.event_log_start_fields());

		let mut unresolved = Vec::new();
		for (i, (host, _, _)) in slot_hosts(&self.config).into_iter().enumerate() {
			if self.stop_requested.load(Ordering::Relaxed) {
				break;
			}
			let slot = i as u32 + 1;
			if !self.try_start_host(&host, Some(slot), false) {
				unresolved.push((host, slot));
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
		let mut timers = vec![self.event_log_timer()];
		if !unresolved.is_empty() {
			let names: Vec<&str> = unresolved.iter().map(|(h, _)| h.as_str()).collect();
			self.log(format!("Will keep trying to resolve {} every {} seconds.", names.join(", "), RESOLVE_RETRY_SECONDS));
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
		self.state.lock().unwrap().timers.extend(timers);
		if !self.stop_requested.load(Ordering::Relaxed) {
			self.status("Running");
		}
		true
	}

	/// Runs `work` on a blocking thread every `period` until it returns false or the run is gone.  The task holds only a
	/// weak reference (`Weak`), which does not keep the run alive.
	fn spawn_timer(self: &Arc<Self>, period: Duration, work: fn(&Arc<PingSession>) -> bool) -> JoinHandle<()> {
		let weak: Weak<PingSession> = Arc::downgrade(self);
		crate::rt::spawn(async move {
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
		for (host, slot) in pending {
			if self.stop_requested.load(Ordering::Relaxed) {
				return false;
			}
			if self.try_start_host(&host, Some(slot), true) {
				self.state.lock().unwrap().unresolved.retain(|h| h.1 != slot);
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

	/// The lowest graph slot no monitor of this run uses (a monitored process's new host takes it).
	fn free_slot(st: &RunState) -> u32 {
		let mut slot = 1;
		while st.sessions.iter().any(|s| s.slot == slot) {
			slot += 1;
		}
		slot
	}

	/// The running session of a host.
	fn host_session(&self, host_key: &str) -> Option<Arc<MonitoringSession>> {
		self.state.lock().unwrap().host_sessions.iter().find(|(_, s)| s.lock().host_key == host_key).map(|(_, s)| Arc::clone(s))
	}

	/// Resolves a host and starts monitoring it in a graph slot (None: the slot it had last if that is free, else the
	/// lowest free one).  The slot's graph continues;
	/// if it had another host, the change is marked in it.  Returns false if the name could not be resolved.
	fn try_start_host(self: &Arc<Self>, host: &str, slot: Option<u32>, quiet_failure: bool) -> bool {
		let (timeout_ms, max_hops) = {
			let s = self.settings.lock().unwrap();
			(s.ping_timeout_ms.clamp(200, 30000), s.max_hops_default)
		};
		let mode = if self.trace_route { SessionMode::TraceRoute } else { SessionMode::Direct };
		let host_key = normalize_host_key(host);
		let slot = slot.unwrap_or_else(|| {
			// A host comes back to the slot it had last, if no other host has had it since (a program's hosts after a
			// restart); otherwise it takes the lowest free one.
			let st = self.state.lock().unwrap();
			self.data
				.sessions()
				.into_iter()
				.filter_map(|s| {
					let l = s.lock();
					(l.host_key == host_key && l.mode == mode).then(|| (l.occupants.last().map_or(i64::MIN, |o| o.since_unix_ms), s.slot))
				})
				.max()
				.map(|(_, slot)| slot)
				.filter(|slot| !st.sessions.iter().any(|s| s.slot == *slot))
				.unwrap_or_else(|| Self::free_slot(&st))
		});
		let existing = self.data.slot(slot);
		// The slot had this host last (rather than another host, or this one in the other mode).
		let same_host = existing.as_ref().is_some_and(|s| {
			let st = s.lock();
			st.host_key == host_key && st.mode == mode
		});
		let interval_ms = self.state.lock().unwrap().interval_ms;
		// A resumed session keeps the address it pinged before while the name still resolves to it.
		let keep = existing.as_ref().filter(|_| same_host).map(|s| s.lock().target);
		let (ip, display_name) = match dns::resolve_host(host, self.config.prefer_ipv4, keep) {
			Ok(r) => r,
			Err(e) => {
				if !quiet_failure {
					self.event_log.note(&host_key, "UNRESOLVED", format!("error={}", event_log::quote(&e)));
					self.log(e);
				}
				return false;
			}
		};
		let pinger = self.make_pinger(host);
		{
			let st = self.state.lock().unwrap();
			// Already monitored (a retry that raced another).
			if st.sessions.iter().any(|s| s.slot == slot || s.lock().host_key == host_key) {
				return true;
			}
		}
		let is_new = existing.is_none();
		let session = match existing {
			Some(s) => s,
			None => MonitoringSession::new(ip, &display_name, mode, interval_ms, timeout_ms, 0, false, Some(&host_key), slot),
		};
		let previous_target = session.lock().target;
		if self.config.reverse_dns_lookup {
			session.set_hostname_resolver(Some(Arc::clone(&pinger)));
		}
		let log = Arc::clone(&self.events.log);
		let monitor = RouteMonitor::new(
			Arc::clone(&session),
			pinger,
			RouteMonitorOptions { trace_route: self.trace_route, interval_ms, timeout_ms, max_hops },
			Box::new(move |m| log(m)),
		);

		// A retry that finishes after stop must not start anything, because stop only stops the monitors it finds in the
		// list.  (While start itself runs, stop waits for it, so start's monitors are always found.)
		if self.stop_requested.load(Ordering::Relaxed) && quiet_failure {
			return true;
		}
		{
			let _w = self.writer_lock.lock().unwrap();
			let writer = self.run_writer();
			let mut st = self.state.lock().unwrap();
			if self.stop_requested.load(Ordering::Relaxed) && quiet_failure {
				return true;
			}
			st.sessions.push(Arc::clone(&session));
			st.monitors.push(Arc::clone(&monitor));
			st.host_sessions.push((host.to_string(), Arc::clone(&session)));
			drop(st);
			writer.add_session(&session);
		}
		// After the writer follows the slot (so the change is saved), before the event log does (so it logs the new host).
		let changed = !is_new && !same_host && session.set_occupant(&host_key, mode, &display_name, ip, !self.config.is_process());
		self.wire_session_events(&session);
		if is_new {
			self.data.add(Arc::clone(&session));
			(self.events.session_created)(&session);
		} else if changed {
			session.update_target(ip, &display_name, Some(timeout_ms));
		} else {
			// After the writer exists, so that a change of address (a route event) is saved.
			session.reset_route_tracking();
			if session.update_target(ip, &display_name, Some(timeout_ms)) {
				self.log(format!("{host} now resolves to {ip} (was {previous_target})."));
			}
		}
		self.event_log.note(&host_key, "HOST", format!("ip={ip}"));
		self.log(format!(
			"{}{}{}{}",
			if self.trace_route { "Tracing route to " } else { "Pinging " },
			display_name,
			format!(" every {interval_ms} ms"),
			if is_new {
				String::new()
			} else if changed {
				format!(" (in graph slot {slot}, after another host)")
			} else {
				" (continuing the saved graph)".to_string()
			}
		));
		{
			// The interval may have changed while this host was being resolved; the monitor must not miss that.
			monitor.set_interval_ms(self.state.lock().unwrap().interval_ms);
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
		self.apply_saving(true);
		self.prune_saved_data(now);
		self.apply_event_logging();
		self.event_log.start(&self.event_log_start_fields());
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
			self.event_log_timer(),
			self.spawn_timer(PROCESS_POLL_INTERVAL, |run| {
				run.poll_process();
				true
			}),
			self.spawn_timer(PRUNE_INTERVAL, |run| {
				run.prune_saved_data(clock::now_unix_ms());
				true
			}),
		];
		self.state.lock().unwrap().timers.extend(timers);
		if !self.stop_requested.load(Ordering::Relaxed) {
			self.status("Running");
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
				(_, true) => {
					self.event_log.note("-", "PROCESS", format!("state=running instances={}", pids.len()));
					self.log(format!("{name} is running{}.", if pids.len() > 1 { format!(" ({} instances)", pids.len()) } else { String::new() }));
				}
				(None, false) => {
					self.event_log.note("-", "PROCESS", "state=waiting");
					self.log(format!("Waiting for {name} to start."));
				}
				(Some(_), false) => {
					self.event_log.note("-", "PROCESS", "state=stopped");
					self.log(format!("{name} is no longer running."));
				}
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

		// Stopping first frees graph slots for the hosts started.
		for ip in to_stop {
			self.stop_host(ip);
		}
		for ip in to_start {
			if self.stop_requested.load(Ordering::Relaxed) {
				return;
			}
			self.try_start_host(&ip.to_string(), None, true);
			self.apply_host_name(ip);
		}
		let json = self.flows_json(running, pids.len(), &listed, flows.len());
		(self.events.process_flows)(json);
	}

	/// The process and its remote hosts, for the user interface: { running, instances, tracing, note, total, flows: [...] }.
	fn flows_json(&self, running: bool, instances: usize, listed: &[&process_net::Flow], total: usize) -> Value {
		let p = self.process.lock().unwrap();
		let items: Vec<Value> = listed
			.iter()
			.map(|f| {
				let monitored = p.hosts.get(&f.remote).is_some_and(|h| h.monitored);
				let session = if monitored { self.host_session(&normalize_host_key(&f.remote.to_string())) } else { None };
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
		crate::rt::spawn_blocking(move || {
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
		let Some(session) = self.host_session(&normalize_host_key(&ip.to_string())) else { return };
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
			let Some(i) = st.host_sessions.iter().position(|(_, s)| s.lock().host_key == key) else { return };
			let (_, session) = st.host_sessions.remove(i);
			st.sessions.retain(|s| !Arc::ptr_eq(s, &session));
			let monitor = st.monitors.iter().position(|m| Arc::ptr_eq(&m.session, &session)).map(|i| st.monitors.remove(i));
			(session, monitor)
		};
		let (session, monitor) = removed;
		if let Some(m) = monitor {
			crate::rt::block_on(m.stop());
		}
		self.event_log.remove_session(session.id, "host-unused");
		self.unwire_session_events(&session);
		self.event_log.note(&key, "HOST_END", "reason=unused");
		if let Some(w) = self.data.current_writer() {
			w.remove_session(&session, clock::now_unix_ms());
		}
		let name = session.lock().display_name.clone();
		self.log(format!(
			"Stopped pinging {name}: {} has not used it for {} seconds.",
			self.config.process_name.trim(),
			PROCESS_LINGER.as_secs()
		));
	}

	fn fail_start(&self) {
		self.event_log.finish();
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
		let (monitors, timers) = {
			let mut st = self.state.lock().unwrap();
			if !st.is_running {
				return; // start gave up on its own
			}
			(std::mem::take(&mut st.monitors), std::mem::take(&mut st.timers))
		};
		self.status("Stopping...");
		for t in timers {
			t.abort();
		}
		for m in &monitors {
			m.stop().await;
		}
		self.event_log.finish();
		// Closing files blocks, so it runs on a thread meant for that.
		let data = Arc::clone(&self.data);
		let _ = tokio::task::spawn_blocking(move || data.close_writer()).await;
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

	/// Changes the interval between pings of the running configuration (and of hosts it starts later).
	pub fn set_ping_interval(&self, interval_ms: i32) -> Result<(), String> {
		if !is_valid_ping_interval_ms(interval_ms as i64) {
			return Err(format!("The ping interval must be from {MIN_PING_INTERVAL_MS} to {MAX_PING_INTERVAL_MS} milliseconds."));
		}
		let mut st = self.state.lock().unwrap();
		if st.interval_ms != interval_ms && st.is_running && !self.stop_requested.load(Ordering::Relaxed) {
			self.event_log.note("-", "INTERVAL", format!("interval={}", fmt_interval(interval_ms)));
		}
		st.interval_ms = interval_ms;
		for m in &st.monitors {
			m.set_interval_ms(interval_ms);
		}
		Ok(())
	}

	/// Applies changed settings to the run in progress: the ping timeout and maximum hops (for pings sent from now on), and
	/// whether graph data is saved to disk and the event log written.  (The payload size is read for every ping, and the retention
	/// every time data is pruned.)  Blocks (it may create files), so call it on a blocking thread.
	pub fn apply_settings(&self) {
		// Even if the run is stopping: the data stays loaded.
		self.apply_saving(false);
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
			// The session first: it must know about a longer timeout before any ping is sent with it (see RunWriter).
			m.session.set_timeout_ms(timeout_ms);
			m.set_timeout_ms(timeout_ms);
			m.set_max_hops(max_hops);
		}
		self.apply_event_logging();
	}

	/// Starts or stops saving graph data to disk, as the settings say (what was kept in memory is saved then).  The writer
	/// goes on as before; only where its data goes changes.
	fn apply_saving(&self, starting: bool) {
		let _w = self.writer_lock.lock().unwrap();
		// Held throughout, so that the run (if it is stopping) does not release it meanwhile.
		let run_lock = self.run_lock.lock().unwrap();
		let on = self.save_to_disk();
		match self.data.set_saving(on, run_lock.is_some()) {
			Ok(changed) if changed && !starting => self.log(if on {
				"Saving graph data to disk from now on, with what was kept in memory."
			} else {
				"Stopped saving graph data to disk.  It is kept in memory from now on."
			}),
			Ok(_) => {}
			Err(e) => self.log(format!("Unable to save the graph data that was kept in memory (it stays in memory, and saving it is tried again while running): {e}")),
		}
	}

	fn release_run_lock(&self) {
		self.run_lock.lock().unwrap().take();
	}

	/// Discards data older than the retention (and the files that hold only such data, if saving to disk), and summarizes.
	fn prune_saved_data(&self, now: i64) {
		let log = Arc::clone(&self.events.log);
		let deleted = self.data.apply_retention(self.retention_ms(), now, &move |m| log(m));
		if deleted > 0 {
			self.log(format!("Deleted {deleted} saved data file{} older than the configuration keeps.", if deleted == 1 { "" } else { "s" }));
		}
	}

	/// The data set's writer, started if needed.  Call with `writer_lock` held.
	fn run_writer(&self) -> Arc<RunWriter> {
		let flush = self.settings.lock().unwrap().data_flush_interval_seconds.max(1);
		let log = Arc::clone(&self.events.log);
		self.data.writer(flush, Arc::new(move |m| log(m)))
	}

	fn wire_session_events(&self, session: &Arc<MonitoringSession>) {
		let id = session.add_listener(Arc::new(RunListener { shared: Arc::clone(&self.shared) }));
		let log_id = session.add_listener(self.event_log.add_session(session));
		self.state.lock().unwrap().listeners.push((Arc::clone(session), id, log_id));
	}

	fn unwire_session_events(&self, session: &Arc<MonitoringSession>) {
		let removed = {
			let mut st = self.state.lock().unwrap();
			let pos = st.listeners.iter().position(|(s, _, _)| Arc::ptr_eq(s, session));
			pos.map(|i| st.listeners.remove(i))
		};
		if let Some((s, id, log_id)) = removed {
			s.remove_listener(id);
			s.remove_listener(log_id);
		}
	}
}

/// "1s" or "250ms".
fn fmt_interval(ms: i32) -> String {
	if ms % 1000 == 0 {
		format!("{}s", ms / 1000)
	} else {
		format!("{ms}ms")
	}
}

/// Counts the results of the sessions of a run.
struct RunListener {
	shared: Arc<RunShared>,
}

impl SessionListener for RunListener {
	fn on_event(&self, _s: &MonitoringSession, _st: &SessionState, event: &SessionEvent) {
		match event {
			SessionEvent::SampleCompleted { sample, .. } => {
				self.shared.sent.fetch_add(1, Ordering::Relaxed);
				if sample.is_lost() {
					self.shared.lost.fetch_add(1, Ordering::Relaxed);
				}
			}
			SessionEvent::SampleVoided { previous, .. } => {
				self.shared.sent.fetch_sub(1, Ordering::Relaxed);
				if previous.is_lost() {
					self.shared.lost.fetch_sub(1, Ordering::Relaxed);
				}
			}
			_ => {}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::settings::Settings;
	use crate::storage::config_data;
	use crate::storage::convert::Hints;

	/// A real run (on the simulated network), with saving turned on and off while it goes on.
	#[test]
	fn saving_is_switched_during_a_run() {
		let _alone = crate::send_phase::ONE_TEST_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
		let root = std::env::temp_dir().join(format!("pt-run-switch-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&root);
		let config = PingConfiguration {
			guid: "test-guid".into(),
			display_name: "Test".into(),
			hosts: vec!["sim:demo".into()],
			ping_interval_ms: 100,
			do_trace_route: false,
			..Default::default()
		};
		// (Event logging stays off: it would write to the real data folder.)
		let mut st = Settings::default();
		st.data_flush_interval_seconds = 1;
		st.ping_timeout_ms = 200;
		let settings: SharedSettings = Arc::new(Mutex::new(st));
		assert!(!settings.lock().unwrap().save_session_data && !settings.lock().unwrap().event_logging);
		let data = Arc::new(config_data::ConfigDataSet::new(&root, &config.guid, "Test", false).unwrap());
		let logged = Arc::new(Mutex::new(Vec::<String>::new()));
		let l2 = Arc::clone(&logged);
		let lock = data.try_acquire_run_lock().unwrap().unwrap();
		let run = PingSession::new(config, Arc::clone(&settings), Arc::clone(&data), lock, PingSessionEvents {
			session_created: Box::new(|_| {}),
			log: Arc::new(move |m| l2.lock().unwrap().push(m)),
			status_changed: Box::new(|_| {}),
			stopped: Box::new(|| {}),
			process_flows: Box::new(|_| {}),
		});
		let files = || config_data::storage_usage(&root).1;
		let wait_for = |what: &str, done: &dyn Fn() -> bool| {
			let started = std::time::Instant::now();
			while !done() {
				assert!(started.elapsed() < Duration::from_secs(20), "{what}: {:?}", logged.lock().unwrap());
				std::thread::sleep(Duration::from_millis(50));
			}
		};
		assert!(run.start());
		wait_for("kept in memory", &|| data.has_memory());
		assert_eq!(files(), 0);
		settings.lock().unwrap().save_session_data = true;
		run.apply_settings();
		assert!(!data.has_memory());
		let saved = files();
		assert!(saved > 0);
		settings.lock().unwrap().save_session_data = false;
		run.apply_settings();
		let size = config_data::storage_usage(&root).0;
		wait_for("kept in memory again", &|| data.has_memory());
		assert_eq!(config_data::storage_usage(&root).0, size, "nothing more is written");
		crate::rt::block_on(run.stop());
		assert!(data.has_memory());
		assert_eq!(config_data::storage_usage(&root).0, size);
		// Turned on after the run: every ping that got a result is saved.
		assert!(data.set_saving(true, false).unwrap());
		let sent = run.sent_count();
		let count = |d: &config_data::ConfigDataSet| {
			let (s, mut n) = (d.slot(1).unwrap(), 0);
			let now = clock::now_unix_ms();
			s.query_all(now / 60_000 - 3, 60_000, 5, |_, r| n = r.iter().map(|c| c.1.n.iter().map(|n| *n as i64).sum::<i64>()).sum());
			n
		};
		let n = count(&data);
		assert!(n > 5 && n <= sent && n >= sent - 10, "{n} of {sent}");
		let loaded = config_data::ConfigDataSet::load(&root, "test-guid", "Test", &Hints::default(), &|m| panic!("{m}")).unwrap();
		assert_eq!(count(&loaded), n);
		let logged = logged.lock().unwrap().clone();
		assert_eq!(logged.iter().filter(|m| m.contains("Saving graph data to disk from now on")).count(), 1, "{logged:?}");
		assert_eq!(logged.iter().filter(|m| m.contains("Stopped saving graph data")).count(), 1, "{logged:?}");
		let _ = std::fs::remove_dir_all(&root);
	}
}
