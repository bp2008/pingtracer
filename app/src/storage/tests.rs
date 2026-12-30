//! Tests of the saved data as a whole (format version 6): the writer, the store's queries against an all-in-memory
//! reference, summaries, retention, graph slots and their hosts, conversion from versions 4 and 5, and what write
//! failures, crashes and damaged files do.
//!
//! The reference: every test session has a twin that receives the same pings but is never saved, so it keeps everything
//! in memory.  Whatever the saved session answers (from disk and memory together) must equal what the twin answers.

use super::codec::*;
use super::config_data::{ConfigDataSet, merge_intervals};
use super::convert::Hints;
use super::frame;
use super::records::*;
use super::session::{MonitoringSession, SessionMode};
use super::stats::Stats;
use super::store::*;
use super::writer::RunWriter;
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;

// ----- Helpers -----

struct TempDir(PathBuf);

impl TempDir {
	fn new(name: &str) -> TempDir {
		use std::sync::atomic::AtomicU32;
		static N: AtomicU32 = AtomicU32::new(0);
		let d = std::env::temp_dir().join(format!("pt-store-test-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
		let _ = std::fs::remove_dir_all(&d);
		std::fs::create_dir_all(&d).unwrap();
		TempDir(d)
	}
}

impl Drop for TempDir {
	fn drop(&mut self) {
		let _ = std::fs::remove_dir_all(&self.0);
	}
}

fn files_in(dir: &Path) -> Vec<String> {
	let mut v: Vec<String> = std::fs::read_dir(dir).map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
	v.sort();
	v
}

fn no_log() -> super::writer::LogFn {
	Arc::new(|_m: String| {})
}

struct Rng(u64);

impl Rng {
	fn next(&mut self) -> u64 {
		self.0 ^= self.0 << 13;
		self.0 ^= self.0 >> 7;
		self.0 ^= self.0 << 17;
		self.0
	}
	fn below(&mut self, n: u64) -> u64 {
		self.next() % n
	}
}

/// The address a hop answers from: hop 3 alternates between two addresses on every ping (the worst case for summaries),
/// hop 5 changes address at `change_at`.
fn hop_address(ttl: u8, seq: u64, t: i64, change_at: i64) -> IpAddr {
	match ttl {
		3 => IpAddr::V4(Ipv4Addr::new(10, 3, (seq % 2) as u8, 1)),
		5 if t >= change_at => IpAddr::V4(Ipv4Addr::new(10, 55, 0, 1)),
		_ => IpAddr::V4(Ipv4Addr::new(10, ttl, 0, 1)),
	}
}

/// A saved session and its never-saved twin, fed the same pings.
struct Sim {
	live: Arc<MonitoringSession>,
	twin: Arc<MonitoringSession>,
	rng: Rng,
	/// Time of the next ping (Unix ms).
	next: i64,
	interval: i64,
	hops: u8,
	seq: u64,
	change_at: i64,
	/// Pings fed so far.
	fed: u64,
	/// A host pinged directly as versions 4 and 5 saved it: the live session gets its pings in TTL 0 (the twin in row 1,
	/// where they are once converted).
	old_direct: bool,
}

impl Sim {
	fn new(key: &str, start: i64, interval: i64, hops: u8, seed: u64) -> Sim {
		Sim::in_slot(key, 1, start, interval, hops, seed)
	}

	fn in_slot(key: &str, slot: u32, start: i64, interval: i64, hops: u8, seed: u64) -> Sim {
		Sim::make(key, slot, SessionMode::TraceRoute, start, interval, hops, seed)
	}

	/// A simulation of a host in a slot; its pings are in rows 1 to `hops` (1 for a host pinged directly).
	fn make(key: &str, slot: u32, mode: SessionMode, start: i64, interval: i64, hops: u8, seed: u64) -> Sim {
		let target = IpAddr::V4(Ipv4Addr::new(10, hops, seed as u8, 1));
		let mk = || MonitoringSession::new(target, key, mode, interval as i32, 1000, start, false, Some(key), slot);
		Sim { live: mk(), twin: mk(), rng: Rng(seed | 1), next: start, interval, hops, seq: 0, change_at: start + 10 * HOUR, fed: 0, old_direct: false }
	}

	/// Feeds the pings sent before `until`.  Every 50th cycle is skipped entirely (as if paused), so that some columns are
	/// empty.
	fn feed_until(&mut self, until: i64) {
		let mut per_ttl: BTreeMap<u8, Vec<(i64, u16, Option<IpAddr>)>> = BTreeMap::new();
		while self.next < until {
			let t = self.next;
			self.seq += 1;
			if self.seq % 50 != 0 {
				for ttl in 1..=self.hops {
					let r = self.rng.below(1000);
					let (rtt, addr) = if r < 40 {
						(RTT_LOST, None)
					} else {
						let spike = if r > 990 { 400 } else { 0 };
						((2 + ttl as u64 * 3 + self.rng.below(25) + spike) as u16, Some(hop_address(ttl, self.seq, t, self.change_at)))
					};
					per_ttl.entry(ttl).or_default().push((t, rtt, addr));
					self.fed += 1;
				}
			}
			// A little jitter, as real ping times have.
			self.next += self.interval + self.rng.below(7) as i64 - 3;
		}
		for s in [&self.live, &self.twin] {
			let row0 = self.old_direct && Arc::ptr_eq(s, &self.live);
			for (ttl, list) in &per_ttl {
				let records: Vec<PingSample> =
					list.iter().map(|(t, rtt, a)| PingSample::new(t - s.start_unix_ms, *rtt, a.map_or(ADDR_NONE, |ip| s.load_address(ip)))).collect();
				s.load_records(if row0 { ttl - 1 } else { *ttl }, &records);
			}
		}
	}
}

/// A column's statistics in a comparable form: (n, lost, min, max, sum, address if only one replied, more than one).
type Col = (u32, u32, u16, u16, u64, Option<IpAddr>, bool);

fn normalize(st: &super::session::SessionState, results: &[(u8, super::hop_series::ColumnStats, usize)]) -> BTreeMap<(u8, usize), Col> {
	let mut m = BTreeMap::new();
	for (ttl, c, _) in results {
		for i in 0..c.n.len() {
			if c.n[i] == 0 {
				continue;
			}
			let replies = c.n[i] - c.lost[i];
			let multi = c.flags[i] & super::hop_series::FLAG_MULTIPLE_ADDRESSES != 0;
			let v = if replies == 0 {
				(c.n[i], c.lost[i], 0, 0, 0, None, false)
			} else {
				(c.n[i], c.lost[i], c.min[i], c.max[i], c.sum[i].round() as u64, if multi { None } else { st.addresses.address(c.addr[i]) }, multi)
			};
			m.insert((*ttl, i), v);
		}
	}
	m
}

fn query_live(s: &MonitoringSession, start_col: i64, ms: i64, n: usize) -> BTreeMap<(u8, usize), Col> {
	let mut out = None;
	s.query_all(start_col, ms, n, |st, r| out = Some(normalize(st, r)));
	out.unwrap()
}

fn query_twin(s: &MonitoringSession, start_col: i64, ms: i64, n: usize) -> BTreeMap<(u8, usize), Col> {
	let mut st = s.lock();
	let r = s.query(&mut st, start_col, ms, n);
	normalize(&st, &r)
}

const WIDTHS: [i64; 9] = [1000, 7000, 10_000, MIN, 5 * MIN, 15 * MIN, HOUR, 4 * HOUR, 24 * HOUR];

/// Compares the saved session with its twin over [t0, t1) in columns of every width, in chunks of an odd size (like the
/// window's queries, not aligned to anything).
fn compare(sim: &Sim, t0: i64, t1: i64, widths: &[i64], what: &str) {
	for &ms in widths {
		let (c0, c1) = (t0.div_euclid(ms), (t1 + ms - 1).div_euclid(ms));
		let mut c = c0;
		while c < c1 {
			let n = (c1 - c).min(97) as usize;
			let a = query_live(&sim.live, c, ms, n);
			let b = query_twin(&sim.twin, c, ms, n);
			if a != b {
				let diff: Vec<_> = b.iter().filter(|(k, v)| a.get(k) != Some(v)).take(5).map(|(k, v)| (k, v, a.get(k))).collect();
				let extra: Vec<_> = a.iter().filter(|(k, _)| !b.contains_key(k)).take(5).collect();
				panic!("{what}: columns of {ms} ms from column {c}: {} differ; first (key, want, got): {diff:?}; extra: {extra:?}", b.len().abs_diff(a.len()) + diff.len());
			}
			c += n as i64;
		}
	}
}

/// Total pings in the saved session over [t0, t1) (columns of a minute).
fn count_live(s: &MonitoringSession, t0: i64, t1: i64, ms: i64) -> u64 {
	let (c0, c1) = (t0.div_euclid(ms), (t1 + ms - 1).div_euclid(ms));
	let mut total = 0;
	let mut c = c0;
	while c < c1 {
		let n = (c1 - c).min(500) as usize;
		total += query_live(s, c, ms, n).values().map(|v| v.0 as u64).sum::<u64>();
		c += n as i64;
	}
	total
}

fn open_store(dir: &Path) -> Arc<ConfigStore> {
	Arc::new(ConfigStore::open(dir, "test-guid", "Test"))
}

/// A Saturday evening (UTC) before the change to daylight saving time in North America and Europe, so that a run of a
/// day or two crosses local midnights, UTC midnights and, in those time zones, a 23-hour day.
fn start_time() -> i64 {
	utc_ms(2026, 3, 7) + 20 * HOUR + 13 * MIN + 17_250
}

// ----- Calendar, names and intervals -----

#[test]
fn utc_calendar() {
	assert_eq!(utc_ms(1970, 1, 1), 0);
	assert_eq!(utc_ms(2000, 3, 1), 951_868_800_000);
	assert_eq!(utc_ms(2024, 2, 29) + DAY_MS, utc_ms(2024, 3, 1));
	assert_eq!(utc_ms(2100, 2, 28) + DAY_MS, utc_ms(2100, 3, 1));
	for days in (-800_000i64..800_000).step_by(13) {
		let t = days * DAY_MS + 12_345;
		let (y, m, d) = utc_ymd(t);
		assert_eq!(utc_ms(y, m, d), days * DAY_MS);
	}
}

#[test]
fn file_names_and_periods() {
	let t = utc_ms(2026, 12, 31) + 23 * HOUR + 59 * MIN;
	assert_eq!(Tier::M1.file_name(t), "1m-2026-12.ptsum");
	assert_eq!(Tier::M15.file_name(t), "15m-2026.ptsum");
	assert_eq!(Tier::H1.file_name(t), "1h.ptsum");
	assert_eq!(Tier::M1.period(t), (utc_ms(2026, 12, 1), utc_ms(2027, 1, 1)));
	assert_eq!(Tier::M15.period(t), (utc_ms(2026, 1, 1), utc_ms(2027, 1, 1)));
	assert_eq!(Tier::H1.period(t), (i64::MIN, i64::MAX));
	// Every period contains its time, and the file name of any time in a period is the same.
	let mut rng = Rng(7);
	for _ in 0..20_000 {
		let t = utc_ms(1990, 1, 1) + rng.below(80 * 365 * DAY_MS as u64) as i64;
		for tier in TIERS {
			let (s, e) = tier.period(t);
			assert!(s <= t && t < e, "{tier:?} {t}");
			assert_eq!(tier.file_name(s), tier.file_name(t));
			assert_eq!(tier.file_name(e - 1), tier.file_name(t));
			if tier == Tier::H1 {
				// One file for all time.
				continue;
			}
			assert_ne!(tier.file_name(e), tier.file_name(t));
			// The 1-minute frames (15 minutes) never cross a file boundary.
			if tier != Tier::Raw {
				assert_eq!(s % M1_FRAME_MS, 0);
			}
		}
	}
}

#[test]
fn file_names_parse_back() {
	let dir = TempDir::new("names");
	let t = start_time();
	for (i, tier) in TIERS.into_iter().enumerate() {
		let name = tier.file_name(t + i as i64 * 40 * DAY_MS);
		std::fs::write(dir.0.join(&name), b"").unwrap();
	}
	// Files that are not the store's are ignored, whatever they hold.
	// Version 5 files too (converted when the configuration is loaded, not read by the store).
	for other in ["raw-2026-03-07.ptrc", "1m-2026-03.pts", "1h.pts", "raw-2026-3-07.ptday", "1m-2026.pts", "15m-26.pts", "notes.txt", "20260307-201317-host-trace.ptrc", "1h-2026.pts.damaged"] {
		std::fs::write(dir.0.join(other), b"junk").unwrap();
	}
	let store = open_store(&dir.0);
	assert_eq!(store.disk_usage().1, 4);
	assert_eq!(store.raw_files().len(), 1);
}

/// Interval sets checked against a bitmap.
#[test]
fn interval_sets() {
	let mut rng = Rng(99);
	let random_set = |rng: &mut Rng| -> Intervals {
		let n = rng.below(6);
		merge((0..n).map(|_| {
			let a = rng.below(60) as i64;
			(a, a + rng.below(15) as i64)
		})
		.collect())
	};
	let bits = |s: &[(i64, i64)]| -> Vec<bool> { (0..80).map(|t| s.iter().any(|&(a, b)| a <= t && t < b)).collect() };
	for _ in 0..5000 {
		let (a, b) = (random_set(&mut rng), random_set(&mut rng));
		let (ba, bb) = (bits(&a), bits(&b));
		assert!(a.windows(2).all(|w| w[0].1 < w[1].0), "{a:?}");
		let i = intersect(&a, &b);
		let d = subtract(&a, &b);
		assert_eq!(bits(&i), ba.iter().zip(&bb).map(|(x, y)| *x && *y).collect::<Vec<_>>());
		assert_eq!(bits(&d), ba.iter().zip(&bb).map(|(x, y)| *x && !*y).collect::<Vec<_>>());
		for t in 0..80 {
			assert_eq!(point_in(&a, t), ba[t as usize]);
			let e = t + rng.below(5) as i64 + 1;
			assert_eq!(contains(&a, t, e), (t..e).all(|x| ba[x as usize]) && a.iter().any(|iv| iv.0 <= t && e <= iv.1));
		}
	}
}

// ----- The writer and queries -----

/// Runs a simulated session for `hours`, flushing as the timer would, and returns the simulation and the writer.
fn run_sim(dir: &Path, start: i64, hours: i64, flush_every: i64, interval: i64) -> (Sim, Arc<ConfigStore>, Arc<RunWriter>, i64) {
	let store = open_store(dir);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	let mut sim = Sim::new("host.example", start, interval, 6, 12345);
	w.add_session(&sim.live);
	let end = start + hours * HOUR;
	let mut now = start;
	while now < end {
		now += flush_every;
		sim.feed_until(now);
		w.flush_at(now);
	}
	(sim, store, w, now)
}

#[test]
fn saved_data_answers_like_memory() {
	let dir = TempDir::new("answers");
	let start = start_time();
	let (sim, store, w, now) = run_sim(&dir.0, start, 30, MIN, 1000);
	let (floor, raw_to) = w.progress();
	assert!(floor > start + 29 * HOUR && floor % M1_FRAME_MS == 0, "the floor follows the 15-minute marks");
	assert!(raw_to > now - 5000 && raw_to <= now - 3000, "pings are saved once past their timeout plus the margin");
	// Memory holds only what is not summarized yet: at most 15 minutes and a partial chunk per hop.
	for h in sim.live.lock().hops() {
		assert!(h.count < 15 * 60 + 4096 + 100, "hop {} holds {} records", h.ttl, h.count);
	}
	compare(&sim, start - HOUR, now + HOUR, &WIDTHS, "running");
	// Summaries of complete UTC days, then every width again (now partly answered by the coarser tiers).
	assert!(store.rollup(now + 2 * HOUR).unwrap() > 0);
	assert_eq!(store.rollup(now + 2 * HOUR).unwrap(), 0, "rolling up twice writes nothing");
	compare(&sim, start - HOUR, now + HOUR, &WIDTHS, "rolled up");
	// Closing writes the rest, and then everything comes from disk.
	w.close_at(true, now + 10);
	assert_eq!(sim.live.lock().disk_floor_unix, i64::MAX);
	compare(&sim, start - HOUR, now + HOUR, &WIDTHS, "closed");
	// The same from a store opened afresh (as another PingTracer would see it).
	let fresh = open_store(&dir.0);
	assert!(fresh.take_problems().is_empty());
	let s2 = MonitoringSession::new(sim.live.lock().target, "x", SessionMode::TraceRoute, 1000, 1000, start, false, Some("host.example"), 1);
	s2.attach_disk(&fresh);
	s2.set_disk_floor(i64::MAX);
	let total = count_live(&s2, start - HOUR, now + HOUR, MIN);
	assert_eq!(total, sim.fed - 0, "every ping is saved once");
	// One day file per local day, one 1-minute file per UTC month, one 15-minute file per year, one hourly file.
	let names = files_in(&dir.0);
	assert!(names.iter().filter(|n| n.starts_with("raw-")).count() <= 3, "{names:?}");
	assert_eq!(names.iter().filter(|n| n.starts_with("1m-")).count(), 1, "{names:?}");
	assert_eq!(names.iter().filter(|n| n.starts_with("15m-")).count(), 1, "{names:?}");
	assert_eq!(names.iter().filter(|n| n.starts_with("1h")).cloned().collect::<Vec<_>>(), vec!["1h.ptsum"]);
}

/// Runs that stop and start again (with gaps) continue the same files, and their summaries match.
#[test]
fn stop_and_start_reuse_files() {
	let dir = TempDir::new("restart");
	let start = start_time();
	let store = open_store(&dir.0);
	let mut sim = Sim::new("h", start, 1000, 3, 5);
	let mut now = start;
	let mut runs = Vec::new();
	for run in 0..12 {
		let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), now);
		w.add_session(&sim.live);
		let run_start = now;
		let end = now + 37 * MIN + run * 3 * MIN;
		while now < end {
			now += MIN;
			sim.feed_until(now);
			w.flush_at(now);
		}
		w.close_at(true, now);
		runs.push((run_start, now));
		// A pause: nothing is sent.
		now += 11 * MIN + run * 1000;
		sim.next = now;
	}
	compare(&sim, start, now, &WIDTHS, "after restarts");
	let names = files_in(&dir.0);
	assert!(names.len() <= 3, "restarts make no new files: {names:?}");
	// The monitoring periods are what the summaries cover.
	let got = merge_intervals(store.runs(), 0);
	assert_eq!(got.len(), runs.len());
	for (g, r) in got.iter().zip(&runs) {
		assert_eq!(g.0, r.0);
		assert!(g.1 <= r.1 && g.1 > r.1 - 2000, "{g:?} {r:?}");
	}
}

#[test]
fn write_failures_are_retried() {
	let dir = TempDir::new("failures");
	let start = start_time();
	let store = open_store(&dir.0);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	let mut sim = Sim::new("h", start, 1000, 4, 77);
	w.add_session(&sim.live);
	let mut now = start;
	let mut rng = Rng(3);
	let mut failures = 0;
	for step in 0..(6 * 60) {
		now += MIN;
		sim.feed_until(now);
		// Now and then the disk "fills up" for a while.
		if step % 37 == 5 {
			let n = 1 + rng.below(40) as u32;
			store.fail_appends.store(n, Ordering::SeqCst);
			failures += n;
		}
		let floor_before = sim.live.lock().disk_floor_unix;
		w.flush_at(now);
		if store.fail_appends.load(Ordering::SeqCst) > 0 {
			assert_eq!(sim.live.lock().disk_floor_unix, floor_before, "the floor does not move while writes fail");
		}
		if step % 50 == 0 {
			compare(&sim, start, now, &[1000, MIN, HOUR], "failing");
		}
	}
	assert!(failures > 50);
	store.fail_appends.store(0, Ordering::SeqCst);
	w.close_at(true, now);
	compare(&sim, start, now, &WIDTHS, "recovered");
}

/// A crash at any point (the writer simply stops, maybe in the middle of a frame) loses only what was not saved yet: on
/// restart, damaged ends are cut off, missing summaries are made from the full-resolution data, and new data continues.
#[test]
fn crash_and_recover() {
	let dir = TempDir::new("crash");
	let start = start_time();
	let (sim, store, w, now) = run_sim(&dir.0, start, 3, MIN, 1000);
	let (floor, raw_to) = w.progress();
	// The crash: the writer and store are dropped without closing, and a frame was being written to each file.
	std::mem::forget(w);
	drop(store);
	for name in files_in(&dir.0) {
		let path = dir.0.join(&name);
		let mut f = std::fs::OpenOptions::new().append(true).open(&path).unwrap();
		let half = frame::encode_frame(FRAME_RAW, raw_to, raw_to + MIN, &vec![7u8; 3000], None);
		std::io::Write::write_all(&mut f, &half[..half.len() / 2]).unwrap();
	}
	let store = open_store(&dir.0);
	let made = store.recover_summaries(start - DAY_MS).unwrap();
	assert!(made >= 1, "the summaries after the floor are made from the full-resolution data");
	assert!(store.coverage(Tier::M1).last().unwrap().1 >= raw_to - 1);
	let s2 = MonitoringSession::new(sim.live.lock().target, "x", SessionMode::TraceRoute, 1000, 1000, start, false, Some("host.example"), 1);
	s2.attach_disk(&store);
	s2.set_disk_floor(i64::MAX);
	// Everything up to raw_to was saved, at every width.
	let mut cmp = Sim { live: s2, ..sim };
	let twin_cut = MonitoringSession::new(cmp.twin.lock().target, "x", SessionMode::TraceRoute, 1000, 1000, start, false, Some("host.example"), 1);
	{
		let st = cmp.twin.lock();
		for h in st.hops() {
			let mut v = Vec::new();
			h.records_in(i64::MIN, raw_to - start, &mut v);
			let v: Vec<PingSample> = v.iter().map(|r| PingSample::new(r.time_ms, r.rtt, if r.addr == ADDR_NONE { ADDR_NONE } else { twin_cut.load_address(st.addresses.address(r.addr).unwrap()) })).collect();
			twin_cut.load_records(h.ttl, &v);
		}
	}
	cmp.twin = twin_cut;
	assert!(floor < raw_to);
	compare(&cmp, start, now + HOUR, &WIDTHS, "after the crash");
	// And the files take new data.
	let w2 = RunWriter::new_at(Arc::clone(&store), 0, no_log(), now + 5 * MIN);
	assert!(w2.progress().0 >= raw_to);
}

#[test]
fn duplicate_and_overlapping_frames_count_once() {
	let dir = TempDir::new("dups");
	let store = open_store(&dir.0);
	let t = start_time();
	let desc = HostDesc::new("h", SessionMode::Direct);
	let batch = |a: i64, b: i64| {
		let pings: Vec<RawPing> = (a..b).step_by(1000).map(|t| RawPing { time: t, rtt: 10, addr: super::stats::NO_ADDR }).collect();
		RawBatch { hosts: vec![desc.clone()], addrs: vec![], events: vec![], series: vec![RawSeries { host: 0, ttl: 0, pings }] }
	};
	store.append_raw(t, t + MIN, &batch(t, t + MIN)).unwrap();
	// Written again (a retry after an error that was not one).
	store.append_raw(t, t + MIN, &batch(t, t + MIN)).unwrap();
	// A frame that overlaps the first in part is ignored.
	store.append_raw(t + 30_000, t + 90_000, &batch(t + 30_000, t + 90_000)).unwrap();
	store.append_raw(t + MIN, t + 2 * MIN, &batch(t + MIN, t + 2 * MIN)).unwrap();
	// A frame that contains frames that start where it does replaces them (a retry that took in more data).
	store.append_raw(t + 2 * MIN, t + 3 * MIN, &batch(t + 2 * MIN, t + 3 * MIN)).unwrap();
	store.append_raw(t + 2 * MIN, t + 4 * MIN, &batch(t + 2 * MIN, t + 4 * MIN)).unwrap();
	let q = store.query(1, t.div_euclid(1000), 1000, 240, i64::MAX);
	let col = &q.hops[&0];
	assert!(col.iter().all(|s| s.n <= 1), "nothing counted twice");
	assert_eq!(col.iter().map(|s| s.n).sum::<u32>(), 240);
}

/// The coarser summaries and retention, over years of (sparse) data written straight to the store.
#[test]
fn years_of_summaries() {
	let dir = TempDir::new("years");
	let store = open_store(&dir.0);
	let desc = HostDesc::new("h", SessionMode::Direct);
	let t0 = utc_ms(2023, 11, 20) + 7 * HOUR;
	let mut expected: BTreeMap<i64, u32> = BTreeMap::new(); // per hour
	// 15 minutes of 1-minute summaries every 6 hours, for 2.5 years, each followed by the retention pass.
	let mut t = t0;
	let end = utc_ms(2026, 6, 1);
	let mut last_rollup = t0;
	while t < end {
		let buckets: Vec<(i64, Stats)> = (0..15)
			.map(|i| {
				let mut s = Stats::default();
				for k in 0..60 {
					s.add(if k % 17 == 0 { RTT_LOST } else { 20 + (k % 5) as u16 }, super::stats::NO_ADDR);
				}
				(t.div_euclid(MIN) + i, s)
			})
			.collect();
		*expected.entry(t.div_euclid(HOUR)).or_default() += 15 * 60;
		let b = SummaryBatch { bucket_ms: MIN, hosts: vec![desc.clone()], addrs: vec![], series: vec![SummarySeries { host: 0, ttl: 0, buckets }] };
		store.append_summary(Tier::M1, t, t + 15 * MIN, &b).unwrap();
		let now = t + 15 * MIN;
		if now - last_rollup > DAY_MS {
			store.rollup(now).unwrap();
			store.delete_old(i64::MIN, now);
			last_rollup = now;
		}
		t += 6 * HOUR;
	}
	let now = end + 3 * DAY_MS;
	store.rollup(now).unwrap();
	store.delete_old(i64::MIN, now);
	let names = files_in(&dir.0);
	// 1-minute: only the last 31 days (2 months at most); 15-minute: the last 366 days; hourly: everything, in one file.
	assert!(names.iter().filter(|n| n.starts_with("1m-")).count() <= 2, "{names:?}");
	assert_eq!(names.iter().filter(|n| n.starts_with("15m-")).cloned().collect::<Vec<_>>(), vec!["15m-2025.ptsum", "15m-2026.ptsum"]);
	assert_eq!(names.iter().filter(|n| n.starts_with("1h")).cloned().collect::<Vec<_>>(), vec!["1h.ptsum"]);
	// The host never changed, so each summary file describes it once, however many days were rolled up into it.
	for name in names.iter().filter(|n| n.ends_with(".ptsum")) {
		let s = super::frame::scan(&std::fs::File::open(dir.0.join(name)).unwrap(), true).unwrap();
		assert_eq!(s.frames.iter().filter(|f| f.header.kind == FRAME_CATALOG).count(), 1, "{name}");
	}
	// Every ping is still counted, hour by hour, from the hourly summaries.
	let fresh = open_store(&dir.0);
	let cols = ((end - t0) / HOUR + 2) as usize;
	let q = fresh.query(1, t0.div_euclid(HOUR), HOUR, cols, i64::MAX);
	let got: BTreeMap<i64, u32> = q.hops[&0].iter().enumerate().filter(|(_, s)| s.n > 0).map(|(i, s)| (t0.div_euclid(HOUR) + i as i64, s.n)).collect();
	assert_eq!(got, expected);
	// Columns of a day and of a week (read from each day's totals, decoded on several threads): the same pings, column
	// by column, twice (the second time from the cache).
	for width in [DAY_MS, 7 * DAY_MS] {
		let mut want: BTreeMap<i64, u32> = BTreeMap::new();
		for (h, n) in &expected {
			*want.entry((h * HOUR).div_euclid(width)).or_default() += n;
		}
		let c0 = t0.div_euclid(width);
		let cols = (end.div_euclid(width) - c0 + 2) as usize;
		for _ in 0..2 {
			let q = fresh.query(1, c0, width, cols, i64::MAX);
			let got: BTreeMap<i64, u32> = q.hops[&0].iter().enumerate().filter(|(_, s)| s.n > 0).map(|(i, s)| (c0 + i as i64, s.n)).collect();
			assert_eq!(got, want, "{width}");
		}
	}
	// The monitoring periods survive as well.
	assert_eq!(fresh.runs().len(), expected.len());
}

#[test]
fn full_resolution_retention() {
	let dir = TempDir::new("raw-retention");
	let start = start_time();
	let (_sim, store, w, now) = run_sim(&dir.0, start, 50, 5 * MIN, 5000);
	w.close_at(true, now);
	let days = store.raw_files();
	assert!(days.len() >= 3);
	// A cutoff in the middle of the second day deletes the first day only.
	let (deleted, problems) = store.delete_old(days[1].1 + HOUR, now);
	assert!(problems.is_empty());
	assert_eq!(deleted.len(), 1);
	assert_eq!(store.raw_files().len(), days.len() - 1);
	// The 1-minute summaries of that day remain (31 days).
	assert!(files_in(&dir.0).iter().any(|n| n.starts_with("1m-")));
}

/// Full-resolution files come and go (a new day begins, retention deletes an old one) while the store remembers where the
/// summaries' frames are.  The summaries must still be found: once, with one more file deleted than added, a graph zoomed
/// out to 1-hour columns looked for the last file past the end of the list, which ended the background service.
#[test]
fn summaries_are_found_after_full_resolution_files_come_and_go() {
	let dir = TempDir::new("files-moved");
	let start = start_time();
	let (_sim, store, w, now) = run_sim(&dir.0, start, 74, 5 * MIN, 5000);
	w.close_at(true, now);
	store.rollup(now).unwrap();
	let tiers = [Tier::M1, Tier::M15, Tier::H1];
	// Every frame of every summary, which also makes the store remember where they are.
	let before = tiers.map(|t| store.frame_contents(t));
	assert!(before.iter().all(|f| !f.is_empty() && f.iter().all(|x| x.2.is_some())));
	let check = |what: &str| {
		for (tier, want) in tiers.into_iter().zip(&before) {
			assert_eq!(&store.frame_contents(tier), want, "{what}");
		}
	};
	let days = store.raw_files();
	assert!(days.len() >= 4);

	// A new day begins.
	let next_day = days.last().unwrap().2;
	store.append_raw(next_day, next_day + 1000, &RawBatch::default()).unwrap();
	assert_eq!(store.raw_files().len(), days.len() + 1);
	check("after a file was added");

	// Two days are deleted, one at a time.
	for (i, d) in days.iter().take(2).enumerate() {
		assert_eq!(store.delete_old(d.2, now).0.len(), 1);
		check(&format!("after {} files were deleted", i + 1));
	}
}

// ----- Damage -----

/// Copies a directory's files.
fn copy_dir(from: &Path, to: &Path) {
	std::fs::create_dir_all(to).unwrap();
	for n in files_in(from) {
		std::fs::copy(from.join(&n), to.join(&n)).unwrap();
	}
}

fn all_counts(store: &Arc<ConfigStore>, t0: i64, t1: i64, ms: i64) -> BTreeMap<(u8, i64), u32> {
	let mut m = BTreeMap::new();
	let (c0, c1) = (t0.div_euclid(ms), (t1 + ms - 1).div_euclid(ms));
	let mut c = c0;
	while c < c1 {
		let n = (c1 - c).min(300) as usize;
		let q = store.query(1, c, ms, n, i64::MAX);
		for (ttl, cols) in q.hops {
			for (i, s) in cols.iter().enumerate() {
				if s.n > 0 {
					m.insert((ttl, c + i as i64), s.n);
				}
			}
		}
		c += n as i64;
	}
	m
}

/// Random damage to the files only ever makes frames unreadable: every frame read from a damaged copy is one of the
/// original's, unchanged.  Queries never count anything twice (hourly columns, where every other tier is finer, so no
/// bucket is spread over several columns), and nothing panics: reading, rolling up, recovering, retention, writing.
#[test]
fn damage_only_removes_frames() {
	let dir = TempDir::new("damage-src");
	let start = start_time();
	let (_sim, store, w, now) = run_sim(&dir.0, start, 28, 2 * MIN, 2000);
	w.close_at(true, now);
	store.rollup(now + 3 * HOUR).unwrap();
	drop(store);
	let reference = open_store(&dir.0);
	let originals: Vec<std::collections::HashSet<(i64, i64, Option<String>)>> =
		TIERS.iter().map(|&t| reference.frame_contents(t).into_iter().collect()).collect();
	let hourly = all_counts(&reference, start, now, HOUR);
	let mut rng = Rng(2024);
	let names = files_in(&dir.0);
	for round in 0..30 {
		let copy = TempDir::new("damage");
		copy_dir(&dir.0, &copy.0);
		// Damage: flipped bits, zeroed runs, or a cut-off end, in one or more files.
		for _ in 0..1 + round % 3 {
			let name = &names[rng.below(names.len() as u64) as usize];
			let path = copy.0.join(name);
			let mut bytes = std::fs::read(&path).unwrap();
			match rng.below(3) {
				0 => {
					for _ in 0..1 + rng.below(20) {
						let i = rng.below(bytes.len() as u64) as usize;
						bytes[i] ^= 1 << rng.below(8);
					}
				}
				1 => {
					let i = rng.below(bytes.len() as u64) as usize;
					let n = (rng.below(5000) as usize).min(bytes.len() - i);
					bytes[i..i + n].fill(0);
				}
				_ => bytes.truncate(rng.below(bytes.len() as u64) as usize),
			}
			std::fs::write(&path, bytes).unwrap();
		}
		let damaged = open_store(&copy.0);
		for (k, &tier) in TIERS.iter().enumerate() {
			for f in damaged.frame_contents(tier) {
				if f.2.is_some() {
					assert!(originals[k].contains(&f), "round {round}: a {tier:?} frame [{}, {}) that the original does not have", f.0, f.1);
				}
			}
		}
		for (key, n) in all_counts(&damaged, start, now, HOUR) {
			let want = hourly.get(&key).copied().unwrap_or(0);
			assert!(n <= want, "round {round}: hourly column {key:?} counts {n}, more than {want}");
		}
		for ms in [2000, MIN, 15 * MIN] {
			all_counts(&damaged, start, now, ms);
		}
		let _ = damaged.recover_summaries(start - DAY_MS);
		let _ = damaged.rollup(now + 3 * HOUR);
		let _ = damaged.delete_old(i64::MIN, now);
		let w2 = RunWriter::new_at(Arc::clone(&damaged), 0, no_log(), now + HOUR);
		w2.close_at(true, now + HOUR + MIN);
	}
}

/// Every possible length of a summary file (as a crash or a full disk might leave it) opens, and answers no more than
/// the whole file.
#[test]
fn truncated_summary_files() {
	let dir = TempDir::new("trunc-src");
	let start = start_time();
	let (_sim, store, w, now) = run_sim(&dir.0, start, 2, 3 * MIN, 3000);
	w.close_at(true, now);
	drop(store);
	let name = files_in(&dir.0).into_iter().find(|n| n.starts_with("1m-")).unwrap();
	let bytes = std::fs::read(dir.0.join(&name)).unwrap();
	let full = all_counts(&open_store(&dir.0), start, now, MIN);
	let copy = TempDir::new("trunc");
	let step = (bytes.len() / 400).max(1);
	for len in (0..bytes.len()).step_by(step).chain([bytes.len() - 1]) {
		for n in files_in(&copy.0) {
			std::fs::remove_file(copy.0.join(n)).unwrap();
		}
		std::fs::write(copy.0.join(&name), &bytes[..len]).unwrap();
		let s = open_store(&copy.0);
		let got = all_counts(&s, start, now, MIN);
		assert!(got.iter().all(|(k, n)| full.get(k).is_some_and(|f| n <= f)), "length {len}");
		// The store appends after the good part (cutting off the rest).
		let desc = HostDesc::new("x", SessionMode::Direct);
		let b = SummaryBatch { bucket_ms: MIN, hosts: vec![desc], addrs: vec![], series: vec![] };
		s.append_summary(Tier::M1, now + HOUR, now + HOUR + M1_FRAME_MS - (now + HOUR) % M1_FRAME_MS, &b).unwrap();
		let again = open_store(&copy.0);
		assert_eq!(all_counts(&again, start, now, MIN), got, "length {len}: appending keeps what was readable");
		assert!(again.take_problems().is_empty() || len > 0);
	}
}

// ----- Sessions of a configuration -----

#[test]
fn removed_hosts_are_let_go() {
	let dir = TempDir::new("removed");
	let start = start_time();
	let store = open_store(&dir.0);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	let mut a = Sim::new("a", start, 1000, 2, 1);
	let mut b = Sim::in_slot("b", 2, start, 1000, 2, 2);
	w.add_session(&a.live);
	w.add_session(&b.live);
	let mut now = start;
	for _ in 0..20 {
		now += MIN;
		a.feed_until(now);
		b.feed_until(now);
		w.flush_at(now);
	}
	// b stops being pinged.
	w.remove_session(&b.live, now);
	let removed_at = now;
	for _ in 0..40 {
		now += MIN;
		a.feed_until(now);
		w.flush_at(now);
	}
	assert_eq!(b.live.lock().disk_floor_unix, i64::MAX, "everything of b is saved and read from disk");
	assert!(a.live.lock().disk_floor_unix < now);
	compare(&b, start, removed_at + HOUR, &[1000, MIN, HOUR], "removed host");
	compare(&a, start, now, &[1000, MIN, HOUR], "remaining host");
	w.close_at(true, now);
}

/// Turning saving off while running: what can no longer change is saved, the rest stays in memory (as the floor says).
#[test]
fn saving_turned_off_while_running() {
	let dir = TempDir::new("off");
	let start = start_time();
	let (mut sim, _store, w, mut now) = run_sim(&dir.0, start, 1, MIN, 1000);
	w.close_at(false, now);
	for _ in 0..30 {
		now += MIN;
		sim.feed_until(now);
	}
	compare(&sim, start, now, &[1000, MIN, 15 * MIN, HOUR], "saving off");
}

/// Pings with times before what is already saved (the clock was set back) are dropped rather than written over saved
/// frames.
#[test]
fn clock_set_back() {
	let dir = TempDir::new("clock");
	let start = start_time();
	let (sim, store, w, now) = run_sim(&dir.0, start, 1, MIN, 1000);
	let (_, raw_to) = w.progress();
	// A ping recorded "in the past", at a hop that had none (a hop's own times never go back).
	sim.live.load_records(9, &[PingSample::new(raw_to - 10_000 - sim.live.start_unix_ms, 5, ADDR_NONE)]);
	w.flush_at(now + MIN);
	w.close_at(true, now + 2 * MIN);
	assert_eq!(w.dropped(), 1);
	let fresh = open_store(&dir.0);
	assert_eq!(fresh.coverage(Tier::Raw).len(), 1, "no frame overlaps another");
	drop(store);
}

#[test]
fn another_instance_makes_it_stale() {
	let dir = TempDir::new("stale");
	let start = start_time();
	let (_sim, store, w, now) = run_sim(&dir.0, start, 1, MIN, 1000);
	w.close_at(true, now);
	let other = open_store(&dir.0);
	assert!(!other.is_stale());
	assert!(!store.is_stale(), "its own writes do not count");
	let w2 = RunWriter::new_at(Arc::clone(&store), 0, no_log(), now + MIN);
	let mut sim2 = Sim::new("host.example", now + MIN, 1000, 2, 9);
	w2.add_session(&sim2.live);
	sim2.feed_until(now + 20 * MIN);
	w2.flush_at(now + 20 * MIN);
	assert!(other.is_stale());
	assert!(!store.is_stale());
}

// ----- Loading and History -----

#[test]
fn load_opens_sessions_from_the_catalog() {
	let root = TempDir::new("load");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	let start = start_time();
	let (sim, _store, w, now) = run_sim(&dir, start, 2, MIN, 1000);
	sim.live.set_destination_ttl(&mut sim.live.lock(), 6, true);
	w.flush_at(now + 10 * MIN);
	w.close_at(true, now + 10 * MIN);
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &Hints::default(), &|m| panic!("{m}")).unwrap();
	let sessions = set.sessions();
	assert_eq!(sessions.len(), 1, "only slots with saved data");
	let s = &sessions[0];
	{
		let st = s.lock();
		assert_eq!(st.destination_ttl, 6);
		assert_eq!(st.replied_ttls(), (1..=6).collect::<Vec<u8>>());
		assert!(st.route_events().iter().any(|e| e.kind == RouteEventKind::DestinationTtl));
		assert_eq!(st.disk_floor_unix, i64::MAX);
	}
	let cmp = Sim { live: Arc::clone(s), ..sim };
	compare(&cmp, start, now, &[1000, MIN, HOUR], "loaded");
}

#[test]
fn day_files_open_on_their_own() {
	let dir = TempDir::new("dayfile");
	let start = start_time();
	let (sim, store, w, now) = run_sim(&dir.0, start, 26, 2 * MIN, 1000);
	w.close_at(true, now);
	let mut total = 0u64;
	for (path, day_start, _) in store.raw_files() {
		let info = super::day_file::describe(&path).unwrap();
		assert_eq!(info.config_guid, "test-guid");
		assert_eq!(info.start_unix_ms, Tier::Raw.period(day_start).0);
		let opened = super::day_file::open(&path).unwrap();
		assert!(!opened.damaged);
		assert_eq!(opened.sessions.len(), 1);
		let st = opened.sessions[0].lock();
		total += st.hops().map(|h| h.count as u64).sum::<u64>();
	}
	assert_eq!(total, sim.fed);
}

// ----- Conversion from version 4 -----

/// Writes v4 segment files the way PingTracer 3.0.0-a3 did, for `runs` (start, end) of a session.
fn write_v4(dir: &Path, sim: &mut Sim, runs: &[(i64, i64)]) {
	// Every address is known before the writers start (the simulation adds addresses without telling listeners, which
	// version 4 writers would need to save addresses that appear later).
	for ttl in 1..=sim.hops {
		for seq in 0..2 {
			sim.live.load_address(hop_address(ttl, seq, 0, i64::MAX));
			sim.live.load_address(hop_address(ttl, seq, i64::MAX, 0));
		}
	}
	for &(a, b) in runs {
		sim.next = a;
		let w = super::v4_writer::PingDataWriter::new(Arc::clone(&sim.live), dir, "test-guid", 3600, super::data_file::Compression::Brotli, a, None, None).unwrap();
		let mut t = a;
		while t < b {
			t = (t + 10 * MIN).min(b);
			sim.feed_until(t);
			w.flush(true).unwrap();
		}
		w.dispose();
	}
}

#[test]
fn converts_version_4() {
	let root = TempDir::new("v4");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	std::fs::create_dir_all(&dir).unwrap();
	let start = start_time();
	let mut sim = Sim::new("host.example", start, 1000, 5, 42);
	let runs = [(start, start + 7 * HOUR), (start + 9 * HOUR, start + 31 * HOUR), (start + 31 * HOUR + 20 * MIN, start + 33 * HOUR)];
	write_v4(&dir, &mut sim, &runs);
	sim.live.set_destination_ttl(&mut sim.live.lock(), 5, false);
	let v4_files = super::migrate::v4_segments(&dir, "test-guid").len();
	assert!(v4_files >= 4, "{v4_files}");
	let logged = std::sync::Mutex::new(Vec::new());
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &Hints::default(), &|m| logged.lock().unwrap().push(m)).unwrap();
	assert!(super::migrate::v4_segments(&dir, "test-guid").is_empty(), "converted files are deleted: {logged:?}");
	let s = set.sessions().pop().unwrap();
	let cmp = Sim { live: s, ..sim };
	compare(&cmp, start - HOUR, start + 34 * HOUR, &WIDTHS, "converted");
	// The gaps between runs are kept.
	let gaps = cmp.live.lock().gaps.clone();
	assert_eq!(gaps.len(), 2, "{gaps:?}");
	assert!(files_in(&dir).iter().all(|n| !n.contains("-trace")), "{:?}", files_in(&dir));
}

/// A conversion that fails part way (a full disk) keeps the old files of the days not done; the next attempt finishes
/// without counting anything twice (the frames the first attempt wrote are overlapped by the second's).
#[test]
fn interrupted_conversion_resumes() {
	let root = TempDir::new("v4-retry");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	std::fs::create_dir_all(&dir).unwrap();
	let start = start_time();
	let mut sim = Sim::new("host.example", start, 2000, 4, 4);
	write_v4(&dir, &mut sim, &[(start, start + 40 * HOUR)]);
	let before = super::migrate::v4_segments(&dir, "test-guid").len();
	{
		let store = ConfigStore::open(&dir, "test-guid", "Test");
		// The disk fills up in the middle of the first day.
		store.fail_after.store(25, Ordering::SeqCst);
		let r = super::migrate::migrate(&dir, "test-guid", &store, &Hints::default(), start + 41 * HOUR, &|_| {});
		assert!(r.failed_days >= 1 && r.days + r.failed_days >= 2);
		assert_eq!(super::migrate::v4_segments(&dir, "test-guid").len(), before - r.files);
	}
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &Hints::default(), &|_| {}).unwrap();
	assert!(super::migrate::v4_segments(&dir, "test-guid").is_empty());
	let cmp = Sim { live: set.sessions().pop().unwrap(), ..sim };
	compare(&cmp, start, start + 41 * HOUR, &WIDTHS, "converted after an interruption");
}

/// Converts a copy of real data of versions 4 and 5 (as the configuration's loading does) and checks that every ping is
/// there afterwards; prints sizes, file counts, times and the slots found.  `PT_DATA` names a data folder
/// (`...\pt3\data`, next to the `hosts.cfg` its configurations are read from); it is copied first, and the copy converted.
/// Run with `cargo test --release storage::tests::real_data_conversion -- --ignored --nocapture`.
#[test]
#[ignore]
fn real_data_conversion() {
	let Ok(src) = std::env::var("PT_DATA") else { return };
	let configs: Vec<crate::configs::PingConfiguration> = match crate::xml::load_file(&Path::new(&src).join("..").join("hosts.cfg")) {
		Ok(Some(doc)) => doc
			.child("configurations")
			.map(|c| c.children_named("PingConfiguration").map(crate::configs::PingConfiguration::from_element).collect())
			.unwrap_or_default(),
		_ => Vec::new(),
	};
	let work = TempDir::new("real");
	let now = crate::clock::now_unix_ms();
	let dir_size = |d: &Path| -> (u64, usize) {
		let f: Vec<u64> = std::fs::read_dir(d).unwrap().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()).map(|m| m.len()).collect();
		(f.iter().sum(), f.len())
	};
	// The configurations' data directories: in by-guid since 3.0.0-a5's release, in the data folder itself before.
	let by_guid = Path::new(&src).join(super::config_data::BY_GUID_FOLDER);
	let src_dirs = if by_guid.is_dir() { by_guid } else { PathBuf::from(&src) };
	for e in std::fs::read_dir(&src_dirs).unwrap().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
		let guid = e.file_name().to_string_lossy().into_owned();
		let dir = super::config_data::config_dir(&work.0, &guid);
		copy_dir(&e.path(), &dir);
		let cfg = configs.iter().find(|c| c.guid == guid);
		let hints = cfg.map(|c| Hints { process: c.is_process(), hosts: crate::ping_session::session_keys(c) }).unwrap_or_default();
		let mut before = 0u64;
		for p in &super::migrate::v4_segments(&dir, &guid) {
			if let Ok(r) = super::reader::load(p) {
				before += r.session.lock().hops().map(|h| h.count as u64).sum::<u64>();
			}
		}
		let v4 = before;
		before += v5_raw_pings(&dir);
		let (size0, files0) = dir_size(&dir);
		let t = std::time::Instant::now();
		let set = ConfigDataSet::load(&work.0, &guid, &guid, &hints, &|m| println!("  {m}")).unwrap();
		let t_load = t.elapsed();
		assert!(super::migrate::v4_segments(&dir, &guid).is_empty() && super::convert::v5_files(&dir).is_empty(), "{guid}: every old file converted");
		let fresh = open_store(&dir);
		let mut after = 0u64;
		for (info, b) in fresh.read_raw(i64::MIN, i64::MAX) {
			after += b.series.iter().map(|s| s.pings.iter().filter(|p| p.time >= info.header.from && p.time < info.header.to).count() as u64).sum::<u64>();
		}
		let (size1, files1) = dir_size(&dir);
		println!(
			"{guid} ({}): {before} pings ({v4} of version 4) in {files0} files ({:.1} MB) -> {after} pings in {files1} files ({:.1} MB); loaded in {:.1} s",
			cfg.map_or("?".to_string(), |c| format!("{}{}", c.display_name, if c.is_process() { ", a process" } else { "" })),
			size0 as f64 / 1e6,
			size1 as f64 / 1e6,
			t_load.as_secs_f64(),
		);
		for n in files_in(&dir) {
			let m = std::fs::metadata(dir.join(&n)).unwrap();
			println!("    {n} {} KB", m.len() / 1024);
		}
		assert_eq!(before, after, "{guid}");
		for s in set.sessions() {
			let st = s.lock();
			let hosts: Vec<String> = st.occupants.iter().rev().take(4).map(|o| format!("{} {}", o.key, o.mode.json_name())).collect();
			println!("    slot {}: {} hosts, newest first: {}", s.slot, st.occupants.len(), hosts.join(", "));
		}
		// Queries over everything: hourly over all of it, and by the minute over the last day.
		let runs = fresh.runs();
		if let (Some(first), Some(last)) = (runs.first(), runs.last()) {
			let mut total = 0u64;
			for c in fresh.slots_seen() {
				let t = std::time::Instant::now();
				let q = fresh.query(c.desc.slot, first.0.div_euclid(4 * HOUR), 4 * HOUR, ((last.1 + 4 * HOUR - 1).div_euclid(4 * HOUR) - first.0.div_euclid(4 * HOUR)) as usize, i64::MAX);
				let t4 = t.elapsed();
				let t = std::time::Instant::now();
				let q2 = fresh.query(c.desc.slot, (last.1 - DAY_MS).div_euclid(MIN), MIN, 1440, i64::MAX);
				let tm = t.elapsed();
				let t = std::time::Instant::now();
				let q3 = fresh.query(c.desc.slot, (last.1 - HOUR).div_euclid(1000), 1000, 3600, i64::MAX);
				let ts = t.elapsed();
				let n = |q: &DiskColumns| q.hops.values().flatten().map(|s| s.n as u64).sum::<u64>();
				total += n(&q);
				println!(
					"    slot {}: 4 h columns {} ms ({} pings), 1 min over a day {} ms ({}), 1 s over an hour {} ms ({})",
					c.desc.slot,
					t4.as_millis(),
					n(&q),
					tm.as_millis(),
					n(&q2),
					ts.as_millis(),
					n(&q3)
				);
			}
			// The summaries count every ping, except those of the last 15 minutes of a run that are only in the day files.
			println!("    hourly summaries: {total} pings");
		}
	}
	let _ = now;
}

/// The full-resolution pings in a folder's version 5 day files (overlapping frames resolved as the store does).
fn v5_raw_pings(dir: &Path) -> u64 {
	let mut frames = Vec::new();
	for (path, tier) in super::convert::v5_files(dir) {
		if tier != Tier::Raw {
			continue;
		}
		let file = std::fs::File::open(&path).unwrap();
		for f in frame::scan_version(&file, false, None, frame::FORMAT_VERSION_V5).unwrap().frames.into_iter().filter(|f| f.header.kind == FRAME_RAW) {
			frames.push((path.clone(), f));
		}
	}
	frames.sort_by(|a, b| a.1.header.from.cmp(&b.1.header.from).then(b.1.header.to.cmp(&a.1.header.to)).then(b.1.offset.cmp(&a.1.offset)));
	let (mut covered_to, mut n) = (i64::MIN, 0u64);
	for (path, f) in frames {
		if f.header.from < covered_to {
			continue;
		}
		covered_to = f.header.to;
		let file = std::fs::File::open(&path).unwrap();
		let b = RawBatch::decode(&frame::read_frame(&file, &f).unwrap(), f.header.from).unwrap();
		n += b.series.iter().map(|s| s.pings.iter().filter(|p| p.time >= f.header.from && p.time < f.header.to).count() as u64).sum::<u64>();
	}
	n
}

/// Catalogs are written only when a description changes; when each host last had data comes from the data, also after
/// the 1-minute files (and their catalogs) are gone.
#[test]
fn last_seen_comes_from_the_data() {
	let dir = TempDir::new("seen");
	let store = open_store(&dir.0);
	let (a, mut b) = (HostDesc::new("a", SessionMode::Direct), HostDesc::new("b", SessionMode::Direct));
	b.slot = 2;
	let t0 = utc_ms(2025, 1, 10);
	store.append_catalog(t0, &[(a.clone(), t0), (b.clone(), t0)]).unwrap();
	let a_stops = t0 + 40 * DAY_MS;
	let end = t0 + 120 * DAY_MS;
	let mut t = t0;
	while t < end {
		let mut series = vec![];
		let hosts = if t < a_stops { vec![a.clone(), b.clone()] } else { vec![b.clone()] };
		for h in 0..hosts.len() {
			let mut s = Stats::default();
			s.add(20, super::stats::NO_ADDR);
			series.push(SummarySeries { host: h, ttl: 0, buckets: vec![(t.div_euclid(MIN) + 7, s)] });
		}
		store.append_summary(Tier::M1, t, t + 15 * MIN, &SummaryBatch { bucket_ms: MIN, hosts, addrs: vec![], series }).unwrap();
		t += 6 * HOUR;
	}
	store.rollup(end + 2 * DAY_MS).unwrap();
	store.delete_old(i64::MIN, end + 60 * DAY_MS);
	assert!(files_in(&dir.0).iter().all(|n| !n.starts_with("1m-")), "the 1-minute files are gone");
	let fresh = open_store(&dir.0);
	let catalog = fresh.catalog();
	assert!(catalog.iter().all(|c| c.last_seen <= t0 + DAY_MS), "the catalogs were not rewritten: {catalog:?}");
	let seen = fresh.slots_seen();
	assert_eq!(seen.iter().map(|c| c.desc.slot).collect::<Vec<_>>(), vec![1, 2]);
	let last = |k: &str| seen.iter().find(|c| c.desc.key == k).unwrap().last_seen;
	// The hourly buckets, clipped to their 15-minute pieces: each host's last piece ends at its last data.
	let last_piece = |stop: i64| (stop - 1).div_euclid(6 * HOUR) * 6 * HOUR + 15 * MIN;
	assert_eq!(last("a"), last_piece(a_stops));
	assert_eq!(last("b"), last_piece(end));
	// Each summary file describes the two hosts once.
	for name in files_in(&dir.0) {
		let s = super::frame::scan(&std::fs::File::open(dir.0.join(&name)).unwrap(), true).unwrap();
		assert_eq!(s.frames.iter().filter(|f| f.header.kind == FRAME_CATALOG).count(), 1, "{name}");
	}
}

// ----- Graph slots -----

/// A change of host in a slot, between flushes: the rows continue; what was before the change is saved as the first
/// host's and what came after as the second's; loading tells both hosts, and when the change was.
#[test]
fn a_changed_host_continues_the_slot() {
	let root = TempDir::new("occupant");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	let start = start_time();
	let store = open_store(&dir);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	let mut sim = Sim::new("a.example", start, 1000, 4, 9);
	w.add_session(&sim.live);
	let change = start + 2 * HOUR + 20_500;
	let mut now = start;
	let mut changed = false;
	while now < start + 5 * HOUR {
		now += MIN;
		if !changed && now > change {
			sim.feed_until(change);
			let ip = IpAddr::V4(Ipv4Addr::new(10, 9, 9, 9));
			for s in [&sim.live, &sim.twin] {
				assert!(s.set_occupant_at("b.example", SessionMode::TraceRoute, "b.example", ip, true, change - start));
				assert!(!s.set_occupant_at("b.example", SessionMode::TraceRoute, "b.example", ip, true, change - start), "already there");
			}
			changed = true;
		}
		sim.feed_until(now);
		w.flush_at(now);
	}
	w.close_at(true, now);
	compare(&sim, start, now, &WIDTHS, "after a change of host");
	// Before the change, the first host's; after, the second's.
	let fresh = open_store(&dir);
	let mut seen = (0, 0);
	for (info, b) in fresh.read_raw(i64::MIN, i64::MAX) {
		for s in &b.series {
			let d = &b.hosts[s.host];
			assert_eq!(d.slot, 1);
			for p in s.pings.iter().filter(|p| p.time >= info.header.from && p.time < info.header.to) {
				assert_eq!(p.time < change, d.key == "a.example", "{} at {}", d.key, p.time - change);
				if p.time < change { seen.0 += 1 } else { seen.1 += 1 }
			}
		}
	}
	assert!(seen.0 > 0 && seen.1 > 0);
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &Hints::default(), &|m| panic!("{m}")).unwrap();
	let sessions = set.sessions();
	assert_eq!(sessions.len(), 1, "one slot");
	let s = &sessions[0];
	{
		let st = s.lock();
		assert_eq!((st.host_key.as_str(), s.slot), ("b.example", 1));
		let o: Vec<_> = st.occupants.iter().map(|o| (o.key.as_str(), o.configured)).collect();
		assert_eq!(o, vec![("a.example", false), ("b.example", true)]);
		assert_eq!(st.occupants[1].since_unix_ms, change);
		let host_events: Vec<_> = st.route_events().iter().filter(|e| e.kind == RouteEventKind::Host).copied().collect();
		assert_eq!(host_events.len(), 1);
		assert_eq!(host_events[0].value & HOST_CONFIGURED, HOST_CONFIGURED);
		assert_eq!(s.to_unix_ms(host_events[0].time_ms), change);
	}
	compare(&Sim { live: Arc::clone(s), ..sim }, start, now, &WIDTHS, "loaded after a change of host");
}

/// The interval in effect is recorded while running: when a run begins and when it changes; the same interval again
/// records nothing.  Pruning keeps the one in effect at the cutoff, and the events are
/// saved and read back.
#[test]
fn intervals_are_recorded() {
	let root = TempDir::new("intervals");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	let target = IpAddr::V4(Ipv4Addr::new(10, 1, 1, 1));
	// On the real clock, which the session times its events by.
	let start = crate::clock::now_unix_ms();
	let s = MonitoringSession::new(target, "a.example", SessionMode::Direct, 1000, 1000, start, false, Some("a.example"), 1);
	let store = open_store(&dir);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	w.add_session(&s);
	let intervals = |s: &MonitoringSession| s.lock().route_events().iter().filter(|e| e.kind == RouteEventKind::Interval).map(|e| (e.value, e.initial)).collect::<Vec<_>>();
	s.set_interval_ms(2000);
	assert!(intervals(&s).is_empty(), "not running: nothing recorded");
	s.set_running(true);
	s.set_interval_ms(2000);
	s.set_interval_ms(500);
	s.set_interval_ms(250);
	s.set_running(false);
	s.set_running(true);
	assert_eq!(intervals(&s), vec![(2000, true), (500, true), (250, true)]);
	s.load_records(1, &[PingSample::new(5, 12, ADDR_NONE)]);
	w.close_at(true, crate::clock::now_unix_ms() + 1000);
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &Hints::default(), &|m| panic!("{m}")).unwrap();
	let loaded = &set.sessions()[0];
	assert_eq!(intervals(loaded), vec![(2000, true), (500, true), (250, true)], "read back");
	// Pruned past all but the last: that one is kept, as it is still in effect.
	s.prune_before_unix(crate::clock::now_unix_ms() + 60_000);
	assert_eq!(intervals(&s), vec![(250, true)]);
}

/// Makes a folder's files what version 5 wrote: no slots, a host pinged directly in TTL 0.  Version 6 data of one host
/// per slot only (version 5 listed a host once per frame).
fn downgrade_to_v5(dir: &Path) {
	let direct = |d: &HostDesc| d.mode == SessionMode::Direct;
	let ttl = |d: &HostDesc, t: u8| if direct(d) && t == 1 { 0 } else { t };
	let host = |d: &HostDesc| {
		let mut d = d.clone();
		if direct(&d) && !d.replied.is_empty() {
			d.replied = vec![0];
		}
		d
	};
	for name in files_in(dir) {
		let Some((tier, _)) = Tier::parse_file_name(&name) else { continue };
		let path = dir.join(&name);
		let file = std::fs::File::open(&path).unwrap();
		let scan = frame::scan(&file, true).unwrap();
		let kind = if tier == Tier::Raw { frame::FileKind::Raw } else { frame::FileKind::Summary };
		let mut out = frame::file_header_bytes(kind).to_vec();
		out[4..6].copy_from_slice(&frame::FORMAT_VERSION_V5.to_le_bytes());
		for f in &scan.frames {
			let p = frame::read_frame(&file, f).unwrap();
			let (from, to) = (f.header.from, f.header.to);
			let payload = match f.header.kind {
				FRAME_INFO => p,
				FRAME_CATALOG => {
					let mut c = Catalog::decode(&p).unwrap();
					c.hosts = c.hosts.iter().map(|(d, s)| (host(d), *s)).collect();
					c.encode_as(PAYLOAD_FORMAT_V5)
				}
				FRAME_RAW => {
					let mut b = RawBatch::decode(&p, from).unwrap();
					for s in b.series.iter_mut() {
						s.ttl = ttl(&b.hosts[s.host], s.ttl);
					}
					b.events.retain(|e| !matches!(e.kind, RouteEventKind::Host | RouteEventKind::Interval));
					b.hosts = b.hosts.iter().map(host).collect();
					b.encode_as(from, PAYLOAD_FORMAT_V5)
				}
				FRAME_SUMMARY => {
					let mut b = SummaryBatch::decode(&p, from).unwrap();
					for s in b.series.iter_mut() {
						s.ttl = ttl(&b.hosts[s.host], s.ttl);
					}
					b.hosts = b.hosts.iter().map(host).collect();
					b.encode_as(from, PAYLOAD_FORMAT_V5)
				}
				FRAME_EVENTS => {
					let mut b = EventBatch::decode(&p, from).unwrap();
					b.events.retain(|e| !matches!(e.kind, RouteEventKind::Host | RouteEventKind::Interval));
					for e in b.events.iter_mut() {
						e.ttl = ttl(&b.hosts[e.host], e.ttl);
					}
					b.hosts = b.hosts.iter().map(host).collect();
					b.encode_as(from, PAYLOAD_FORMAT_V5)
				}
				k => panic!("frame kind {k}"),
			};
			out.extend(frame::encode_frame(f.header.kind, from, to, &payload, if f.header.kind == FRAME_INFO { None } else { Some(5) }));
		}
		drop(file);
		std::fs::remove_file(&path).unwrap();
		let v5 = name.replace(".ptday", ".ptrc").replace(".ptsum", ".pts");
		std::fs::write(dir.join(v5), out).unwrap();
	}
}

/// Pings per (row, column) of several simulations together, from their twins.
fn twin_counts(sims: &[&Sim], t0: i64, t1: i64, ms: i64) -> BTreeMap<(u8, usize), u32> {
	let n = ((t1 + ms - 1).div_euclid(ms) - t0.div_euclid(ms)) as usize;
	let mut m = BTreeMap::new();
	for s in sims {
		for (k, v) in query_twin(&s.twin, t0.div_euclid(ms), ms, n) {
			*m.entry(k).or_insert(0) += v.0;
		}
	}
	m
}

fn live_counts(s: &MonitoringSession, t0: i64, t1: i64, ms: i64) -> BTreeMap<(u8, usize), u32> {
	let n = ((t1 + ms - 1).div_euclid(ms) - t0.div_euclid(ms)) as usize;
	query_live(s, t0.div_euclid(ms), ms, n).into_iter().map(|(k, v)| (k, v.0)).collect()
}

/// Version 5 data of a list of two hosts pinged directly, where the first host was later replaced by a third: converted,
/// the list's hosts are in slots 1 and 2, the third host continues slot 1, and direct pings are in row 1.  Every ping is
/// counted once at every width, and the old files are gone.
#[test]
fn converts_version_5() {
	let root = TempDir::new("v5");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	let start = start_time();
	let store = open_store(&dir);
	let w = RunWriter::new_at(Arc::clone(&store), 0, no_log(), start);
	let mut a = Sim::make("a.example", 1, SessionMode::Direct, start, 1000, 1, 1);
	let mut b = Sim::make("b.example", 2, SessionMode::Direct, start, 2000, 1, 2);
	let mut c = Sim::make("c.example", 1, SessionMode::Direct, start, 1000, 1, 3);
	let (a_stops, c_starts, end) = (start + 10 * HOUR, start + 12 * HOUR, start + 30 * HOUR);
	c.next = c_starts;
	w.add_session(&a.live);
	w.add_session(&b.live);
	let mut now = start;
	while now < end {
		now += MIN;
		if now <= a_stops {
			a.feed_until(now);
		} else if a.live.lock().hops().count() > 0 && now - MIN <= a_stops {
			w.remove_session(&a.live, now);
		}
		if now > c_starts && now - MIN <= c_starts {
			w.add_session(&c.live);
		}
		if now > c_starts {
			c.feed_until(now);
		}
		b.feed_until(now);
		w.flush_at(now);
	}
	store.rollup(end + 2 * DAY_MS).unwrap();
	w.close_at(true, now);
	drop(store);
	downgrade_to_v5(&dir);
	assert!(files_in(&dir).iter().all(|n| n.ends_with(".ptrc") || n.ends_with(".pts")), "{:?}", files_in(&dir));
	let hints = Hints { process: false, hosts: vec![("c.example".into(), SessionMode::Direct), ("b.example".into(), SessionMode::Direct)] };
	let logged = std::sync::Mutex::new(Vec::new());
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &hints, &|m| logged.lock().unwrap().push(m)).unwrap();
	let logged = logged.into_inner().unwrap();
	assert!(super::convert::v5_files(&dir).is_empty(), "converted files are deleted: {logged:?}");
	assert!(logged.iter().any(|m| m.contains("Converted")), "{logged:?}");
	let sessions = set.sessions();
	assert_eq!(sessions.iter().map(|s| (s.slot, s.lock().host_key.clone())).collect::<Vec<_>>(), vec![(1, "c.example".to_string()), (2, "b.example".to_string())]);
	assert_eq!(sessions[0].lock().occupants.iter().map(|o| o.key.as_str()).collect::<Vec<_>>(), vec!["a.example", "c.example"]);
	for ms in [1000, 7000, MIN, 15 * MIN, HOUR, 4 * HOUR, 24 * HOUR] {
		assert_eq!(live_counts(&sessions[0], start - HOUR, end + HOUR, ms), twin_counts(&[&a, &c], start - HOUR, end + HOUR, ms), "slot 1, {ms} ms columns");
		assert_eq!(live_counts(&sessions[1], start - HOUR, end + HOUR, ms), twin_counts(&[&b], start - HOUR, end + HOUR, ms), "slot 2, {ms} ms columns");
	}
	assert!(live_counts(&sessions[1], start, end, HOUR).keys().all(|k| k.0 == 1), "a host pinged directly is in row 1");
	compare(&Sim { live: Arc::clone(&sessions[1]), ..b }, start - HOUR, end + HOUR, &WIDTHS, "converted");
	// Every summary file names both slots' hosts.
	for name in files_in(&dir).iter().filter(|n| n.ends_with(".ptsum")) {
		let f = std::fs::File::open(dir.join(name)).unwrap();
		let s = frame::scan(&f, true).unwrap();
		let mut named = std::collections::BTreeSet::new();
		for fr in s.frames.iter().filter(|fr| fr.header.kind == FRAME_CATALOG) {
			for (d, _) in Catalog::decode(&frame::read_frame(&f, fr).unwrap()).unwrap().hosts {
				named.insert((d.slot, d.key));
			}
		}
		assert!(named.contains(&(2, "b.example".to_string())) && named.contains(&(1, "c.example".to_string())), "{name}: {named:?}");
	}
	// Loading again converts nothing.
	let again = ConfigDataSet::load(&root.0, "test-guid", "Test", &hints, &|m| panic!("{m}")).unwrap();
	assert_eq!(again.sessions().len(), 2);
}

/// Version 4 data of a list of two hosts pinged directly (in TTL 0), where the first host was later replaced: converted
/// into slots by the list's order, with a Host event at the change, and the pings in row 1.
#[test]
fn converts_version_4_hosts_into_slots() {
	let root = TempDir::new("v4-slots");
	let dir = super::config_data::config_dir(&root.0, "test-guid");
	std::fs::create_dir_all(&dir).unwrap();
	let start = start_time();
	let mk = |key: &str, seed| {
		let mut s = Sim::make(key, 1, SessionMode::Direct, start, 1000, 1, seed);
		s.old_direct = true;
		s
	};
	let (mut a, mut b, mut c) = (mk("a.example", 1), mk("b.example", 2), mk("c.example", 3));
	write_v4(&dir, &mut a, &[(start, start + 5 * HOUR)]);
	write_v4(&dir, &mut b, &[(start, start + 5 * HOUR), (start + 6 * HOUR, start + 9 * HOUR)]);
	write_v4(&dir, &mut c, &[(start + 6 * HOUR, start + 9 * HOUR)]);
	let hints = Hints { process: false, hosts: vec![("c.example".into(), SessionMode::Direct), ("b.example".into(), SessionMode::Direct)] };
	let set = ConfigDataSet::load(&root.0, "test-guid", "Test", &hints, &|_| {}).unwrap();
	assert!(super::migrate::v4_segments(&dir, "test-guid").is_empty());
	let sessions = set.sessions();
	assert_eq!(sessions.iter().map(|s| (s.slot, s.lock().host_key.clone())).collect::<Vec<_>>(), vec![(1, "c.example".to_string()), (2, "b.example".to_string())]);
	{
		let st = sessions[0].lock();
		let o: Vec<_> = st.occupants.iter().map(|o| (o.key.as_str(), o.configured)).collect();
		assert_eq!(o, vec![("a.example", false), ("c.example", true)]);
		assert_eq!(st.replied_ttls(), vec![1]);
	}
	for ms in [1000, MIN, HOUR] {
		assert_eq!(live_counts(&sessions[0], start - HOUR, start + 10 * HOUR, ms), twin_counts(&[&a, &c], start - HOUR, start + 10 * HOUR, ms), "slot 1, {ms} ms columns");
	}
	compare(&Sim { live: Arc::clone(&sessions[1]), ..b }, start - HOUR, start + 10 * HOUR, &WIDTHS, "converted");
}

// ----- Data directories in by-guid -----

#[test]
fn old_data_directories_move_into_by_guid() {
	use super::config_data::{BY_GUID_FOLDER, OldDir, config_dir, move_into_by_guid, move_old_dir, old_config_dir};
	let root = TempDir::new("by-guid");
	let (g1, g2, g3) = ("11111111-1111-4111-8111-111111111111", "22222222-2222-4222-8222-222222222222", "custom-id");
	for g in [g1, g2, g3, "not-a-guid", "by-name"] {
		std::fs::create_dir_all(old_config_dir(&root.0, g)).unwrap();
		std::fs::write(old_config_dir(&root.0, g).join("raw-2026-12-01.ptday"), g).unwrap();
	}
	std::fs::write(root.0.join("33333333-3333-4333-8333-333333333333"), "a file, not a folder").unwrap();
	let logged = std::sync::Mutex::new(Vec::new());
	// Folders named like GUIDs, and for known configurations, move; nothing else does.
	let left = move_into_by_guid(&root.0, &[g3.to_string()], &|m| logged.lock().unwrap().push(m));
	assert!(left.is_empty());
	assert_eq!(files_in(&root.0.join(BY_GUID_FOLDER)), vec![g1, g2, g3]);
	assert_eq!(files_in(&root.0), vec!["33333333-3333-4333-8333-333333333333", BY_GUID_FOLDER, "by-name", "not-a-guid"]);
	assert_eq!(std::fs::read_to_string(config_dir(&root.0, g1).join("raw-2026-12-01.ptday")).unwrap(), g1);
	assert_eq!(logged.lock().unwrap().len(), 1, "one line for all: {:?}", logged.lock().unwrap());
	// Done: nothing more to move.
	assert!(move_into_by_guid(&root.0, &[], &|m| panic!("{m}")).is_empty());

	// An older version, run afterwards, makes the old folder again: it is left, and reported.
	std::fs::create_dir(old_config_dir(&root.0, g1)).unwrap();
	std::fs::write(old_config_dir(&root.0, g1).join("raw-2026-12-02.ptday"), "older").unwrap();
	assert_eq!(move_into_by_guid(&root.0, &[], &|m| panic!("{m}")), vec![g1]);
	assert_eq!(move_old_dir(&root.0, g1), OldDir::Duplicate);
	// Opening the configuration's data uses by-guid, and leaves the old folder alone.
	let set = ConfigDataSet::new(&root.0, g1, "One").unwrap();
	assert_eq!(set.directory, config_dir(&root.0, g1));
	assert!(old_config_dir(&root.0, g1).join("raw-2026-12-02.ptday").is_file());
	// Deleting it leaves the newer data.
	assert!(super::config_data::delete_old_dir(&root.0, g1).unwrap());
	assert!(!old_config_dir(&root.0, g1).exists());
	assert!(config_dir(&root.0, g1).join("raw-2026-12-01.ptday").is_file());

	// An old folder of a configuration with nothing in by-guid (made by the older version) moves when its data is opened.
	let g4 = "44444444-4444-4444-8444-444444444444";
	std::fs::create_dir(old_config_dir(&root.0, g4)).unwrap();
	let set = ConfigDataSet::new(&root.0, g4, "Four").unwrap();
	assert!(set.directory.is_dir() && !old_config_dir(&root.0, g4).exists());

	// Deleting a configuration deletes both.
	std::fs::create_dir(old_config_dir(&root.0, g2)).unwrap();
	assert!(super::config_data::delete_data(&root.0, g2).unwrap());
	assert!(!old_config_dir(&root.0, g2).exists() && !config_dir(&root.0, g2).exists());
}

#[test]
fn guid_forms() {
	use super::config_data::looks_like_guid;
	assert!(looks_like_guid("4a48c8f0-b1a0-4b8c-a7f5-91a80728028d"));
	assert!(looks_like_guid("4A48C8F0-B1A0-4B8C-A7F5-91A80728028D"));
	for not in ["by-guid", "4a48c8f0-b1a0-4b8c-a7f5-91a80728028", "4a48c8f0b1a04b8ca7f591a80728028d", "4a48c8f0-b1a0-4b8c-a7f5-91a80728028g", ""] {
		assert!(!looks_like_guid(not), "{not}");
	}
}
