//! Continuously monitors one target.  Once per interval it dispatches one "cycle": in traceroute mode, a ping to every TTL
//! from 1 to the destination's hop number, all sent at the same moment; in direct mode, a single ping to the destination.
//! Cycles may overlap (a cycle lasts until its slowest ping times out), which keeps the sampling cadence exact.
//!
//! Every ping is recorded in the session at send time as a pending record and completed in place when its result arrives,
//! so results can arrive in any order.  Route length is tracked continuously:
//! - An echo reply from the destination at a lower TTL than expected shortens the route immediately.
//! - A "TTL expired" reply at the expected destination TTL means the route got longer; the next cycles scan further.
//! - If the destination stops replying, extra TTLs are periodically probed in case it moved further away.
//! - Records at TTLs beyond the destination (which can only echo the destination's own reply) are voided.

use crate::ping::{PingOutcome, PingOutcomeKind, Pinger};
use crate::storage::records::{RTT_PENDING, RecordHandle};
use crate::storage::session::{MonitoringSession, SessionState};
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;
use tokio::time::{Duration, Instant};

const EXTENSION_TTLS: i32 = 6;
const EXTENSION_CYCLES: i32 = 5;
const CONFIRM_LENGTHEN_CYCLES: i32 = 3;
const SILENT_AFTER_UNANSWERED_PINGS: i32 = 10;
const SILENT_AFTER_NO_REPLY_MS: i64 = 5 * 60 * 1000;
const SILENT_PROBE_EVERY_N_CYCLES: i64 = 5;

pub struct RouteMonitorOptions {
	/// Ping every TTL up to the destination each cycle; otherwise only the destination.
	pub trace_route: bool,
	pub interval_ms: i32,
	/// Start paused (see [`RouteMonitor::set_paused`]).
	pub paused: bool,
	pub timeout_ms: i32,
	/// Largest TTL that will ever be probed.
	pub max_hops: i32,
}

/// One dispatch of pings.
struct Cycle {
	dispatched: Vec<(u8, RecordHandle)>,
	echoes: Vec<(u8, RecordHandle)>,
	min_echo_ttl: i32,
	expired_at_or_beyond_destination: bool,
	/// True if the destination's hop number was unknown when this cycle was dispatched.
	discovery: bool,
	/// The address this cycle's pings were sent to.
	target: IpAddr,
	remaining: usize,
}

/// Route tracking state.  Always locked after the session (lock order: session, then this).
struct TraceState {
	cycle_number: i64,
	consecutive_misses: i32,
	consecutive_beyond: i32,
	extension_cycles_left: i32,
	highest_reply_ttl: i32,
	discovery_logged: bool,
	/// Cycles with pings still in flight, by number.
	active: HashMap<i64, Cycle>,
	/// Set when monitoring stops; results arriving later are ignored.
	stopped: bool,
}

struct Lifecycle {
	started: bool,
	stop_called: bool,
	/// Set when the interval changes or pinging resumes: the next cycle is timed from now.
	reset: bool,
	/// Set when pinging resumes: a cycle is sent at once.
	run_now: bool,
	task: Option<crate::rt::JoinHandle<()>>,
}

pub struct RouteMonitor {
	pub session: Arc<MonitoringSession>,
	pinger: Arc<dyn Pinger>,
	trace_route: bool,
	direct_ttl: u8,
	interval_ms: AtomicI32,
	paused: AtomicBool,
	timeout_ms: AtomicI32,
	max_hops: AtomicI32,
	life: Mutex<Lifecycle>,
	wake: Notify,
	trace: Mutex<TraceState>,
	in_flight: AtomicI32,
	log: Box<dyn Fn(String) + Send + Sync>,
}

impl RouteMonitor {
	pub fn new(session: Arc<MonitoringSession>, pinger: Arc<dyn Pinger>, options: RouteMonitorOptions, log: Box<dyn Fn(String) + Send + Sync>) -> Arc<RouteMonitor> {
		Arc::new(RouteMonitor {
			session,
			pinger,
			trace_route: options.trace_route,
			direct_ttl: 128,
			interval_ms: AtomicI32::new(options.interval_ms.max(50)),
			paused: AtomicBool::new(options.paused),
			timeout_ms: AtomicI32::new(options.timeout_ms.clamp(100, 60000)),
			max_hops: AtomicI32::new(options.max_hops.clamp(1, 255)),
			life: Mutex::new(Lifecycle { started: false, stop_called: false, reset: false, run_now: false, task: None }),
			wake: Notify::new(),
			trace: Mutex::new(TraceState {
				cycle_number: 0,
				consecutive_misses: 0,
				consecutive_beyond: 0,
				extension_cycles_left: 0,
				highest_reply_ttl: 0,
				discovery_logged: false,
				active: HashMap::new(),
				stopped: false,
			}),
			in_flight: AtomicI32::new(0),
			log,
		})
	}

	/// The ping timeout.  A change applies to pings sent from then on.
	pub fn set_timeout_ms(&self, v: i32) {
		self.timeout_ms.store(v.clamp(100, 60000), Ordering::Relaxed);
	}

	/// Largest TTL that will be probed.  A change applies from the next cycle.
	pub fn set_max_hops(&self, v: i32) {
		self.max_hops.store(v.clamp(1, 255), Ordering::Relaxed);
	}

	pub fn set_interval_ms(&self, v: i32) {
		let v = v.max(50);
		let mut life = self.life.lock().unwrap();
		self.interval_ms.store(v, Ordering::Relaxed);
		self.session.set_interval_ms(v);
		if !self.paused.load(Ordering::Relaxed) {
			life.reset = true;
			self.wake.notify_one();
		}
	}

	/// While paused, the monitor stays started (the session keeps running and keeps its interval) but sends no pings.
	/// Unpausing sends a cycle at once and then one every interval.
	pub fn set_paused(&self, paused: bool) {
		let mut life = self.life.lock().unwrap();
		if self.paused.swap(paused, Ordering::Relaxed) == paused {
			return;
		}
		if !life.started || life.stop_called {
			return;
		}
		self.session.set_paused(paused);
		life.reset = true;
		life.run_now = !paused;
		self.wake.notify_one();
	}

	/// Starts monitoring.  Does nothing if already started, or if [`stop`](Self::stop) was called first.
	pub fn start(self: &Arc<Self>) {
		let mut life = self.life.lock().unwrap();
		if life.started || life.stop_called {
			return;
		}
		life.started = true;
		if !self.trace_route {
			let target = self.session.lock().target;
			self.session.ensure_address(target);
		}
		self.session.set_interval_ms(self.interval_ms.load(Ordering::Relaxed));
		self.session.set_paused(self.paused.load(Ordering::Relaxed));
		self.session.set_running(true);
		let me = Arc::clone(self);
		life.task = Some(crate::rt::spawn(async move { me.run_loop().await }));
	}

	async fn run_loop(self: Arc<Self>) {
		let mut next = Instant::now();
		loop {
			{
				let mut life = self.life.lock().unwrap();
				if life.stop_called {
					return;
				}
				let now = Instant::now();
				let interval = Duration::from_millis(self.interval_ms.load(Ordering::Relaxed) as u64);
				if life.run_now {
					life.run_now = false;
					life.reset = false;
					next = now; // dispatched below
				} else if life.reset {
					life.reset = false;
					next = now + interval;
				}
			}
			let paused = self.paused.load(Ordering::Relaxed);
			if !paused && Instant::now() >= next {
				self.run_cycle();
				let interval = Duration::from_millis(self.interval_ms.load(Ordering::Relaxed) as u64);
				next += interval;
				// After a stall (e.g. the computer slept), continue from now rather than catching up.
				if next <= Instant::now() {
					next = Instant::now() + interval;
				}
			}
			if paused {
				self.wake.notified().await;
			} else {
				tokio::select! {
					_ = tokio::time::sleep_until(next) => {}
					_ = self.wake.notified() => {}
				}
			}
		}
	}

	/// Stops dispatching new cycles.  Pings still in flight are not waited for: once monitoring stops their outcome is
	/// unknown, so their records are voided and late results are ignored.
	pub async fn stop(&self) {
		let task = {
			let mut life = self.life.lock().unwrap();
			life.stop_called = true;
			life.task.take()
		};
		self.wake.notify_one();
		let Some(task) = task else { return };
		let _ = task.await;
		self.abandon_in_flight();
		self.session.set_running(false);
	}

	fn abandon_in_flight(&self) {
		let mut st = self.session.lock();
		let mut tr = self.trace.lock().unwrap();
		tr.stopped = true;
		for (_, cycle) in tr.active.drain() {
			for (ttl, h) in cycle.dispatched {
				if st.hop(ttl).and_then(|hop| hop.try_get(h)).is_some_and(|s| s.rtt == RTT_PENDING) {
					self.session.void_ping(&mut st, ttl, h);
				}
			}
		}
	}

	/// Dispatches one cycle.
	fn run_cycle(self: &Arc<Self>) {
		let (number, target, ttls_handles) = {
			let mut st = self.session.lock();
			let mut tr = self.trace.lock().unwrap();
			tr.cycle_number += 1;
			let number = tr.cycle_number;
			// The target is read each cycle: it changes when the host name resolves to a different address.
			let target = st.target;
			// A host pinged directly is in row 1 (but the TTL sent is high enough to reach it).
			let ttls = if self.trace_route { self.choose_trace_ttls(&st, &mut tr) } else { vec![1u8] };
			let dispatched: Vec<(u8, RecordHandle)> = ttls.iter().map(|&ttl| (ttl, self.session.begin_ping(&mut st, ttl))).collect();
			if !dispatched.is_empty() {
				tr.active.insert(
					number,
					Cycle {
						dispatched: dispatched.clone(),
						echoes: Vec::new(),
						min_echo_ttl: i32::MAX,
						expired_at_or_beyond_destination: false,
						discovery: st.destination_ttl == 0,
						target,
						remaining: dispatched.len(),
					},
				);
			}
			(number, target, dispatched)
		};
		let timeout = self.timeout_ms.load(Ordering::Relaxed) as u32;
		for (ttl, handle) in ttls_handles {
			let me = Arc::clone(self);
			let ping_ttl = if self.trace_route { ttl } else { self.direct_ttl };
			self.in_flight.fetch_add(1, Ordering::Relaxed);
			let future = self.pinger.ping(target, ping_ttl, timeout);
			crate::rt::spawn(async move {
				let outcome = future.await;
				me.on_result(number, ttl, handle, outcome);
				me.in_flight.fetch_sub(1, Ordering::Relaxed);
			});
		}
	}

	fn choose_trace_ttls(&self, st: &SessionState, tr: &mut TraceState) -> Vec<u8> {
		let dest = st.destination_ttl as i32;
		let max_hops = self.max_hops.load(Ordering::Relaxed);
		let mut scan_max;
		if dest > 0 {
			scan_max = dest;
			if tr.extension_cycles_left == 0 && tr.consecutive_misses >= 5 && tr.consecutive_misses % 20 == 5 {
				tr.extension_cycles_left = EXTENSION_CYCLES;
			}
			if tr.extension_cycles_left > 0 {
				tr.extension_cycles_left -= 1;
				scan_max = dest + EXTENSION_TTLS;
			}
			if tr.consecutive_misses >= 60 && tr.consecutive_misses % 60 == 0 {
				scan_max = max_hops;
			}
		} else {
			scan_max = (tr.highest_reply_ttl + EXTENSION_TTLS).max(10);
			if tr.cycle_number % 30 == 1 {
				scan_max = max_hops;
			}
		}
		let scan_max = scan_max.min(max_hops);
		let now = self.session.now_ms();
		(1..=scan_max)
			.filter(|&ttl| ttl == dest || !is_silent(st, ttl as u8, now) || (tr.cycle_number + ttl as i64) % SILENT_PROBE_EVERY_N_CYCLES == 0)
			.map(|t| t as u8)
			.collect()
	}

	fn on_result(&self, number: i64, ttl: u8, handle: RecordHandle, outcome: PingOutcome) {
		let mut st = self.session.lock();
		let mut tr = self.trace.lock().unwrap();
		if tr.stopped {
			return; // monitoring stopped while this ping was in flight; its record was voided
		}
		// Take the cycle out while processing it, so that it and the rest of the state can be changed independently.
		let Some(mut cycle) = tr.active.remove(&number) else { return };
		if self.trace_route {
			self.process_trace_result(&mut st, &mut tr, &mut cycle, ttl, handle, outcome);
		} else {
			let ok = outcome.kind == PingOutcomeKind::EchoReply;
			self.session.complete_ping(&mut st, ttl, handle, ok, outcome.rtt_ms, if ok { Some(outcome.from.unwrap_or(cycle.target)) } else { None });
		}
		cycle.remaining -= 1;
		if cycle.remaining == 0 {
			if self.trace_route {
				self.end_trace_cycle(&mut st, &mut tr, &cycle);
			}
		} else {
			tr.active.insert(number, cycle);
		}
	}

	fn process_trace_result(&self, st: &mut SessionState, tr: &mut TraceState, cycle: &mut Cycle, ttl: u8, handle: RecordHandle, outcome: PingOutcome) {
		let stale = cycle.target != st.target;
		match outcome.kind {
			PingOutcomeKind::EchoReply => {
				let t = ttl as i32;
				if t > cycle.min_echo_ttl {
					// The destination already replied at a lower TTL in this cycle, so this TTL is beyond the destination.
					self.session.void_ping(st, ttl, handle);
					return;
				}
				self.session.complete_ping(st, ttl, handle, true, outcome.rtt_ms, Some(cycle.target));
				if t < cycle.min_echo_ttl {
					let session = &self.session;
					cycle.echoes.retain(|&(et, eh)| {
						if et as i32 > t {
							session.void_ping(st, et, eh);
							false
						} else {
							true
						}
					});
					cycle.min_echo_ttl = t;
				}
				cycle.echoes.push((ttl, handle));
				let dest = st.destination_ttl as i32;
				if (dest == 0 || t < dest) && !stale {
					// During discovery, replies from TTLs beyond the destination can arrive first; that is not a route change.
					self.session.set_destination_ttl(st, ttl, cycle.discovery);
					if !cycle.discovery {
						(self.log)(format!("{}: route shortened, destination is now hop {} (was {})", st.display_name, ttl, dest));
					}
				}
			}
			PingOutcomeKind::TtlExpired => {
				self.session.complete_ping(st, ttl, handle, true, outcome.rtt_ms, outcome.from);
				tr.highest_reply_ttl = tr.highest_reply_ttl.max(ttl as i32);
				let dest = st.destination_ttl as i32;
				if dest > 0 && ttl as i32 >= dest {
					cycle.expired_at_or_beyond_destination = true;
				}
			}
			PingOutcomeKind::Lost => {
				self.session.complete_ping(st, ttl, handle, false, 0, None);
			}
		}
	}

	fn end_trace_cycle(&self, st: &mut SessionState, tr: &mut TraceState, cycle: &Cycle) {
		let dest = st.destination_ttl as i32;
		if cycle.discovery && dest > 0 && !tr.discovery_logged {
			tr.discovery_logged = true;
			(self.log)(format!("{}: destination reached at hop {}", st.display_name, dest));
		}
		let stale = cycle.target != st.target;
		if stale {
			// Sent to the previous target: only clean up what lies beyond the destination (below).
		} else if cycle.min_echo_ttl != i32::MAX && dest > 0 && cycle.min_echo_ttl <= dest {
			tr.consecutive_misses = 0;
			tr.consecutive_beyond = 0;
			tr.extension_cycles_left = 0;
		} else if cycle.min_echo_ttl != i32::MAX && dest > 0 {
			// The destination replied, but only beyond the TTL where we thought it was.
			tr.consecutive_beyond += 1;
			if cycle.expired_at_or_beyond_destination || tr.consecutive_beyond >= CONFIRM_LENGTHEN_CYCLES {
				self.session.set_destination_ttl(st, cycle.min_echo_ttl as u8, false);
				(self.log)(format!("{}: route lengthened, destination is now hop {} (was {})", st.display_name, cycle.min_echo_ttl, dest));
				tr.consecutive_misses = 0;
				tr.consecutive_beyond = 0;
				tr.extension_cycles_left = 0;
			} else {
				tr.extension_cycles_left = tr.extension_cycles_left.max(1);
			}
		} else {
			tr.consecutive_misses += 1;
			tr.consecutive_beyond = 0;
			if cycle.expired_at_or_beyond_destination && dest > 0 {
				// A router answered at the destination's TTL, so the destination must be further away now.
				tr.extension_cycles_left = tr.extension_cycles_left.max(EXTENSION_CYCLES);
			}
		}
		// Anything recorded beyond the (possibly updated) destination is not a real hop.
		let final_dest = st.destination_ttl;
		if final_dest > 0 {
			for &(ttl, h) in &cycle.dispatched {
				if ttl > final_dest {
					self.session.void_ping(st, ttl, h);
				}
			}
		}
	}
}

/// A hop is silent if it has not answered many consecutive pings and has not answered at all for several minutes.
fn is_silent(st: &SessionState, ttl: u8, now: i64) -> bool {
	match st.hop(ttl) {
		Some(h) if h.sent_since_last_reply >= SILENT_AFTER_UNANSWERED_PINGS => h.last_reply_time_ms < 0 || now - h.last_reply_time_ms > SILENT_AFTER_NO_REPLY_MS,
		_ => false,
	}
}
