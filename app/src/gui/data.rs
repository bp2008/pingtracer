//! Everything the graphs display: a port of the browser interface's DataStore.js.
//!
//! Data is cached as time-aligned "columns".  For a zoom level of `ms` milliseconds per column, column c covers Unix time
//! [c * ms, (c + 1) * ms).  Because columns are aligned to absolute time, a cached column stays valid as the view scrolls,
//! and a live ping is added to exactly one column of each cached zoom level.
//!
//! Columns are cached in chunks of [`CHUNK_COLS`], loaded from the server with column queries.  Live pings received while
//! a chunk is loading are folded into it and then replaced by the query's answer (which the server guarantees includes
//! them).

use super::conn::Connection;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

pub const CHUNK_COLS: usize = 256;
const MAX_CHUNKS_PER_ZOOM: usize = 64;
const MAX_ZOOMS_PER_SESSION: usize = 12;
/// Queries sent and not yet answered.  Answers are taken once a frame, so this many is what one frame can ask for: enough
/// for every host of a few graphs (the server answers several at once, most in well under a millisecond), few enough that
/// after a quick series of zoom steps the server is not left working through views no longer shown.
const MAX_CONCURRENT_QUERIES: usize = 32;
/// The server's limit on columns per query, in chunks.
const MAX_CHUNKS_PER_QUERY: usize = 16;
/// Finer zoom levels than this many times the requested one are not used for provisional data (too many columns).
const MAX_PROVISIONAL_RATIO: i64 = 64;
/// How long individual live results are kept for [`Session::recent_health`].
const RECENT_KEEP_MS: f64 = 120_000.0;

pub const ADDR_NONE: u16 = 0xFFFF;
pub const RTT_LOST: u16 = 0xFFFF;
pub const FLAG_MULTI_ADDR: u8 = 1;
/// In the value of a [`RouteKind::Host`] event: the configuration was edited.
pub const HOST_CONFIGURED: i64 = 1;

/// Aggregated statistics for [`CHUNK_COLS`] columns of one hop.
#[derive(Clone)]
pub struct HopChunk {
	pub n: [u16; CHUNK_COLS],
	pub lost: [u16; CHUNK_COLS],
	pub min: [u16; CHUNK_COLS],
	pub max: [u16; CHUNK_COLS],
	pub sum: [f64; CHUNK_COLS],
	pub addr: [u16; CHUNK_COLS],
	pub flags: [u8; CHUNK_COLS],
}

impl HopChunk {
	fn new() -> Box<HopChunk> {
		Box::new(HopChunk {
			n: [0; CHUNK_COLS],
			lost: [0; CHUNK_COLS],
			min: [0; CHUNK_COLS],
			max: [0; CHUNK_COLS],
			sum: [0.0; CHUNK_COLS],
			addr: [ADDR_NONE; CHUNK_COLS],
			flags: [0; CHUNK_COLS],
		})
	}

	fn add(&mut self, i: usize, rtt: u16, addr: u16) {
		if self.n[i] == 0 {
			self.min[i] = 0xFFFF;
			self.max[i] = 0;
			self.addr[i] = ADDR_NONE;
		}
		self.n[i] = self.n[i].saturating_add(1);
		if rtt == RTT_LOST {
			self.lost[i] = self.lost[i].saturating_add(1);
			return;
		}
		self.sum[i] += rtt as f64;
		self.min[i] = self.min[i].min(rtt);
		self.max[i] = self.max[i].max(rtt);
		let a = self.addr[i];
		if a == ADDR_NONE {
			self.addr[i] = addr;
		} else if a != addr {
			self.flags[i] |= FLAG_MULTI_ADDR;
			// The most recent responder wins for live data.
			self.addr[i] = addr;
		}
	}

	fn remove(&mut self, i: usize, rtt: u16) {
		if self.n[i] == 0 {
			return;
		}
		self.n[i] -= 1;
		if rtt == RTT_LOST {
			self.lost[i] = self.lost[i].saturating_sub(1);
		} else {
			self.sum[i] = (self.sum[i] - rtt as f64).max(0.0);
		}
		if self.n[i] == 0 {
			self.lost[i] = 0;
			self.sum[i] = 0.0;
			self.flags[i] = 0;
			self.addr[i] = ADDR_NONE;
		} else if self.n[i] == self.lost[i] {
			self.sum[i] = 0.0;
			self.addr[i] = ADDR_NONE;
		}
	}

	/// Adds column `j` of `src` into column `i` (for provisional data).  The address is the one with the most replies among
	/// the merged columns; columns with different addresses are flagged as multi-address.
	fn merge(&mut self, i: usize, src: &HopChunk, j: usize) {
		let (n, lost) = (src.n[j], src.lost[j]);
		let succ = n - lost.min(n);
		if self.n[i] == 0 {
			self.min[i] = 0xFFFF;
			self.max[i] = 0;
			self.addr[i] = ADDR_NONE;
		}
		let t_succ = self.n[i] - self.lost[i].min(self.n[i]);
		self.n[i] = self.n[i].saturating_add(n);
		self.lost[i] = (self.lost[i].saturating_add(lost)).min(self.n[i]);
		self.flags[i] |= src.flags[j];
		if succ == 0 {
			return;
		}
		self.sum[i] += src.sum[j];
		self.min[i] = self.min[i].min(src.min[j]);
		self.max[i] = self.max[i].max(src.max[j]);
		let a = src.addr[j];
		if a == ADDR_NONE {
			return;
		}
		if self.addr[i] == ADDR_NONE {
			self.addr[i] = a;
		} else if self.addr[i] != a {
			self.flags[i] |= FLAG_MULTI_ADDR;
			if succ > t_succ {
				self.addr[i] = a;
			}
		}
	}
}

/// ttl -> the hop's columns.
pub type Hops = BTreeMap<u8, Box<HopChunk>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ChunkState {
	Empty,
	Loading,
	Loaded,
}

struct Chunk {
	state: ChunkState,
	hops: Hops,
	touched: u64,
	generation: u64,
	/// Loaded without asking: the chunk is outside the session's time.
	assumed_empty: bool,
}

struct ZoomCache {
	chunks: HashMap<i64, Chunk>,
	touched: u64,
	/// Provisional data for chunks that are not loaded yet: chunk index -> (data version it was built for, hops).
	prov: HashMap<i64, (u64, Option<Hops>)>,
}

/// A session's description, as the server sends it (`session` messages).
#[derive(Clone, Debug, Default)]
pub struct SessionMeta {
	pub channel: String,
	pub id: u32,
	pub target: String,
	pub targets: Vec<String>,
	pub display_name: String,
	pub start_ms: f64,
	/// None while it runs.
	pub end_ms: Option<f64>,
	/// Times between runs when nothing was monitored.
	pub gaps: Vec<(f64, f64)>,
	pub mode: String,
	pub interval_ms: f64,
	pub timeout_ms: f64,
	pub dest_ttl: u8,
	pub replied_ttls: Vec<u8>,
	pub running: bool,
	/// The configuration's graph slot (from 1): the configuration's sessions are shown in this order.
	pub slot: u32,
	/// The hosts the slot had, oldest first (the last is the current one).
	pub occupants: Vec<Occupant>,
}

/// A host that was in a graph slot, from a time on.
#[derive(Clone, Debug, PartialEq)]
pub struct Occupant {
	pub since_ms: f64,
	pub key: String,
	/// "trace" or "direct".
	pub mode: String,
	pub display_name: String,
	/// The change was an edit of the configuration.
	pub configured: bool,
}

impl SessionMeta {
	/// The host in the slot at a time.
	pub fn occupant_at(&self, t: f64) -> Option<&Occupant> {
		let i = self.occupants.partition_point(|o| o.since_ms <= t);
		self.occupants.get(i.saturating_sub(1))
	}

	/// The name of the host in the slot at a time.
	pub fn name_at(&self, t: f64) -> &str {
		match self.occupant_at(t) {
			Some(o) if self.occupants.len() > 1 && !o.display_name.is_empty() => &o.display_name,
			Some(o) if self.occupants.len() > 1 && !o.key.is_empty() => &o.key,
			_ => &self.display_name,
		}
	}

	/// The host (as configured, or the address of a program's host) in the slot at a time.
	pub fn host_at(&self, t: f64) -> &str {
		match self.occupant_at(t) {
			Some(o) if self.occupants.len() > 1 && !o.key.is_empty() => &o.key,
			_ if !self.target.is_empty() => &self.target,
			_ => &self.display_name,
		}
	}

	/// The slot had a traced route at some time (its rows are hops), though its host may be pinged directly now.
	pub fn ever_traced(&self) -> bool {
		self.mode == "trace" || self.occupants.iter().any(|o| o.mode == "trace")
	}

	pub fn from_json(v: &Value) -> SessionMeta {
		let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
		let f = |k: &str| v.get(k).and_then(Value::as_f64);
		let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
		SessionMeta {
			channel: s("channel"),
			id: f("id").unwrap_or(0.0) as u32,
			target: s("target"),
			targets: v.get("targets").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
			display_name: s("displayName"),
			start_ms: f("startMs").unwrap_or(0.0),
			end_ms: f("endMs"),
			gaps: v
				.get("gaps")
				.and_then(Value::as_array)
				.map(|a| a.iter().filter_map(|g| Some((g.get(0)?.as_f64()?, g.get(1)?.as_f64()?))).collect())
				.unwrap_or_default(),
			mode: s("mode"),
			interval_ms: f("intervalMs").unwrap_or(1000.0),
			timeout_ms: f("timeoutMs").unwrap_or(4000.0),
			dest_ttl: f("destTtl").unwrap_or(0.0) as u8,
			replied_ttls: v.get("repliedTtls").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_u64).map(|t| t as u8).collect()).unwrap_or_default(),
			running: b("running"),
			slot: f("slot").unwrap_or(0.0) as u32,
			occupants: v
				.get("occupants")
				.and_then(Value::as_array)
				.map(|a| {
					a.iter()
						.map(|o| Occupant {
							since_ms: o.get("sinceMs").and_then(Value::as_f64).unwrap_or(0.0),
							key: o.get("key").and_then(Value::as_str).unwrap_or("").to_string(),
							mode: o.get("mode").and_then(Value::as_str).unwrap_or("").to_string(),
							display_name: o.get("displayName").and_then(Value::as_str).unwrap_or("").to_string(),
							configured: o.get("configured").and_then(Value::as_bool).unwrap_or(false),
						})
						.collect()
				})
				.unwrap_or_default(),
		}
	}
}

#[derive(Clone, Debug)]
pub struct Address {
	pub ip: String,
	pub host: String,
}

impl Address {
	/// "host [ip]", or the address alone.
	pub fn label(&self) -> String {
		if self.host.is_empty() { self.ip.clone() } else { format!("{} [{}]", self.host, self.ip) }
	}
}

#[derive(Clone, Debug, PartialEq)]
pub enum RouteKind {
	/// A hop answered from another address; `value` is the address id.
	Addr,
	/// The destination's hop changed; `value` is the new ttl.
	Dest,
	/// The destination address changed; `value` is the address id.
	Target,
	/// Another host took the slot; `value` has [`HOST_CONFIGURED`] if the configuration was edited.
	Host,
	/// The ping interval in effect from then on, in milliseconds.  Always marked initial (not drawn).
	Interval,
	Other(String),
}

#[derive(Clone, Debug)]
pub struct RouteEvent {
	pub t: f64,
	pub kind: RouteKind,
	pub ttl: u8,
	pub value: i64,
	pub initial: bool,
}

/// A hop's recent live results summarized (see [`Session::recent_health`]).
#[derive(Clone, Copy, Debug)]
pub struct Health {
	/// Pings whose outcome is final in the span, and how many of them were lost.
	pub n: u32,
	pub lost: u32,
	/// Replies since the span began and their average round trip time.
	pub replies: u32,
	pub avg: Option<f64>,
	/// No reply for a while although the hop was answering.
	pub overdue: bool,
}

pub struct Session {
	pub id: u32,
	pub meta: SessionMeta,
	pub addresses: HashMap<u16, Address>,
	/// Sorted by time.
	pub route_events: Vec<RouteEvent>,
	/// The [`RouteKind::Interval`] events as (time, interval ms), sorted by time; and the longest interval.
	pub intervals: Vec<(f64, i64)>,
	pub longest_interval: i64,
	/// ttl -> address ids in order of first appearance at that hop (for stable colors).
	pub hop_addresses: HashMap<u8, Vec<u16>>,
	pub replied_ttls: HashSet<u8>,
	zooms: HashMap<i64, ZoomCache>,
	/// Ids of every address the session has pinged as its destination.
	target_addr_ids: HashSet<u16>,
	/// ttl -> recent live results (send time, rtt), not necessarily in time order.
	recent: HashMap<u8, Vec<(f64, u16)>>,
	/// ttl -> the send times of pings whose results have not come yet, sorted (from a server that reports pings as they
	/// are sent).  A ping's bar ends where the next ping was sent, answered or not; see [`Session::next_sent`].
	sent: HashMap<u8, Vec<f64>>,
	/// viewer -> the touch counter of its latest ensure call.
	wants: HashMap<u64, u64>,
}

impl Session {
	fn new(meta: SessionMeta) -> Session {
		Session {
			id: meta.id,
			replied_ttls: meta.replied_ttls.iter().copied().collect(),
			meta,
			addresses: HashMap::new(),
			route_events: Vec::new(),
			intervals: Vec::new(),
			longest_interval: 0,
			hop_addresses: HashMap::new(),
			zooms: HashMap::new(),
			target_addr_ids: HashSet::new(),
			recent: HashMap::new(),
			sent: HashMap::new(),
			wants: HashMap::new(),
		}
	}

	/// Notes a ping sent (kind 2) or one whose result is in or will not come (kinds 0 and 3).
	fn note_sent(&mut self, ttl: u8, kind: u8, t: f64) {
		let list = self.sent.entry(ttl).or_default();
		let i = list.partition_point(|&s| s < t);
		if kind == 2 {
			if list.get(i) != Some(&t) {
				list.insert(i, t);
			}
			// Results come within the timeout; one that never came (the run was stopped) no longer matters after this.
			let keep = t - self.meta.timeout_ms.max(4000.0) - self.meta.interval_ms.max(1000.0) - 60_000.0;
			if list.first().is_some_and(|&s| s < keep) {
				list.retain(|&s| s >= keep);
			}
		} else if list.get(i) == Some(&t) {
			list.remove(i);
		}
	}

	/// The send time of the first ping at this hop still awaiting its result that was sent at or after `t`.
	pub fn next_sent(&self, ttl: u8, t: f64) -> Option<f64> {
		let list = self.sent.get(&ttl)?;
		list.get(list.partition_point(|&s| s < t)).copied()
	}

	fn note_recent(&mut self, ttl: u8, kind: u8, t: f64, rtt: u16) {
		if kind != 0 {
			if let Some(list) = self.recent.get_mut(&ttl) {
				if let Some(i) = list.iter().rposition(|r| r.0 == t && r.1 == rtt) {
					list.remove(i);
				}
			}
			return;
		}
		let list = self.recent.entry(ttl).or_default();
		list.push((t, rtt));
		if list.len() >= 256 && list.len().is_power_of_two() {
			list.retain(|r| r.0 >= t - RECENT_KEEP_MS);
		}
	}

	/// Summarizes a hop's recent live results at time `now`, for the live strip.  Showing only the newest result would
	/// hide loss: a lost ping is reported a timeout after it was sent, while replies to later pings keep arriving.  So loss
	/// is counted only among pings old enough that their outcome is final, over a span of several intervals, while latency
	/// comes from all recent replies.
	pub fn recent_health(&self, ttl: u8, now: f64) -> Option<Health> {
		let list = self.recent.get(&ttl).filter(|l| !l.is_empty())?;
		let interval = if self.meta.interval_ms > 0.0 { self.meta.interval_ms } else { 1000.0 };
		let timeout = if self.meta.timeout_ms > 0.0 { self.meta.timeout_ms } else { 4000.0 };
		let final_to = now - timeout - 1000.0;
		let final_from = final_to - (interval * 5.0).max(5000.0);
		let (mut n, mut lost, mut replies, mut sum, mut newest) = (0u32, 0u32, 0u32, 0.0, f64::NEG_INFINITY);
		for &(t, rtt) in list {
			if t < final_from {
				continue;
			}
			let fin = t <= final_to;
			if fin {
				n += 1;
			}
			if rtt == RTT_LOST {
				if fin {
					lost += 1;
				}
				continue;
			}
			replies += 1;
			sum += rtt as f64;
			newest = newest.max(t);
		}
		let overdue = replies >= 2 && now - newest > (2.0 * interval).max(1500.0) + 500.0;
		Some(Health { n, lost, replies, avg: (replies > 0).then(|| sum / replies as f64), overdue })
	}

	/// True if an address id is (or was) the session's destination.
	pub fn is_target_addr(&self, id: u16) -> bool {
		id != ADDR_NONE && self.target_addr_ids.contains(&id)
	}

	fn update_targets(&mut self) {
		let mut ips: HashSet<&str> = self.meta.targets.iter().map(String::as_str).collect();
		if !self.meta.target.is_empty() {
			ips.insert(&self.meta.target);
		}
		self.target_addr_ids = self.addresses.iter().filter(|(_, a)| ips.contains(a.ip.as_str())).map(|(id, _)| *id).collect();
	}

	/// The index of an address among those seen at a hop (0 for the first), for a stable color.
	pub fn address_index_at_hop(&self, ttl: u8, id: u16) -> usize {
		self.hop_addresses.get(&ttl).and_then(|l| l.iter().position(|a| *a == id)).unwrap_or(0)
	}

	/// The address a hop answered from most recently, as text.
	pub fn hop_name(&self, ttl: u8) -> Option<String> {
		let id = *self.hop_addresses.get(&ttl)?.last()?;
		self.addresses.get(&id).map(Address::label)
	}

	/// True if chunk `ci` of zoom level `ms` has been loaded (it may also hold live data received since).
	pub fn is_loaded(&self, ms: i64, ci: i64) -> bool {
		self.zooms.get(&ms).and_then(|z| z.chunks.get(&ci)).is_some_and(|c| c.state == ChunkState::Loaded)
	}

	/// The hop data to display for chunk `ci` of zoom level `ms`, after [`DataStore::prepare`] for it.
	pub fn hops(&self, ms: i64, ci: i64) -> Option<&Hops> {
		let z = self.zooms.get(&ms)?;
		let chunk = z.chunks.get(&ci);
		if let Some(c) = chunk {
			if c.state == ChunkState::Loaded {
				return Some(&c.hops);
			}
		}
		match z.prov.get(&ci) {
			Some((_, Some(h))) => Some(h),
			_ => chunk.filter(|c| !c.hops.is_empty()).map(|c| &c.hops),
		}
	}

	/// The statistics of one column of a hop (n, lost, min, max, sum, addr, flags), after [`DataStore::prepare`].
	pub fn column(&self, ms: i64, ttl: u8, col: i64) -> Option<(&HopChunk, usize)> {
		let ci = col.div_euclid(CHUNK_COLS as i64);
		let h = self.hops(ms, ci)?.get(&ttl)?;
		Some((h, (col - ci * CHUNK_COLS as i64) as usize))
	}
}

/// A query on its way: which chunks it fills, and their generation when it was sent.
struct PendingQuery {
	session: u32,
	ms: i64,
	chunks: Vec<(i64, u64)>,
}

struct QueuedQuery {
	session: u32,
	ms: i64,
	chunks: Vec<i64>,
}

pub struct DataStore {
	pub sessions: HashMap<u32, Session>,
	/// Session ids in the order they arrived.
	order: Vec<u32>,
	active: HashMap<u32, PendingQuery>,
	queue: VecDeque<QueuedQuery>,
	next_qid: u32,
	touch: u64,
	/// Incremented whenever any cached column changes (provisional data built before then is rebuilt).
	data_version: u64,
	/// channel -> a number that changes whenever its sessions, or their data, change (so that views redraw).
	channel_versions: HashMap<String, u64>,
	/// channel -> a number that changes whenever its sessions' metadata (sessions, addresses, route events) changes.
	meta_versions: HashMap<String, u64>,
	version_counter: u64,
	/// Recent changes of cached columns, so that a graph recomputes only those (see [`Change`]).
	changes: VecDeque<Change>,
	change_seq: u64,
}

/// Columns [c0, c1) of a session's zoom level changed: from live data, or (`bulk`) a query's answer.
#[derive(Clone, Copy, Debug)]
pub struct Change {
	pub seq: u64,
	pub session: u32,
	pub ms: i64,
	pub c0: i64,
	pub c1: i64,
	pub bulk: bool,
}

const MAX_CHANGES: usize = 4096;

impl Default for DataStore {
	fn default() -> Self {
		DataStore {
			sessions: HashMap::new(),
			order: Vec::new(),
			active: HashMap::new(),
			queue: VecDeque::new(),
			next_qid: 1,
			touch: 0,
			data_version: 0,
			channel_versions: HashMap::new(),
			meta_versions: HashMap::new(),
			version_counter: 0,
			changes: VecDeque::new(),
			change_seq: 0,
		}
	}
}

impl DataStore {
	fn bump(&mut self, channel: &str) {
		self.version_counter += 1;
		match self.channel_versions.get_mut(channel) {
			Some(v) => *v = self.version_counter,
			None => {
				self.channel_versions.insert(channel.to_string(), self.version_counter);
			}
		}
	}

	fn bump_meta(&mut self, channel: &str) {
		self.bump(channel);
		let v = self.version_counter;
		self.meta_versions.insert(channel.to_string(), v);
	}

	/// Changes whenever a channel's session metadata changes.
	pub fn meta_version_of(&self, channel: &str) -> u64 {
		self.meta_versions.get(channel).copied().unwrap_or(0)
	}

	/// The sequence number of the latest change of cached columns.
	pub fn change_seq(&self) -> u64 {
		self.change_seq
	}

	/// The changes after `seq`; None if some of them have been forgotten (then everything must be recomputed).
	pub fn changes_since(&self, seq: u64) -> Option<impl Iterator<Item = &Change>> {
		if seq < self.change_seq && self.changes.front().is_none_or(|c| c.seq > seq + 1) {
			return None;
		}
		Some(self.changes.iter().filter(move |c| c.seq > seq))
	}

	fn note_change(&mut self, session: u32, ms: i64, c0: i64, c1: i64, bulk: bool) {
		self.change_seq += 1;
		self.changes.push_back(Change { seq: self.change_seq, session, ms, c0, c1, bulk });
		if self.changes.len() > MAX_CHANGES {
			self.changes.pop_front();
		}
	}

	pub fn clear(&mut self) {
		self.sessions.clear();
		self.order.clear();
		self.queue.clear();
		self.active.clear();
		self.version_counter += 1;
		let v = self.version_counter;
		for x in self.channel_versions.values_mut() {
			*x = v;
		}
		for x in self.meta_versions.values_mut() {
			*x = v;
		}
	}

	/// Drops a channel's sessions and their data.  Answers to their queries still on the way are ignored (a session that
	/// comes back with the same id must not take them for answers to its own).
	pub fn reset_channel(&mut self, channel: &str) {
		if !self.sessions.values().any(|s| s.meta.channel == channel) {
			return;
		}
		self.sessions.retain(|_, s| s.meta.channel != channel);
		let sessions = &self.sessions;
		self.order.retain(|id| sessions.contains_key(id));
		self.queue.retain(|q| sessions.contains_key(&q.session));
		self.active.retain(|_, q| sessions.contains_key(&q.session));
		self.bump_meta(channel);
	}

	/// The sessions of a channel, in order.
	pub fn sessions_of(&self, channel: &str) -> Vec<&Session> {
		self.order.iter().filter_map(|id| self.sessions.get(id)).filter(|s| s.meta.channel == channel).collect()
	}

	pub fn session_ids_of(&self, channel: &str) -> Vec<u32> {
		self.sessions_of(channel).iter().map(|s| s.id).collect()
	}

	/// Forgets what a viewer that is going away wanted loaded.
	pub fn forget_viewer(&mut self, viewer: u64) {
		for s in self.sessions.values_mut() {
			s.wants.remove(&viewer);
		}
	}

	/// Handles a JSON message for the data (session metadata); false if it was not one.
	pub fn on_json(&mut self, v: &Value) -> bool {
		match v.get("type").and_then(Value::as_str).unwrap_or("") {
			"channelReset" => {
				let channel = v.get("channel").and_then(Value::as_str).unwrap_or("");
				self.reset_channel(channel);
			}
			"session" => {
				let meta = SessionMeta::from_json(v);
				let channel = meta.channel.clone();
				match self.sessions.get_mut(&meta.id) {
					None => {
						let id = meta.id;
						let mut s = Session::new(meta);
						s.update_targets();
						self.sessions.insert(id, s);
						self.order.push(id);
						// A configuration's sessions in slot order (stable: those of other channels keep theirs).
						let sessions = &self.sessions;
						self.order.sort_by_key(|id| sessions.get(id).map_or(0, |s| s.meta.slot));
					}
					Some(s) => {
						let end_changed = s.meta.end_ms != meta.end_ms;
						s.replied_ttls = meta.replied_ttls.iter().copied().collect();
						s.meta = meta;
						s.update_targets();
						if end_changed {
							for z in s.zooms.values_mut() {
								for c in z.chunks.values_mut() {
									if c.state == ChunkState::Loaded && c.assumed_empty {
										c.state = ChunkState::Empty;
									}
								}
							}
							self.data_version += 1;
						}
					}
				}
				self.bump_meta(&channel);
			}
			"addresses" => {
				let id = v.get("sessionId").and_then(Value::as_u64).unwrap_or(0) as u32;
				let Some(s) = self.sessions.get_mut(&id) else { return true };
				for a in v.get("items").and_then(Value::as_array).into_iter().flatten() {
					let Some(aid) = a.get("id").and_then(Value::as_u64) else { continue };
					let aid = aid as u16;
					let prev = s.addresses.get(&aid);
					let pick = |k: &str, old: Option<&String>| {
						a.get(k).and_then(Value::as_str).filter(|x| !x.is_empty()).map(str::to_string).or_else(|| old.cloned()).unwrap_or_default()
					};
					let ip = pick("ip", prev.map(|p| &p.ip));
					let host = pick("host", prev.map(|p| &p.host));
					s.addresses.insert(aid, Address { ip, host });
				}
				s.update_targets();
				let channel = s.meta.channel.clone();
				self.bump_meta(&channel);
			}
			"routeEvents" => {
				let id = v.get("sessionId").and_then(Value::as_u64).unwrap_or(0) as u32;
				let Some(s) = self.sessions.get_mut(&id) else { return true };
				for e in v.get("items").and_then(Value::as_array).into_iter().flatten() {
					let kind = match e.get("kind").and_then(Value::as_str).unwrap_or("") {
						"addr" => RouteKind::Addr,
						"dest" => RouteKind::Dest,
						"target" => RouteKind::Target,
						"host" => RouteKind::Host,
						"interval" => RouteKind::Interval,
						other => RouteKind::Other(other.to_string()),
					};
					let ev = RouteEvent {
						t: e.get("t").and_then(Value::as_f64).unwrap_or(0.0),
						kind,
						ttl: e.get("ttl").and_then(Value::as_u64).unwrap_or(0) as u8,
						value: e.get("value").and_then(Value::as_i64).unwrap_or(0),
						initial: e.get("initial").and_then(Value::as_bool).unwrap_or(false),
					};
					if ev.kind == RouteKind::Interval {
						s.intervals.push((ev.t, ev.value));
						s.longest_interval = s.longest_interval.max(ev.value);
					}
					if ev.kind == RouteKind::Addr {
						let list = s.hop_addresses.entry(ev.ttl).or_default();
						let a = ev.value as u16;
						if !list.contains(&a) {
							list.push(a);
						}
					}
					s.route_events.push(ev);
				}
				if s.route_events.windows(2).any(|w| w[0].t > w[1].t) {
					s.route_events.sort_by(|a, b| a.t.total_cmp(&b.t));
				}
				if s.intervals.windows(2).any(|w| w[0].0 > w[1].0) {
					s.intervals.sort_by(|a, b| a.0.total_cmp(&b.0));
				}
				let channel = s.meta.channel.clone();
				self.bump_meta(&channel);
			}
			_ => return false,
		}
		true
	}

	/// Handles a binary frame: live results or a query's answer.
	pub fn on_binary(&mut self, data: &[u8], conn: &Connection) {
		match data.first() {
			Some(&crate::frames::LIVE_BATCH) => self.on_live(data),
			Some(&crate::frames::QUERY_RESULT) => {
				self.on_query_result(data);
				self.pump(conn);
			}
			_ => {}
		}
	}

	fn on_live(&mut self, d: &[u8]) {
		if d.len() < 3 {
			return;
		}
		let count = u16::from_le_bytes([d[1], d[2]]) as usize;
		let mut changed: HashSet<String> = HashSet::new();
		let mut any = false;
		let mut ranges: HashMap<(u32, i64), (i64, i64)> = HashMap::new();
		let mut new_replies: Vec<String> = Vec::new();
		for k in 0..count {
			let o = 3 + k * 16;
			if o + 16 > d.len() {
				break;
			}
			let sid = u16::from_le_bytes([d[o], d[o + 1]]) as u32;
			let ttl = d[o + 2];
			let kind = d[o + 3];
			let t = f64::from_le_bytes(d[o + 4..o + 12].try_into().unwrap());
			let rtt = u16::from_le_bytes([d[o + 12], d[o + 13]]);
			let addr = u16::from_le_bytes([d[o + 14], d[o + 15]]);
			let Some(s) = self.sessions.get_mut(&sid) else { continue };
			if kind != 1 {
				s.note_sent(ttl, kind, t);
			}
			if kind >= 2 {
				// No result: only where the bars before it end changes.
				for &ms in s.zooms.keys() {
					let col = (t / ms as f64).floor() as i64;
					let r = ranges.entry((sid, ms)).or_insert((col, col + 1));
					r.0 = r.0.min(col);
					r.1 = r.1.max(col + 1);
				}
				any = true;
				continue;
			}
			s.note_recent(ttl, kind, t, rtt);
			if kind == 0 && rtt != RTT_LOST && s.replied_ttls.insert(ttl) {
				new_replies.push(s.meta.channel.clone());
			}
			for (&ms, z) in &mut s.zooms {
				let col = (t / ms as f64).floor() as i64;
				let ci = col.div_euclid(CHUNK_COLS as i64);
				let Some(chunk) = z.chunks.get_mut(&ci) else { continue };
				if chunk.state == ChunkState::Empty {
					continue;
				}
				let i = (col - ci * CHUNK_COLS as i64) as usize;
				if kind == 0 {
					chunk.hops.entry(ttl).or_insert_with(HopChunk::new).add(i, rtt, addr);
				} else if let Some(h) = chunk.hops.get_mut(&ttl) {
					h.remove(i, rtt);
				}
				any = true;
				let r = ranges.entry((sid, ms)).or_insert((col, col + 1));
				r.0 = r.0.min(col);
				r.1 = r.1.max(col + 1);
			}
			if !changed.contains(&s.meta.channel) {
				changed.insert(s.meta.channel.clone());
			}
		}
		if any {
			self.data_version += 1;
		}
		for ((sid, ms), (c0, c1)) in ranges {
			self.note_change(sid, ms, c0, c1, false);
		}
		for c in changed {
			self.bump(&c);
		}
		for c in new_replies {
			self.bump_meta(&c);
		}
	}

	fn zoom(&mut self, sid: u32, ms: i64) {
		self.touch += 1;
		let touch = self.touch;
		let Some(s) = self.sessions.get_mut(&sid) else { return };
		if !s.zooms.contains_key(&ms) {
			s.zooms.insert(ms, ZoomCache { chunks: HashMap::new(), touched: touch, prov: HashMap::new() });
			if s.zooms.len() > MAX_ZOOMS_PER_SESSION {
				if let Some(oldest) = s.zooms.iter().filter(|(k, _)| **k != ms).min_by_key(|(_, z)| z.touched).map(|(k, _)| *k) {
					s.zooms.remove(&oldest);
				}
			}
		}
		if let Some(z) = s.zooms.get_mut(&ms) {
			z.touched = touch;
		}
	}

	/// Makes sure columns [c0, c1] of a session at a zoom level are loaded or loading.  Returns true if all are loaded.
	///
	/// The chunks named by a viewer's latest call for a session (the view plus one chunk on each side) are the ones it
	/// wants.  Queries still waiting to be sent for chunks that no viewer wants any more are dropped, so after a quick
	/// series of zoom steps the server works only on what is on screen now.  A viewer that never pans (a waterfall) passes
	/// `prefetch` false.
	#[allow(clippy::too_many_arguments)]
	pub fn ensure(&mut self, sid: u32, ms: i64, c0: i64, c1: i64, server_now: f64, viewer: u64, prefetch: bool, conn: &Connection) -> bool {
		if !self.sessions.contains_key(&sid) {
			return true;
		}
		self.zoom(sid, ms);
		self.touch += 1;
		let touch = self.touch;
		let s = self.sessions.get_mut(&sid).unwrap();
		s.wants.insert(viewer, touch);
		let session_end = s.meta.end_ms.unwrap_or(server_now + 60_000.0);
		let session_start = s.meta.start_ms;
		let z = s.zooms.get_mut(&ms).unwrap();
		let cc = CHUNK_COLS as i64;
		let (first, last) = (c0.div_euclid(cc), c1.div_euclid(cc));
		let side = if prefetch { 1 } else { 0 };
		let mut all_loaded = true;
		let mut urgent: Vec<Vec<i64>> = Vec::new();
		let mut run_open = false;
		let mut prefetches: Vec<i64> = Vec::new();
		for ci in first - side..=last + side {
			let chunk = z.chunks.entry(ci).or_insert_with(|| Chunk { state: ChunkState::Empty, hops: Hops::new(), touched: 0, generation: 0, assumed_empty: false });
			chunk.touched = touch;
			let visible = ci >= first && ci <= last;
			let mut queue = false;
			if chunk.state == ChunkState::Empty {
				let start = (ci * cc * ms) as f64;
				let end = ((ci + 1) * cc * ms) as f64;
				if start > session_end || end <= session_start {
					chunk.state = ChunkState::Loaded;
					chunk.assumed_empty = true;
					z.prov.remove(&ci);
				} else {
					chunk.state = ChunkState::Loading;
					queue = true;
				}
			}
			if queue && visible {
				if !run_open {
					urgent.push(Vec::new());
					run_open = true;
				}
				let run = urgent.last_mut().unwrap();
				run.push(ci);
				if run.len() == MAX_CHUNKS_PER_QUERY {
					run_open = false;
				}
			} else {
				run_open = false;
				if queue {
					prefetches.push(ci);
				}
			}
			if visible && z.chunks.get(&ci).is_some_and(|c| c.state != ChunkState::Loaded) {
				all_loaded = false;
			}
		}
		// Evict the chunks touched longest ago (not those loading).
		if z.chunks.len() > MAX_CHUNKS_PER_ZOOM {
			let mut list: Vec<(u64, i64)> = z.chunks.iter().filter(|(_, c)| c.state != ChunkState::Loading).map(|(k, c)| (c.touched, *k)).collect();
			list.sort();
			let excess = z.chunks.len() - MAX_CHUNKS_PER_ZOOM;
			for (_, k) in list.into_iter().take(excess) {
				z.chunks.remove(&k);
				z.prov.remove(&k);
			}
		}
		let any = !urgent.is_empty() || !prefetches.is_empty();
		for run in urgent.into_iter().rev() {
			self.queue.push_front(QueuedQuery { session: sid, ms, chunks: run });
		}
		for ci in prefetches {
			self.queue.push_back(QueuedQuery { session: sid, ms, chunks: vec![ci] });
		}
		if any {
			self.pump(conn);
		}
		all_loaded
	}

	fn pump(&mut self, conn: &Connection) {
		while self.active.len() < MAX_CONCURRENT_QUERIES {
			let Some(q) = self.queue.pop_front() else { break };
			let Some(s) = self.sessions.get_mut(&q.session) else { continue };
			let wanted: HashSet<u64> = s.wants.values().copied().collect();
			let Some(z) = s.zooms.get_mut(&q.ms) else { continue };
			let still_wanted = q.chunks.iter().any(|ci| z.chunks.get(ci).is_some_and(|c| wanted.contains(&c.touched)));
			if !still_wanted || !conn.is_connected() {
				for ci in &q.chunks {
					if let Some(c) = z.chunks.get_mut(ci) {
						if c.state == ChunkState::Loading {
							c.state = ChunkState::Empty;
						}
					}
				}
				continue;
			}
			let mut chunks = Vec::new();
			for ci in &q.chunks {
				if let Some(c) = z.chunks.get_mut(ci) {
					c.generation += 1;
					chunks.push((*ci, c.generation));
				}
			}
			let qid = self.next_qid;
			self.next_qid = self.next_qid.wrapping_add(1).max(1);
			let first_col = q.chunks[0] * CHUNK_COLS as i64;
			let sent = conn.send(json!({
				"action": "query",
				"qid": qid,
				"sessionId": q.session,
				"msPerCol": q.ms,
				"startCol": first_col,
				"colCount": q.chunks.len() * CHUNK_COLS,
			}));
			if sent {
				self.active.insert(qid, PendingQuery { session: q.session, ms: q.ms, chunks });
			} else {
				for ci in &q.chunks {
					if let Some(c) = z.chunks.get_mut(ci) {
						c.state = ChunkState::Empty;
					}
				}
			}
		}
	}

	fn on_query_result(&mut self, d: &[u8]) {
		let mut r = Reader { d, o: 1 };
		let (Some(qid), Some(_sid), Some(_ms), Some(start_col), Some(_count), Some(hop_count)) = (r.u32(), r.u16(), r.u32(), r.f64(), r.u16(), r.u16()) else { return };
		let Some(q) = self.active.remove(&qid) else { return };
		let Some(s) = self.sessions.get_mut(&q.session) else { return };
		let channel = s.meta.channel.clone();
		let Some(z) = s.zooms.get_mut(&q.ms) else { return };
		let cc = CHUNK_COLS as i64;
		let first_ci = (start_col as i64).div_euclid(cc);
		let fresh: Vec<bool> = q.chunks.iter().map(|(ci, g)| z.chunks.get(ci).is_some_and(|c| c.generation == *g)).collect();
		if !fresh.contains(&true) {
			return;
		}
		for (k, (ci, _)) in q.chunks.iter().enumerate() {
			if fresh[k] {
				if let Some(c) = z.chunks.get_mut(ci) {
					c.hops.clear();
				}
			}
		}
		for _ in 0..hop_count {
			let (Some(ttl), Some(non_empty)) = (r.u8(), r.u16()) else { break };
			for _ in 0..non_empty {
				let (Some(col), Some(n), Some(lost), Some(min), Some(max), Some(sum), Some(addr), Some(flags)) = (r.u16(), r.u16(), r.u16(), r.u16(), r.u16(), r.f32(), r.u16(), r.u8()) else {
					return;
				};
				let k = col as usize / CHUNK_COLS;
				if k >= q.chunks.len() || !fresh[k] {
					continue;
				}
				let ci = first_ci + k as i64;
				let Some(c) = z.chunks.get_mut(&ci) else { continue };
				let h = c.hops.entry(ttl).or_insert_with(HopChunk::new);
				let i = col as usize - k * CHUNK_COLS;
				h.n[i] = n;
				h.lost[i] = lost;
				h.min[i] = min;
				h.max[i] = max;
				h.sum[i] = sum as f64;
				h.addr[i] = addr;
				h.flags[i] = flags;
			}
		}
		for (k, (ci, _)) in q.chunks.iter().enumerate() {
			if fresh[k] {
				if let Some(c) = z.chunks.get_mut(ci) {
					c.state = ChunkState::Loaded;
					c.assumed_empty = false;
				}
				z.prov.remove(ci);
			}
		}
		self.data_version += 1;
		let (sid, ms) = (q.session, q.ms);
		let fresh_cis: Vec<i64> = q.chunks.iter().zip(&fresh).filter(|(_, f)| **f).map(|((ci, _), _)| *ci).collect();
		if let (Some(a), Some(b)) = (fresh_cis.iter().min(), fresh_cis.iter().max()) {
			self.note_change(sid, ms, a * cc, (b + 1) * cc, true);
		}
		self.bump(&channel);
	}

	/// Builds provisional data for the chunks [ci0, ci1] of a zoom level that are not loaded yet, from the other zoom
	/// levels in the cache: finer columns added up, or coarser ones repeated.  So while a zoom step waits for the server,
	/// the graph shows (approximately) the same data as before instead of going blank.  Call before [`Session::hops`].
	pub fn prepare(&mut self, sid: u32, ms: i64, ci0: i64, ci1: i64) {
		let version = self.data_version;
		let Some(s) = self.sessions.get_mut(&sid) else { return };
		for ci in ci0..=ci1 {
			let Some(z) = s.zooms.get(&ms) else { return };
			if z.chunks.get(&ci).is_some_and(|c| c.state == ChunkState::Loaded) {
				continue;
			}
			if z.prov.get(&ci).is_some_and(|p| p.0 == version) {
				continue;
			}
			let built = build_provisional(&s.zooms, ms, ci);
			let z = s.zooms.get_mut(&ms).unwrap();
			if z.prov.len() >= MAX_CHUNKS_PER_ZOOM {
				z.prov.clear();
			}
			z.prov.insert(ci, (version, built));
		}
	}
}

fn build_provisional(zooms: &HashMap<i64, ZoomCache>, ms: i64, ci: i64) -> Option<Hops> {
	let mut finer: Vec<(i64, &ZoomCache)> = Vec::new();
	let mut coarser: Vec<(i64, &ZoomCache)> = Vec::new();
	for (&m, z) in zooms {
		if m < ms && ms / m <= MAX_PROVISIONAL_RATIO {
			finer.push((m, z));
		} else if m > ms {
			coarser.push((m, z));
		}
	}
	if finer.is_empty() && coarser.is_empty() {
		return None;
	}
	finer.sort_by_key(|(m, _)| -*m);
	coarser.sort_by_key(|(m, _)| *m);
	let cc = CHUNK_COLS as i64;
	let base = ci * cc;
	let mut covered = [false; CHUNK_COLS];
	let mut remaining = CHUNK_COLS;
	let mut out: Option<Hops> = None;
	for (m, z) in finer.into_iter().chain(coarser) {
		if remaining == 0 {
			break;
		}
		let loaded = |k: i64| z.chunks.get(&k).filter(|c| c.state == ChunkState::Loaded);
		let mut take: Vec<(usize, i64, i64)> = Vec::new();
		for (i, cov) in covered.iter_mut().enumerate() {
			if *cov {
				continue;
			}
			let t0 = (base + i as i64) * ms;
			let (a, b) = if m < ms { ((t0 + m - 1).div_euclid(m), (t0 + ms + m - 1).div_euclid(m) - 1) } else { (t0.div_euclid(m), t0.div_euclid(m)) };
			if b < a {
				continue;
			}
			if !(a.div_euclid(cc)..=b.div_euclid(cc)).all(|k| loaded(k).is_some()) {
				continue;
			}
			*cov = true;
			remaining -= 1;
			take.push((i, a, b));
		}
		if take.is_empty() {
			continue;
		}
		let out = out.get_or_insert_with(Hops::new);
		for (i, a, b) in take {
			for j in a..=b {
				let k = j.div_euclid(cc);
				let Some(src) = loaded(k) else { continue };
				let jj = (j - k * cc) as usize;
				for (ttl, h) in &src.hops {
					if h.n[jj] == 0 {
						continue;
					}
					out.entry(*ttl).or_insert_with(HopChunk::new).merge(i, h, jj);
				}
			}
		}
	}
	out
}

/// Reads little-endian numbers from a frame.
struct Reader<'a> {
	d: &'a [u8],
	o: usize,
}

impl Reader<'_> {
	fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
		let b = self.d.get(self.o..self.o + N)?.try_into().ok()?;
		self.o += N;
		Some(b)
	}
	fn u8(&mut self) -> Option<u8> {
		self.take::<1>().map(|b| b[0])
	}
	fn u16(&mut self) -> Option<u16> {
		self.take().map(u16::from_le_bytes)
	}
	fn u32(&mut self) -> Option<u32> {
		self.take().map(u32::from_le_bytes)
	}
	fn f32(&mut self) -> Option<f32> {
		self.take().map(f32::from_le_bytes)
	}
	fn f64(&mut self) -> Option<f64> {
		self.take().map(f64::from_le_bytes)
	}
}
