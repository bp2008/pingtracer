//! Converts a configuration's version 4 segment files (one per host, run and day) into version 6 files (see
//! `docs/storage.md`), a local day at a time: the day's full-resolution frames and 1-minute summaries are written, read back
//! and counted, and only then are the day's old files deleted.  The hosts get slots by when their segments were recorded
//! (see [`super::convert`]).  Run it with the configuration's run lock held.
//!
//! An interruption (a crash, a full disk) leaves the old files of the unfinished day in place; the next attempt writes
//! that day again, and the frames written the first time are ignored where the new ones overlap them (see "Coverage" in
//! [`super::store`]), so nothing is counted twice.

use super::codec::*;
use super::convert::{Activity, Hints, SlotPlan, assign_event_batch, assign_raw};
use super::data_file;
use super::reader;
use super::records::*;
use super::stats::NO_ADDR;
use super::store::{Accumulator, ConfigStore, M1_FRAME_MS, Tier, merge};
use crate::clock::local;
use std::collections::{BTreeMap, HashMap};
use std::io;
use std::path::{Path, PathBuf};

/// A version 4 segment of the configuration.
struct Segment {
	path: PathBuf,
	start: i64,
	end: i64,
	key: String,
	mode: super::session::SessionMode,
}

pub struct Migrated {
	pub days: usize,
	pub files: usize,
	pub pings: u64,
	/// Days whose old files were kept because something went wrong (logged).
	pub failed_days: usize,
}

/// The configuration's version 4 segment files.
pub fn v4_segments(directory: &Path, config_guid: &str) -> Vec<PathBuf> {
	data_file::data_files_in(directory)
		.into_iter()
		.filter(|p| {
			data_file::describe(p, None).is_some_and(|f| f.version == data_file::CURRENT_VERSION && f.config_guid.eq_ignore_ascii_case(config_guid))
		})
		.collect()
}

/// One host's data of a day, from its segments.
struct Host {
	desc: HostDesc,
	/// The addresses of the host's pings and events (ids are indexes into it).
	addrs: AddrTable,
	/// TTL -> (Unix time, rtt, address id or NO_ADDR).
	series: BTreeMap<u8, Vec<(i64, u16, u32)>>,
	/// (Unix time, kind, ttl, address id or previous destination hop, initial).
	events: Vec<(i64, RouteEventKind, u8, u32, bool)>,
	last_seen: i64,
}

impl Host {
	/// The frame's id for one of the host's address ids.
	fn addr(&self, id: u32, table: &mut AddrTable) -> u32 {
		match self.addrs.entries.get(id as usize) {
			Some(a) if id != NO_ADDR => table.id(a.ip, Some(&a.host)),
			_ => NO_ADDR,
		}
	}
}

pub fn migrate(directory: &Path, config_guid: &str, store: &ConfigStore, hints: &Hints, now: i64, log: &dyn Fn(String)) -> Migrated {
	let mut result = Migrated { days: 0, files: 0, pings: 0, failed_days: 0 };
	let mut segments: Vec<Segment> = v4_segments(directory, config_guid)
		.into_iter()
		.filter_map(|p| data_file::describe(&p, None).map(|f| Segment { path: p, start: f.start_unix_ms, end: f.end_unix_ms, key: f.host_key, mode: f.mode }))
		.collect();
	if segments.is_empty() {
		return result;
	}
	segments.sort_by_key(|s| s.start);
	// The slots: each segment is a time its host had data.
	let activity: Vec<Activity> = segments.iter().map(|s| Activity { key: s.key.clone(), mode: s.mode, from: s.start, to: s.end.max(s.start) + 1 }).collect();
	let plan = SlotPlan::build(&activity, hints);
	let descs: Vec<HostDesc> = segments
		.iter()
		.rev()
		.filter_map(|s| data_file::describe(&s.path, None).map(|f| (s, f)))
		.map(|(s, f)| HostDesc {
			slot: 0,
			key: s.key.clone(),
			mode: s.mode,
			display_name: f.display_name,
			interval_ms: 0,
			timeout_ms: 0,
			dest_ttl: 0,
			targets: Vec::new(),
			replied: Vec::new(),
		})
		.collect();
	if let Err(e) = super::convert::write_host_events(store, &plan, &|k, m| descs.iter().find(|d| d.key == k && d.mode == m).cloned(), !hints.process) {
		log(format!("Unable to save when the graph slots' hosts changed: {e}"));
	}
	// By the local day each segment starts in (segments end by the next midnight).
	let mut days: BTreeMap<i64, Vec<Segment>> = BTreeMap::new();
	for s in segments {
		days.entry(local::day_start_unix_ms(s.start)).or_default().push(s);
	}
	let mut catalog: Vec<(HostDesc, i64)> = Vec::new();
	for (day, segs) in days {
		match migrate_day(store, day, &segs, &plan, &mut catalog, log) {
			Ok(pings) => {
				result.days += 1;
				result.pings += pings;
				for s in &segs {
					match std::fs::remove_file(&s.path) {
						Ok(()) => result.files += 1,
						Err(e) => log(format!("Unable to delete {} after converting it: {e}", name(&s.path))),
					}
				}
			}
			Err(e) => {
				result.failed_days += 1;
				log(format!("Unable to convert the saved data of {} (the old files are kept): {e}", fmt_day(day)));
			}
		}
	}
	if let Err(e) = store.append_catalog(now, &catalog) {
		log(format!("Unable to save the list of hosts: {e}"));
	}
	store.close_files(true, now);
	result
}

fn name(p: &Path) -> String {
	p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

fn fmt_day(t: i64) -> String {
	let l = local::from_unix_ms(t);
	format!("{:04}-{:02}-{:02}", l.year, l.month, l.day)
}

fn migrate_day(store: &ConfigStore, day: i64, segs: &[Segment], plan: &SlotPlan, catalog: &mut Vec<(HostDesc, i64)>, log: &dyn Fn(String)) -> io::Result<u64> {
	let mut hosts: Vec<Host> = Vec::new();
	let mut coverage = Vec::new();
	let mut expected = 0u64;
	for seg in segs {
		let r = match reader::load(&seg.path) {
			Ok(r) => r,
			Err(e) => {
				// An unreadable file has nothing to convert; it is deleted with the others.
				log(format!("Unable to read {} (skipped): {e}", name(&seg.path)));
				continue;
			}
		};
		let s = &r.session;
		let st = s.lock();
		let origin = s.start_unix_ms;
		let desc = s.descriptor(&st);
		let i = match hosts.iter().position(|h| h.desc.key == desc.key && h.desc.mode == desc.mode) {
			Some(i) => {
				let h = &mut hosts[i].desc;
				// The latest segment describes the host best, but every address it ever pinged is kept.
				let mut targets = h.targets.clone();
				for t in &desc.targets {
					if !targets.contains(t) {
						targets.push(*t);
					}
				}
				let mut replied = h.replied.clone();
				replied.extend(desc.replied.iter().copied());
				replied.sort();
				replied.dedup();
				*h = HostDesc { targets, replied, ..desc };
				i
			}
			None => {
				hosts.push(Host { desc, addrs: AddrTable::default(), series: BTreeMap::new(), events: Vec::new(), last_seen: i64::MIN });
				hosts.len() - 1
			}
		};
		let h = &mut hosts[i];
		// The segment's address ids to the host's.
		let mut ids: HashMap<u16, u32> = HashMap::new();
		let mut addr = |table: &mut AddrTable, id: u16| -> u32 {
			if id == ADDR_NONE {
				return NO_ADDR;
			}
			*ids.entry(id).or_insert_with(|| match st.addresses.address(id) {
				Some(ip) => table.id(ip, st.addresses.hostname(id)),
				None => NO_ADDR,
			})
		};
		let (mut first, mut last) = (i64::MAX, i64::MIN);
		let mut list = Vec::new();
		for hop in st.hops() {
			list.clear();
			let mut cursor = 0;
			hop.copy_stable_records(&mut cursor, i64::MAX, &mut list);
			let v = h.series.entry(hop.ttl).or_default();
			for p in &list {
				let t = origin + p.time_ms;
				first = first.min(t);
				last = last.max(t);
				v.push((t, p.rtt, if p.is_lost() { NO_ADDR } else { addr(&mut h.addrs, p.addr) }));
			}
			expected += list.len() as u64;
		}
		for e in st.route_events() {
			let t = origin + e.time_ms;
			let value = match e.kind {
				RouteEventKind::DestinationTtl => e.value & 0xFF,
				RouteEventKind::Host | RouteEventKind::Interval => e.value,
				RouteEventKind::HopAddress | RouteEventKind::Target => match addr(&mut h.addrs, e.value as u16) {
					NO_ADDR => continue,
					a => a,
				},
			};
			first = first.min(t);
			last = last.max(t);
			h.events.push((t, e.kind, e.ttl, value, e.initial));
		}
		h.last_seen = h.last_seen.max(last);
		if first <= last {
			coverage.push((first.min(seg.start), last.max(seg.end) + 1));
		}
	}
	for h in hosts.iter_mut() {
		for v in h.series.values_mut() {
			v.sort_by_key(|p| p.0);
		}
		h.events.sort_by_key(|e| e.0);
	}
	// Frames must stay within the day's file.
	let day_end = local::next_midnight_unix_ms(day);
	let coverage: Vec<(i64, i64)> = merge(coverage).into_iter().map(|(a, b)| (a.max(day), b.min(day_end))).filter(|i| i.1 > i.0).collect();
	let mut written = 0u64;
	for &(s, e) in &coverage {
		// In 15-minute pieces, aligned to the 1-minute summary frames.
		let mut a = s;
		while a < e {
			let b = ((a.div_euclid(M1_FRAME_MS) + 1) * M1_FRAME_MS).min(e);
			let raw = assign_raw(&raw_piece(&hosts, a, b, true), plan);
			written += raw.series.iter().map(|s| s.pings.len() as u64).sum::<u64>();
			note_hosts(catalog, &raw);
			let mut acc = Accumulator::default();
			acc.add_raw_clipped(&raw, a, b, Tier::M1.bucket_ms());
			store.append_raw(a, b, &raw)?;
			store.append_summary(Tier::M1, a, b, &acc.finish(Tier::M1.bucket_ms()))?;
			a = b;
		}
	}
	// Route events in the 1-minute files as well (by UTC month).
	let mut times: Vec<i64> = hosts.iter().flat_map(|h| h.events.iter().map(|e| e.0)).filter(|&t| t >= day && t < day_end).collect();
	times.sort();
	let mut i = 0;
	while i < times.len() {
		let (_, month_end) = Tier::M1.period(times[i]);
		let j = times.partition_point(|&t| t < month_end);
		let (a, b) = (times[i], times[j - 1] + 1);
		let raw = raw_piece(&hosts, a, b, false);
		store.append_events(a, b, &assign_event_batch(&EventBatch { hosts: raw.hosts, addrs: raw.addrs, events: raw.events }, plan))?;
		i = j;
	}
	// Read back: every ping must be there exactly once.
	let mut found = 0u64;
	for (info, b) in store.read_raw(day, day_end) {
		found += b.series.iter().map(|s| s.pings.iter().filter(|p| p.time >= info.header.from && p.time < info.header.to).count() as u64).sum::<u64>();
	}
	let in_day: u64 = hosts.iter().flat_map(|h| h.series.values()).map(|v| v.iter().filter(|p| p.0 >= day && p.0 < day_end).count() as u64).sum();
	if found != in_day || written != in_day {
		return Err(io::Error::other(format!("{found} pings read back after writing {written} of {in_day} ({expected} in the old files).")));
	}
	if in_day != expected {
		log(format!("{}: {} pings outside the day were left out.", fmt_day(day), expected - in_day));
	}
	Ok(expected)
}

/// Adds the hosts of a converted frame to the catalog, with when each last had data.
fn note_hosts(catalog: &mut Vec<(HostDesc, i64)>, b: &RawBatch) {
	for (i, d) in b.hosts.iter().enumerate() {
		let last = b.series.iter().filter(|s| s.host == i).filter_map(|s| s.pings.last().map(|p| p.time)).max().unwrap_or(i64::MIN);
		match catalog.iter_mut().find(|(c, _)| c.same(d)) {
			Some(c) => {
				c.0 = c.0.merged(d);
				c.1 = c.1.max(last);
			}
			None => catalog.push((d.clone(), last)),
		}
	}
}

fn raw_piece(hosts: &[Host], a: i64, b: i64, with_pings: bool) -> RawBatch {
	let mut batch = RawBatch::default();
	let mut table = AddrTable::default();
	for h in hosts {
		let host = batch.hosts.len();
		let mut used = false;
		for (ttl, v) in h.series.iter().filter(|_| with_pings) {
			let lo = v.partition_point(|p| p.0 < a);
			let hi = v.partition_point(|p| p.0 < b);
			if lo < hi {
				let pings = v[lo..hi].iter().map(|&(time, rtt, a)| RawPing { time, rtt, addr: h.addr(a, &mut table) }).collect();
				batch.series.push(RawSeries { host, ttl: *ttl, pings });
				used = true;
			}
		}
		for e in h.events.iter().filter(|e| e.0 >= a && e.0 < b) {
			let value = if e.1.has_address() { h.addr(e.3, &mut table) } else { e.3 };
			batch.events.push(EventRec { host, time: e.0, kind: e.1, ttl: e.2, value, initial: e.4 });
			used = true;
		}
		if used {
			batch.hosts.push(h.desc.clone());
		}
	}
	batch.addrs = table.entries;
	batch
}
