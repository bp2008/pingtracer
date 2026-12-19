//! Saves a running configuration's data to its [`ConfigStore`] (format version 6; see `docs/storage.md`): one writer per
//! run, for all of the run's sessions (slots).  A slot's records are saved under the host that was in the slot when each
//! was sent.
//!
//! Every flush (each `dataFlushIntervalSeconds`) writes a full-resolution frame of everything that can no longer change:
//! completed pings older than the longest ping timeout plus a margin, so a reply that comes late but within the timeout is
//! never missed.  The frame covers the time from the end of the previous one to that point (split at local midnight, where
//! the day files change).  Whenever that crosses a 15-minute mark (UTC), a frame of 1-minute summaries is made for the 15
//! minutes from the session data in memory, and the sessions' disk floor moves up to the mark: from then on the disk answers
//! for that time, and memory before it is freed.  A frame that fails to be written is kept and tried again at the next
//! flush; the floor does not move meanwhile, so nothing is lost while the disk is full, for example.
//!
//! Lock ordering: the writer's state, then a session's lock, then the writer's event queue.

use super::codec::*;
use super::records::*;
use super::session::{MonitoringSession, SessionEvent, SessionListener, SessionState};
use super::stats::NO_ADDR;
use super::store::{Accumulator, ConfigStore, M1_FRAME_MS, Tier};
use crate::clock::{self, local};
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

/// A ping is saved once it is this long past its timeout.
const STABLE_MARGIN_MS: i64 = 2000;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Queues route events (runs under the session's lock, so it only queues).
struct WriterListener {
	queue: Arc<Mutex<Vec<RouteEvent>>>,
}

impl SessionListener for WriterListener {
	fn on_event(&self, _s: &MonitoringSession, _st: &SessionState, event: &SessionEvent) {
		if let SessionEvent::RouteEvent(e) = event {
			lock(&self.queue).push(*e);
		}
	}
}

struct Entry {
	session: Arc<MonitoringSession>,
	/// Per TTL: the logical index of the next record to save.
	cursors: Vec<i64>,
	listener: Option<u64>,
	queue: Arc<Mutex<Vec<RouteEvent>>>,
	/// When the session stopped being monitored; it is let go once everything up to then is saved.
	ended: Option<i64>,
	/// The description last saved in a catalog.
	saved_desc: Option<HostDesc>,
	last_seen: i64,
}

/// What one flush took from a session.
struct HostData {
	desc: HostDesc,
	/// The addresses the pings and events refer to, by the session's address id: (address, host name).
	addrs: HashMap<u16, (IpAddr, String)>,
	/// (ttl, pings as (Unix time, rtt, session address id or ADDR_NONE)).
	series: Vec<(u8, Vec<(i64, u16, u16)>)>,
	/// (Unix time, kind, ttl, value as in RouteEvent, initial).
	events: Vec<(i64, RouteEventKind, u8, u32, bool)>,
}

impl HostData {
	/// The frame's id for a session address id.
	fn addr(&self, id: u16, table: &mut AddrTable) -> u32 {
		match self.addrs.get(&id) {
			Some((ip, host)) => table.id(*ip, Some(host)),
			None => NO_ADDR,
		}
	}
}

/// A frame waiting to be written.
enum Pending {
	Raw(i64, i64, RawBatch),
	Events(i64, i64, EventBatch),
}

struct State {
	entries: Vec<Entry>,
	/// Everything before this has been taken from the sessions (Unix ms); `pending` holds what is not written yet.
	raw_to: i64,
	/// 1-minute summaries are written up to here, and the sessions' disk floor is here.
	m1_to: i64,
	pending: Vec<Pending>,
	closed: bool,
	failing: bool,
	/// Pings dropped because their time was before the data already saved (the clock was set back).
	dropped: u64,
}

pub type LogFn = Arc<dyn Fn(String) + Send + Sync>;

pub struct RunWriter {
	pub store: Arc<ConfigStore>,
	state: Mutex<State>,
	log: LogFn,
}

impl RunWriter {
	/// Starts saving a run.  `flush_interval_seconds` = 0 starts no timer (tests flush by hand).
	pub fn new(store: Arc<ConfigStore>, flush_interval_seconds: i32, log: LogFn) -> Arc<RunWriter> {
		Self::new_at(store, flush_interval_seconds, log, clock::now_unix_ms())
	}

	pub fn new_at(store: Arc<ConfigStore>, flush_interval_seconds: i32, log: LogFn, now: i64) -> Arc<RunWriter> {
		// Never before what is saved already: frames must not overlap.
		let start = now.max(store.coverage_end());
		let w = Arc::new(RunWriter {
			store,
			state: Mutex::new(State {
				entries: Vec::new(),
				raw_to: start,
				m1_to: start,
				pending: Vec::new(),
				closed: false,
				failing: false,
				dropped: 0,
			}),
			log,
		});
		if flush_interval_seconds > 0 {
			// The task holds only a weak reference, so it ends once the writer is gone or closed.
			let weak: Weak<RunWriter> = Arc::downgrade(&w);
			let period = std::time::Duration::from_secs(flush_interval_seconds.max(1) as u64);
			crate::rt::spawn(async move {
				let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
				loop {
					interval.tick().await;
					let Some(w) = weak.upgrade() else { return };
					if lock(&w.state).closed {
						return;
					}
					// File I/O blocks, so it runs on a thread meant for that rather than an async worker thread.
					let _ = tokio::task::spawn_blocking(move || w.flush()).await;
				}
			});
		}
		w
	}

	/// Starts saving a session (from what it receives from now on).
	pub fn add_session(&self, session: &Arc<MonitoringSession>) {
		let mut st = lock(&self.state);
		if st.closed {
			return;
		}
		let m1_to = st.m1_to;
		if let Some(e) = st.entries.iter_mut().find(|e| Arc::ptr_eq(&e.session, session)) {
			if e.ended.take().is_some() && e.listener.is_none() {
				e.listener = Some(session.add_listener(Arc::new(WriterListener { queue: Arc::clone(&e.queue) })));
			}
			return;
		}
		session.attach_disk(&self.store);
		session.set_disk_floor(m1_to);
		let cursors = {
			let s = session.lock();
			let mut c = vec![0i64; 256];
			for h in s.hops() {
				c[h.ttl as usize] = h.end_index();
			}
			c
		};
		let queue = Arc::new(Mutex::new(Vec::new()));
		let listener = Some(session.add_listener(Arc::new(WriterListener { queue: Arc::clone(&queue) })));
		st.entries.push(Entry { session: Arc::clone(session), cursors, listener, queue, ended: None, saved_desc: None, last_seen: i64::MIN });
	}

	/// Stops saving a session whose monitor has stopped (what it has is still saved).
	pub fn remove_session(&self, session: &Arc<MonitoringSession>, now: i64) {
		let mut st = lock(&self.state);
		if let Some(e) = st.entries.iter_mut().find(|e| Arc::ptr_eq(&e.session, session)) {
			e.ended = Some(now);
			if let Some(id) = e.listener.take() {
				session.remove_listener(id);
			}
		}
	}

	pub fn flush(&self) {
		let mut st = lock(&self.state);
		if !st.closed {
			self.flush_locked(&mut st, false, false, clock::now_unix_ms());
		}
	}

	/// Flushes as at time `now` (tests).
	#[cfg(test)]
	pub fn flush_at(&self, now: i64) {
		let mut st = lock(&self.state);
		if !st.closed {
			self.flush_locked(&mut st, false, false, now);
		}
	}

	/// Writes everything and closes the files.  `final_flush`: the monitors have stopped, so every completed ping is
	/// written whatever its age, and the sessions are then read from disk only.  Otherwise (saving was turned off while the
	/// run goes on) only what can no longer change is written, and the sessions keep the rest in memory.
	pub fn close(&self, final_flush: bool) {
		self.close_at(final_flush, clock::now_unix_ms());
	}

	pub fn close_at(&self, final_flush: bool, now: i64) {
		let mut st = lock(&self.state);
		if st.closed {
			return;
		}
		for e in st.entries.iter_mut() {
			if let Some(id) = e.listener.take() {
				e.session.remove_listener(id);
			}
		}
		let ok = self.flush_locked(&mut st, final_flush, true, now);
		st.closed = true;
		if ok && final_flush {
			for e in &st.entries {
				e.session.set_disk_floor(i64::MAX);
			}
		} else if !ok {
			(self.log)("Some graph data could not be saved; it is kept in memory until PingTracer closes.".into());
		}
		st.entries.clear();
		self.store.close_files(true, now);
	}

	/// Saved up to (1-minute summaries; the disk floor), and taken from the sessions up to (Unix ms).
	#[cfg(test)]
	pub fn progress(&self) -> (i64, i64) {
		let st = lock(&self.state);
		(st.m1_to, st.raw_to)
	}

	/// Returns true if everything taken from the sessions is written.
	fn flush_locked(&self, st: &mut State, final_flush: bool, partial_summary: bool, now: i64) -> bool {
		self.take(st, final_flush, now);
		if !self.write_pending(st) {
			return false;
		}
		// 1-minute summaries, 15 minutes at a time (and what there is at the end).
		loop {
			let w = st.m1_to;
			let mark = (w.div_euclid(M1_FRAME_MS) + 1) * M1_FRAME_MS;
			let b = if mark <= st.raw_to {
				mark
			} else if partial_summary && st.raw_to > w {
				st.raw_to
			} else {
				break;
			};
			let batch = summarize(&st.entries, w, b);
			if let Err(e) = self.store.append_summary(Tier::M1, w, b, &batch) {
				self.failed(st, &e);
				return false;
			}
			st.m1_to = b;
			for e in &st.entries {
				e.session.set_disk_floor(b);
			}
			// Sessions no longer monitored are let go once all of their data is saved.
			let gone: Vec<Arc<MonitoringSession>> = st.entries.iter().filter(|e| e.ended.is_some_and(|t| t <= b)).map(|e| Arc::clone(&e.session)).collect();
			if !gone.is_empty() {
				st.entries.retain(|e| !e.ended.is_some_and(|t| t <= b));
				for s in gone {
					s.set_disk_floor(i64::MAX);
				}
			}
		}
		self.save_catalog(st, now);
		if st.failing {
			st.failing = false;
			(self.log)("Saving graph data works again.".into());
		}
		true
	}

	/// Takes what can no longer change from the sessions, as frames waiting to be written.
	fn take(&self, st: &mut State, final_flush: bool, now: i64) {
		let from = st.raw_to;
		// The end: everything sent before it is complete (or void) and will not change.
		let mut to = if final_flush { now } else { i64::MAX };
		for e in &st.entries {
			let s = e.session.lock();
			if final_flush {
				to = to.max(e.session.to_unix_ms(s.last_record_time_ms) + 1);
			} else {
				to = to.min(now - (e.session.longest_pending_timeout_ms(&s) as i64 + STABLE_MARGIN_MS));
			}
		}
		if to == i64::MAX {
			to = now - STABLE_MARGIN_MS;
		}
		// A ping still waiting for its result (normally there is none this old) holds the end back.
		for e in &st.entries {
			let s = e.session.lock();
			let origin = e.session.start_unix_ms;
			for h in s.hops() {
				to = to.min(origin + h.stable_end(e.cursors[h.ttl as usize], to - origin));
			}
		}
		if to <= from {
			return;
		}
		let mut hosts: Vec<HostData> = Vec::new();
		for e in st.entries.iter_mut() {
			let s = e.session.lock();
			let origin = e.session.start_unix_ms;
			// One part per host the slot had in this time (nearly always one).
			let changes = e.session.occupant_changes_after(&s, from);
			let part_of = |t: i64| changes.partition_point(|&c| c <= t);
			let mut parts: Vec<HostData> = (0..=changes.len())
				.map(|i| HostData {
					desc: e.session.descriptor_at(&s, if i == 0 { from } else { changes[i - 1] }),
					addrs: HashMap::new(),
					series: Vec::new(),
					events: Vec::new(),
				})
				.collect();
			let note = |data: &mut HostData, id: u16| -> bool {
				if id == ADDR_NONE {
					return false;
				}
				if !data.addrs.contains_key(&id) {
					let Some(ip) = s.addresses.address(id) else { return false };
					data.addrs.insert(id, (ip, s.addresses.hostname(id).unwrap_or("").to_string()));
				}
				true
			};
			let mut list = Vec::new();
			for h in s.hops() {
				list.clear();
				h.copy_stable_records(&mut e.cursors[h.ttl as usize], to - origin, &mut list);
				let mut pings: Vec<Vec<(i64, u16, u16)>> = vec![Vec::new(); parts.len()];
				for r in &list {
					let t = origin + r.time_ms;
					if t < from {
						st.dropped += 1;
						continue;
					}
					let p = part_of(t);
					let a = if !r.is_lost() && note(&mut parts[p], r.addr) { r.addr } else { ADDR_NONE };
					pings[p].push((t, r.rtt, a));
				}
				for (p, pings) in pings.into_iter().enumerate() {
					if let Some(last) = pings.last() {
						e.last_seen = e.last_seen.max(last.0);
						parts[p].series.push((h.ttl, pings));
					}
				}
			}
			{
				let mut q = lock(&e.queue);
				// At the end, all of them (an event's time is the session clock's, which may differ a little).
				let take = if final_flush { q.len() } else { q.iter().filter(|ev| origin + ev.time_ms < to).count() };
				// Events are queued in time order.
				for ev in q.drain(..take) {
					let t = (origin + ev.time_ms).clamp(from, to - 1);
					let p = part_of(t);
					if !ev.kind.has_address() || note(&mut parts[p], ev.value as u16) {
						parts[p].events.push((t, ev.kind, ev.ttl, ev.value, ev.initial));
					}
				}
			}
			hosts.extend(parts.into_iter().filter(|d| !d.series.is_empty() || !d.events.is_empty()));
		}
		// Frames: full resolution per local day; route events (again) in the 1-minute file of their UTC month.
		let mut a = from;
		while a < to {
			let b = local::next_midnight_unix_ms(a).min(to);
			st.pending.push(Pending::Raw(a, b, raw_batch(&hosts, a, b)));
			a = b;
		}
		let mut events: Vec<i64> = hosts.iter().flat_map(|h| h.events.iter().map(|e| e.0)).collect();
		events.sort();
		let mut i = 0;
		while i < events.len() {
			let (_, month_end) = Tier::M1.period(events[i]);
			let j = events.partition_point(|&t| t < month_end);
			let (a, b) = (events[i], events[j - 1] + 1);
			st.pending.push(Pending::Events(a, b, event_batch(&hosts, a, b)));
			i = j;
		}
		st.raw_to = to;
	}

	fn write_pending(&self, st: &mut State) -> bool {
		while !st.pending.is_empty() {
			let r = match &st.pending[0] {
				Pending::Raw(a, b, batch) => self.store.append_raw(*a, *b, batch),
				Pending::Events(a, b, batch) => self.store.append_events(*a, *b, batch),
			};
			if let Err(e) = r {
				self.failed(st, &e);
				return false;
			}
			st.pending.remove(0);
		}
		true
	}

	/// Saves the descriptions of hosts that are new or changed (but for the destination hop, which the data frames
	/// record).  When a host last had data is told by the data itself (see [`ConfigStore::hosts_seen`]).
	fn save_catalog(&self, st: &mut State, now: i64) {
		let mut list = Vec::new();
		let mut which = Vec::new();
		for (i, e) in st.entries.iter().enumerate() {
			let desc = e.session.descriptor(&e.session.lock());
			if !e.saved_desc.as_ref().is_some_and(|s| s.covers(&desc)) {
				list.push((desc, e.last_seen));
				which.push(i);
			}
		}
		if list.is_empty() {
			return;
		}
		match self.store.append_catalog(now, &list) {
			Ok(()) => {
				for (i, (d, _)) in which.into_iter().zip(list) {
					st.entries[i].saved_desc = Some(d);
				}
			}
			Err(e) => self.failed(st, &e),
		}
	}

	fn failed(&self, st: &mut State, e: &io::Error) {
		if !st.failing {
			st.failing = true;
			(self.log)(format!("Unable to save graph data (it is kept in memory and saving is tried again at each flush): {e}"));
		}
	}

	#[cfg(test)]
	pub fn dropped(&self) -> u64 {
		lock(&self.state).dropped
	}
}

fn raw_batch(hosts: &[HostData], a: i64, b: i64) -> RawBatch {
	let mut batch = RawBatch::default();
	let mut table = AddrTable::default();
	for hd in hosts {
		let host = batch.hosts.len();
		let mut used = false;
		for (ttl, pings) in &hd.series {
			let lo = pings.partition_point(|p| p.0 < a);
			let hi = pings.partition_point(|p| p.0 < b);
			if lo == hi {
				continue;
			}
			let pings = pings[lo..hi].iter().map(|&(time, rtt, a)| RawPing { time, rtt, addr: hd.addr(a, &mut table) }).collect();
			batch.series.push(RawSeries { host, ttl: *ttl, pings });
			used = true;
		}
		for e in hd.events.iter().filter(|e| e.0 >= a && e.0 < b) {
			batch.events.push(event_rec(host, hd, e, &mut table));
			used = true;
		}
		if used {
			batch.hosts.push(hd.desc.clone());
		}
	}
	batch.addrs = table.entries;
	batch
}

fn event_batch(hosts: &[HostData], a: i64, b: i64) -> EventBatch {
	let mut batch = EventBatch::default();
	let mut table = AddrTable::default();
	for hd in hosts {
		let host = batch.hosts.len();
		let mut used = false;
		for e in hd.events.iter().filter(|e| e.0 >= a && e.0 < b) {
			batch.events.push(event_rec(host, hd, e, &mut table));
			used = true;
		}
		if used {
			batch.hosts.push(hd.desc.clone());
		}
	}
	batch.addrs = table.entries;
	batch.events.sort_by_key(|e| e.time);
	batch
}

fn event_rec(host: usize, hd: &HostData, e: &(i64, RouteEventKind, u8, u32, bool), table: &mut AddrTable) -> EventRec {
	let value = match e.1 {
		RouteEventKind::DestinationTtl => e.3 & 0xFF,
		RouteEventKind::Host | RouteEventKind::Interval => e.3,
		RouteEventKind::HopAddress | RouteEventKind::Target => hd.addr(e.3 as u16, table),
	};
	EventRec { host, time: e.0, kind: e.1, ttl: e.2, value, initial: e.4 }
}

/// 1-minute summaries of the sessions' records in [a, b), from memory.
fn summarize(entries: &[Entry], a: i64, b: i64) -> SummaryBatch {
	let mut acc = Accumulator::default();
	let mut records = Vec::new();
	for e in entries {
		let s = e.session.lock();
		let origin = e.session.start_unix_ms;
		let changes = e.session.occupant_changes_after(&s, a);
		// The accumulator's host index of each part (see `take`).
		let mut parts: Vec<Option<usize>> = vec![None; changes.len() + 1];
		for hop in s.hops() {
			records.clear();
			hop.records_in(a - origin, b - origin, &mut records);
			if records.is_empty() {
				continue;
			}
			let mut names: HashMap<u16, Option<(IpAddr, &str)>> = HashMap::new();
			for r in &records {
				let t = origin + r.time_ms;
				let p = changes.partition_point(|&c| c <= t);
				let hi = *parts[p].get_or_insert_with(|| acc.host(&e.session.descriptor_at(&s, if p == 0 { a } else { changes[p - 1] })));
				let addr = if r.is_lost() || r.addr == ADDR_NONE {
					None
				} else {
					*names.entry(r.addr).or_insert_with(|| s.addresses.address(r.addr).map(|ip| (ip, s.addresses.hostname(r.addr).unwrap_or(""))))
				};
				acc.add_ping(hi, hop.ttl, origin + r.time_ms, r.rtt, addr.map(|(ip, n)| (ip, Some(n))), Tier::M1.bucket_ms());
			}
		}
	}
	acc.finish(Tier::M1.bucket_ms())
}
