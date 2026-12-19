//! The payloads of version 6 frames (see `docs/storage.md`), and of version 5 frames for converting them.
//!
//! Every data frame stands alone: it names the hosts and addresses it refers to in tables of its own, so that any single
//! frame can be read without the rest of its file.  Each payload starts with a format byte; a reader skips payloads of a
//! format it does not know, so that later versions can add to a frame type without breaking older readers.
//!
//! Integers in payloads are little-endian, or LEB128 varints where marked; "zigzag" maps signed values to unsigned ones so
//! that small negative numbers stay short.  Strings are a u16 length and UTF-8.

use super::data_file::{ByteReader, PutBytes, unzigzag, zigzag};
use super::records::{MAX_RTT, RTT_LOST, RouteEventKind};
use super::session::SessionMode;
use super::stats::{NO_ADDR, Stats};
use std::collections::HashMap;
use std::io;
use std::net::IpAddr;

// Frame types.
/// The file's description (uncompressed).  The first frame of every file.
pub const FRAME_INFO: u8 = 0x01;
/// Descriptions of the configuration's hosts, written when a file is made and when they change.
pub const FRAME_CATALOG: u8 = 0x02;
/// Full-resolution pings.
pub const FRAME_RAW: u8 = 0x10;
/// Summary buckets.
pub const FRAME_SUMMARY: u8 = 0x20;
/// Route events (in summary files; full-resolution frames carry their own).
pub const FRAME_EVENTS: u8 = 0x30;

/// The payload format of version 6 files: hosts carry their slot, and a direct host's pings are in row 1.
pub const PAYLOAD_FORMAT: u8 = 2;
/// The payload format of version 5 files (read only to convert them): no slots, and a direct host's pings are at TTL 0.
pub const PAYLOAD_FORMAT_V5: u8 = 1;
/// The format of info frames (the same in both versions).
const INFO_FORMAT: u8 = 1;

fn invalid(msg: &str) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Reads a count, rejecting one that could not fit in the bytes left (each item takes at least `min_item_len` bytes).
fn count(r: &mut ByteReader, min_item_len: usize) -> io::Result<usize> {
	let n = r.varint()?;
	let left = (r.buf.len() - r.pos) as u64;
	if n > left / min_item_len.max(1) as u64 {
		return Err(invalid("Count larger than the data."));
	}
	Ok(n as usize)
}

/// Reads a payload's format byte: [`PAYLOAD_FORMAT`] or [`PAYLOAD_FORMAT_V5`].
fn format_byte(r: &mut ByteReader) -> io::Result<u8> {
	let f = r.u8()?;
	if f != PAYLOAD_FORMAT && f != PAYLOAD_FORMAT_V5 {
		return Err(io::Error::new(io::ErrorKind::Unsupported, format!("Unknown payload format {f}.")));
	}
	Ok(f)
}

// ----- Hosts -----

/// What a frame says about one host of the configuration: the host that occupied a slot.  A frame lists a host once per
/// slot it occupied during the frame's time (usually once).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostDesc {
	/// The graph slot (from 1) the host's pings are in.  0 in version 5 data (not assigned yet).
	pub slot: u32,
	/// The host entry (trimmed and lower-cased) or, for a configuration that monitors a program, the address.
	pub key: String,
	pub mode: SessionMode,
	pub display_name: String,
	pub interval_ms: i32,
	pub timeout_ms: i32,
	/// The hop at which the destination answers (0 if unknown, and in Direct mode, whose pings are in row 1).
	pub dest_ttl: u8,
	/// Every address the host name has resolved to, oldest first; the last is the current one.
	pub targets: Vec<IpAddr>,
	/// The rows (TTLs) that have ever answered, ascending.
	pub replied: Vec<u8>,
}

/// What identifies a host in a slot: (slot, key, mode).
pub type HostId = (u32, String, SessionMode);

impl HostDesc {
	#[cfg(test)]
	pub fn new(key: &str, mode: SessionMode) -> HostDesc {
		HostDesc { slot: 1, key: key.to_string(), mode, display_name: key.to_string(), interval_ms: 0, timeout_ms: 0, dest_ttl: 0, targets: Vec::new(), replied: Vec::new() }
	}

	pub fn id(&self) -> HostId {
		(self.slot, self.key.clone(), self.mode)
	}

	/// True if both describe the same host in the same slot.
	pub fn same(&self, other: &HostDesc) -> bool {
		self.slot == other.slot && self.mode == other.mode && self.key == other.key
	}

	/// `newer`, keeping everything ever known of the host's targets and replying hops from this one.
	pub fn merged(&self, newer: &HostDesc) -> HostDesc {
		let mut d = newer.clone();
		for t in &self.targets {
			if !d.targets.contains(t) {
				d.targets.insert(0, *t);
			}
		}
		for t in &self.replied {
			if !d.replied.contains(t) {
				d.replied.push(*t);
			}
		}
		d.replied.sort();
		d
	}

	/// True if a catalog that already says this would learn nothing from `newer`.  The destination hop is left out: it
	/// can change with every route change, and the data frames record it (see [`ConfigStore::hosts_seen`]).
	///
	/// [`ConfigStore::hosts_seen`]: super::store::ConfigStore::hosts_seen
	pub fn covers(&self, newer: &HostDesc) -> bool {
		let mut m = self.merged(newer);
		m.dest_ttl = self.dest_ttl;
		m == *self
	}

	fn put(&self, b: &mut Vec<u8>, format: u8) {
		if format != PAYLOAD_FORMAT_V5 {
			b.put_varint(self.slot as u64);
		}
		b.put_string(&self.key);
		b.put_u8(self.mode as u8);
		b.put_string(&self.display_name);
		b.put_i32(self.interval_ms);
		b.put_i32(self.timeout_ms);
		b.put_u8(self.dest_ttl);
		let targets = &self.targets[self.targets.len().saturating_sub(255)..];
		b.put_varint(targets.len() as u64);
		for t in targets {
			b.put_ip(Some(*t));
		}
		b.put_varint(self.replied.len() as u64);
		b.extend_from_slice(&self.replied);
	}

	fn get(r: &mut ByteReader, format: u8) -> io::Result<HostDesc> {
		let slot = if format == PAYLOAD_FORMAT_V5 { 0 } else { u32::try_from(r.varint()?).map_err(|_| invalid("Invalid slot."))? };
		let key = r.string()?;
		let mode = match r.u8()? {
			1 => SessionMode::TraceRoute,
			2 => SessionMode::Direct,
			m => return Err(invalid(&format!("Unknown mode {m}."))),
		};
		let display_name = r.string()?;
		let interval_ms = r.i32()?;
		let timeout_ms = r.i32()?;
		let dest_ttl = r.u8()?;
		let n = count(r, 1)?;
		let mut targets = Vec::with_capacity(n);
		for _ in 0..n {
			if let Some(ip) = r.ip()? {
				targets.push(ip);
			}
		}
		let n = count(r, 1)?;
		let replied = r.bytes(n)?.to_vec();
		Ok(HostDesc { slot, key, mode, display_name, interval_ms, timeout_ms, dest_ttl, targets, replied })
	}
}

fn put_hosts(b: &mut Vec<u8>, hosts: &[HostDesc], format: u8) {
	b.put_varint(hosts.len() as u64);
	for h in hosts {
		h.put(b, format);
	}
}

fn get_hosts(r: &mut ByteReader, format: u8) -> io::Result<Vec<HostDesc>> {
	let n = count(r, 16)?;
	(0..n).map(|_| HostDesc::get(r, format)).collect()
}

// ----- Addresses -----

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddrEntry {
	pub ip: IpAddr,
	/// Reverse DNS name ("" if unknown).
	pub host: String,
}

/// Builds a frame's address table.
#[derive(Default)]
pub struct AddrTable {
	pub entries: Vec<AddrEntry>,
	index: HashMap<IpAddr, u32>,
}

impl AddrTable {
	/// The frame's id for an address, adding it if needed.  A host name replaces an empty one.
	pub fn id(&mut self, ip: IpAddr, host: Option<&str>) -> u32 {
		if let Some(&i) = self.index.get(&ip) {
			if let Some(h) = host.filter(|h| !h.is_empty()) {
				let e = &mut self.entries[i as usize];
				if e.host.is_empty() {
					e.host = h.to_string();
				}
			}
			return i;
		}
		let i = self.entries.len() as u32;
		self.entries.push(AddrEntry { ip, host: host.unwrap_or("").to_string() });
		self.index.insert(ip, i);
		i
	}
}

fn put_addrs(b: &mut Vec<u8>, addrs: &[AddrEntry]) {
	b.put_varint(addrs.len() as u64);
	for a in addrs {
		b.put_ip(Some(a.ip));
		b.put_string(&a.host);
	}
}

fn get_addrs(r: &mut ByteReader) -> io::Result<Vec<AddrEntry>> {
	let n = count(r, 7)?;
	let mut v = Vec::with_capacity(n);
	for _ in 0..n {
		let ip = r.ip()?.ok_or_else(|| invalid("Missing address."))?;
		let host = r.string()?;
		v.push(AddrEntry { ip, host });
	}
	Ok(v)
}

/// Reads an address reference (id + 1; 0 for none), checking it against the table.
fn get_addr_ref(r: &mut ByteReader, table_len: usize) -> io::Result<u32> {
	let v = r.varint()?;
	if v == 0 {
		return Ok(NO_ADDR);
	}
	if v > table_len as u64 {
		return Err(invalid("Address reference out of range."));
	}
	Ok((v - 1) as u32)
}

fn addr_ref(a: u32) -> u64 {
	if a == NO_ADDR { 0 } else { a as u64 + 1 }
}

fn get_host_ref(r: &mut ByteReader, hosts: usize) -> io::Result<usize> {
	let h = r.varint()?;
	if h >= hosts as u64 {
		return Err(invalid("Host reference out of range."));
	}
	Ok(h as usize)
}

// ----- Route events -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EventRec {
	pub host: usize,
	pub time: i64,
	pub kind: RouteEventKind,
	pub ttl: u8,
	/// HopAddress and Target: an address id of the frame's table.  DestinationTtl: the previous destination hop.  Host: flags.
	pub value: u32,
	pub initial: bool,
}

fn put_events(b: &mut Vec<u8>, events: &[EventRec], from: i64) {
	b.put_varint(events.len() as u64);
	for e in events {
		b.put_varint(e.host as u64);
		b.put_varint(zigzag(e.time - from));
		b.put_u8(e.kind as u8);
		b.put_u8(e.ttl);
		b.put_varint(if e.kind.has_address() { addr_ref(e.value) } else { e.value as u64 });
		b.put_u8(e.initial as u8);
	}
}

fn get_events(r: &mut ByteReader, from: i64, hosts: usize, addrs: usize) -> io::Result<Vec<EventRec>> {
	let n = count(r, 6)?;
	let mut v = Vec::with_capacity(n);
	for _ in 0..n {
		let host = get_host_ref(r, hosts)?;
		let time = from.wrapping_add(unzigzag(r.varint()?));
		let kind = r.u8()?;
		let ttl = r.u8()?;
		let value = r.varint()?;
		let initial = r.u8()? != 0;
		let Some(kind) = RouteEventKind::from_u8(kind) else { continue };
		let value = match kind {
			RouteEventKind::DestinationTtl => (value & 0xFF) as u32,
			RouteEventKind::Host => (value & 0xFFFF) as u32,
			RouteEventKind::Interval => value.min(u32::MAX as u64) as u32,
			_ => {
				if value == 0 || value > addrs as u64 {
					continue;
				}
				(value - 1) as u32
			}
		};
		v.push(EventRec { host, time, kind, ttl, value, initial });
	}
	Ok(v)
}

// ----- Full-resolution frames -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawPing {
	/// When the ping was sent (Unix ms).
	pub time: i64,
	/// Round trip time, or RTT_LOST.
	pub rtt: u16,
	/// An address id of the frame's table, or NO_ADDR.
	pub addr: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawSeries {
	pub host: usize,
	pub ttl: u8,
	/// In time order.
	pub pings: Vec<RawPing>,
}

/// The completed pings of a configuration's hosts over the frame's time range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RawBatch {
	pub hosts: Vec<HostDesc>,
	pub addrs: Vec<AddrEntry>,
	pub events: Vec<EventRec>,
	pub series: Vec<RawSeries>,
}

impl RawBatch {
	pub fn encode(&self, from: i64) -> Vec<u8> {
		self.encode_as(from, PAYLOAD_FORMAT)
	}

	/// In a given payload format (the version 5 one only to make test data).
	pub fn encode_as(&self, from: i64, format: u8) -> Vec<u8> {
		let mut b = Vec::with_capacity(64 + self.series.iter().map(|s| s.pings.len() * 3).sum::<usize>());
		b.put_u8(format);
		put_hosts(&mut b, &self.hosts, format);
		put_addrs(&mut b, &self.addrs);
		put_events(&mut b, &self.events, from);
		b.put_varint(self.series.len() as u64);
		for s in &self.series {
			b.put_varint(s.host as u64);
			b.put_u8(s.ttl);
			b.put_varint(s.pings.len() as u64);
			let base = s.pings.first().map_or(from, |p| p.time);
			b.put_varint(zigzag(base - from));
			// Times as second differences: steady pinging makes them mostly zero.
			let (mut prev_t, mut prev_d) = (base, 0i64);
			for p in &s.pings {
				let d = p.time - prev_t;
				b.put_varint(zigzag(d - prev_d));
				prev_d = d;
				prev_t = p.time;
			}
			// Round trip times as differences, with 0 for a lost ping.
			let mut prev_c = 0i64;
			for p in &s.pings {
				let c = if p.rtt == RTT_LOST || p.rtt > MAX_RTT { 0 } else { p.rtt as i64 + 1 };
				b.put_varint(zigzag(c - prev_c));
				prev_c = c;
			}
			for p in &s.pings {
				b.put_varint(addr_ref(p.addr));
			}
		}
		b
	}

	pub fn decode(payload: &[u8], from: i64) -> io::Result<RawBatch> {
		let mut r = ByteReader::new(payload);
		let format = format_byte(&mut r)?;
		let hosts = get_hosts(&mut r, format)?;
		let addrs = get_addrs(&mut r)?;
		let events = get_events(&mut r, from, hosts.len(), addrs.len())?;
		let n = count(&mut r, 3)?;
		let mut series = Vec::with_capacity(n);
		for _ in 0..n {
			let host = get_host_ref(&mut r, hosts.len())?;
			let ttl = r.u8()?;
			let len = count(&mut r, 3)?;
			let base = from.wrapping_add(unzigzag(r.varint()?));
			let mut times = Vec::with_capacity(len);
			let (mut t, mut d) = (base, 0i64);
			for _ in 0..len {
				d = d.wrapping_add(unzigzag(r.varint()?));
				t = t.wrapping_add(d);
				times.push(t);
			}
			let mut pings = Vec::with_capacity(len);
			let mut c = 0i64;
			for &time in &times {
				c = c.wrapping_add(unzigzag(r.varint()?));
				let rtt = if c <= 0 { RTT_LOST } else if c - 1 > MAX_RTT as i64 { MAX_RTT } else { (c - 1) as u16 };
				pings.push(RawPing { time, rtt, addr: NO_ADDR });
			}
			for p in &mut pings {
				p.addr = get_addr_ref(&mut r, addrs.len())?;
				if p.rtt == RTT_LOST {
					p.addr = NO_ADDR;
				}
			}
			series.push(RawSeries { host, ttl, pings });
		}
		Ok(RawBatch { hosts, addrs, events, series })
	}
}

// ----- Summary frames -----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SummarySeries {
	pub host: usize,
	pub ttl: u8,
	/// (bucket index, statistics), ascending by index.  Bucket i covers Unix time [i * bucket_ms, (i + 1) * bucket_ms),
	/// within the frame's time range.  Addresses are ids of the frame's table.
	pub buckets: Vec<(i64, Stats)>,
}

/// Summary buckets of a configuration's hosts over the frame's time range.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SummaryBatch {
	pub bucket_ms: i64,
	pub hosts: Vec<HostDesc>,
	pub addrs: Vec<AddrEntry>,
	pub series: Vec<SummarySeries>,
}

impl SummaryBatch {
	/// The time a bucket's statistics cover: the bucket, clipped to the frame's range.
	pub fn span(&self, index: i64, from: i64, to: i64) -> (i64, i64) {
		let s = index * self.bucket_ms;
		(s.max(from), (s + self.bucket_ms).min(to))
	}

	pub fn encode(&self, from: i64) -> Vec<u8> {
		self.encode_as(from, PAYLOAD_FORMAT)
	}

	pub fn encode_as(&self, from: i64, format: u8) -> Vec<u8> {
		let mut b = Vec::with_capacity(64 + self.series.iter().map(|s| s.buckets.len() * 8).sum::<usize>());
		b.put_u8(format);
		b.put_varint(self.bucket_ms as u64);
		put_hosts(&mut b, &self.hosts, format);
		put_addrs(&mut b, &self.addrs);
		b.put_varint(self.series.len() as u64);
		let first_bucket = from.div_euclid(self.bucket_ms.max(1));
		for s in &self.series {
			b.put_varint(s.host as u64);
			b.put_u8(s.ttl);
			b.put_varint(s.buckets.len() as u64);
			// Each column for every bucket in turn: similar values side by side compress best.
			let mut prev = first_bucket - 1;
			for (i, _) in &s.buckets {
				b.put_varint(zigzag(i - prev - 1));
				prev = *i;
			}
			for (_, st) in &s.buckets {
				b.put_varint(st.n as u64);
			}
			for (_, st) in &s.buckets {
				b.put_varint(st.lost as u64);
			}
			let mut prev_min = 0i64;
			for (_, st) in s.buckets.iter().filter(|(_, st)| st.replies() > 0) {
				b.put_varint(zigzag(st.min as i64 - prev_min));
				prev_min = st.min as i64;
			}
			for (_, st) in s.buckets.iter().filter(|(_, st)| st.replies() > 0) {
				b.put_varint((st.max - st.min) as u64);
			}
			// The sum as its excess over min × replies: small and steady on a quiet link.
			for (_, st) in s.buckets.iter().filter(|(_, st)| st.replies() > 0) {
				b.put_varint(st.sum - st.min as u64 * st.replies() as u64);
			}
			for (_, st) in s.buckets.iter().filter(|(_, st)| st.replies() > 0) {
				b.put_varint(addr_ref(st.addr));
			}
			// 0 when one address answered every reply.
			for (_, st) in s.buckets.iter().filter(|(_, st)| st.replies() > 0) {
				b.put_varint((st.replies() - st.votes) as u64);
			}
		}
		b
	}

	pub fn decode(payload: &[u8], from: i64) -> io::Result<SummaryBatch> {
		let mut r = ByteReader::new(payload);
		let format = format_byte(&mut r)?;
		let bucket_ms = r.varint()?;
		if bucket_ms == 0 || bucket_ms > 366 * 86_400_000 {
			return Err(invalid("Invalid bucket width."));
		}
		let bucket_ms = bucket_ms as i64;
		let hosts = get_hosts(&mut r, format)?;
		let addrs = get_addrs(&mut r)?;
		let n = count(&mut r, 3)?;
		let first_bucket = from.div_euclid(bucket_ms);
		let mut series = Vec::with_capacity(n);
		let big = |v: u64| -> io::Result<u32> { u32::try_from(v).map_err(|_| invalid("Count too large.")) };
		for _ in 0..n {
			let host = get_host_ref(&mut r, hosts.len())?;
			let ttl = r.u8()?;
			let len = count(&mut r, 3)?;
			let mut buckets: Vec<(i64, Stats)> = Vec::with_capacity(len);
			let mut prev = first_bucket - 1;
			for _ in 0..len {
				let gap = unzigzag(r.varint()?);
				if gap < 0 {
					return Err(invalid("Buckets out of order."));
				}
				prev = prev.checked_add(gap).and_then(|v| v.checked_add(1)).ok_or_else(|| invalid("Bucket index overflow."))?;
				buckets.push((prev, Stats::default()));
			}
			for b in buckets.iter_mut() {
				b.1.n = big(r.varint()?)?;
			}
			for b in buckets.iter_mut() {
				let lost = big(r.varint()?)?;
				if lost > b.1.n {
					return Err(invalid("More losses than pings."));
				}
				b.1.lost = lost;
			}
			let mut prev_min = 0i64;
			for (_, st) in buckets.iter_mut().filter(|(_, st)| st.replies() > 0) {
				let m = prev_min.saturating_add(unzigzag(r.varint()?));
				if !(0..=MAX_RTT as i64).contains(&m) {
					return Err(invalid("Invalid minimum."));
				}
				st.min = m as u16;
				prev_min = m;
			}
			for (_, st) in buckets.iter_mut().filter(|(_, st)| st.replies() > 0) {
				let span = r.varint()?;
				if span > MAX_RTT as u64 || st.min as u64 + span > MAX_RTT as u64 {
					return Err(invalid("Invalid maximum."));
				}
				st.max = st.min + span as u16;
			}
			for (_, st) in buckets.iter_mut().filter(|(_, st)| st.replies() > 0) {
				let excess = r.varint()?;
				let base = st.min as u64 * st.replies() as u64;
				st.sum = base.checked_add(excess).ok_or_else(|| invalid("Invalid sum."))?;
				if st.sum > st.max as u64 * st.replies() as u64 {
					return Err(invalid("Invalid sum."));
				}
			}
			for (_, st) in buckets.iter_mut().filter(|(_, st)| st.replies() > 0) {
				st.addr = get_addr_ref(&mut r, addrs.len())?;
			}
			for (_, st) in buckets.iter_mut().filter(|(_, st)| st.replies() > 0) {
				let minority = r.varint()?;
				if minority > st.replies() as u64 {
					return Err(invalid("Invalid vote count."));
				}
				st.votes = st.replies() - minority as u32;
			}
			series.push(SummarySeries { host, ttl, buckets });
		}
		Ok(SummaryBatch { bucket_ms, hosts, addrs, series })
	}
}

// ----- Route events of summary files -----

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventBatch {
	pub hosts: Vec<HostDesc>,
	pub addrs: Vec<AddrEntry>,
	pub events: Vec<EventRec>,
}

impl EventBatch {
	pub fn encode(&self, from: i64) -> Vec<u8> {
		self.encode_as(from, PAYLOAD_FORMAT)
	}

	pub fn encode_as(&self, from: i64, format: u8) -> Vec<u8> {
		let mut b = Vec::new();
		b.put_u8(format);
		put_hosts(&mut b, &self.hosts, format);
		put_addrs(&mut b, &self.addrs);
		put_events(&mut b, &self.events, from);
		b
	}

	pub fn decode(payload: &[u8], from: i64) -> io::Result<EventBatch> {
		let mut r = ByteReader::new(payload);
		let format = format_byte(&mut r)?;
		let hosts = get_hosts(&mut r, format)?;
		let addrs = get_addrs(&mut r)?;
		let events = get_events(&mut r, from, hosts.len(), addrs.len())?;
		Ok(EventBatch { hosts, addrs, events })
	}
}

// ----- Catalog -----

/// The hosts of a configuration, with when each last had data (Unix ms).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
	pub hosts: Vec<(HostDesc, i64)>,
}

impl Catalog {
	pub fn encode(&self) -> Vec<u8> {
		self.encode_as(PAYLOAD_FORMAT)
	}

	pub fn encode_as(&self, format: u8) -> Vec<u8> {
		let mut b = Vec::new();
		b.put_u8(format);
		b.put_varint(self.hosts.len() as u64);
		for (h, seen) in &self.hosts {
			h.put(&mut b, format);
			b.put_i64(*seen);
		}
		b
	}

	pub fn decode(payload: &[u8]) -> io::Result<Catalog> {
		let mut r = ByteReader::new(payload);
		let format = format_byte(&mut r)?;
		let n = count(&mut r, 24)?;
		let mut hosts = Vec::with_capacity(n);
		for _ in 0..n {
			let h = HostDesc::get(&mut r, format)?;
			let seen = r.i64()?;
			hosts.push((h, seen));
		}
		Ok(Catalog { hosts })
	}
}

// ----- File info -----

/// What a file holds.  Written uncompressed as the first frame of every file; its frame's time range is the period
/// the file is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
	pub config_guid: String,
	/// The configuration's name when the file was made (for listing files).
	pub config_name: String,
	/// Width of the summary buckets (0 in a full-resolution file).
	pub bucket_ms: i64,
	/// The program that made the file, for diagnosis.
	pub writer: String,
}

impl FileInfo {
	pub fn encode(&self) -> Vec<u8> {
		let mut b = Vec::new();
		b.put_u8(INFO_FORMAT);
		b.put_string(&self.config_guid);
		b.put_string(&self.config_name);
		b.put_varint(self.bucket_ms as u64);
		b.put_string(&self.writer);
		b
	}

	pub fn decode(payload: &[u8]) -> io::Result<FileInfo> {
		let mut r = ByteReader::new(payload);
		if r.u8()? != INFO_FORMAT {
			return Err(io::Error::new(io::ErrorKind::Unsupported, "Unknown info format."));
		}
		Ok(FileInfo { config_guid: r.string()?, config_name: r.string()?, bucket_ms: r.varint()? as i64, writer: r.string()? })
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::net::{Ipv4Addr, Ipv6Addr};

	pub fn host(key: &str) -> HostDesc {
		HostDesc {
			slot: 2,
			key: key.into(),
			mode: SessionMode::TraceRoute,
			display_name: format!("Name of {key}"),
			interval_ms: 500,
			timeout_ms: 4000,
			dest_ttl: 9,
			targets: vec![IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8)), IpAddr::V6(Ipv6Addr::LOCALHOST)],
			replied: vec![1, 2, 3, 9],
		}
	}

	fn rng(seed: u64) -> impl FnMut() -> u64 {
		let mut s = seed;
		move || {
			s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			s >> 33
		}
	}

	pub fn sample_raw(seed: u64, from: i64) -> RawBatch {
		let mut next = rng(seed);
		let mut addrs = AddrTable::default();
		let a = addrs.id(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), Some("router.example"));
		let b2 = addrs.id(IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0, 0, 0, 0, 0, 0x1111)), None);
		let mut series = Vec::new();
		for ttl in 1..4u8 {
			let mut t = from + (next() % 50) as i64;
			let pings = (0..200)
				.map(|_| {
					t += 450 + (next() % 100) as i64;
					let lost = next() % 10 == 0;
					RawPing { time: t, rtt: if lost { RTT_LOST } else { (next() % 2000) as u16 }, addr: if lost { NO_ADDR } else if next() % 2 == 0 { a } else { b2 } }
				})
				.collect();
			series.push(RawSeries { host: (ttl % 2) as usize, ttl, pings });
		}
		let events = vec![
			EventRec { host: 0, time: from + 5, kind: RouteEventKind::HopAddress, ttl: 2, value: b2, initial: true },
			EventRec { host: 1, time: from + 99, kind: RouteEventKind::DestinationTtl, ttl: 7, value: 6, initial: false },
			EventRec { host: 1, time: from + 120, kind: RouteEventKind::Host, ttl: 0, value: 1, initial: false },
		];
		RawBatch { hosts: vec![host("a.example"), host("b.example")], addrs: addrs.entries, events, series }
	}

	#[test]
	fn raw_round_trip() {
		let from = 1_765_000_000_000;
		let b = sample_raw(1, from);
		let bytes = b.encode(from);
		assert_eq!(RawBatch::decode(&bytes, from).unwrap(), b);
	}

	pub fn sample_summary(seed: u64, from: i64, bucket_ms: i64) -> SummaryBatch {
		let mut next = rng(seed);
		let mut series = Vec::new();
		for ttl in 0..3u8 {
			let mut buckets = Vec::new();
			let mut i = from / bucket_ms;
			for _ in 0..30 {
				i += 1 + (next() % 3) as i64;
				let mut s = Stats::default();
				for _ in 0..(next() % 130) {
					s.add(if next() % 7 == 0 { RTT_LOST } else { (next() % 3000) as u16 }, (next() % 2) as u32);
				}
				buckets.push((i, s));
			}
			series.push(SummarySeries { host: 0, ttl, buckets });
		}
		let mut addrs = AddrTable::default();
		addrs.id(IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)), Some("one.one"));
		addrs.id(IpAddr::V4(Ipv4Addr::new(1, 0, 0, 1)), None);
		SummaryBatch { bucket_ms, hosts: vec![host("x")], addrs: addrs.entries, series }
	}

	#[test]
	fn summary_round_trip() {
		let from = 1_765_000_000_000 / 60_000 * 60_000;
		let b = sample_summary(3, from, 60_000);
		let bytes = b.encode(from);
		assert_eq!(SummaryBatch::decode(&bytes, from).unwrap(), b);
	}

	#[test]
	fn other_payloads_round_trip() {
		let from = 1_765_000_000_000;
		let raw = sample_raw(5, from);
		let e = EventBatch { hosts: raw.hosts.clone(), addrs: raw.addrs.clone(), events: raw.events.clone() };
		assert_eq!(EventBatch::decode(&e.encode(from), from).unwrap(), e);
		let c = Catalog { hosts: vec![(host("a"), 5), (host("b"), -1)] };
		assert_eq!(Catalog::decode(&c.encode()).unwrap(), c);
		let i = FileInfo { config_guid: "g".into(), config_name: "name".into(), bucket_ms: 60_000, writer: "PingTracer".into() };
		assert_eq!(FileInfo::decode(&i.encode()).unwrap(), i);
	}

	/// Decoding damaged payloads (the frame checksum is the main defense, so this only matters for a payload damaged in
	/// a way the checksum missed, or written by a buggy writer) must fail cleanly, never panic or allocate wildly.
	#[test]
	fn damaged_payloads_fail_cleanly() {
		let from = 1_765_000_000_000 / 60_000 * 60_000;
		let raw = sample_raw(9, from).encode(from);
		let sum = sample_summary(9, from, 60_000).encode(from);
		let mut next = rng(11);
		for payload in [raw, sum] {
			for cut in 0..payload.len() {
				let _ = RawBatch::decode(&payload[..cut], from);
				let _ = SummaryBatch::decode(&payload[..cut], from);
			}
			for _ in 0..3000 {
				let mut p = payload.clone();
				for _ in 0..1 + next() % 4 {
					let i = (next() as usize) % p.len();
					p[i] = next() as u8;
				}
				let _ = RawBatch::decode(&p, from);
				let _ = SummaryBatch::decode(&p, from);
				let _ = EventBatch::decode(&p, from);
				let _ = Catalog::decode(&p);
			}
		}
	}

	/// Version 5 payloads (read to convert them) decode with slot 0.
	#[test]
	fn version_5_payloads_decode() {
		let from = 1_765_000_000_000;
		let b = sample_raw(2, from);
		let d = RawBatch::decode(&b.encode_as(from, PAYLOAD_FORMAT_V5), from).unwrap();
		let mut expected = b.clone();
		for h in &mut expected.hosts {
			h.slot = 0;
		}
		assert_eq!(d, expected);
		let c = Catalog { hosts: vec![(host("a"), 5)] };
		assert_eq!(Catalog::decode(&c.encode_as(PAYLOAD_FORMAT_V5)).unwrap().hosts[0].0.slot, 0);
	}

	#[test]
	fn unknown_payload_format_is_unsupported() {
		let from = 0;
		let mut p = sample_raw(1, from).encode(from);
		p[0] = 3;
		assert_eq!(RawBatch::decode(&p, from).unwrap_err().kind(), io::ErrorKind::Unsupported);
	}
}
