//! Traffic per process and remote address, collected from the trace (see [`super::etw`]), and the lifetime of the trace
//! session.

use super::etw::{NetEvent, Tracer};
use super::tables;
use super::{Flow, ProcessSummary};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

/// Traffic rates are averaged over this many whole seconds (the current, incomplete second is not counted).
const RATE_SECONDS: u64 = 3;
const BUCKETS: usize = RATE_SECONDS as usize + 1;
/// Remote addresses with no traffic for this long are forgotten.
const FORGET_FLOW_AFTER_MS: u64 = 10 * 60 * 1000;
/// TCP connections with no traffic for this long are forgotten (they are listed again if they send anything).
const FORGET_TCB_AFTER_MS: u64 = 60 * 60 * 1000;
/// Tracing continues this long after the process list was last requested.
const PICKER_KEEPALIVE: Duration = Duration::from_secs(60);
/// After tracing failed to start, it is tried again no sooner than this.
const RETRY_AFTER: Duration = Duration::from_secs(60);
/// Ports remembered per remote address.
const MAX_PORTS: usize = 6;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> u64 {
	static START: OnceLock<Instant> = OnceLock::new();
	START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

#[derive(Default)]
struct FlowAgg {
	sent: u64,
	recv: u64,
	/// Bytes per whole second: (second, sent, received), indexed by second modulo the count.
	buckets: [(u64, u64, u64); BUCKETS],
	last_ms: u64,
	tcp: bool,
	udp: bool,
	ports: Vec<u16>,
}

impl FlowAgg {
	fn add(&mut self, now: u64, port: u16, sent: bool, bytes: u64) {
		let sec = now / 1000;
		let b = &mut self.buckets[(sec % BUCKETS as u64) as usize];
		if b.0 != sec {
			*b = (sec, 0, 0);
		}
		if sent {
			self.sent += bytes;
			b.1 += bytes;
		} else {
			self.recv += bytes;
			b.2 += bytes;
		}
		self.last_ms = now;
		if port != 0 && !self.ports.contains(&port) && self.ports.len() < MAX_PORTS {
			self.ports.push(port);
		}
	}

	/// (sent, received) bytes per second over the last whole seconds.
	fn rates(&self, now: u64) -> (f64, f64) {
		let sec = now / 1000;
		let (mut s, mut r) = (0u64, 0u64);
		for b in &self.buckets {
			if b.0 < sec && b.0 + RATE_SECONDS >= sec {
				s += b.1;
				r += b.2;
			}
		}
		(s as f64 / RATE_SECONDS as f64, r as f64 / RATE_SECONDS as f64)
	}
}

struct Tcb {
	pid: u32,
	remote: SocketAddr,
	last_ms: u64,
}

#[derive(Default)]
struct Traffic {
	/// By process id, then remote address.
	flows: HashMap<u32, HashMap<IpAddr, FlowAgg>>,
	tcbs: HashMap<u64, Tcb>,
}

static TRAFFIC: Mutex<Option<Traffic>> = Mutex::new(None);

fn with_traffic<R>(f: impl FnOnce(&mut Traffic) -> R) -> R {
	let mut t = lock(&TRAFFIC);
	f(t.get_or_insert_with(Traffic::default))
}

/// Called on the trace thread for each decoded event.
pub fn on_event(e: NetEvent) {
	let now = now_ms();
	with_traffic(|t| match e {
		NetEvent::Udp { pid, remote, sent, bytes } => {
			let f = t.flows.entry(pid).or_default().entry(remote.ip()).or_default();
			f.udp = true;
			f.add(now, remote.port(), sent, bytes as u64);
		}
		NetEvent::TcpOpen { tcb, pid, remote } => {
			t.tcbs.insert(tcb, Tcb { pid, remote, last_ms: now });
		}
		NetEvent::TcpData { tcb, sent, bytes } => {
			let Some(c) = t.tcbs.get_mut(&tcb) else { return };
			c.last_ms = now;
			let (pid, remote) = (c.pid, c.remote);
			let f = t.flows.entry(pid).or_default().entry(remote.ip()).or_default();
			f.tcp = true;
			f.add(now, remote.port(), sent, bytes as u64);
		}
	});
}

fn prune() {
	let now = now_ms();
	with_traffic(|t| {
		for per_pid in t.flows.values_mut() {
			per_pid.retain(|_, f| now.saturating_sub(f.last_ms) < FORGET_FLOW_AFTER_MS);
		}
		t.flows.retain(|_, m| !m.is_empty());
		t.tcbs.retain(|_, c| now.saturating_sub(c.last_ms) < FORGET_TCB_AFTER_MS);
	});
}

// ----- Queries -----

fn flow_entry(out: &mut HashMap<IpAddr, Flow>, ip: IpAddr) -> &mut Flow {
	out.entry(ip).or_insert_with(|| Flow {
		remote: ip,
		tcp: false,
		udp: false,
		ports: Vec::new(),
		tcp_connections: 0,
		sent_bps: 0.0,
		recv_bps: 0.0,
		sent_total: 0,
		recv_total: 0,
		idle_ms: None,
	})
}

/// Adds the traced traffic and the open TCP connections of the given processes into flows by remote address.
fn collect(pids: &HashSet<u32>, connections: &[tables::TcpConnection], now: u64) -> HashMap<IpAddr, Flow> {
	let mut out: HashMap<IpAddr, Flow> = HashMap::new();
	with_traffic(|t| {
		for pid in pids {
			let Some(per_pid) = t.flows.get(pid) else { continue };
			for (ip, a) in per_pid {
				let f = flow_entry(&mut out, *ip);
				let (s, r) = a.rates(now);
				f.sent_bps += s;
				f.recv_bps += r;
				f.sent_total += a.sent;
				f.recv_total += a.recv;
				f.tcp |= a.tcp;
				f.udp |= a.udp;
				let idle = now.saturating_sub(a.last_ms);
				f.idle_ms = Some(f.idle_ms.map_or(idle, |i| i.min(idle)));
				for p in &a.ports {
					if !f.ports.contains(p) && f.ports.len() < MAX_PORTS {
						f.ports.push(*p);
					}
				}
			}
		}
	});
	for c in connections.iter().filter(|c| pids.contains(&c.pid)) {
		let f = flow_entry(&mut out, c.remote.ip());
		f.tcp = true;
		f.tcp_connections += 1;
		if !f.ports.contains(&c.remote.port()) && f.ports.len() < MAX_PORTS {
			f.ports.push(c.remote.port());
		}
	}
	out
}

pub fn flows_for(pids: &[u32]) -> Vec<Flow> {
	if pids.is_empty() {
		return Vec::new();
	}
	let pids: HashSet<u32> = pids.iter().copied().collect();
	let mut list: Vec<Flow> = collect(&pids, &tables::tcp_connections(), now_ms()).into_values().collect();
	list.sort_by(|a, b| b.rate().total_cmp(&a.rate()).then(b.tcp_connections.cmp(&a.tcp_connections)).then(a.remote.cmp(&b.remote)));
	list
}

/// How many programs with windows lead the picker's list, in the order Alt+Tab shows them.
const RECENT_PROGRAMS: usize = 5;

/// Programs whose windows Alt+Tab lists but that are no use to monitor: Explorer's folders, and the frames of Store apps
/// (whose own processes have no windows of their own).
const NOT_RECENT: [&str; 2] = ["explorer.exe", "applicationframehost.exe"];

/// The programs for the configuration editor's picker: first, up to [`RECENT_PROGRAMS`] with windows the user switched
/// to most recently (as Alt+Tab orders them), whether or not they use the network yet; then the others with open TCP
/// connections or traffic in the last minute, busiest first.  PingTracer itself and the system's own pseudo-processes
/// are left out.
pub fn process_summaries() -> Vec<ProcessSummary> {
	let now = now_ms();
	let procs = tables::processes();
	let connections = tables::tcp_connections();
	let own_pid = std::process::id();
	let own_name = std::env::current_exe().ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase())).unwrap_or_default();
	let name_of: HashMap<u32, String> = procs.iter().cloned().collect();
	let mut by_name: HashMap<String, (String, HashSet<u32>)> = HashMap::new();
	for (pid, name) in procs {
		if pid <= 4 || pid == own_pid || name.to_lowercase() == own_name {
			continue;
		}
		by_name.entry(name.to_lowercase()).or_insert_with(|| (name.clone(), HashSet::new())).1.insert(pid);
	}
	let instances: HashMap<String, usize> = by_name.iter().map(|(k, (_, pids))| (k.clone(), pids.len())).collect();
	let mut list: Vec<ProcessSummary> = by_name
		.into_values()
		.filter_map(|(name, pids)| {
			let flows: Vec<Flow> = collect(&pids, &connections, now)
				.into_values()
				.filter(|f| super::is_monitorable(f.remote) && (f.tcp_connections > 0 || f.idle_ms.is_some_and(|i| i < 60_000)))
				.collect();
			if flows.is_empty() {
				return None;
			}
			Some(ProcessSummary {
				name,
				instances: pids.len(),
				remotes: flows.len(),
				tcp_connections: flows.iter().map(|f| f.tcp_connections).sum(),
				sent_bps: flows.iter().map(|f| f.sent_bps).sum(),
				recv_bps: flows.iter().map(|f| f.recv_bps).sum(),
				recent: false,
			})
		})
		.collect();
	list.sort_by(|a, b| {
		(b.sent_bps + b.recv_bps).total_cmp(&(a.sent_bps + a.recv_bps)).then(b.remotes.cmp(&a.remotes)).then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
	});

	let mut recent: Vec<ProcessSummary> = Vec::new();
	for pid in tables::processes_by_recent_focus() {
		if recent.len() >= RECENT_PROGRAMS {
			break;
		}
		let Some(name) = name_of.get(&pid) else { continue };
		let key = name.to_lowercase();
		// PingTracer's own processes are not in `instances`.
		let Some(&count) = instances.get(&key) else { continue };
		if NOT_RECENT.contains(&key.as_str()) || recent.iter().any(|r| r.name.to_lowercase() == key) {
			continue;
		}
		let summary = match list.iter().position(|p| p.name.to_lowercase() == key) {
			Some(i) => list.remove(i),
			None => ProcessSummary { name: name.clone(), instances: count, remotes: 0, tcp_connections: 0, sent_bps: 0.0, recv_bps: 0.0, recent: false },
		};
		recent.push(ProcessSummary { recent: true, ..summary });
	}
	recent.extend(list);
	recent
}

// ----- The trace session's lifetime -----

#[derive(Default)]
struct Manager {
	users: usize,
	picker_until: Option<Instant>,
	tracer: Option<Tracer>,
	error: Option<(Instant, String)>,
	housekeeping: bool,
	shut_down: bool,
}

static MANAGER: Mutex<Option<Manager>> = Mutex::new(None);

fn with_manager<R>(f: impl FnOnce(&mut Manager) -> R) -> R {
	let mut m = lock(&MANAGER);
	f(m.get_or_insert_with(Manager::default))
}

fn ensure_running(m: &mut Manager) {
	if m.shut_down || m.tracer.is_some() || m.error.as_ref().is_some_and(|(t, _)| t.elapsed() < RETRY_AFTER) {
		return;
	}
	match Tracer::start() {
		Ok(t) => {
			m.tracer = Some(t);
			m.error = None;
			crate::logger::info("Network activity tracing started.");
		}
		Err(e) => {
			crate::logger::info(format!("Network activity tracing is not available: {e}"));
			m.error = Some((Instant::now(), e));
		}
	}
	if !m.housekeeping {
		m.housekeeping = true;
		let _ = std::thread::Builder::new().name("network trace housekeeping".into()).spawn(housekeeping);
	}
}

/// Every few seconds: forgets old traffic, and stops tracing once nothing needs it.
fn housekeeping() {
	loop {
		std::thread::sleep(Duration::from_secs(5));
		prune();
		let idle = with_manager(|m| {
			let unused = m.users == 0 && m.picker_until.is_none_or(|t| Instant::now() >= t);
			if unused { m.tracer.take() } else { None }
		});
		if let Some(t) = idle {
			t.stop();
			crate::logger::info("Network activity tracing stopped (nothing uses it).");
		}
	}
}

pub fn acquire() {
	with_manager(|m| {
		m.users += 1;
		ensure_running(m);
	});
}

pub fn release() {
	with_manager(|m| m.users = m.users.saturating_sub(1));
}

pub fn touch_picker() {
	with_manager(|m| {
		m.picker_until = Some(Instant::now() + PICKER_KEEPALIVE);
		ensure_running(m);
	});
}

pub fn tracing_status() -> Result<(), String> {
	with_manager(|m| {
		// A process configuration that is running retries now and then (a user may have been added to the group).
		if m.users > 0 {
			ensure_running(m);
		}
		match (&m.tracer, &m.error) {
			(Some(_), _) => Ok(()),
			(None, Some((_, e))) => Err(e.clone()),
			(None, None) => Err("Network activity tracing is not running.".into()),
		}
	})
}

pub fn shutdown() {
	let t = with_manager(|m| {
		m.shut_down = true;
		m.tracer.take()
	});
	if let Some(t) = t {
		t.stop();
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn rates_count_whole_seconds() {
		let mut f = FlowAgg::default();
		f.add(10_100, 443, true, 300);
		f.add(11_500, 443, true, 300);
		f.add(12_900, 443, false, 600);
		f.add(13_100, 443, true, 999); // the current second: not counted yet
		let (s, r) = f.rates(13_200);
		assert_eq!((s, r), (200.0, 200.0));
		// Three seconds later only the last second is in the window.
		let (s, r) = f.rates(16_000);
		assert_eq!((s, r), (333.0, 0.0));
		assert_eq!(f.ports, vec![443]);
		assert_eq!((f.sent, f.recv), (1599, 600));
	}

	/// Traces this process's own traffic: a UDP exchange with a public DNS server and an HTTP download, whose sizes are
	/// known, must show up with the right byte counts.  Needs the network and the right to trace (administrator, or the
	/// Performance Log Users group): cargo test process_net -- --ignored --nocapture
	#[test]
	#[ignore]
	fn traces_own_traffic() {
		use std::io::{Read, Write};
		// Connected before tracing starts: known from the provider's list of open connections.
		let mut early = std::net::TcpStream::connect(("www.google.com", 80)).unwrap();
		let early_remote = early.peer_addr().unwrap().ip().to_canonical();
		acquire();
		tracing_status().expect("tracing");
		std::thread::sleep(Duration::from_millis(1500));
		let pid = std::process::id();

		// UDP: a DNS query for example.com to 8.8.8.8.
		let sock = std::net::UdpSocket::bind("0.0.0.0:0").unwrap();
		sock.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
		let query: Vec<u8> = [&[0x12u8, 0x34, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0][..], b"examplecom ", &[0, 1, 0, 1]].concat();
		let mut udp_sent = 0;
		let mut udp_recv = 0;
		for _ in 0..5 {
			udp_sent += sock.send_to(&query, "8.8.8.8:53").unwrap();
			let mut buf = [0u8; 1500];
			if let Ok((n, _)) = sock.recv_from(&mut buf) {
				udp_recv += n;
			}
		}

		// TCP: an HTTP request to example.com, connected after tracing started.
		let mut tcp = std::net::TcpStream::connect(("example.com", 80)).unwrap();
		let tcp_remote = tcp.peer_addr().unwrap().ip().to_canonical();
		let request = b"GET / HTTP/1.1
Host: example.com
Connection: close

";
		tcp.write_all(request).unwrap();
		let mut body = Vec::new();
		tcp.read_to_end(&mut body).unwrap();

		let early_request = b"GET / HTTP/1.1
Host: www.google.com
Connection: close

";
		early.write_all(early_request).unwrap();
		let mut early_body = Vec::new();
		early.read_to_end(&mut early_body).unwrap();

		std::thread::sleep(Duration::from_millis(2500)); // events are delivered at least once a second
		let flows = flows_for(&[pid]);
		for f in &flows {
			println!("{:?}", f);
		}
		println!("events seen {}, undecoded {}", super::super::etw::EVENTS_SEEN.load(std::sync::atomic::Ordering::Relaxed),
			super::super::etw::EVENTS_UNDECODED.load(std::sync::atomic::Ordering::Relaxed));
		println!("udp sent {udp_sent} received {udp_recv}; tcp sent {} received {}", request.len(), body.len());
		let dns = flows.iter().find(|f| f.remote == "8.8.8.8".parse::<IpAddr>().unwrap()).expect("the DNS server is listed");
		assert!(dns.udp);
		assert_eq!(dns.sent_total, udp_sent as u64);
		assert_eq!(dns.recv_total, udp_recv as u64);
		let web = flows.iter().find(|f| f.remote == tcp_remote).expect("the web server is listed");
		assert!(web.tcp);
		assert_eq!(web.sent_total, request.len() as u64);
		// The provider counts the connection's FIN as a received byte (it takes one sequence number).
		assert!(web.recv_total == body.len() as u64 || web.recv_total == body.len() as u64 + 1, "{} / {}", web.recv_total, body.len());
		let g = flows.iter().find(|f| f.remote == early_remote).expect("the connection opened before tracing is listed");
		assert_eq!(g.sent_total, early_request.len() as u64);
		assert!(g.recv_total == early_body.len() as u64 || g.recv_total == early_body.len() as u64 + 1, "{} / {}", g.recv_total, early_body.len());
		release();
		shutdown();
	}

	/// The cost of tracing on its own: CPU time of this process while it only traces the whole computer's network
	/// activity for 30 seconds.  (2026-12-03: under one 15.6 ms timer tick, even with a 100 MB download during it, about
	/// 58,000 events.)  cargo test --release trace_cost -- --ignored --nocapture
	#[test]
	#[ignore]
	fn trace_cost() {
		use windows_sys::Win32::Foundation::FILETIME;
		use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
		let cpu_ms = || {
			let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
			let (mut a, mut b, mut k, mut u) = (z, z, z, z);
			// SAFETY: valid out pointers.
			unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut k, &mut u) };
			let t = |f: FILETIME| ((f.dwHighDateTime as u64) << 32 | f.dwLowDateTime as u64) as f64 / 10_000.0;
			t(k) + t(u)
		};
		acquire();
		tracing_status().expect("tracing");
		std::thread::sleep(Duration::from_secs(2));
		let seen0 = super::super::etw::EVENTS_SEEN.load(std::sync::atomic::Ordering::Relaxed);
		let c0 = cpu_ms();
		std::thread::sleep(Duration::from_secs(30));
		let c1 = cpu_ms();
		let seen = super::super::etw::EVENTS_SEEN.load(std::sync::atomic::Ordering::Relaxed) - seen0;
		println!("{seen} events in 30 s ({:.0}/s); CPU {:.1} ms ({:.3}% of one core, {:.2} µs per event)", seen as f64 / 30.0, c1 - c0, (c1 - c0) / 300.0,
			(c1 - c0) * 1000.0 / seen.max(1) as f64);
		release();
		shutdown();
	}
}
