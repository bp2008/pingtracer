//! All data collected in one graph slot of a configuration: one [`HopSeries`] per row (per TTL in a traced route; row 1
//! for a host pinged directly), the table of responding addresses, and route events.  The host in the slot (its
//! occupant) can change: the rows continue, and a [`RouteEventKind::Host`] event marks the change.
//!
//! Thread safety: the data is in a [`SessionState`] behind a mutex.  Events are delivered to listeners while the mutex is
//! held, so that they observe changes in exactly the order they happened; listeners must therefore do nothing but queue
//! work, and must not lock the session again (Rust's mutex is not re-entrant: that would deadlock).  They receive the
//! locked state as an argument for anything they need to read.

use super::hop_series::{ColumnStats, HopSeries};
use super::records::*;
use crate::clock;
use crate::ping::Pinger;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, OnceLock};
use super::codec::HostDesc;
use super::store::ConfigStore;

/// An address reappearing at a hop after this long without being seen there produces a new route event.
pub const ADDRESS_REAPPEAR_MS: i64 = 10 * 60 * 1000;
/// New addresses at a hop within this long after the hop first replied are considered part of route discovery.
pub const HOP_LEARNING_MS: i64 = 30 * 1000;
const MAX_ROUTE_EVENTS: usize = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum SessionMode {
	/// Every TTL from 1 to the destination is pinged each cycle (continuous traceroute).
	TraceRoute = 1,
	/// Only the destination is pinged.  Its data is in row 1.
	Direct = 2,
}

impl SessionMode {
	pub fn from_u8(v: u8) -> SessionMode {
		if v == 2 { SessionMode::Direct } else { SessionMode::TraceRoute }
	}
	pub fn json_name(self) -> &'static str {
		match self {
			SessionMode::Direct => "direct",
			SessionMode::TraceRoute => "trace",
		}
	}
}

/// Something that happened to a session.  Delivered to listeners with the session locked.
pub enum SessionEvent<'a> {
	/// A pending record was completed.
	SampleCompleted { ttl: u8, sample: PingSample },
	/// A completed record was voided.  Carries the record as it was before.
	SampleVoided { ttl: u8, previous: PingSample },
	/// A ping was sent: a pending record was added at this time.
	PingSent { ttl: u8, time_ms: i64 },
	/// A pending record was voided before its result came: no [`SessionEvent::SampleCompleted`] follows for it.
	PendingVoided { ttl: u8, time_ms: i64 },
	AddressAdded { id: u16, ip: IpAddr },
	HostnameResolved { id: u16, host: &'a str },
	RouteEvent(RouteEvent),
	/// The destination TTL, replied TTLs, interval, timeout, history, or running state changed.
	StateChanged,
}

/// Receives a session's events.  `Send + Sync` means it can be shared between threads (the compiler checks this).
pub trait SessionListener: Send + Sync {
	fn on_event(&self, session: &MonitoringSession, state: &SessionState, event: &SessionEvent);
}

#[derive(Default)]
struct HopRouteState {
	first_reply_ms: Option<i64>,
	last_seen: HashMap<u16, i64>,
}

/// A host that was in a slot, from a time on.
#[derive(Clone, Debug, PartialEq)]
pub struct Occupant {
	/// From when (Unix ms).
	pub since_unix_ms: i64,
	pub key: String,
	pub mode: SessionMode,
	pub display_name: String,
	/// The change was made by editing the configuration (rather than by a monitored process using another host).
	pub configured: bool,
}

/// The most occupants a session remembers (a busy process changes them often).
const MAX_OCCUPANTS: usize = 1000;

/// The mutable data of a session.  Read it through [`MonitoringSession::lock`].
pub struct SessionState {
	/// The host in the slot now: its host entry (trimmed and lower-cased) or, for a configuration that monitors a process,
	/// its address.
	pub host_key: String,
	pub mode: SessionMode,
	/// The slot's hosts since the oldest one known, oldest first: changes are recorded as they happen and read back from
	/// the saved route events.  The last one is the current host, except in a session read from old data.
	pub occupants: Vec<Occupant>,
	/// The address being pinged.  May change when the host name resolves differently.
	pub target: IpAddr,
	pub display_name: String,
	/// Earliest time that data is kept for (Unix ms).  Advances as old data is pruned.
	pub data_start_unix_ms: i64,
	/// Periods between runs during which nothing was monitored (Unix ms, ascending), for drawing.
	pub gaps: Vec<(i64, i64)>,
	/// Every address this session has pinged as its destination, oldest first.
	pub targets: Vec<IpAddr>,
	pub is_running: bool,
	pub interval_ms: i32,
	pub timeout_ms: i32,
	/// TTL at which the destination replies, or 0 if unknown.  Always 0 in Direct mode (where the destination is row 1).
	pub destination_ttl: u8,
	/// Session time of the last record (approximate session end for loaded sessions).
	pub last_record_time_ms: i64,
	/// The saved data on disk answers for everything before this time (Unix ms), and memory for everything from it on:
	/// the records before it are ignored, and freed as their chunks empty.  i64::MIN when nothing is on disk (saving is
	/// off), i64::MAX when everything is (a configuration that is not running).
	pub disk_floor_unix: i64,
	pub addresses: AddressTable,
	hops: Vec<Option<HopSeries>>,
	replied: [bool; 256],
	route_state: Vec<Option<HopRouteState>>,
	route_events: Vec<RouteEvent>,
	/// The value of the last [`RouteEventKind::Interval`] event (recorded or loaded).
	interval_noted: Option<u32>,
	/// A longer timeout that pings sent before the timeout was lowered may still be waiting for, and until when.
	earlier_timeout_ms: i32,
	earlier_timeout_until_ms: i64,
	/// Looks up host names of new addresses (None disables lookups).
	hostname_resolver: Option<Arc<dyn Pinger>>,
	listeners: Arc<Vec<(u64, Arc<dyn SessionListener>)>>,
}

impl SessionState {
	pub fn hop(&self, ttl: u8) -> Option<&HopSeries> {
		self.hops[ttl as usize].as_ref()
	}

	/// Series that exist, in TTL order.
	pub fn hops(&self) -> impl Iterator<Item = &HopSeries> {
		self.hops.iter().flatten()
	}

	/// TTLs that have ever replied, ascending.
	pub fn replied_ttls(&self) -> Vec<u8> {
		(0..=255u8).filter(|&t| self.replied[t as usize]).collect()
	}

	pub fn route_events(&self) -> &[RouteEvent] {
		&self.route_events
	}
}

static NEXT_ID: AtomicU32 = AtomicU32::new(0);
static NEXT_LISTENER_ID: AtomicU64 = AtomicU64::new(1);

pub struct MonitoringSession {
	/// Unique in the process; the user interface refers to sessions by it.
	pub id: u32,
	/// Origin of the session times.  For a session rebuilt from saved segments, the start of the oldest one.
	pub start_unix_ms: i64,
	/// The configuration's graph slot, from 1 (see `docs/storage.md`).  The host in it is in [`SessionState::host_key`].
	pub slot: u32,
	/// True if loaded from a file to view, never to receive new data.
	pub read_only: bool,
	/// The configuration's saved data, which answers queries for times before `disk_floor_unix`.
	disk: OnceLock<Arc<ConfigStore>>,
	state: Mutex<SessionState>,
}

/// Normalizes a configuration host entry into a host key.
pub fn normalize_host_key(host: &str) -> String {
	host.trim().to_lowercase()
}

impl MonitoringSession {
	pub fn new(
		target: IpAddr,
		display_name: &str,
		mode: SessionMode,
		interval_ms: i32,
		timeout_ms: i32,
		start_unix_ms: i64,
		read_only: bool,
		host_key: Option<&str>,
		slot: u32,
	) -> Arc<MonitoringSession> {
		let start = if start_unix_ms > 0 { start_unix_ms } else { clock::now_unix_ms() };
		let host_key = match host_key {
			Some(k) if !k.trim().is_empty() => k.to_string(),
			_ => normalize_host_key(&target.to_string()),
		};
		let display_name = if display_name.trim().is_empty() { target.to_string() } else { display_name.to_string() };
		Arc::new(MonitoringSession {
			id: NEXT_ID.fetch_add(1, Ordering::Relaxed) + 1,
			start_unix_ms: start,
			slot,
			read_only,
			disk: OnceLock::new(),
			state: Mutex::new(SessionState {
				occupants: vec![Occupant { since_unix_ms: start, key: host_key.clone(), mode, display_name: display_name.clone(), configured: false }],
				host_key,
				mode,
				target,
				display_name,
				data_start_unix_ms: start,
				gaps: Vec::new(),
				targets: vec![target],
				is_running: false,
				interval_ms,
				timeout_ms,
				destination_ttl: 0,
				last_record_time_ms: 0,
				disk_floor_unix: i64::MIN,
				addresses: AddressTable::default(),
				hops: (0..256).map(|_| None).collect(),
				replied: [false; 256],
				route_state: (0..256).map(|_| None).collect(),
				route_events: Vec::new(),
				interval_noted: None,
				earlier_timeout_ms: 0,
				earlier_timeout_until_ms: i64::MIN,
				hostname_resolver: None,
				listeners: Arc::new(Vec::new()),
			}),
		})
	}

	/// Locks the session's data.  Hold the guard briefly; never lock a session from within a listener.
	pub fn lock(&self) -> MutexGuard<'_, SessionState> {
		// A poisoned mutex (a thread panicked while holding it) is still usable; the data is plain values.
		self.state.lock().unwrap_or_else(|e| e.into_inner())
	}

	/// Current session time in milliseconds.
	pub fn now_ms(&self) -> i64 {
		(clock::now_unix_ms() - self.start_unix_ms).max(0)
	}

	pub fn to_unix_ms(&self, session_ms: i64) -> i64 {
		self.start_unix_ms + session_ms
	}

	fn emit(&self, st: &SessionState, event: SessionEvent) {
		for (_, l) in st.listeners.iter() {
			l.on_event(self, st, &event);
		}
	}

	/// Adds a listener; returns an id for [`remove_listener`](Self::remove_listener).
	pub fn add_listener(&self, listener: Arc<dyn SessionListener>) -> u64 {
		let id = NEXT_LISTENER_ID.fetch_add(1, Ordering::Relaxed);
		let mut st = self.lock();
		let mut list: Vec<_> = st.listeners.iter().cloned().collect();
		list.push((id, listener));
		st.listeners = Arc::new(list);
		id
	}

	pub fn remove_listener(&self, id: u64) {
		let mut st = self.lock();
		if st.listeners.iter().any(|(i, _)| *i == id) {
			let list: Vec<_> = st.listeners.iter().filter(|(i, _)| *i != id).cloned().collect();
			st.listeners = Arc::new(list);
		}
	}

	pub fn set_hostname_resolver(&self, resolver: Option<Arc<dyn Pinger>>) {
		self.lock().hostname_resolver = resolver;
	}

	// ----- Recording -----

	/// Records that a ping is being sent now to the given TTL, returning a handle used to complete it.
	pub fn begin_ping(&self, st: &mut SessionState, ttl: u8) -> RecordHandle {
		let now = self.now_ms();
		if now > st.last_record_time_ms {
			st.last_record_time_ms = now;
		}
		let hop = st.hops[ttl as usize].get_or_insert_with(|| HopSeries::new(ttl));
		let handle = hop.begin(now);
		// The record's time (kept non-decreasing, so it can be later than now).
		let time_ms = hop.last_time_ms();
		self.emit(st, SessionEvent::PingSent { ttl, time_ms });
		handle
	}

	/// Completes a pending ping.  `from` is the replying address (None for loss).  Returns false if the record no longer
	/// exists or was already completed.
	pub fn complete_ping(self: &Arc<Self>, st: &mut SessionState, ttl: u8, handle: RecordHandle, success: bool, rtt_ms: i64, from: Option<IpAddr>) -> bool {
		if st.hops[ttl as usize].is_none() {
			return false;
		}
		let (mut addr, mut rtt) = (ADDR_NONE, RTT_LOST);
		if success {
			addr = from.map(|ip| self.get_address_id(st, ip)).unwrap_or(ADDR_NONE);
			rtt = clamp_rtt(rtt_ms);
		}
		let Some(completed) = st.hops[ttl as usize].as_mut().unwrap().complete(handle, rtt, addr) else { return false };
		if success {
			self.on_reply(st, ttl, addr, completed.time_ms);
		}
		self.emit(st, SessionEvent::SampleCompleted { ttl, sample: completed });
		true
	}

	/// Voids a record (completed or pending) so that it is excluded from all statistics.
	pub fn void_ping(&self, st: &mut SessionState, ttl: u8, handle: RecordHandle) -> bool {
		let Some(hop) = st.hops[ttl as usize].as_mut() else { return false };
		let Some(previous) = hop.make_void(handle) else { return false };
		let no_replies_left = hop.reply_count == 0;
		if previous.is_completed() {
			self.emit(st, SessionEvent::SampleVoided { ttl, previous });
		} else {
			self.emit(st, SessionEvent::PendingVoided { ttl, time_ms: previous.time_ms });
		}
		if previous.is_success() && no_replies_left && st.replied[ttl as usize] {
			// The only replies at this TTL turned out to be bogus (e.g. echoes from beyond the destination).
			st.replied[ttl as usize] = false;
			self.emit(st, SessionEvent::StateChanged);
		}
		true
	}

	/// Appends completed records for one TTL (disk loading).
	pub fn load_records(&self, ttl: u8, records: &[PingSample]) {
		if records.is_empty() {
			return;
		}
		let mut st = self.lock();
		let st = &mut *st;
		let hop = st.hops[ttl as usize].get_or_insert_with(|| HopSeries::new(ttl));
		for r in records {
			hop.append_completed(*r);
			if r.time_ms > st.last_record_time_ms {
				st.last_record_time_ms = r.time_ms;
			}
			if r.is_success() {
				st.replied[ttl as usize] = true;
			}
		}
	}

	/// Adds an address without starting a host name lookup (disk loading).  Returns its id.
	pub fn load_address(&self, ip: IpAddr) -> u16 {
		self.lock().addresses.get_or_add(ip).0
	}

	pub fn load_hostname(&self, id: u16, host: &str) {
		self.lock().addresses.set_hostname(id, host.to_string());
	}

	/// Sets the destination TTL without recording a route event (disk loading).
	pub fn load_destination_ttl(&self, ttl: u8) {
		let mut st = self.lock();
		st.destination_ttl = if st.mode == SessionMode::Direct { 0 } else { ttl };
	}

	pub fn load_route_event(&self, e: RouteEvent) {
		let mut st = self.lock();
		st.route_events.push(e);
		if e.kind == RouteEventKind::DestinationTtl && st.mode != SessionMode::Direct {
			st.destination_ttl = e.ttl;
		}
		if e.kind == RouteEventKind::Host {
			// The new host's route is not known yet.
			st.destination_ttl = 0;
		}
		if e.kind == RouteEventKind::Interval {
			st.interval_noted = Some(e.value);
		}
		Self::apply_target_event(&mut st, e);
		if e.time_ms > st.last_record_time_ms {
			st.last_record_time_ms = e.time_ms;
		}
	}

	/// Records that an address was this session's destination at some time (disk loading).
	pub fn note_target(&self, ip: IpAddr) {
		let mut st = self.lock();
		if !st.targets.contains(&ip) {
			st.targets.push(ip);
		}
	}

	/// For a loaded or imported Target event, makes its address the current target.
	fn apply_target_event(st: &mut SessionState, e: RouteEvent) {
		if e.kind != RouteEventKind::Target {
			return;
		}
		if let Some(ip) = st.addresses.address(e.value as u16) {
			st.target = ip;
			if !st.targets.contains(&ip) {
				st.targets.push(ip);
			}
		}
	}

	fn get_address_id(self: &Arc<Self>, st: &mut SessionState, ip: IpAddr) -> u16 {
		let (id, added) = st.addresses.get_or_add(ip);
		if added {
			self.emit(st, SessionEvent::AddressAdded { id, ip });
			self.start_hostname_lookup(st, id, ip);
		}
		id
	}

	/// Ensures an address is in the table (e.g. the target) and returns its id.
	pub fn ensure_address(self: &Arc<Self>, ip: IpAddr) -> u16 {
		let mut st = self.lock();
		self.get_address_id(&mut st, ip)
	}

	fn on_reply(&self, st: &mut SessionState, ttl: u8, addr: u16, time_ms: i64) {
		if !st.replied[ttl as usize] {
			st.replied[ttl as usize] = true;
			self.emit(st, SessionEvent::StateChanged);
		}
		let rs = st.route_state[ttl as usize].get_or_insert_with(HopRouteState::default);
		let first = *rs.first_reply_ms.get_or_insert(time_ms);
		let new_event = match rs.last_seen.get(&addr) {
			Some(&last) => time_ms - last > ADDRESS_REAPPEAR_MS,
			None => true,
		};
		rs.last_seen.insert(addr, time_ms);
		if new_event {
			let initial = time_ms - first < HOP_LEARNING_MS;
			self.add_route_event(st, RouteEvent { time_ms, kind: RouteEventKind::HopAddress, ttl, value: addr as u32, initial });
		}
	}

	fn add_route_event(&self, st: &mut SessionState, e: RouteEvent) {
		if st.route_events.len() >= MAX_ROUTE_EVENTS {
			st.route_events.drain(..MAX_ROUTE_EVENTS / 10);
		}
		st.route_events.push(e);
		self.emit(st, SessionEvent::RouteEvent(e));
	}

	/// Sets the destination TTL, recording a route event when it changes.  `initial`: part of route discovery rather than
	/// a route change.
	pub fn set_destination_ttl(&self, st: &mut SessionState, ttl: u8, initial: bool) {
		if ttl == st.destination_ttl {
			return;
		}
		let old = st.destination_ttl;
		st.destination_ttl = ttl;
		let e = RouteEvent { time_ms: self.now_ms(), kind: RouteEventKind::DestinationTtl, ttl, value: old as u32, initial: initial || old == 0 };
		self.add_route_event(st, e);
		self.emit(st, SessionEvent::StateChanged);
	}

	pub fn set_running(&self, running: bool) {
		let mut st = self.lock();
		if st.is_running != running {
			st.is_running = running;
			self.emit(&st, SessionEvent::StateChanged);
			self.note_interval(&mut st);
		}
	}

	/// While running, records the interval in effect when it differs from the one last recorded: see
	/// [`RouteEventKind::Interval`].
	fn note_interval(&self, st: &mut SessionState) {
		if !st.is_running {
			return;
		}
		let value = st.interval_ms.max(1) as u32;
		if st.interval_noted == Some(value) {
			return;
		}
		st.interval_noted = Some(value);
		self.add_route_event(st, RouteEvent { time_ms: self.now_ms(), kind: RouteEventKind::Interval, ttl: 0, value, initial: true });
	}

	/// Puts another host in the slot (or the same host in the other mode): its rows continue from now on with the new
	/// host's data, and a [`RouteEventKind::Host`] event marks the change.  `configured`: the configuration was edited (as
	/// opposed to a monitored process using another host).  Returns false if that host is in the slot already.
	pub fn set_occupant(self: &Arc<Self>, key: &str, mode: SessionMode, display_name: &str, target: IpAddr, configured: bool) -> bool {
		self.set_occupant_at(key, mode, display_name, target, configured, self.now_ms())
	}

	/// [`set_occupant`](Self::set_occupant) at a given session time (tests).
	pub fn set_occupant_at(self: &Arc<Self>, key: &str, mode: SessionMode, display_name: &str, target: IpAddr, configured: bool, now: i64) -> bool {
		let mut st = self.lock();
		if st.host_key == key && st.mode == mode {
			return false;
		}
		st.host_key = key.to_string();
		st.mode = mode;
		if !display_name.trim().is_empty() {
			st.display_name = display_name.to_string();
		}
		self.get_address_id(&mut st, target);
		st.target = target;
		if !st.targets.contains(&target) {
			st.targets.push(target);
		}
		// The new host's route is learned anew.
		for r in st.route_state.iter_mut() {
			*r = None;
		}
		st.destination_ttl = 0;
		let o = Occupant { since_unix_ms: self.to_unix_ms(now), key: key.to_string(), mode, display_name: st.display_name.clone(), configured };
		st.occupants.push(o);
		if st.occupants.len() > MAX_OCCUPANTS {
			st.occupants.drain(..MAX_OCCUPANTS / 10);
		}
		let e = RouteEvent { time_ms: now, kind: RouteEventKind::Host, ttl: 0, value: if configured { HOST_CONFIGURED } else { 0 }, initial: false };
		self.add_route_event(&mut st, e);
		self.emit(&st, SessionEvent::StateChanged);
		true
	}

	/// Sets the slot's earlier hosts (disk loading: from the saved [`RouteEventKind::Host`] events, which tell when each
	/// came), keeping the current host last.
	pub fn set_occupants(&self, mut list: Vec<Occupant>) {
		let mut st = self.lock();
		list.sort_by_key(|o| o.since_unix_ms);
		match list.last_mut() {
			Some(o) if o.key == st.host_key && o.mode == st.mode => o.display_name = st.display_name.clone(),
			last => {
				let since = last.map_or(self.start_unix_ms, |o| o.since_unix_ms + 1);
				list.push(Occupant { since_unix_ms: since, key: st.host_key.clone(), mode: st.mode, display_name: st.display_name.clone(), configured: false });
			}
		}
		st.occupants = list;
	}

	/// Updates the target: before a resumed run, or during a run when the host name resolves to a different address.  A
	/// different address is recorded as a Target route event, and the monitor pings it from its next cycle on.  Returns
	/// true if the address changed.
	pub fn update_target(self: &Arc<Self>, target: IpAddr, display_name: &str, timeout_ms: Option<i32>) -> bool {
		let mut st = self.lock();
		let changed = target != st.target;
		if changed {
			let id = self.get_address_id(&mut st, target);
			st.target = target;
			if !st.targets.contains(&target) {
				st.targets.push(target);
			}
			let e = RouteEvent { time_ms: self.now_ms(), kind: RouteEventKind::Target, ttl: 0, value: id as u32, initial: false };
			self.add_route_event(&mut st, e);
		}
		if !display_name.trim().is_empty() && st.display_name != display_name {
			st.display_name = display_name.to_string();
			let (key, mode) = (st.host_key.clone(), st.mode);
			if let Some(o) = st.occupants.last_mut().filter(|o| o.key == key && o.mode == mode) {
				o.display_name = display_name.to_string();
			}
		}
		if let Some(t) = timeout_ms {
			self.set_timeout_locked(&mut st, t);
		}
		self.emit(&st, SessionEvent::StateChanged);
		changed
	}

	/// Changes the ping timeout (the monitor's own timeout is changed separately).
	pub fn set_timeout_ms(&self, timeout_ms: i32) {
		let mut st = self.lock();
		if timeout_ms == st.timeout_ms {
			return;
		}
		self.set_timeout_locked(&mut st, timeout_ms);
		self.emit(&st, SessionEvent::StateChanged);
	}

	fn set_timeout_locked(&self, st: &mut SessionState, timeout_ms: i32) {
		let longest = self.longest_pending_timeout_ms(st);
		if timeout_ms < longest {
			// Pings already sent keep the longer timeout; remember it until they have all had their chance to finish.
			st.earlier_timeout_ms = longest;
			st.earlier_timeout_until_ms = self.now_ms() + longest as i64;
		}
		st.timeout_ms = timeout_ms;
	}

	/// The longest time a ping sent recently may still be waiting for its result.  Records older than this (plus a margin)
	/// will not change any more.
	pub fn longest_pending_timeout_ms(&self, st: &SessionState) -> i32 {
		if self.now_ms() < st.earlier_timeout_until_ms { st.timeout_ms.max(st.earlier_timeout_ms) } else { st.timeout_ms }
	}

	/// Forgets which addresses each hop has answered from, so that a resumed run treats the route it finds as discovery.
	pub fn reset_route_tracking(&self) {
		let mut st = self.lock();
		for r in st.route_state.iter_mut() {
			*r = None;
		}
	}

	/// Sets the data start and the gaps between runs, notifying listeners if they changed.
	pub fn set_history(&self, data_start_unix_ms: i64, gaps: Vec<(i64, i64)>) {
		let mut st = self.lock();
		if data_start_unix_ms == st.data_start_unix_ms && gaps == st.gaps {
			return;
		}
		st.data_start_unix_ms = data_start_unix_ms;
		st.gaps = gaps;
		self.emit(&st, SessionEvent::StateChanged);
	}

	pub fn set_interval_ms(&self, interval_ms: i32) {
		let mut st = self.lock();
		if st.interval_ms != interval_ms {
			st.interval_ms = interval_ms;
			self.emit(&st, SessionEvent::StateChanged);
			self.note_interval(&mut st);
		}
	}

	// ----- Saved data -----

	/// Connects the session to its configuration's saved data.
	pub fn attach_disk(&self, store: &Arc<ConfigStore>) {
		let _ = self.disk.set(Arc::clone(store));
	}

	/// Moves the boundary between saved and in-memory data (see [`SessionState::disk_floor_unix`]).
	pub fn set_disk_floor(&self, unix_ms: i64) {
		let mut st = self.lock();
		st.disk_floor_unix = unix_ms;
		let rel = match unix_ms {
			i64::MIN | i64::MAX => unix_ms,
			t => t - self.start_unix_ms,
		};
		for h in st.hops.iter_mut().flatten() {
			h.set_floor(rel);
		}
	}

	/// What the saved data should say about the slot's current host.
	pub fn descriptor(&self, st: &SessionState) -> HostDesc {
		HostDesc {
			slot: self.slot,
			key: st.host_key.clone(),
			mode: st.mode,
			display_name: st.display_name.clone(),
			interval_ms: st.interval_ms,
			timeout_ms: st.timeout_ms,
			dest_ttl: st.destination_ttl,
			targets: st.targets.clone(),
			replied: st.replied_ttls(),
		}
	}

	/// What the saved data should say about the host that was in the slot at `unix_ms`.
	pub fn descriptor_at(&self, st: &SessionState, unix_ms: i64) -> HostDesc {
		let mut d = self.descriptor(st);
		let i = st.occupants.partition_point(|o| o.since_unix_ms <= unix_ms);
		if let Some(o) = i.checked_sub(1).map(|i| &st.occupants[i]) {
			if o.key != d.key || o.mode != d.mode {
				d.key = o.key.clone();
				d.mode = o.mode;
				d.display_name = o.display_name.clone();
				d.dest_ttl = 0;
			}
		}
		d
	}

	/// The times from which the slot had another host, after `from_unix_ms` (for splitting records by host).
	pub fn occupant_changes_after(&self, st: &SessionState, from_unix_ms: i64) -> Vec<i64> {
		st.occupants.iter().map(|o| o.since_unix_ms).filter(|&t| t > from_unix_ms).collect()
	}

	/// Takes what the saved data says about the slot's newest host (loading); `last_seen` is when it last had data (Unix ms).
	pub fn load_descriptor(&self, d: &HostDesc, last_seen: i64) {
		let mut st = self.lock();
		st.host_key = d.key.clone();
		st.mode = d.mode;
		st.display_name = d.display_name.clone();
		if let Some(o) = st.occupants.last_mut() {
			o.key = d.key.clone();
			o.mode = d.mode;
			o.display_name = d.display_name.clone();
		}
		if last_seen > self.start_unix_ms {
			st.last_record_time_ms = st.last_record_time_ms.max(last_seen - self.start_unix_ms);
		}
		for t in &d.targets {
			if !st.targets.contains(t) {
				st.targets.push(*t);
			}
		}
		if let Some(t) = d.targets.last() {
			st.target = *t;
		}
		if d.mode != SessionMode::Direct {
			st.destination_ttl = d.dest_ttl;
		}
		for &t in &d.replied {
			st.replied[t as usize] = true;
		}
	}

	/// The session id of an address read from disk, adding it (with its host name) if needed.
	fn address_from_disk(&self, st: &mut SessionState, ip: IpAddr, host: &str) -> u16 {
		let (id, added) = st.addresses.get_or_add(ip);
		if id == ADDR_NONE {
			return id;
		}
		if added {
			self.emit(st, SessionEvent::AddressAdded { id, ip });
		}
		if !host.is_empty() && st.addresses.hostname(id).is_none() {
			st.addresses.set_hostname(id, host.to_string());
			self.emit(st, SessionEvent::HostnameResolved { id, host });
		}
		id
	}

	/// Answers a column query from the saved data and memory together.  `send` receives the results with the session
	/// locked (see "Consistency" in hub.rs).  Reading the disk happens without the lock; should the boundary between
	/// disk and memory move meanwhile (a summary was just written), the disk is read again.
	pub fn query_all(&self, start_col: i64, ms_per_col: i64, col_count: usize, send: impl FnOnce(&SessionState, &[(u8, ColumnStats, usize)])) {
		let store = self.disk.get();
		loop {
			let floor = self.lock().disk_floor_unix;
			let disk = store.filter(|_| floor != i64::MIN && ms_per_col > 0).map(|s| s.query(self.slot, start_col, ms_per_col, col_count, floor));
			let mut st = self.lock();
			if st.disk_floor_unix != floor {
				continue;
			}
			let mut results = self.query(&mut st, start_col, ms_per_col, col_count);
			if let Some(d) = disk.filter(|d| !d.hops.is_empty()) {
				let ids: Vec<u16> = d.addrs.iter().map(|a| self.address_from_disk(&mut st, a.ip, &a.host)).collect();
				for (ttl, cols) in d.hops {
					let i = match results.iter().position(|r| r.0 == ttl) {
						Some(i) => i,
						None => {
							results.push((ttl, ColumnStats::new(col_count), 0));
							results.len() - 1
						}
					};
					let r = &mut results[i];
					for (c, s) in cols.iter().enumerate() {
						let addr = if s.addr == super::stats::NO_ADDR { ADDR_NONE } else { ids[s.addr as usize] };
						if r.1.add_stats(c, s, addr) {
							r.2 += 1;
						}
					}
				}
				results.sort_by_key(|r| r.0);
			}
			send(&st, &results);
			return;
		}
	}

	// ----- Query / prune -----

	/// Aggregates every hop into time-aligned columns: (ttl, stats, non-empty column count) for hops with data.
	pub fn query(&self, st: &mut SessionState, start_col: i64, ms_per_col: i64, col_count: usize) -> Vec<(u8, ColumnStats, usize)> {
		let mut results = Vec::new();
		if ms_per_col <= 0 || col_count == 0 {
			return results;
		}
		for h in st.hops.iter_mut().flatten() {
			if h.count == 0 {
				continue;
			}
			let mut stats = ColumnStats::new(col_count);
			let non_empty = h.aggregate(self.start_unix_ms, start_col, ms_per_col, &mut stats);
			if non_empty > 0 {
				results.push((h.ttl, stats, non_empty));
			}
		}
		results
	}

	/// Discards data recorded before `cutoff_unix_ms`.  Records are dropped in whole chunks, so a little older data may remain.
	pub fn prune_before_unix(&self, cutoff_unix_ms: i64) {
		if cutoff_unix_ms <= self.start_unix_ms {
			return;
		}
		let cutoff = cutoff_unix_ms - self.start_unix_ms;
		let mut st = self.lock();
		for h in st.hops.iter_mut().flatten() {
			h.prune_older_than(cutoff);
		}
		let remove = st.route_events.iter().take_while(|e| e.time_ms < cutoff).count();
		// The interval in effect at the cutoff is kept: the graph needs it for the data after it.
		let keep = st.route_events[..remove].iter().rposition(|e| e.kind == RouteEventKind::Interval);
		let kept = keep.map(|i| st.route_events[i]);
		st.route_events.drain(..remove);
		if let Some(e) = kept {
			st.route_events.insert(0, e);
		}
	}

	// ----- Reverse DNS -----

	fn start_hostname_lookup(self: &Arc<Self>, st: &mut SessionState, id: u16, ip: IpAddr) {
		let Some(resolver) = st.hostname_resolver.clone() else { return };
		if let Some(cached) = DNS_CACHE.lock().unwrap().get(&ip).cloned() {
			if !cached.is_empty() {
				st.addresses.set_hostname(id, cached.clone());
				self.emit(st, SessionEvent::HostnameResolved { id, host: &cached });
			}
			return;
		}
		let session = Arc::clone(self);
		// Runs on the async runtime; the lookup itself runs on a blocking thread (see Pinger::reverse_lookup).
		crate::rt::spawn(async move {
			let host = {
				let _permit = DNS_CONCURRENCY.acquire().await;
				resolver.reverse_lookup(ip).await
			};
			let host = host.filter(|h| !h.trim().is_empty() && *h != ip.to_string()).unwrap_or_default();
			DNS_CACHE.lock().unwrap().insert(ip, host.clone());
			if !host.is_empty() {
				let mut st = session.lock();
				st.addresses.set_hostname(id, host.clone());
				session.emit(&st, SessionEvent::HostnameResolved { id, host: &host });
			}
		});
	}
}

static DNS_CACHE: LazyLock<Mutex<HashMap<IpAddr, String>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static DNS_CONCURRENCY: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
