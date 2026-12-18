//! Converts a configuration's saved data of format version 5 to version 6 (see "Converting older data" in
//! `docs/storage.md`), and assigns slots to the hosts of older data, which had none (version 4 data uses the same plan:
//! see [`super::migrate`]).
//!
//! **Slots.**  Version 6 data is kept by graph slot: a traced route's hops are rows 1, 2, 3… of slot 1, the hosts of a
//! list are slots 1, 2, 3… in its order, and a monitored process's hosts take the lowest free slot.  Older data was kept
//! by host, so the slots are worked out from when each host had data, in the order the hosts started: a host of the
//! configuration's list takes its place in the list when no other host held that slot at the time; any other host takes
//! the lowest slot no other host held then.  That gives a traced route slot 1 whatever its host was, and the hosts of a
//! list the slots the list gives them.  A process's hosts share at most [`MAX_PROCESS_SLOTS`] slots.
//!
//! The conversion reads every version 5 frame twice (once to find the hosts' times, once to convert), writes the version
//! 6 frames with the same time ranges, counts the pings of both, and only then deletes the version 5 files.  If anything
//! fails, they are kept, and converted again at the next load; frames written the first time are ignored where the new
//! ones overlap them (see "Coverage" in [`super::store`]).

use super::codec::*;
use super::frame::{self, FORMAT_VERSION_V5, FileKind, FrameInfo};
use super::session::SessionMode;
use super::store::{ConfigStore, Intervals, TIERS, Tier, intersect, merge, subtract};
use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};

/// The most hosts of a monitored process pinged at once (see `ping_session.rs`): the most slots its hosts take.
pub const MAX_PROCESS_SLOTS: usize = 20;
/// Breaks in a host's data up to this long do not free its slot.
const GAP_MS: i64 = 60_000;

/// What converting needs to know of the configuration, as it is now.
#[derive(Clone, Debug, Default)]
pub struct Hints {
	/// It monitors a process (whose hosts come and go).
	pub process: bool,
	/// Its hosts in order (the nth is in slot n): (host key, mode).
	pub hosts: Vec<(String, SessionMode)>,
}

/// A time a host had data: [from, to).
#[derive(Clone, Debug)]
pub struct Activity {
	pub key: String,
	pub mode: SessionMode,
	pub from: i64,
	pub to: i64,
}

fn mode_index(m: SessionMode) -> usize {
	if m == SessionMode::Direct { 1 } else { 0 }
}

/// Which slot each host's data is in, and when.
#[derive(Default, Debug)]
pub struct SlotPlan {
	/// Host key -> by mode: (from, to, slot), ascending.
	hosts: HashMap<String, [Vec<(i64, i64, u32)>; 2]>,
}

impl SlotPlan {
	/// Assigns slots to the hosts' times of activity (see the module notes).
	pub fn build(activity: &[Activity], hints: &Hints) -> SlotPlan {
		let mut first_seen: HashMap<(&str, SessionMode), usize> = HashMap::new();
		let mut times: BTreeMap<(&str, SessionMode), Vec<(i64, i64)>> = BTreeMap::new();
		for a in activity.iter().filter(|a| a.to > a.from) {
			let n = first_seen.len();
			first_seen.entry((&a.key, a.mode)).or_insert(n);
			times.entry((&a.key, a.mode)).or_default().push((a.from, a.to));
		}
		// Each host's times, joined across short breaks: (from, to, order, host).
		let mut all: Vec<(i64, i64, usize, (&str, SessionMode))> = Vec::new();
		for (h, mut v) in times {
			v.sort();
			// A host in the list, in either mode (a traced route turned off is the same host).
			let order = hints.hosts.iter().position(|(k, _)| k == h.0).unwrap_or(1_000_000 + first_seen[&h]);
			let mut cur = v[0];
			for &(s, e) in &v[1..] {
				if s <= cur.1 + GAP_MS {
					cur.1 = cur.1.max(e);
				} else {
					all.push((cur.0, cur.1, order, h));
					cur = (s, e);
				}
			}
			all.push((cur.0, cur.1, order, h));
		}
		all.sort_by_key(|x| (x.0, x.2));
		// Each slot's end so far.
		let mut ends: Vec<i64> = Vec::new();
		let mut plan = SlotPlan::default();
		for (from, to, order, (key, mode)) in all {
			// Its place in the list, if it is in the list and that slot is free.
			let preferred = (!hints.process && order < hints.hosts.len()).then_some(order).filter(|&i| ends.get(i).is_none_or(|&e| e <= from));
			if let Some(i) = preferred {
				while ends.len() <= i {
					ends.push(i64::MIN);
				}
			}
			let i = match preferred.or_else(|| ends.iter().position(|&e| e <= from)) {
				Some(i) => i,
				None if !hints.process || ends.len() < MAX_PROCESS_SLOTS => {
					ends.push(i64::MIN);
					ends.len() - 1
				}
				// More hosts at once than a process run pings (summaries are coarse): they share the slot that frees first.
				None => (0..ends.len()).min_by_key(|&i| ends[i]).unwrap_or(0),
			};
			ends[i] = ends[i].max(to);
			plan.hosts.entry(key.to_string()).or_default()[mode_index(mode)].push((from, to, i as u32 + 1));
		}
		for v in plan.hosts.values_mut() {
			for m in v.iter_mut() {
				m.sort();
			}
		}
		plan
	}

	/// The slot of a host's data at `t`: the one it had then, else the one it had nearest that time (1 for a host
	/// without data).
	pub fn slot_at(&self, key: &str, mode: SessionMode, t: i64) -> u32 {
		let Some(v) = self.hosts.get(key).map(|h| &h[mode_index(mode)]).filter(|v| !v.is_empty()) else { return 1 };
		let i = v.partition_point(|x| x.0 <= t);
		if i > 0 && t < v[i - 1].1 {
			return v[i - 1].2;
		}
		match (i.checked_sub(1).map(|j| &v[j]), v.get(i)) {
			(Some(b), Some(a)) => {
				if t - b.1 <= a.0 - t {
					b.2
				} else {
					a.2
				}
			}
			(Some(b), None) => b.2,
			(None, Some(a)) => a.2,
			(None, None) => 1,
		}
	}

	/// When each slot's host changed: (time, slot, key, mode) of each host that followed another in its slot.
	pub fn host_changes(&self) -> Vec<(i64, u32, String, SessionMode)> {
		let mut all: Vec<(u32, i64, &str, SessionMode)> = Vec::new();
		for (key, by_mode) in &self.hosts {
			for (mi, v) in by_mode.iter().enumerate() {
				let mode = if mi == 1 { SessionMode::Direct } else { SessionMode::TraceRoute };
				all.extend(v.iter().map(|&(from, _, slot)| (slot, from, key.as_str(), mode)));
			}
		}
		all.sort();
		let mut out = Vec::new();
		for w in all.windows(2) {
			let (a, b) = (w[0], w[1]);
			if a.0 == b.0 && (a.2, a.3) != (b.2, b.3) {
				out.push((b.1, b.0, b.2.to_string(), b.3));
			}
		}
		out.sort_by_key(|c| c.0);
		out
	}

	/// Every host's slots, with when it last had data in each: (key, mode, slot, end).
	pub fn host_slots(&self) -> Vec<(String, SessionMode, u32, i64)> {
		let mut out: Vec<(String, SessionMode, u32, i64)> = Vec::new();
		for (key, by_mode) in &self.hosts {
			for (mi, v) in by_mode.iter().enumerate() {
				let mode = if mi == 1 { SessionMode::Direct } else { SessionMode::TraceRoute };
				let mut ends: BTreeMap<u32, i64> = BTreeMap::new();
				for &(_, e, s) in v {
					let x = ends.entry(s).or_insert(e);
					*x = (*x).max(e);
				}
				out.extend(ends.into_iter().map(|(s, e)| (key.clone(), mode, s, e)));
			}
		}
		out.sort_by(|a, b| (a.2, &a.0).cmp(&(b.2, &b.0)));
		out
	}
}

/// Saves a [`RouteEventKind::Host`] event at each change of a slot's host in the plan (older data had no slots, so it has
/// no such events).  `desc` gives a host's description; `configured`: the changes were edits of the configuration.
pub fn write_host_events(store: &ConfigStore, plan: &SlotPlan, desc: &dyn Fn(&str, SessionMode) -> Option<HostDesc>, configured: bool) -> io::Result<()> {
	let value = if configured { super::records::HOST_CONFIGURED as u32 } else { 0 };
	let mut batch = EventBatch::default();
	let mut period = (i64::MIN, i64::MIN);
	let mut first = 0;
	let flush = |b: &mut EventBatch, from: i64| -> io::Result<()> {
		if !b.events.is_empty() {
			let to = b.events.iter().map(|e| e.time).max().unwrap_or(from) + 1;
			store.append_events(from, to, b)?;
		}
		*b = EventBatch::default();
		Ok(())
	};
	for (t, slot, key, mode) in plan.host_changes() {
		let Some(mut d) = desc(&key, mode) else { continue };
		d.slot = slot;
		if t >= period.1 || t < period.0 {
			flush(&mut batch, first)?;
			period = Tier::M1.period(t);
			first = t;
		}
		let host = match batch.hosts.iter().position(|h| h.same(&d)) {
			Some(i) => i,
			None => {
				batch.hosts.push(d);
				batch.hosts.len() - 1
			}
		};
		batch.events.push(EventRec { host, time: t, kind: super::records::RouteEventKind::Host, ttl: 0, value, initial: false });
	}
	flush(&mut batch, first)
}

/// A row of older data: a direct host's pings were at TTL 0, and are in row 1 now.
fn row_of(mode: SessionMode, ttl: u8) -> u8 {
	if mode == SessionMode::Direct && ttl == 0 { 1 } else { ttl }
}

/// Builds a converted frame's host table: one entry per older host and slot.
struct HostTable<'a> {
	from: &'a [HostDesc],
	ids: HashMap<(usize, u32), usize>,
	hosts: Vec<HostDesc>,
}

impl<'a> HostTable<'a> {
	fn new(from: &'a [HostDesc]) -> HostTable<'a> {
		HostTable { from, ids: HashMap::new(), hosts: Vec::new() }
	}

	fn id(&mut self, h: usize, slot: u32) -> usize {
		*self.ids.entry((h, slot)).or_insert_with(|| {
			let mut d = self.from[h].clone();
			d.slot = slot;
			if d.mode == SessionMode::Direct {
				d.dest_ttl = 0;
				d.replied = if d.replied.is_empty() { Vec::new() } else { vec![1] };
			}
			self.hosts.push(d);
			self.hosts.len() - 1
		})
	}
}

fn assign_events(events: &[EventRec], hosts: &[HostDesc], table: &mut HostTable, plan: &SlotPlan) -> Vec<EventRec> {
	events
		.iter()
		.filter_map(|e| {
			let d = hosts.get(e.host)?;
			let host = table.id(e.host, plan.slot_at(&d.key, d.mode, e.time));
			Some(EventRec { host, ttl: row_of(d.mode, e.ttl), ..*e })
		})
		.collect()
}

/// Older full-resolution data in its slots (see [`SlotPlan`]).
pub fn assign_raw(b: &RawBatch, plan: &SlotPlan) -> RawBatch {
	let mut table = HostTable::new(&b.hosts);
	let mut series: BTreeMap<(usize, u8), Vec<RawPing>> = BTreeMap::new();
	for s in &b.series {
		let Some(d) = b.hosts.get(s.host) else { continue };
		let row = row_of(d.mode, s.ttl);
		for p in &s.pings {
			let h = table.id(s.host, plan.slot_at(&d.key, d.mode, p.time));
			series.entry((h, row)).or_default().push(*p);
		}
	}
	let events = assign_events(&b.events, &b.hosts, &mut table, plan);
	RawBatch {
		hosts: table.hosts,
		addrs: b.addrs.clone(),
		events,
		series: series.into_iter().map(|((host, ttl), pings)| RawSeries { host, ttl, pings }).collect(),
	}
}

/// Older summaries in their slots: each bucket goes to the slot its host had at the bucket's start.
pub fn assign_summary(b: &SummaryBatch, from: i64, to: i64, plan: &SlotPlan) -> SummaryBatch {
	let mut table = HostTable::new(&b.hosts);
	let mut series: BTreeMap<(usize, u8), Vec<(i64, super::stats::Stats)>> = BTreeMap::new();
	for s in &b.series {
		let Some(d) = b.hosts.get(s.host) else { continue };
		let row = row_of(d.mode, s.ttl);
		for (i, st) in &s.buckets {
			let h = table.id(s.host, plan.slot_at(&d.key, d.mode, b.span(*i, from, to).0));
			series.entry((h, row)).or_default().push((*i, *st));
		}
	}
	SummaryBatch {
		bucket_ms: b.bucket_ms,
		hosts: table.hosts,
		addrs: b.addrs.clone(),
		series: series.into_iter().map(|((host, ttl), buckets)| SummarySeries { host, ttl, buckets }).collect(),
	}
}

pub fn assign_event_batch(b: &EventBatch, plan: &SlotPlan) -> EventBatch {
	let mut table = HostTable::new(&b.hosts);
	let events = assign_events(&b.events, &b.hosts, &mut table, plan);
	EventBatch { hosts: table.hosts, addrs: b.addrs.clone(), events }
}

/// The times a frame's hosts had data, within `own` (the time this frame's tier is the finest for): pings, and the time
/// up to the next ping (a host pinged every 5 minutes is active in between); summary buckets whole.
fn frame_activity(d: &Decoded, from: i64, to: i64, own: &[(i64, i64)], out: &mut Vec<Activity>) {
	let mut push = |h: &HostDesc, spans: Vec<(i64, i64)>| {
		for (s, e) in intersect(&merge(spans), own) {
			out.push(Activity { key: h.key.clone(), mode: h.mode, from: s, to: e });
		}
	};
	match d {
		Decoded::Raw(b) => {
			for s in &b.series {
				let Some(h) = b.hosts.get(s.host) else { continue };
				let step = (h.interval_ms as i64).clamp(1000, 3_600_000);
				let spans: Vec<(i64, i64)> = s.pings.iter().filter(|p| p.time >= from && p.time < to).map(|p| (p.time, (p.time + step).min(to).max(p.time + 1))).collect();
				push(h, spans);
			}
		}
		Decoded::Summary(b) => {
			for s in &b.series {
				let Some(h) = b.hosts.get(s.host) else { continue };
				let spans: Vec<(i64, i64)> = s.buckets.iter().map(|(i, _)| b.span(*i, from, to)).filter(|x| x.1 > x.0).collect();
				push(h, spans);
			}
		}
	}
}

enum Decoded {
	Raw(RawBatch),
	Summary(SummaryBatch),
}

/// Pings (full resolution) or pings counted (summaries) in a frame's range.
fn frame_pings(d: &Decoded, from: i64, to: i64) -> u64 {
	match d {
		Decoded::Raw(b) => b.series.iter().map(|s| s.pings.iter().filter(|p| p.time >= from && p.time < to).count() as u64).sum(),
		Decoded::Summary(b) => b
			.series
			.iter()
			.flat_map(|s| s.buckets.iter().filter(|(i, _)| {
				let (bs, be) = b.span(*i, from, to);
				be > bs
			}))
			.map(|(_, st)| st.n as u64)
			.sum(),
	}
}

/// Converts data frames (of one tier) on several threads: (from, the frame encoded, its pings) in the order given; None
/// for a frame that cannot be read.
fn convert_frames(frames: &[(usize, FrameInfo)], open: &[Option<File>], plan: &SlotPlan) -> Vec<Option<(i64, Vec<u8>, u64)>> {
	let one = |(fi, info): &(usize, FrameInfo)| -> Option<(i64, Vec<u8>, u64)> {
		let file = open[*fi].as_ref()?;
		let (from, to) = (info.header.from, info.header.to);
		Some(match read_v5(file, info)? {
			Decoded::Raw(b) => {
				let b = assign_raw(&b, plan);
				let pings = frame_pings(&Decoded::Raw(b.clone()), from, to);
				(from, frame::encode_frame(FRAME_RAW, from, to, &b.encode(from), Some(super::store::RAW_QUALITY)), pings)
			}
			Decoded::Summary(b) => {
				let b = assign_summary(&b, from, to, plan);
				let pings = frame_pings(&Decoded::Summary(b.clone()), from, to);
				(from, frame::encode_frame(FRAME_SUMMARY, from, to, &b.encode(from), Some(super::store::SUMMARY_QUALITY)), pings)
			}
		})
	};
	let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).clamp(1, 16);
	if frames.len() < 8 || threads == 1 {
		return frames.iter().map(one).collect();
	}
	// Interleaved, so that each thread gets frames of every size.
	let parts: Vec<Vec<(usize, Option<(i64, Vec<u8>, u64)>)>> = std::thread::scope(|scope| {
		let handles: Vec<_> = (0..threads)
			.map(|k| {
				let one = &one;
				scope.spawn(move || frames.iter().enumerate().skip(k).step_by(threads).map(|(i, f)| (i, one(f))).collect::<Vec<_>>())
			})
			.collect();
		handles.into_iter().map(|h| h.join().unwrap_or_default()).collect()
	});
	let mut out: Vec<Option<(i64, Vec<u8>, u64)>> = (0..frames.len()).map(|_| None).collect();
	for (i, r) in parts.into_iter().flatten() {
		out[i] = r;
	}
	out
}

/// A version 5 frame, read and decoded.
fn read_v5(file: &File, info: &FrameInfo) -> Option<Decoded> {
	let payload = frame::read_frame(file, info).ok()?;
	match info.header.kind {
		FRAME_RAW => RawBatch::decode(&payload, info.header.from).ok().map(Decoded::Raw),
		FRAME_SUMMARY => SummaryBatch::decode(&payload, info.header.from).ok().map(Decoded::Summary),
		_ => None,
	}
}

/// The configuration's version 5 files: (path, tier).
pub fn v5_files(directory: &Path) -> Vec<(PathBuf, Tier)> {
	let Ok(rd) = std::fs::read_dir(directory) else { return Vec::new() };
	let mut v: Vec<(PathBuf, Tier)> = rd
		.flatten()
		.filter_map(|e| {
			let name = e.file_name().to_string_lossy().into_owned();
			let (tier, _) = Tier::parse_v5_file_name(&name)?;
			e.file_type().ok().filter(|t| t.is_file())?;
			// A version 5 day file has the name a version 4 file could not have ("raw-" and a date), but check the header.
			let f = File::open(e.path()).ok()?;
			frame::read_file_header_of(&f, FORMAT_VERSION_V5).is_ok().then_some((e.path(), tier))
		})
		.collect();
	v.sort();
	v
}

pub struct Converted {
	pub files: usize,
	pub pings: u64,
}

/// Converts the configuration's version 5 files (see the module notes).  Run it with the configuration's run lock held.
pub fn convert_v5(directory: &Path, store: &ConfigStore, hints: &Hints, now: i64, log: &dyn Fn(String)) -> io::Result<Converted> {
	let files = v5_files(directory);
	// Every frame: by tier, the data frames (file index, frame) with overlaps resolved; and the event frames.
	let mut data: [Vec<(usize, FrameInfo)>; 4] = Default::default();
	let mut events: Vec<(usize, FrameInfo)> = Vec::new();
	let mut open: Vec<Option<File>> = Vec::new();
	for (i, (path, tier)) in files.iter().enumerate() {
		let kind = if *tier == Tier::Raw { FileKind::Raw } else { FileKind::Summary };
		let file = File::open(path).ok();
		match file.as_ref().map(|f| frame::scan_version(f, false, Some(kind), FORMAT_VERSION_V5)) {
			Some(Ok(s)) => {
				for f in s.frames {
					match f.header.kind {
						FRAME_RAW | FRAME_SUMMARY if f.header.to >= f.header.from => data[*tier as usize].push((i, f)),
						FRAME_EVENTS => events.push((i, f)),
						_ => {}
					}
				}
			}
			Some(Err(e)) => log(format!("Unable to read {} (left as it is): {e}", name(path))),
			None => log(format!("Unable to open {} (left as it is).", name(path))),
		}
		open.push(file);
	}
	let mut coverage: [Intervals; 4] = Default::default();
	for t in TIERS {
		let v = &mut data[t as usize];
		v.sort_by(|a, b| a.1.header.from.cmp(&b.1.header.from).then(b.1.header.to.cmp(&a.1.header.to)).then(b.1.offset.cmp(&a.1.offset)));
		let mut covered_to = i64::MIN;
		v.retain(|(_, f)| {
			let keep = f.header.from >= covered_to;
			if keep {
				covered_to = f.header.to;
			}
			keep
		});
		coverage[t as usize] = merge(v.iter().map(|(_, f)| (f.header.from, f.header.to)).collect());
	}
	// Pass 1: when each host had data, from the finest tier covering each time; the pings, to count them after; and the
	// hosts' newest descriptions.
	let mut activity = Vec::new();
	let mut expected = [0u64; 4];
	let mut descs: HashMap<(String, SessionMode), (i64, HostDesc)> = HashMap::new();
	let mut finer: Intervals = Vec::new();
	for t in TIERS {
		let own = subtract(&coverage[t as usize], &finer);
		for (fi, info) in &data[t as usize] {
			let Some(file) = &open[*fi] else { continue };
			let Some(d) = read_v5(file, info) else { continue };
			expected[t as usize] += frame_pings(&d, info.header.from, info.header.to);
			frame_activity(&d, info.header.from, info.header.to, &own, &mut activity);
			let hosts = match &d {
				Decoded::Raw(b) => &b.hosts,
				Decoded::Summary(b) => &b.hosts,
			};
			for h in hosts {
				let e = descs.entry((h.key.clone(), h.mode)).or_insert((i64::MIN, h.clone()));
				if info.header.to >= e.0 {
					*e = (info.header.to, e.1.merged(h));
				}
			}
		}
		finer = merge([finer, coverage[t as usize].clone()].concat());
	}
	let plan = SlotPlan::build(&activity, hints);
	// Pass 2: the frames, converted.  The hosts' descriptions first, so that every summary file made gets a copy.
	let mut written = [0u64; 4];
	let catalog: Vec<(HostDesc, i64)> = plan
		.host_slots()
		.into_iter()
		.filter_map(|(key, mode, slot, end)| {
			let (_, d) = descs.get(&(key, mode))?;
			let mut d = d.clone();
			d.slot = slot;
			if d.mode == SessionMode::Direct {
				d.dest_ttl = 0;
				d.replied = if d.replied.is_empty() { Vec::new() } else { vec![1] };
			}
			Some((d, end))
		})
		.collect();
	store.append_catalog(now, &catalog)?;
	write_host_events(
		store,
		&plan,
		&|k, m| catalog.iter().find(|(d, _)| d.key == k && d.mode == m).map(|(d, _)| d.clone()),
		!hints.process,
	)?;
	for t in TIERS {
		// Converting (compressing, mostly) in parallel; appending in order.
		// Each file's frames are appended together (a flush to disk for each would take longer than converting them).
		let mut batch: Vec<Vec<u8>> = Vec::new();
		let mut batch_from = 0;
		for (from, frame, pings) in convert_frames(&data[t as usize], &open, &plan).into_iter().flatten() {
			written[t as usize] += pings;
			if !batch.is_empty() && (t.period(from) != t.period(batch_from) || batch.len() >= 256) {
				store.append_encoded(t, batch_from, &std::mem::take(&mut batch))?;
			}
			if batch.is_empty() {
				batch_from = from;
			}
			batch.push(frame);
		}
		if !batch.is_empty() {
			store.append_encoded(t, batch_from, &batch)?;
		}
	}
	for (fi, info) in &events {
		let Some(file) = &open[*fi] else { continue };
		let Ok(payload) = frame::read_frame(file, info) else { continue };
		let Ok(b) = EventBatch::decode(&payload, info.header.from) else { continue };
		store.append_events(info.header.from, info.header.to, &assign_event_batch(&b, &plan))?;
	}
	// Read back: every ping of every tier must be there, once.
	for t in TIERS {
		let found = store.count_pings(t, &coverage[t as usize]);
		if found != expected[t as usize] || written[t as usize] != expected[t as usize] {
			return Err(io::Error::other(format!(
				"{} pings of the {} data read back after writing {} of {}.",
				found,
				tier_name(t),
				written[t as usize],
				expected[t as usize]
			)));
		}
	}
	store.close_files(true, now);
	drop(open);
	let mut deleted = 0;
	for (path, _) in &files {
		match std::fs::remove_file(path) {
			Ok(()) => deleted += 1,
			Err(e) => log(format!("Unable to delete {} after converting it: {e}", name(path))),
		}
	}
	Ok(Converted { files: deleted, pings: expected[Tier::Raw as usize] })
}

fn tier_name(t: Tier) -> &'static str {
	match t {
		Tier::Raw => "full-resolution",
		Tier::M1 => "1-minute",
		Tier::M15 => "15-minute",
		Tier::H1 => "1-hour",
	}
}

fn name(p: &Path) -> String {
	p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn act(key: &str, mode: SessionMode, from: i64, to: i64) -> Activity {
		Activity { key: key.into(), mode, from, to }
	}

	const T: SessionMode = SessionMode::TraceRoute;
	const D: SessionMode = SessionMode::Direct;
	const H: i64 = 3_600_000;

	#[test]
	fn a_changed_host_takes_the_same_slot() {
		let plan = SlotPlan::build(&[act("a", T, 0, H), act("b", T, H + 2000, 2 * H), act("a", T, 3 * H, 4 * H)], &Hints::default());
		for (k, t) in [("a", 10), ("b", H + 5000), ("a", 3 * H + 10)] {
			assert_eq!(plan.slot_at(k, T, t), 1);
		}
		// Traceroute turned off: the host pinged directly takes the slot too.
		let plan = SlotPlan::build(&[act("a", T, 0, H), act("a", D, H + 10, 2 * H)], &Hints::default());
		assert_eq!(plan.slot_at("a", D, H + 100), 1);
	}

	#[test]
	fn a_list_gets_slots_in_its_order() {
		let hints = Hints { process: false, hosts: vec![("c".into(), D), ("a".into(), D), ("b".into(), D)] };
		// Started together (the same first bucket): the list's order decides.
		let plan = SlotPlan::build(&[act("a", D, 0, H), act("b", D, 0, H), act("c", D, 0, H)], &hints);
		assert_eq!((plan.slot_at("c", D, 5), plan.slot_at("a", D, 5), plan.slot_at("b", D, 5)), (1, 2, 3));
		// Hosts of an older list: the current list's hosts take their places when free, others the lowest free slot.
		let plan = SlotPlan::build(&[act("x", D, 0, H), act("y", D, 0, H), act("a", D, H + 1000, 2 * H), act("c", D, H + 2000, 2 * H)], &hints);
		assert_eq!((plan.slot_at("x", D, 5), plan.slot_at("y", D, 5)), (1, 2));
		assert_eq!((plan.slot_at("c", D, H + 5000), plan.slot_at("a", D, H + 5000)), (1, 2));
		// Its place held by an older host: the lowest free slot instead.
		let plan = SlotPlan::build(&[act("x", D, 0, 3 * H), act("b", D, H, 2 * H)], &hints);
		assert_eq!((plan.slot_at("x", D, 5), plan.slot_at("b", D, H + 5)), (1, 3));
		let plan = SlotPlan::build(&[act("x", D, 0, 3 * H), act("y", D, 0, 3 * H), act("a", D, H, 2 * H)], &hints);
		assert_eq!(plan.slot_at("a", D, H + 5), 3);
	}

	#[test]
	fn process_hosts_reuse_free_slots_and_share_beyond_the_limit() {
		let hints = Hints { process: true, hosts: Vec::new() };
		let mut a = Vec::new();
		// 30 hosts, each used for 10 minutes, one starting every 5 minutes: never more than 2 at once.
		for i in 0..30 {
			a.push(act(&format!("10.0.0.{i}"), D, i * 300_000, i * 300_000 + 600_000));
		}
		let plan = SlotPlan::build(&a, &hints);
		let max = (0..30).map(|i| plan.slot_at(&format!("10.0.0.{i}"), D, i * 300_000 + 1)).max().unwrap();
		assert_eq!(max, 2);
		// 30 at once: no more than the limit.
		let a: Vec<Activity> = (0..30).map(|i| act(&format!("10.0.0.{i}"), D, 0, H)).collect();
		let plan = SlotPlan::build(&a, &hints);
		assert_eq!((0..30).map(|i| plan.slot_at(&format!("10.0.0.{i}"), D, 1)).max().unwrap(), MAX_PROCESS_SLOTS as u32);
	}

	#[test]
	fn the_nearest_slot_outside_activity() {
		let plan = SlotPlan::build(&[act("a", T, 0, H), act("b", T, 0, H), act("b", T, 5 * H, 6 * H)], &Hints::default());
		assert_eq!(plan.slot_at("b", T, 2 * H), 2);
		assert_eq!(plan.slot_at("b", T, 5 * H), 1);
		assert_eq!(plan.slot_at("unknown", T, 0), 1);
	}
}
