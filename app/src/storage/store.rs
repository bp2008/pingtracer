//! A configuration's saved data on disk, format version 6 (see `docs/storage.md`): full-resolution day files and
//! summary files of three resolutions, in the configuration's data directory.
//!
//! Nothing of the history is held in memory but an index of the files' frames (their time ranges and places), the hosts'
//! descriptions, recent route events and a cache of decoded frames (shared by all stores, of bounded size).  Graph
//! queries read what they need.
//!
//! **Coverage.**  Every data frame covers a time range `[from, to)`: it holds everything the configuration recorded in that
//! range (for the hosts it lists).  The coverage of a tier is the union of its frames' ranges, and also tells when the
//! configuration was monitoring.  Frames of one tier never overlap; should they (a write retried after an error that left
//! the first attempt behind, or a clock set back), a frame that contains others replaces them and any other overlapping
//! frame is ignored, so nothing is counted twice.
//!
//! **In memory.**  While saving is off, a store writes nothing to the disk: the same frames go into files in memory
//! ([`MemFile`]), so the graphs have the same summaries, and full resolution costs one or two bytes a ping.  When saving is
//! turned on, [`ConfigStore::set_saving`] writes them to the disk.

use super::codec::*;
use super::frame::{self, AppendFile, FileKind, FrameInfo, MemFile, Source};
use super::records::RouteEventKind;
use super::session::SessionMode;
use super::stats::{NO_ADDR, Stats};
use crate::clock::local;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

pub const DAY_MS: i64 = 86_400_000;
pub const RAW_EXTENSION: &str = "ptday";
pub const SUMMARY_EXTENSION: &str = "ptsum";
/// The extensions of version 5 files (converted when found).
pub const V5_RAW_EXTENSION: &str = "ptrc";
pub const V5_SUMMARY_EXTENSION: &str = "pts";
/// How long 1-minute and 15-minute summaries are kept (at least; whole files are deleted).
pub const KEEP_1M_MS: i64 = 31 * DAY_MS;
pub const KEEP_15M_MS: i64 = 366 * DAY_MS;
/// A UTC day is rolled up into the coarser summaries once it has been over for this long.
pub const ROLLUP_DELAY_MS: i64 = 3_600_000;
/// 1-minute summary frames cover this much time each.
pub const M1_FRAME_MS: i64 = 15 * 60_000;
/// Decoded frames kept for reuse, in (estimated) bytes.
const CACHE_BUDGET: usize = 24 << 20;
/// Brotli qualities: full-resolution frames are written every minute; summary frames are small and written rarely.
pub const RAW_QUALITY: u32 = 5;
pub const SUMMARY_QUALITY: u32 = 9;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- Tiers -----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tier {
	Raw = 0,
	M1 = 1,
	M15 = 2,
	H1 = 3,
}

pub const TIERS: [Tier; 4] = [Tier::Raw, Tier::M1, Tier::M15, Tier::H1];

impl Tier {
	pub fn bucket_ms(self) -> i64 {
		match self {
			Tier::Raw => 0,
			Tier::M1 => 60_000,
			Tier::M15 => 900_000,
			Tier::H1 => 3_600_000,
		}
	}

	fn kind(self) -> FileKind {
		if self == Tier::Raw { FileKind::Raw } else { FileKind::Summary }
	}

	/// The period of the file that holds data at `t`: a local day (full resolution), a UTC month (1 minute), a UTC year
	/// (15 minutes) or all time (1 hour: one file).
	pub fn period(self, t: i64) -> (i64, i64) {
		match self {
			Tier::Raw => (local::day_start_unix_ms(t), local::next_midnight_unix_ms(t)),
			Tier::M1 => {
				let (y, m, _) = utc_ymd(t);
				let (ny, nm) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
				(utc_ms(y, m, 1), utc_ms(ny, nm, 1))
			}
			Tier::M15 => {
				let (y, _, _) = utc_ymd(t);
				(utc_ms(y, 1, 1), utc_ms(y + 1, 1, 1))
			}
			Tier::H1 => (i64::MIN, i64::MAX),
		}
	}

	pub fn file_name(self, t: i64) -> String {
		match self {
			Tier::Raw => {
				let l = local::from_unix_ms(t);
				format!("raw-{:04}-{:02}-{:02}.{RAW_EXTENSION}", l.year, l.month, l.day)
			}
			Tier::M1 => {
				let (y, m, _) = utc_ymd(t);
				format!("1m-{y:04}-{m:02}.{SUMMARY_EXTENSION}")
			}
			Tier::M15 => format!("15m-{:04}.{SUMMARY_EXTENSION}", utc_ymd(t).0),
			Tier::H1 => format!("1h.{SUMMARY_EXTENSION}"),
		}
	}

	/// The tier and the period start of a file name this store writes.
	pub fn parse_file_name(name: &str) -> Option<(Tier, i64)> {
		Self::parse_name(name, RAW_EXTENSION, SUMMARY_EXTENSION)
	}

	/// The tier and period start of a version 5 file's name.
	pub fn parse_v5_file_name(name: &str) -> Option<(Tier, i64)> {
		Self::parse_name(name, V5_RAW_EXTENSION, V5_SUMMARY_EXTENSION)
	}

	fn parse_name(name: &str, raw_ext: &str, summary_ext: &str) -> Option<(Tier, i64)> {
		let lower = name.to_ascii_lowercase();
		let (stem, ext) = lower.rsplit_once('.')?;
		let num = |s: &str| -> Option<u32> { (!s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok()).flatten() };
		let parts: Vec<&str> = stem.split('-').collect();
		if ext == raw_ext {
			return match parts.as_slice() {
				["raw", y, m, d] if y.len() == 4 && m.len() == 2 && d.len() == 2 => {
					let (y, m, d) = (num(y)? as i32, num(m)?, num(d)?);
					((1..=12).contains(&m) && (1..=31).contains(&d)).then(|| (Tier::Raw, local_noon(y, m, d)))
				}
				_ => None,
			};
		}
		if ext != summary_ext {
			return None;
		}
		match parts.as_slice() {
			["1m", y, m] if y.len() == 4 && m.len() == 2 => {
				let (y, m) = (num(y)? as i32, num(m)?);
				(1..=12).contains(&m).then(|| (Tier::M1, utc_ms(y, m, 1)))
			}
			["15m", y] if y.len() == 4 => Some((Tier::M15, utc_ms(num(y)? as i32, 1, 1))),
			["1h"] => Some((Tier::H1, 0)),
			_ => None,
		}
	}
}

/// Which tiers answer a query with columns of `ms`, best first.  Full resolution is read from disk only for columns
/// narrower than a minute, where the summaries are too coarse; otherwise the finest summary that is no finer than the
/// columns comes first, then the others in order of how well they fit.
pub fn tier_preference(ms: i64) -> &'static [Tier] {
	if ms < 60_000 {
		&[Tier::Raw, Tier::M1, Tier::M15, Tier::H1]
	} else if ms < 900_000 {
		&[Tier::M1, Tier::M15, Tier::H1]
	} else if ms < 3_600_000 {
		&[Tier::M15, Tier::M1, Tier::H1]
	} else {
		&[Tier::H1, Tier::M15, Tier::M1]
	}
}

// ----- UTC calendar -----

fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
	let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
	let era = y.div_euclid(400);
	let yoe = y - era * 400;
	let m = m as i64;
	let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
	let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
	era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i32, u32, u32) {
	let z = z + 719_468;
	let era = z.div_euclid(146_097);
	let doe = z - era * 146_097;
	let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
	let y = yoe + era * 400;
	let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
	let mp = (5 * doy + 2) / 153;
	let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
	let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
	((if m <= 2 { y + 1 } else { y }) as i32, m, d)
}

pub fn utc_ymd(t: i64) -> (i32, u32, u32) {
	civil_from_days(t.div_euclid(DAY_MS))
}

pub fn utc_ms(y: i32, m: u32, d: u32) -> i64 {
	days_from_civil(y, m, d) * DAY_MS
}

/// A time on the given local date (its noon, which every time zone's day contains).
fn local_noon(y: i32, m: u32, d: u32) -> i64 {
	let guess = utc_ms(y, m, d) + DAY_MS / 2;
	let offset = local::utc_offset_minutes(guess) as i64 * 60_000;
	guess - offset
}

pub fn utc_day(t: i64) -> (i64, i64) {
	let s = t.div_euclid(DAY_MS) * DAY_MS;
	(s, s + DAY_MS)
}

// ----- Interval sets (sorted, disjoint, half-open) -----

pub type Intervals = Vec<(i64, i64)>;

pub fn merge(mut v: Intervals) -> Intervals {
	v.retain(|i| i.1 > i.0);
	v.sort();
	let mut out: Intervals = Vec::with_capacity(v.len());
	for (s, e) in v {
		match out.last_mut() {
			Some(last) if s <= last.1 => last.1 = last.1.max(e),
			_ => out.push((s, e)),
		}
	}
	out
}

pub fn intersect(a: &[(i64, i64)], b: &[(i64, i64)]) -> Intervals {
	let (mut i, mut j, mut out) = (0, 0, Vec::new());
	while i < a.len() && j < b.len() {
		let s = a[i].0.max(b[j].0);
		let e = a[i].1.min(b[j].1);
		if s < e {
			out.push((s, e));
		}
		if a[i].1 < b[j].1 { i += 1 } else { j += 1 }
	}
	out
}

pub fn subtract(a: &[(i64, i64)], b: &[(i64, i64)]) -> Intervals {
	let mut out = Vec::new();
	let mut j = 0;
	for &(s0, e) in a {
		let mut s = s0;
		while j < b.len() && b[j].1 <= s {
			j += 1;
		}
		let mut k = j;
		while k < b.len() && b[k].0 < e {
			if b[k].0 > s {
				out.push((s, b[k].0));
			}
			s = s.max(b[k].1);
			k += 1;
		}
		if s < e {
			out.push((s, e));
		}
	}
	out
}

/// True if [s, e) lies within one interval of the set (for a point, s == e: within means s is inside).
pub fn contains(set: &[(i64, i64)], s: i64, e: i64) -> bool {
	let i = set.partition_point(|iv| iv.1 <= s);
	i < set.len() && set[i].0 <= s && (e <= set[i].1) && (s < set[i].1)
}

/// True if [s, e) (not empty) overlaps an interval of the set.
fn overlaps(set: &[(i64, i64)], s: i64, e: i64) -> bool {
	let i = set.partition_point(|iv| iv.1 <= s);
	s < e && i < set.len() && set[i].0 < e
}

// ----- The index -----

struct FileEntry {
	path: PathBuf,
	tier: Tier,
	/// Some period time (a time inside the file's period), from the name.
	period_t: i64,
	/// Data frames, once the file has been scanned (full-resolution files are scanned when first needed).
	frames: Option<Vec<FrameInfo>>,
	/// The size it had when indexed or last appended to (to notice another PingTracer instance writing to it).
	size: u64,
	/// A file in memory (its `path` is only a name for it: see [`MEMORY_FOLDER`]).
	mem: Option<Arc<MemFile>>,
}

/// Files in memory have paths in this folder of the configuration's data directory, which does not exist.
const MEMORY_FOLDER: &str = "(memory)";

/// Where to read frames from.
#[derive(Clone)]
struct FileRef {
	path: PathBuf,
	mem: Option<Arc<MemFile>>,
}

impl FileRef {
	fn open(&self) -> io::Result<Source> {
		match &self.mem {
			Some(m) => Ok(Source::Memory(Arc::clone(m))),
			None => File::open(&self.path).map(Source::Disk),
		}
	}
}

impl FileEntry {
	fn file_ref(&self) -> FileRef {
		FileRef { path: self.path.clone(), mem: self.mem.clone() }
	}

	fn period(&self) -> (i64, i64) {
		self.tier.period(self.period_t)
	}
}

/// A route event read from a summary file.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredEvent {
	/// The slot, and the host that was in it.
	pub slot: u32,
	pub key: String,
	pub mode: SessionMode,
	pub display_name: String,
	pub time: i64,
	pub kind: RouteEventKind,
	pub ttl: u8,
	/// The address (HopAddress and Target events).
	pub ip: Option<IpAddr>,
	pub host_name: String,
	/// The previous destination hop (DestinationTtl events), the flags (Host events), or the interval (Interval events).
	pub value: u32,
	pub initial: bool,
}

#[derive(Clone, Debug)]
pub struct CatalogEntry {
	pub desc: HostDesc,
	/// When the host last had data (Unix ms; i64::MIN if unknown).
	pub last_seen: i64,
	/// When this entry was written, to tell which entry is newest.
	written: i64,
}

#[derive(Clone)]
pub enum Decoded {
	Raw(Arc<RawBatch>),
	Summary(Arc<SummaryBatch>),
}

/// What the cache holds of a frame: the frame decoded, or its totals.
#[derive(Clone)]
enum Cached {
	Frame(Decoded),
	Totals(Arc<FrameTotals>),
}

impl Cached {
	fn size(&self) -> usize {
		match self {
			Cached::Frame(Decoded::Raw(b)) => 256 + b.series.iter().map(|s| 64 + s.pings.len() * 16).sum::<usize>() + b.addrs.len() * 64,
			Cached::Frame(Decoded::Summary(b)) => 256 + b.series.iter().map(|s| 64 + s.buckets.len() * 48).sum::<usize>() + b.addrs.len() * 64,
			Cached::Totals(t) => 160 + t.series.len() * 48,
		}
	}
}

/// A summary frame's statistics added up per slot and row: what a query with columns so wide that the frame lies in one
/// of them takes from it (a daily 1-hour frame, in columns of a day or more).  Only numbers (addresses by an id of
/// [`ADDRS`]), about 50 bytes a series, so that the cache holds decades of them.
pub struct FrameTotals {
	/// (slot, row, statistics with an address id of [`ADDRS`]).
	series: Vec<(u32, u8, Stats)>,
}

/// The addresses that frame totals name, shared by all of them.  Grows with the distinct addresses (and names) met.
static ADDRS: std::sync::LazyLock<Mutex<AddrTable>> = std::sync::LazyLock::new(|| Mutex::new(AddrTable::default()));

impl FrameTotals {
	fn of(b: &SummaryBatch, from: i64, to: i64) -> FrameTotals {
		let mut series: Vec<(u32, u8, Stats)> = Vec::with_capacity(b.series.len());
		for s in &b.series {
			let mut total = Stats::default();
			for (i, st) in &s.buckets {
				let (bs, be) = b.span(*i, from, to);
				if be > bs {
					total.merge(st);
				}
			}
			if total.is_empty() {
				continue;
			}
			if let Some(a) = b.addrs.get(total.addr as usize) {
				total.addr = lock(&ADDRS).id(a.ip, Some(&a.host));
			}
			// Hosts that shared a slot during the frame (it changed hands) add up in it.
			let slot = b.hosts[s.host].slot;
			match series.iter_mut().find(|x| x.0 == slot && x.1 == s.ttl) {
				Some(x) => x.2.merge(&total),
				None => series.push((slot, s.ttl, total)),
			}
		}
		FrameTotals { series }
	}
}

/// A frame: its file, place and header (so that a frame written where a damaged one was cut off is not mistaken for it),
/// and whether this is its totals.
type CacheKey = (u32, u64, i64, i64, u32, bool);

fn cache_key(file_id: u32, info: &FrameInfo) -> CacheKey {
	(file_id, info.offset, info.header.from, info.header.to, info.header.len, false)
}

/// Numbers for file paths, so that the cache's keys are cheap to hash and copy: path -> id, and the paths by id.
static FILE_IDS: std::sync::LazyLock<Mutex<(HashMap<PathBuf, u32>, Vec<PathBuf>)>> = std::sync::LazyLock::new(Default::default);

fn file_id(path: &Path) -> u32 {
	let mut ids = lock(&FILE_IDS);
	if let Some(&i) = ids.0.get(path) {
		return i;
	}
	let i = ids.1.len() as u32;
	ids.1.push(path.to_path_buf());
	ids.0.insert(path.to_path_buf(), i);
	i
}

static CACHE: std::sync::LazyLock<Mutex<Cache>> = std::sync::LazyLock::new(|| Mutex::new(Cache::default()));

#[derive(Default)]
struct Cache {
	map: HashMap<CacheKey, (Cached, u64)>,
	bytes: usize,
	tick: u64,
}

impl Cache {
	fn get(&mut self, key: &CacheKey) -> Option<Cached> {
		self.tick += 1;
		let t = self.tick;
		self.map.get_mut(key).map(|e| {
			e.1 = t;
			e.0.clone()
		})
	}

	fn put(&mut self, key: CacheKey, d: Cached) {
		let size = d.size();
		if size > CACHE_BUDGET / 4 {
			return;
		}
		self.tick += 1;
		if let Some(old) = self.map.insert(key, (d, self.tick)) {
			self.bytes -= old.0.size();
		}
		self.bytes += size;
		if self.bytes > CACHE_BUDGET {
			// The least recently used, down to 7/8 of the budget, so that eviction is rare however small the entries.
			let mut by_age: Vec<(u64, CacheKey)> = self.map.iter().map(|(k, v)| (v.1, *k)).collect();
			by_age.sort_unstable_by_key(|e| e.0);
			for (_, k) in by_age {
				if self.bytes <= CACHE_BUDGET / 8 * 7 {
					break;
				}
				if let Some(e) = self.map.remove(&k) {
					self.bytes -= e.0.size();
				}
			}
		}
	}

	/// Forgets the frames of a file, or of every file in a directory.
	fn forget(&mut self, path: &Path) {
		let ids: HashSet<u32> = {
			let ids = lock(&FILE_IDS);
			ids.1.iter().enumerate().filter(|(_, p)| p.starts_with(path)).map(|(i, _)| i as u32).collect()
		};
		let keys: Vec<_> = self.map.keys().filter(|k| ids.contains(&k.0)).copied().collect();
		for k in keys {
			if let Some(e) = self.map.remove(&k) {
				self.bytes -= e.0.size();
			}
		}
	}
}

#[derive(Default)]
struct Inner {
	files: Vec<FileEntry>,
	/// By host and slot; in the order they were first seen.
	catalog: Vec<CatalogEntry>,
	/// What the catalogs in each tier's files say of each host, and when that was written: a tier's files get a catalog
	/// only when they would learn something from it.
	tier_descs: [HashMap<HostId, (HostDesc, i64)>; 4],
	events: Vec<StoredEvent>,
	/// Resolved frames per tier, ordered by start (see "Coverage" above): (index in `files`, frame).  Adding or removing a
	/// file of any tier moves the files after it: see [`Inner::files_moved`].
	resolved: [Option<Arc<Vec<(usize, FrameInfo)>>>; 4],
	coverage: [Option<Arc<Intervals>>; 4],
	/// Files open for appending.
	appenders: HashMap<PathBuf, AppendFile>,
	/// Problems found (damage, unreadable files), already logged.
	problems: Vec<String>,
	/// Saving is off: frames go into files in memory, and the files on disk are left as they are.
	in_memory: bool,
	/// By tier: hosts were described while saving was off.  Files in memory do not hold catalogs (this store's own serves),
	/// so the files on disk need one when saving is turned on.
	catalog_unsaved: [bool; 4],
}

impl Inner {
	/// Call after adding or removing a file: every tier's resolved frames refer to files by index, and those of the other
	/// tiers have changed too (a new day's full-resolution file comes before every summary file).
	fn files_moved(&mut self) {
		self.resolved = Default::default();
	}
}

/// Where a host's records are in a decoded frame.
fn host_index(hosts: &[HostDesc], d: &HostDesc) -> Option<usize> {
	hosts.iter().position(|h| h.same(d))
}

pub struct ConfigStore {
	pub directory: PathBuf,
	pub config_guid: String,
	config_name: Mutex<String>,
	inner: Mutex<Inner>,
	/// Held while frames are decoded ahead of a query (see [`ConfigStore::warm`]).
	warming: Mutex<()>,
	/// Held while the files in memory are written to the disk.
	unloading: Mutex<()>,
	/// Tests: how many of the next appends fail (as a full disk would make them).
	#[cfg(test)]
	pub fail_appends: std::sync::atomic::AtomicU32,
	/// Tests: appends fail once this many more have succeeded (-1: never).
	#[cfg(test)]
	pub fail_after: std::sync::atomic::AtomicI64,
}

/// Columns of statistics read from disk for one slot, by row.  Addresses are indexes into `addrs`.
#[derive(Default, Debug)]
pub struct DiskColumns {
	pub addrs: Vec<AddrEntry>,
	pub hops: BTreeMap<u8, Vec<Stats>>,
}

impl ConfigStore {
	/// Opens a configuration's directory (which need not exist) and indexes its summary files.  Reads only frame headers,
	/// the catalogs and the route events.
	pub fn open(directory: &Path, config_guid: &str, config_name: &str) -> ConfigStore {
		let store = ConfigStore::empty(directory, config_guid, config_name);
		store.refresh();
		store
	}

	/// A store that keeps what is written to it in memory, for when saving is off.  Does not read the directory.
	pub fn in_memory(directory: &Path, config_guid: &str, config_name: &str) -> ConfigStore {
		let store = ConfigStore::empty(directory, config_guid, config_name);
		lock(&store.inner).in_memory = true;
		// (An earlier store in memory used the same names.)
		lock(&CACHE).forget(directory);
		store
	}

	fn empty(directory: &Path, config_guid: &str, config_name: &str) -> ConfigStore {
		ConfigStore {
			directory: directory.to_path_buf(),
			config_guid: config_guid.to_string(),
			config_name: Mutex::new(config_name.to_string()),
			inner: Mutex::new(Inner::default()),
			warming: Mutex::new(()),
			unloading: Mutex::new(()),
			#[cfg(test)]
			fail_appends: std::sync::atomic::AtomicU32::new(0),
			#[cfg(test)]
			fail_after: std::sync::atomic::AtomicI64::new(-1),
		}
	}

	// ----- Saving on and off -----

	/// Turns saving to disk on or off for this store.
	///
	/// Off: what is written from now on is kept in memory.  The files on disk stay, and are still read.
	/// On: indexes the files on disk, and writes what is in memory to them.  What cannot be written stays in memory (and
	/// readable); [`ConfigStore::write_memory`] tries again.
	pub fn set_saving(&self, on: bool, now: i64) -> io::Result<()> {
		if on {
			if lock(&self.inner).in_memory {
				self.index(true);
			}
			self.write_memory(now)
		} else {
			let mut inner = lock(&self.inner);
			inner.in_memory = true;
			inner.appenders.clear();
			Ok(())
		}
	}

	/// Whether saving is on, but something is still only in memory (it could not be written).
	pub fn has_unsaved(&self) -> bool {
		let inner = lock(&self.inner);
		!inner.in_memory && (inner.catalog_unsaved.contains(&true) || inner.files.iter().any(|f| f.mem.is_some()))
	}

	/// Whether any data is only in memory.
	pub fn has_memory(&self) -> bool {
		lock(&self.inner).files.iter().any(|f| f.mem.as_ref().is_some_and(|m| !m.is_empty()))
	}

	/// The size of the data that is only in memory.
	pub fn memory_usage(&self) -> u64 {
		lock(&self.inner).files.iter().filter_map(|f| f.mem.as_ref()).map(|m| m.len()).sum()
	}

	/// Writes the files in memory to the disk, if saving is on.
	pub fn write_memory(&self, now: i64) -> io::Result<()> {
		let _one_at_a_time = lock(&self.unloading);
		loop {
			let next = {
				let inner = lock(&self.inner);
				if inner.in_memory {
					return Ok(());
				}
				inner.files.iter().find(|f| f.mem.is_some()).map(|f| (f.path.clone(), f.tier, f.period_t, Arc::clone(f.mem.as_ref().unwrap())))
			};
			let Some((path, tier, t, mem)) = next else { break };
			let frames = mem.frames();
			if !frames.is_empty() {
				// While both hold them, they count once (see "Coverage").
				self.append_to_disk(&mut lock(&self.inner), tier, t, &frames.iter().map(|f| f.1.as_ref()).collect::<Vec<_>>())?;
			}
			let mut inner = lock(&self.inner);
			if mem.count() == frames.len() {
				// Not emptied: a query may be reading it.
				inner.files.retain(|f| f.path != path);
			} else {
				// Saving was turned off again meanwhile, and more has been added.
				for (offset, _) in &frames {
					mem.remove(*offset);
				}
				if let Some(kept) = inner.files.iter_mut().find(|f| f.path == path).and_then(|f| f.frames.as_mut()) {
					kept.retain(|k| !frames.iter().any(|(offset, _)| *offset == k.offset));
				}
			}
			inner.files_moved();
			inner.coverage[tier as usize] = None;
			lock(&CACHE).forget(&path);
		}
		for tier in TIERS {
			let hosts: Vec<(HostDesc, i64)> = {
				let inner = lock(&self.inner);
				if inner.in_memory || !inner.catalog_unsaved[tier as usize] {
					continue;
				}
				inner.catalog.iter().map(|e| (e.desc.clone(), e.last_seen)).collect()
			};
			self.append_catalog_in(tier, now, &hosts)?;
			let mut inner = lock(&self.inner);
			// (If saving was turned off again meanwhile, the catalog went nowhere.)
			let unsaved = inner.in_memory;
			inner.catalog_unsaved[tier as usize] = unsaved;
		}
		Ok(())
	}

	pub fn set_config_name(&self, name: &str) {
		*lock(&self.config_name) = name.to_string();
	}

	/// Indexes the directory again (after another PingTracer instance wrote to it).  Files this store has open for
	/// appending are kept.
	pub fn refresh(&self) {
		self.index(false);
	}

	/// [`ConfigStore::refresh`], keeping the files in memory.  `saving`: also ends keeping data in memory.
	fn index(&self, saving: bool) {
		let mut entries: Vec<FileEntry> = Vec::new();
		if let Ok(rd) = std::fs::read_dir(&self.directory) {
			for e in rd.flatten() {
				let name = e.file_name().to_string_lossy().into_owned();
				if let Some((tier, t)) = Tier::parse_file_name(&name) {
					if let Some(m) = e.metadata().ok().filter(|m| m.is_file()) {
						entries.push(FileEntry { path: e.path(), tier, period_t: t, frames: None, size: m.len(), mem: None });
					}
				}
			}
		}
		entries.sort_by_key(|f| (f.tier, f.period_t));
		let mut catalog: Vec<CatalogEntry> = Vec::new();
		let mut tier_descs: [HashMap<HostId, (HostDesc, i64)>; 4] = Default::default();
		let mut events = Vec::new();
		let mut problems = Vec::new();
		for f in entries.iter_mut().filter(|f| f.tier != Tier::Raw) {
			match index_file(&f.path, f.tier) {
				Ok((frames, extra, damage)) => {
					if damage {
						problems.push(format!("{} is damaged in places; the damaged parts are skipped.", file_name(&f.path)));
					}
					f.frames = Some(frames);
					let file = File::open(&f.path).ok();
					for fi in extra {
						let Some(file) = &file else { break };
						let Ok(payload) = frame::read_frame(file, &fi) else { continue };
						match fi.header.kind {
							FRAME_CATALOG => {
								if let Ok(c) = Catalog::decode(&payload) {
									for (d, seen) in c.hosts {
										note_tier_desc(&mut tier_descs[f.tier as usize], &d, fi.header.from);
										merge_catalog(&mut catalog, d, seen, fi.header.from);
									}
								}
							}
							FRAME_EVENTS => {
								if let Ok(b) = EventBatch::decode(&payload, fi.header.from) {
									events.extend(stored_events(&b));
								}
							}
							_ => {}
						}
					}
				}
				Err(e) => problems.push(format!("Unable to read {}: {e}", file_name(&f.path))),
			}
		}
		events.sort_by_key(|e: &StoredEvent| e.time);
		events.dedup();
		let mut inner = lock(&self.inner);
		if inner.files.iter().any(|f| f.mem.is_some()) || inner.in_memory {
			entries.extend(inner.files.extract_if(.., |f| f.mem.is_some()));
			entries.sort_by_key(|f| (f.tier, f.period_t));
			for c in std::mem::take(&mut inner.catalog) {
				merge_catalog(&mut catalog, c.desc, c.last_seen, c.written);
			}
			events.append(&mut inner.events);
			events.sort_by_key(|e| e.time);
			let mut unique: Vec<StoredEvent> = Vec::with_capacity(events.len());
			for e in events {
				if !unique.iter().rev().take_while(|u| u.time == e.time).any(|u| *u == e) {
					unique.push(e);
				}
			}
			events = unique;
		}
		if saving {
			inner.in_memory = false;
		}
		inner.files = entries;
		inner.catalog = catalog;
		inner.tier_descs = tier_descs;
		inner.events = events;
		inner.resolved = Default::default();
		inner.coverage = Default::default();
		inner.problems = problems;
		lock(&CACHE).forget(&self.directory);
	}

	/// Problems found while indexing (each reported once).
	pub fn take_problems(&self) -> Vec<String> {
		std::mem::take(&mut lock(&self.inner).problems)
	}

	pub fn catalog(&self) -> Vec<CatalogEntry> {
		lock(&self.inner).catalog.clone()
	}

	/// Every slot's newest host, brought up to date from the data: its description and last-seen time from the newest
	/// frame that has data in the slot.  (Catalogs are written only when a description changes, so the data frames are
	/// what tell when a slot last had data, and which of its hosts that was.)  Frames are read newest first, each time span
	/// from its coarsest tier (one frame a day once rolled up), until every slot is found, but never frames that end
	/// before what the catalog already tells of a slot.  Ordered by slot.
	pub fn slots_seen(&self) -> Vec<CatalogEntry> {
		let mut best: BTreeMap<u32, CatalogEntry> = BTreeMap::new();
		for e in self.catalog().into_iter().filter(|e| e.desc.slot > 0) {
			match best.get(&e.desc.slot) {
				Some(b) if (b.last_seen, b.written) >= (e.last_seen, e.written) => {}
				_ => {
					best.insert(e.desc.slot, e);
				}
			}
		}
		let mut left: Vec<(u32, i64)> = best.iter().map(|(s, e)| (*s, e.last_seen)).collect();
		if left.is_empty() {
			return best.into_values().collect();
		}
		let frames: Vec<(FileRef, FrameInfo)> = {
			let mut inner = lock(&self.inner);
			let mut out = Vec::new();
			// Each tier answers only after the coarser ones end.
			let mut end = i64::MIN;
			for tier in [Tier::H1, Tier::M15, Tier::M1, Tier::Raw] {
				if tier == Tier::Raw {
					self.ensure_raw(&mut inner, end, i64::MAX);
				}
				let mut tier_end = end;
				for (fi, f) in resolved(&mut inner, tier).iter() {
					if f.header.from >= end {
						out.push((inner.files[*fi].file_ref(), *f));
						tier_end = tier_end.max(f.header.to);
					}
				}
				end = tier_end;
			}
			out.sort_by_key(|(_, f)| std::cmp::Reverse(f.header.to));
			out
		};
		let mut files: HashMap<PathBuf, Option<Source>> = HashMap::new();
		for (path, info) in frames {
			left.retain(|l| info.header.to > l.1);
			if left.is_empty() {
				break;
			}
			let Some(file) = files.entry(path.path.clone()).or_insert_with(|| path.open().ok()) else { continue };
			let Some(d) = self.decode(file_id(&path.path), file, &info) else { continue };
			let (hosts, ends): (&[HostDesc], Vec<(usize, i64)>) = match &d {
				Decoded::Raw(b) => (&b.hosts, b.series.iter().filter_map(|s| s.pings.last().map(|p| (s.host, p.time))).collect()),
				Decoded::Summary(b) => (
					&b.hosts,
					b.series.iter().filter_map(|s| s.buckets.last().map(|(i, _)| (s.host, b.span(*i, info.header.from, info.header.to).1))).collect(),
				),
			};
			// The newest host with data in each slot of the frame.
			let mut seen: HashMap<u32, (i64, usize)> = HashMap::new();
			for (h, t) in ends {
				let Some(desc) = hosts.get(h) else { continue };
				let e = seen.entry(desc.slot).or_insert((t, h));
				if t > e.0 {
					*e = (t, h);
				}
			}
			for (slot, (t, h)) in seen {
				if let Some(i) = left.iter().position(|l| l.0 == slot) {
					left.swap_remove(i);
					let desc = hosts[h].clone();
					let written = info.header.to;
					let entry = match best.get(&slot).filter(|b| b.desc.same(&desc)) {
						Some(b) => CatalogEntry { desc: b.desc.merged(&desc), last_seen: b.last_seen.max(t), written },
						None => CatalogEntry { desc, last_seen: t, written },
					};
					best.insert(slot, entry);
				}
			}
		}
		best.into_values().collect()
	}

	pub fn events(&self) -> Vec<StoredEvent> {
		lock(&self.inner).events.clone()
	}

	/// When the configuration was monitoring, as far as the summaries tell (merged; Unix ms).
	pub fn runs(&self) -> Intervals {
		let mut inner = lock(&self.inner);
		let mut all = Vec::new();
		for t in [Tier::M1, Tier::M15, Tier::H1] {
			all.extend(self.coverage_locked(&mut inner, t).iter().copied());
		}
		merge(all)
	}

	/// What a tier's frames cover (merged).  For full resolution, this reads the frame headers of every day file.
	pub fn coverage(&self, tier: Tier) -> Arc<Intervals> {
		let mut inner = lock(&self.inner);
		if tier == Tier::Raw {
			self.ensure_raw(&mut inner, i64::MIN, i64::MAX);
		}
		self.coverage_locked(&mut inner, tier)
	}

	fn coverage_locked(&self, inner: &mut Inner, tier: Tier) -> Arc<Intervals> {
		if let Some(c) = &inner.coverage[tier as usize] {
			return Arc::clone(c);
		}
		let frames = resolved(inner, tier);
		let c = Arc::new(merge(frames.iter().map(|(_, f)| (f.header.from, f.header.to)).collect()));
		inner.coverage[tier as usize] = Some(Arc::clone(&c));
		c
	}

	/// The latest time any tier covers (i64::MIN if none).
	pub fn coverage_end(&self) -> i64 {
		let mut inner = lock(&self.inner);
		let mut end = i64::MIN;
		for t in TIERS {
			if t == Tier::Raw {
				// The newest day file decides.
				let newest = inner.files.iter().enumerate().filter(|(_, f)| f.tier == Tier::Raw).max_by_key(|(_, f)| f.period_t).map(|(i, _)| i);
				if let Some(i) = newest {
					ensure_scanned(&mut inner, i);
				}
			}
			if let Some(l) = self.coverage_locked(&mut inner, t).last() {
				end = end.max(l.1);
			}
		}
		end
	}

	/// Scans the full-resolution files whose day overlaps [t0, t1).
	fn ensure_raw(&self, inner: &mut Inner, t0: i64, t1: i64) {
		let wanted: Vec<usize> = inner
			.files
			.iter()
			.enumerate()
			.filter(|(_, f)| f.tier == Tier::Raw && f.frames.is_none() && {
				let (s, e) = f.period();
				s < t1 && e > t0
			})
			.map(|(i, _)| i)
			.collect();
		for i in wanted {
			ensure_scanned(inner, i);
		}
	}

	fn decode(&self, fid: u32, file: &Source, info: &FrameInfo) -> Option<Decoded> {
		let key = cache_key(fid, info);
		if let Some(Cached::Frame(d)) = lock(&CACHE).get(&key) {
			return Some(d);
		}
		let payload = file.read_frame(info).ok()?;
		let d = match info.header.kind {
			FRAME_RAW => Decoded::Raw(Arc::new(RawBatch::decode(&payload, info.header.from).ok()?)),
			FRAME_SUMMARY => Decoded::Summary(Arc::new(SummaryBatch::decode(&payload, info.header.from).ok()?)),
			_ => return None,
		};
		lock(&CACHE).put(key, Cached::Frame(d.clone()));
		Some(d)
	}

	/// A summary frame's totals: from the cache, else decoded (without caching the whole frame, which would push out
	/// the totals of others).
	fn totals(&self, fid: u32, file: &Source, info: &FrameInfo) -> Option<Arc<FrameTotals>> {
		let mut key = cache_key(fid, info);
		key.5 = true;
		if let Some(Cached::Totals(t)) = lock(&CACHE).get(&key) {
			return Some(t);
		}
		let whole = lock(&CACHE).get(&cache_key(fid, info));
		let b = match whole {
			Some(Cached::Frame(Decoded::Summary(b))) => b,
			_ => Arc::new(SummaryBatch::decode(&file.read_frame(info).ok()?, info.header.from).ok()?),
		};
		let t = Arc::new(FrameTotals::of(&b, info.header.from, info.header.to));
		lock(&CACHE).put(key, Cached::Totals(Arc::clone(&t)));
		Some(t)
	}

	/// Decodes, on several threads, the summary frames of `files` that a query is about to read and the cache lacks:
	/// their totals where `use_totals` says so, else the whole frame (as many as the cache can hold).  Worth it only for
	/// many frames (years of daily frames, the first time).  One store warms one set at a time, so that queries of
	/// several hosts at once (each wanting the same frames) do not decode them each.
	fn warm(&self, files: &[(FileRef, Vec<FrameInfo>)], use_totals: &dyn Fn(&FrameInfo) -> bool) {
		const MIN_JOBS: usize = 64;
		let missing = || -> Vec<(u32, &FileRef, FrameInfo, bool)> {
			let cache = lock(&CACHE);
			let mut v = Vec::new();
			for (path, frames) in files {
				let fid = file_id(&path.path);
				for info in frames {
					let t = use_totals(info);
					let mut key = cache_key(fid, info);
					key.5 = t;
					if !cache.map.contains_key(&key) {
						v.push((fid, path, *info, t));
					}
				}
			}
			// Whole frames: no more than about half the cache.
			let mut whole = 0;
			v.retain(|j| j.3 || {
				whole += 1;
				whole <= 1000
			});
			v
		};
		if missing().len() < MIN_JOBS {
			return;
		}
		let _one_at_a_time = lock(&self.warming);
		let jobs = missing();
		if jobs.len() < MIN_JOBS {
			return;
		}
		let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8).min(jobs.len() / 32).max(1);
		let next = std::sync::atomic::AtomicUsize::new(0);
		std::thread::scope(|sc| {
			for _ in 0..threads {
				sc.spawn(|| {
					let mut open: HashMap<u32, Option<Source>> = HashMap::new();
					loop {
						let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
						let Some((fid, path, info, totals)) = jobs.get(i) else { break };
						let Some(file) = open.entry(*fid).or_insert_with(|| path.open().ok()) else { continue };
						if *totals {
							self.totals(*fid, file, info);
						} else {
							self.decode(*fid, file, info);
						}
					}
				});
			}
		});
	}

	/// Frames of a tier that overlap a set of intervals, grouped by file: (path, frames).
	fn frames_in(&self, tier: Tier, set: &[(i64, i64)]) -> Vec<(FileRef, Vec<FrameInfo>)> {
		let mut inner = lock(&self.inner);
		if tier == Tier::Raw {
			if let (Some(a), Some(b)) = (set.first(), set.last()) {
				self.ensure_raw(&mut inner, a.0, b.1);
			}
		}
		let frames = resolved(&mut inner, tier);
		let mut by_file: BTreeMap<usize, Vec<FrameInfo>> = BTreeMap::new();
		for (fi, f) in frames.iter() {
			let (s, e) = (f.header.from, f.header.to);
			if overlaps(set, s, e) {
				by_file.entry(*fi).or_default().push(*f);
			}
		}
		by_file.into_iter().map(|(i, v)| (inner.files[i].file_ref(), v)).collect()
	}

	/// Reads one slot's statistics, by row, for columns of `ms` starting at column `start_col`, from the data before `before`
	/// (the part the session holds in memory is not read).
	///
	/// The tiers are tried in the order of [`tier_preference`]; each answers for the time its frames cover that no tier
	/// before it answered for.  A ping, or a summary bucket no wider than a column, goes into the column holding it (its
	/// middle); a bucket wider than the columns goes into each column whose middle it holds.  Either only where that time
	/// is still unanswered.  A frame that cannot be read answers for nothing, so the next tier answers for its time.
	pub fn query(&self, slot: u32, start_col: i64, ms: i64, cols: usize, before: i64) -> DiskColumns {
		let mut out = DiskColumns::default();
		if ms <= 0 || cols == 0 {
			return out;
		}
		let t0 = start_col.saturating_mul(ms);
		let t1 = start_col.saturating_add(cols as i64).saturating_mul(ms).min(before);
		if t1 <= t0 {
			return out;
		}
		let mut ip_ids: HashMap<IpAddr, u32> = HashMap::new();
		// Address ids of [`ADDRS`] -> of `out`.
		let mut shared_ids: HashMap<u32, u32> = HashMap::new();
		let mut remaining: Intervals = vec![(t0, t1)];
		for &tier in tier_preference(ms) {
			if remaining.is_empty() {
				break;
			}
			let mut read: Intervals = Vec::new();
			// A summary frame that lies in one column, all of it unanswered: its totals are what its buckets would add to
			// that column.
			let use_totals = |info: &FrameInfo| {
				let (from, to) = (info.header.from, info.header.to);
				tier != Tier::Raw && tier.bucket_ms() <= ms && to > from && from.div_euclid(ms) == (to - 1).div_euclid(ms) && contains(&remaining, from, to)
			};
			let files = self.frames_in(tier, &remaining);
			if tier != Tier::Raw {
				self.warm(&files, &use_totals);
			}
			for (path, frames) in files {
				let Ok(file) = path.open() else { continue };
				let fid = file_id(&path.path);
				for info in frames {
					let (from, to) = (info.header.from, info.header.to);
					if use_totals(&info) {
						let Some(t) = self.totals(fid, &file, &info) else { continue };
						read.push((from, to));
						let c = from.div_euclid(ms) - start_col;
						if !(0..cols as i64).contains(&c) {
							continue;
						}
						for (_, ttl, st) in t.series.iter().filter(|s| s.0 == slot) {
							let mut st = *st;
							if st.addr != NO_ADDR {
								st.addr = *shared_ids.entry(st.addr).or_insert_with(|| {
									let a = lock(&ADDRS).entries[st.addr as usize].clone();
									*ip_ids.entry(a.ip).or_insert_with(|| {
										out.addrs.push(a);
										(out.addrs.len() - 1) as u32
									})
								});
							}
							out.hops.entry(*ttl).or_insert_with(|| vec![Stats::default(); cols])[c as usize].merge(&st);
						}
						continue;
					}
					let Some(d) = self.decode(fid, &file, &info) else { continue };
					read.push((info.header.from, info.header.to));
					match d {
						Decoded::Raw(b) => {
							if !b.hosts.iter().any(|h| h.slot == slot) {
								continue;
							}
							let map = map_addrs(&b.addrs, &mut ip_ids, &mut out.addrs);
							for s in b.series.iter().filter(|s| b.hosts[s.host].slot == slot) {
								let col = out.hops.entry(s.ttl).or_insert_with(|| vec![Stats::default(); cols]);
								for p in &s.pings {
									if p.time >= info.header.from && p.time < info.header.to && point_in(&remaining, p.time) {
										let c = (p.time.div_euclid(ms) - start_col) as usize;
										col[c].add(p.rtt, if p.addr == NO_ADDR { NO_ADDR } else { map[p.addr as usize] });
									}
								}
							}
						}
						Decoded::Summary(b) => {
							if !b.hosts.iter().any(|h| h.slot == slot) {
								continue;
							}
							let map = map_addrs(&b.addrs, &mut ip_ids, &mut out.addrs);
							for s in b.series.iter().filter(|s| b.hosts[s.host].slot == slot) {
								let col = out.hops.entry(s.ttl).or_insert_with(|| vec![Stats::default(); cols]);
								for (i, st) in &s.buckets {
									let (bs, be) = b.span(*i, info.header.from, info.header.to);
									if be <= bs {
										continue;
									}
									let mut st = *st;
									if st.addr != NO_ADDR {
										st.addr = map[st.addr as usize];
									}
									add_span(col, start_col, ms, bs, be, &st, &remaining);
								}
							}
						}
					}
				}
			}
			remaining = subtract(&remaining, &merge(read));
		}
		out.hops.retain(|_, v| v.iter().any(|s| !s.is_empty()));
		out
	}

	/// The pings (full resolution) or pings counted (summaries) of a tier's frames that lie within `set`.
	pub fn count_pings(&self, tier: Tier, set: &[(i64, i64)]) -> u64 {
		let mut n = 0u64;
		for (path, frames) in self.frames_in(tier, set) {
			let Ok(file) = path.open() else { continue };
			let fid = file_id(&path.path);
			for info in frames.iter().filter(|f| contains(set, f.header.from, f.header.to) || f.header.from == f.header.to) {
				let (from, to) = (info.header.from, info.header.to);
				n += match self.decode(fid, &file, info) {
					Some(Decoded::Raw(b)) => b.series.iter().map(|s| s.pings.iter().filter(|p| p.time >= from && p.time < to).count() as u64).sum::<u64>(),
					Some(Decoded::Summary(b)) => b
						.series
						.iter()
						.flat_map(|s| s.buckets.iter().filter(|(i, _)| {
							let (bs, be) = b.span(*i, from, to);
							be > bs
						}))
						.map(|(_, st)| st.n as u64)
						.sum::<u64>(),
					None => 0,
				};
			}
		}
		n
	}

	/// Every frame of the full-resolution files that overlaps [t0, t1), decoded (for opening a day and for repairs).
	pub fn read_raw(&self, t0: i64, t1: i64) -> Vec<(FrameInfo, Arc<RawBatch>)> {
		let mut out = Vec::new();
		for (path, frames) in self.frames_in(Tier::Raw, &[(t0, t1)]) {
			let Ok(file) = path.open() else { continue };
			let fid = file_id(&path.path);
			for info in frames {
				if let Some(Decoded::Raw(b)) = self.decode(fid, &file, &info) {
					out.push((info, b));
				}
			}
		}
		out
	}

	/// Decoded summary frames of a tier overlapping [t0, t1).  Frames that cannot be read are returned as None.
	fn read_summaries(&self, tier: Tier, t0: i64, t1: i64) -> Vec<(FrameInfo, Option<Arc<SummaryBatch>>)> {
		let mut out = Vec::new();
		for (path, frames) in self.frames_in(tier, &[(t0, t1)]) {
			let file = path.open().ok();
			for info in frames {
				let d = file.as_ref().and_then(|f| self.decode(file_id(&path.path), f, &info));
				out.push((info, match d {
					Some(Decoded::Summary(b)) => Some(b),
					_ => None,
				}));
			}
		}
		out
	}

	// ----- Writing -----

	/// Appends frames to the file of `tier` whose period contains `t`, making the file if needed.  Every frame must lie
	/// within that period.
	fn append(&self, tier: Tier, t: i64, frames: &[Vec<u8>]) -> io::Result<()> {
		let mut inner = lock(&self.inner);
		let frames: Vec<&[u8]> = frames.iter().map(|f| f.as_slice()).collect();
		if inner.in_memory { self.append_to_memory(&mut inner, tier, t, &frames) } else { self.append_to_disk(&mut inner, tier, t, &frames) }
	}

	/// [`ConfigStore::append`] to a file in memory.
	fn append_to_memory(&self, inner: &mut Inner, tier: Tier, t: i64, frames: &[&[u8]]) -> io::Result<()> {
		if frames.iter().all(|f| frame::parse_header(f).is_some_and(|h| h.kind == FRAME_CATALOG)) {
			inner.catalog_unsaved[tier as usize] = true;
			return Ok(());
		}
		let name = tier.file_name(t);
		let path = self.directory.join(MEMORY_FOLDER).join(&name);
		let i = match inner.files.iter().position(|f| f.path == path) {
			Some(i) => i,
			None => {
				let period_t = Tier::parse_file_name(&name).map_or(t, |x| x.1);
				inner.files.push(FileEntry { path: path.clone(), tier, period_t, frames: Some(Vec::new()), size: 0, mem: Some(Default::default()) });
				inner.files.sort_by_key(|f| (f.tier, f.period_t));
				inner.files_moved();
				inner.files.iter().position(|f| f.path == path).unwrap()
			}
		};
		let entry = &mut inner.files[i];
		for f in frames {
			if frame::parse_header(f).is_some_and(|h| h.kind == FRAME_CATALOG) {
				inner.catalog_unsaved[tier as usize] = true;
				continue;
			}
			let info = entry.mem.as_ref().unwrap().append(f)?;
			if matches!(info.header.kind, FRAME_RAW | FRAME_SUMMARY) {
				entry.frames.get_or_insert_with(Vec::new).push(info);
			}
		}
		inner.resolved[tier as usize] = None;
		inner.coverage[tier as usize] = None;
		Ok(())
	}

	/// [`ConfigStore::append`] to a file on disk.
	fn append_to_disk(&self, inner: &mut Inner, tier: Tier, t: i64, frames: &[&[u8]]) -> io::Result<()> {
		#[cfg(test)]
		#[allow(deprecated)] // fetch_update is try_update in newer Rust.
		{
			use std::sync::atomic::Ordering::SeqCst;
			if self.fail_appends.fetch_update(SeqCst, SeqCst, |n| n.checked_sub(1)).is_ok() {
				return Err(io::Error::other("Injected write failure."));
			}
			if self.fail_after.fetch_update(SeqCst, SeqCst, |n| (n > 0).then(|| n - 1)).is_err() && self.fail_after.load(SeqCst) == 0 {
				return Err(io::Error::other("Injected write failure."));
			}
		}
		let path = self.directory.join(tier.file_name(t));
		let (period_start, period_end) = tier.period(t);
		if !inner.appenders.contains_key(&path) {
			std::fs::create_dir_all(&self.directory)?;
			let info = FileInfo {
				config_guid: self.config_guid.clone(),
				config_name: lock(&self.config_name).clone(),
				bucket_ms: tier.bucket_ms(),
				writer: format!("PingTracer {}", env!("CARGO_PKG_VERSION")),
			};
			let mut first = vec![frame::encode_frame(FRAME_INFO, period_start, period_end, &info.encode(), None)];
			if tier != Tier::Raw && !inner.catalog.is_empty() {
				// A new summary file names every host, so it can be read without the older files.  As of the newest
				// catalog it repeats, so that catalogs written later win.
				let c = Catalog { hosts: inner.catalog.iter().map(|e| (e.desc.clone(), e.last_seen)).collect() };
				let at = inner.catalog.iter().map(|e| e.written).max().unwrap_or(i64::MIN);
				first.push(frame::encode_frame(FRAME_CATALOG, at, at, &c.encode(), Some(SUMMARY_QUALITY)));
			}
			let existed = path.exists();
			let opened = AppendFile::open(&path, tier.kind(), &first)?;
			if tier != Tier::Raw && (!existed || opened.moved_aside.is_some()) {
				// The new file holds the catalog's copy.
				let entries: Vec<(HostDesc, i64)> = inner.catalog.iter().map(|e| (e.desc.clone(), e.written)).collect();
				for (d, w) in entries {
					note_tier_desc(&mut inner.tier_descs[tier as usize], &d, w);
				}
			}
			if let Some(a) = &opened.moved_aside {
				inner.problems.push(format!("{} could not be read and was renamed to {}.", file_name(&path), file_name(a)));
			}
			if !opened.damaged.is_empty() {
				inner.problems.push(format!("{} was damaged in places; the damaged parts are skipped.", file_name(&path)));
			}
			let data: Vec<FrameInfo> = opened.frames.iter().filter(|f| matches!(f.header.kind, FRAME_RAW | FRAME_SUMMARY)).copied().collect();
			let size = opened.file.len();
			match inner.files.iter_mut().find(|f| f.path == path) {
				Some(f) => {
					f.frames = Some(data);
					f.size = size;
				}
				None => {
					inner.files.push(FileEntry { path: path.clone(), tier, period_t: t, frames: Some(data), size, mem: None });
					inner.files.sort_by_key(|f| (f.tier, f.period_t));
					inner.files_moved();
				}
			}
			inner.appenders.insert(path.clone(), opened.file);
			lock(&CACHE).forget(&path);
			inner.resolved[tier as usize] = None;
			inner.coverage[tier as usize] = None;
		}
		let appender = inner.appenders.get_mut(&path).unwrap();
		let infos = match appender.append_all(frames) {
			Ok(i) => i,
			Err(e) => {
				// Opened again (and checked) before the next append.
				inner.appenders.remove(&path);
				return Err(e);
			}
		};
		for info in infos {
			let h = info.header;
			debug_assert!(h.kind == FRAME_CATALOG || h.kind == FRAME_EVENTS || (h.from >= period_start && h.to <= period_end));
			let len = info.end();
			if let Some(fe) = inner.files.iter_mut().find(|fe| fe.path == path) {
				fe.size = len;
				if matches!(h.kind, FRAME_RAW | FRAME_SUMMARY) {
					fe.frames.get_or_insert_with(Vec::new).push(info);
				}
			}
			if matches!(h.kind, FRAME_RAW | FRAME_SUMMARY) {
				inner.resolved[tier as usize] = None;
				inner.coverage[tier as usize] = None;
			}
		}
		Ok(())
	}

	/// Closes the files open for appending: all, or those of periods that are over.
	pub fn close_files(&self, all: bool, now: i64) {
		let mut inner = lock(&self.inner);
		inner.appenders.retain(|p, _| {
			!all && Tier::parse_file_name(&file_name(p)).is_some_and(|(tier, t)| {
				let (s, e) = tier.period(t);
				s <= now && now < e
			})
		});
	}

	/// Appends data frames already encoded, all of one file's period (conversion of older data).
	pub fn append_encoded(&self, tier: Tier, from: i64, frames: &[Vec<u8>]) -> io::Result<()> {
		self.append(tier, from, frames)
	}

	pub fn append_raw(&self, from: i64, to: i64, batch: &RawBatch) -> io::Result<()> {
		let f = frame::encode_frame(FRAME_RAW, from, to, &batch.encode(from), Some(RAW_QUALITY));
		self.append(Tier::Raw, from, &[f])
	}

	pub fn append_summary(&self, tier: Tier, from: i64, to: i64, batch: &SummaryBatch) -> io::Result<()> {
		debug_assert_eq!(batch.bucket_ms, tier.bucket_ms());
		let f = frame::encode_frame(FRAME_SUMMARY, from, to, &batch.encode(from), Some(SUMMARY_QUALITY));
		self.append(tier, from, &[f])
	}

	/// Saves route events in the 1-minute file of `from`'s month (all events must be from that month).
	pub fn append_events(&self, from: i64, to: i64, batch: &EventBatch) -> io::Result<()> {
		let f = frame::encode_frame(FRAME_EVENTS, from, to, &batch.encode(from), Some(SUMMARY_QUALITY));
		self.append(Tier::M1, from, &[f])?;
		let mut inner = lock(&self.inner);
		inner.events.extend(stored_events(batch));
		inner.events.sort_by_key(|e| e.time);
		Ok(())
	}

	/// Saves host descriptions in the 1-minute file of `now`'s month, and in the store's catalog.
	pub fn append_catalog(&self, now: i64, hosts: &[(HostDesc, i64)]) -> io::Result<()> {
		self.append_catalog_in(Tier::M1, now, hosts)
	}

	/// Saves host descriptions as of `now` in the file of `tier` holding `now`.
	fn append_catalog_in(&self, tier: Tier, now: i64, hosts: &[(HostDesc, i64)]) -> io::Result<()> {
		if hosts.is_empty() {
			return Ok(());
		}
		let c = Catalog { hosts: hosts.to_vec() };
		let f = frame::encode_frame(FRAME_CATALOG, now, now, &c.encode(), Some(SUMMARY_QUALITY));
		// Into the catalog first: a file made by this append then lists them.
		{
			let mut inner = lock(&self.inner);
			for (d, seen) in hosts {
				note_tier_desc(&mut inner.tier_descs[tier as usize], d, now);
				merge_catalog(&mut inner.catalog, d.clone(), *seen, now);
			}
		}
		self.append(tier, now, &[f])
	}

	// ----- Rolling up -----

	/// Makes the 15-minute and 1-hour summaries of every UTC day that has been over for [`ROLLUP_DELAY_MS`] and has
	/// 1-minute summaries not yet rolled up.  A 1-minute frame that cannot be read is made again from the full-resolution
	/// data when that still exists.  Returns how many frames were written.
	pub fn rollup(&self, now: i64) -> io::Result<usize> {
		let mut written = 0;
		for tier in [Tier::M15, Tier::H1] {
			let done = self.coverage(tier);
			let m1: Vec<FrameInfo> = {
				let mut inner = lock(&self.inner);
				resolved(&mut inner, Tier::M1).iter().map(|(_, f)| *f).collect()
			};
			// Pieces: runs of contiguous 1-minute frames of one day that the tier does not cover yet.
			let mut pieces: Vec<(i64, i64)> = Vec::new();
			for f in m1.iter().filter(|f| f.header.to > f.header.from && !contains(&done, f.header.from, f.header.to)) {
				let (from, to) = (f.header.from, f.header.to);
				if utc_day(from).1 + ROLLUP_DELAY_MS > now {
					continue;
				}
				match pieces.last_mut() {
					Some(p) if p.1 == from && utc_day(p.0) == utc_day(from) => p.1 = to,
					_ => pieces.push((from, to)),
				}
			}
			for (from, to) in pieces {
				// Written even if empty (nothing was sent), as the frame also tells that the configuration was running.
				let batch = self.combine(tier.bucket_ms(), from, to);
				self.write_rolled_up(tier, from, to, &batch)?;
				written += 1;
			}
		}
		Ok(written)
	}

	/// Writes a piece of a day rolled up into `tier`.
	pub(crate) fn write_rolled_up(&self, tier: Tier, from: i64, to: i64, batch: &SummaryBatch) -> io::Result<()> {
		self.append_summary(tier, from, to, batch)?;
		// Hosts the tier's catalogs do not describe (yet, or as they are now), so that the tier can tell which hosts there
		// were after the 1-minute files are gone.  As of the piece's end: newer catalogs win.
		let mut seen: Vec<(HostDesc, i64)> = batch.hosts.iter().map(|h| (h.clone(), i64::MIN)).collect();
		for s in &batch.series {
			if let Some((i, _)) = s.buckets.last() {
				seen[s.host].1 = seen[s.host].1.max(batch.span(*i, from, to).1);
			}
		}
		{
			let inner = lock(&self.inner);
			let known = &inner.tier_descs[tier as usize];
			seen.retain(|(d, _)| !known.get(&d.id()).is_some_and(|(k, _)| k.covers(d)));
		}
		self.append_catalog_in(tier, to - 1, &seen)
	}

	/// The 1-minute summaries over [from, to) (falling back on full resolution for frames that cannot be read), combined
	/// into buckets of `bucket_ms`.
	fn combine(&self, bucket_ms: i64, from: i64, to: i64) -> SummaryBatch {
		let mut acc = Accumulator::default();
		for (info, b) in self.read_summaries(Tier::M1, from, to) {
			if info.header.from < from || info.header.to > to {
				continue;
			}
			match b {
				Some(b) => acc.add_summary(&b, info.header.from, info.header.to, bucket_ms),
				None => {
					for (ri, rb) in self.read_raw(info.header.from, info.header.to) {
						acc.add_raw_clipped(&rb, ri.header.from.max(info.header.from), ri.header.to.min(info.header.to), bucket_ms);
					}
				}
			}
		}
		acc.finish(bucket_ms)
	}

	/// Makes 1-minute summaries for full-resolution data that has none (after a crash between writing the two, or for a
	/// damaged 1-minute frame), for data since `since`.  Returns how many frames were written.
	pub fn recover_summaries(&self, since: i64) -> io::Result<usize> {
		let raw_cov = {
			let mut inner = lock(&self.inner);
			self.ensure_raw(&mut inner, since, i64::MAX);
			// Only the files since then are scanned, which is all that is needed.
			self.coverage_locked(&mut inner, Tier::Raw)
		};
		let m1_cov = self.coverage(Tier::M1);
		let missing = subtract(&intersect(&raw_cov, &[(since, i64::MAX)]), &m1_cov);
		let mut written = 0;
		for (s, e) in missing {
			// In windows aligned to the 1-minute frames.
			let mut a = s;
			while a < e {
				let b = ((a.div_euclid(M1_FRAME_MS) + 1) * M1_FRAME_MS).min(e);
				let mut acc = Accumulator::default();
				for (ri, rb) in self.read_raw(a, b) {
					acc.add_raw_clipped(&rb, ri.header.from.max(a), ri.header.to.min(b), Tier::M1.bucket_ms());
				}
				let batch = acc.finish(Tier::M1.bucket_ms());
				self.append_summary(Tier::M1, a, b, &batch)?;
				written += 1;
				a = b;
			}
		}
		Ok(written)
	}

	// ----- Retention -----

	/// Deletes full-resolution day files that end before `raw_cutoff`, and summary files past their tier's keeping time
	/// (1-minute files only once they are rolled up).  Returns the names of the files deleted, and the problems met.
	/// While saving is off, only data in memory is deleted; there, full resolution goes frame by frame, not by whole days.
	pub fn delete_old(&self, raw_cutoff: i64, now: i64) -> (Vec<String>, Vec<String>) {
		let (mut deleted, mut problems) = (Vec::new(), Vec::new());
		let m15 = self.coverage(Tier::M15);
		let h1 = self.coverage(Tier::H1);
		let victims: Vec<(PathBuf, Tier)> = {
			let mut inner = lock(&self.inner);
			let mut v = Vec::new();
			for i in 0..inner.files.len() {
				if let Some(mem) = inner.files[i].mem.clone().filter(|_| inner.files[i].tier == Tier::Raw) {
					let frames = inner.files[i].frames.get_or_insert_with(Vec::new);
					let before = frames.len();
					frames.retain(|f| {
						let keep = f.header.to > raw_cutoff;
						if !keep {
							mem.remove(f.offset);
						}
						keep
					});
					if frames.len() < before {
						inner.resolved[Tier::Raw as usize] = None;
						inner.coverage[Tier::Raw as usize] = None;
					}
				}
				let f = &inner.files[i];
				if inner.in_memory && f.mem.is_none() {
					continue;
				}
				let (_, end) = f.period();
				let old = match f.tier {
					Tier::Raw => end <= raw_cutoff,
					Tier::M1 => end + KEEP_1M_MS <= now,
					Tier::M15 => end + KEEP_15M_MS <= now,
					Tier::H1 => false,
				};
				if !old {
					continue;
				}
				if f.tier == Tier::M1 {
					ensure_scanned(&mut inner, i);
					let f = &inner.files[i];
					let rolled = f.frames.as_ref().is_some_and(|fr| fr.iter().all(|x| contains(&m15, x.header.from, x.header.to) && contains(&h1, x.header.from, x.header.to)));
					if !rolled {
						continue;
					}
				}
				v.push((inner.files[i].path.clone(), inner.files[i].tier));
			}
			v
		};
		for (path, tier) in victims {
			let mut inner = lock(&self.inner);
			inner.appenders.remove(&path);
			let in_memory = inner.files.iter().any(|f| f.path == path && f.mem.is_some());
			match if in_memory { Ok(()) } else { std::fs::remove_file(&path) } {
				Ok(()) => {
					if !in_memory {
						deleted.push(file_name(&path));
					}
					inner.files.retain(|f| f.path != path);
					inner.files_moved();
					inner.coverage[tier as usize] = None;
					if tier == Tier::M1 {
						// Its route events go with it.
						let (s, e) = tier.period(Tier::parse_file_name(&file_name(&path)).map_or(0, |x| x.1));
						inner.events.retain(|ev| ev.time < s || ev.time >= e);
					}
					lock(&CACHE).forget(&path);
				}
				Err(e) => problems.push(format!("Unable to delete old data file {}: {e}", file_name(&path))),
			}
		}
		(deleted, problems)
	}

	/// True if files were added or changed since they were indexed (another PingTracer instance ran the configuration).
	/// Never while saving is off: the files are not in use then.
	pub fn is_stale(&self) -> bool {
		let inner = lock(&self.inner);
		if inner.in_memory {
			return false;
		}
		let Ok(rd) = std::fs::read_dir(&self.directory) else { return false };
		for e in rd.flatten() {
			let name = e.file_name().to_string_lossy().into_owned();
			if Tier::parse_file_name(&name).is_none() {
				continue;
			}
			let Ok(m) = e.metadata() else { continue };
			match inner.files.iter().find(|f| f.path == e.path()) {
				Some(f) if f.size == m.len() || inner.appenders.contains_key(&f.path) => {}
				_ => return true,
			}
		}
		false
	}

	/// The full-resolution day files, oldest first: (path, day start, day end).
	#[cfg(test)]
	pub fn raw_files(&self) -> Vec<(PathBuf, i64, i64)> {
		let inner = lock(&self.inner);
		inner.files.iter().filter(|f| f.tier == Tier::Raw).map(|f| (f.path.clone(), f.period().0, f.period().1)).collect()
	}

	/// Tests: every frame of a tier the store reads (after resolving overlaps), with its content if it can be read.
	#[cfg(test)]
	pub fn frame_contents(&self, tier: Tier) -> Vec<(i64, i64, Option<String>)> {
		let mut out = Vec::new();
		for (path, frames) in self.frames_in(tier, &[(i64::MIN, i64::MAX)]) {
			let file = path.open().ok();
			for info in frames {
				let d = file.as_ref().and_then(|f| self.decode(file_id(&path.path), f, &info));
				out.push((info.header.from, info.header.to, d.map(|d| match d {
					Decoded::Raw(b) => format!("{b:?}"),
					Decoded::Summary(b) => format!("{b:?}"),
				})));
			}
		}
		out
	}

	/// The total size of the files on disk, and how many there are.
	pub fn disk_usage(&self) -> (u64, usize) {
		let inner = lock(&self.inner);
		let on_disk = || inner.files.iter().filter(|f| f.mem.is_none());
		(on_disk().filter_map(|f| std::fs::metadata(&f.path).ok()).map(|m| m.len()).sum(), on_disk().count())
	}
}

fn file_name(p: &Path) -> String {
	p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// Scans a file: (data frames, catalog and event frames, whether damage was found).
fn index_file(path: &Path, tier: Tier) -> io::Result<(Vec<FrameInfo>, Vec<FrameInfo>, bool)> {
	let file = File::open(path)?;
	let s = frame::scan_as(&file, false, Some(tier.kind()))?;
	if s.kind != Some(tier.kind()) {
		return Err(io::Error::new(io::ErrorKind::InvalidData, "Wrong kind of data file."));
	}
	let damaged = !s.damaged.is_empty();
	let (data, extra): (Vec<FrameInfo>, Vec<FrameInfo>) =
		s.frames.into_iter().filter(|f| f.header.kind != FRAME_INFO).partition(|f| matches!(f.header.kind, FRAME_RAW | FRAME_SUMMARY));
	Ok((data, extra, damaged))
}

fn ensure_scanned(inner: &mut Inner, i: usize) {
	if inner.files[i].frames.is_some() {
		return;
	}
	let (path, tier) = (inner.files[i].path.clone(), inner.files[i].tier);
	let frames = match index_file(&path, tier) {
		Ok((d, _, damaged)) => {
			if damaged {
				inner.problems.push(format!("{} is damaged in places; the damaged parts are skipped.", file_name(&path)));
			}
			d
		}
		Err(e) => {
			inner.problems.push(format!("Unable to read {}: {e}", file_name(&path)));
			Vec::new()
		}
	};
	inner.files[i].frames = Some(frames);
	inner.resolved[tier as usize] = None;
	inner.coverage[tier as usize] = None;
}

/// The frames of a tier with overlaps resolved (see "Coverage" in the module notes), ordered by start.
fn resolved(inner: &mut Inner, tier: Tier) -> Arc<Vec<(usize, FrameInfo)>> {
	if let Some(r) = &inner.resolved[tier as usize] {
		return Arc::clone(r);
	}
	let mut all: Vec<(usize, FrameInfo)> = Vec::new();
	for (i, f) in inner.files.iter().enumerate().filter(|(_, f)| f.tier == tier) {
		let Some(frames) = &f.frames else { continue };
		let (ps, pe) = f.period();
		for fr in frames {
			let h = &fr.header;
			// A frame must lie in its file's period and have a sensible range.
			if h.to < h.from || h.from < ps || h.to > pe {
				continue;
			}
			all.push((i, *fr));
		}
	}
	// Longest first among equal starts, so a containing frame is met before what it contains.
	all.sort_by(|a, b| a.1.header.from.cmp(&b.1.header.from).then(b.1.header.to.cmp(&a.1.header.to)).then(b.1.offset.cmp(&a.1.offset)));
	let mut out: Vec<(usize, FrameInfo)> = Vec::with_capacity(all.len());
	let mut covered_to = i64::MIN;
	for x in all {
		let (s, e) = (x.1.header.from, x.1.header.to);
		// Frames that overlap one already taken are ignored.  Sorting puts a frame that contains others (a retried write that
		// took in more data) before them, so it is the one taken.
		if s >= covered_to {
			covered_to = e;
			out.push(x);
		}
	}
	let r = Arc::new(out);
	inner.resolved[tier as usize] = Some(Arc::clone(&r));
	r
}

fn merge_catalog(catalog: &mut Vec<CatalogEntry>, desc: HostDesc, last_seen: i64, written: i64) {
	match catalog.iter_mut().find(|e| e.desc.same(&desc)) {
		Some(e) => {
			e.last_seen = e.last_seen.max(last_seen);
			if written >= e.written {
				e.desc = e.desc.merged(&desc);
				e.written = written;
			}
		}
		None => catalog.push(CatalogEntry { desc, last_seen, written }),
	}
}

/// Records that a tier's catalogs describe a host as `d` (as of `written`).
fn note_tier_desc(known: &mut HashMap<HostId, (HostDesc, i64)>, d: &HostDesc, written: i64) {
	match known.get_mut(&d.id()) {
		Some(e) => {
			e.0 = if written >= e.1 { e.0.merged(d) } else { d.merged(&e.0) };
			e.1 = e.1.max(written);
		}
		None => {
			known.insert(d.id(), (d.clone(), written));
		}
	}
}

fn stored_events(b: &EventBatch) -> Vec<StoredEvent> {
	b.events
		.iter()
		.filter_map(|e| {
			let h = b.hosts.get(e.host)?;
			let (ip, host_name, value) = if e.kind.has_address() {
				let a = b.addrs.get(e.value as usize)?;
				(Some(a.ip), a.host.clone(), 0)
			} else {
				(None, String::new(), e.value)
			};
			Some(StoredEvent {
				slot: h.slot,
				key: h.key.clone(),
				mode: h.mode,
				display_name: h.display_name.clone(),
				time: e.time,
				kind: e.kind,
				ttl: e.ttl,
				ip,
				host_name,
				value,
				initial: e.initial,
			})
		})
		.collect()
}

/// Maps a frame's address ids to a query's.
fn map_addrs(frame_addrs: &[AddrEntry], ids: &mut HashMap<IpAddr, u32>, out: &mut Vec<AddrEntry>) -> Vec<u32> {
	frame_addrs
		.iter()
		.map(|a| {
			*ids.entry(a.ip).or_insert_with(|| {
				out.push(a.clone());
				(out.len() - 1) as u32
			})
		})
		.collect()
}

/// True if `t` lies in one of the intervals.
pub fn point_in(set: &[(i64, i64)], t: i64) -> bool {
	let i = set.partition_point(|iv| iv.1 <= t);
	i < set.len() && set[i].0 <= t
}

/// Adds statistics that cover [s, e) to columns of `ms` starting at `start_col` (see [`ConfigStore::query`]), where the
/// time is in `open`.
fn add_span(cols: &mut [Stats], start_col: i64, ms: i64, s: i64, e: i64, st: &Stats, open: &[(i64, i64)]) {
	let n = cols.len() as i64;
	if e - s <= ms {
		let mid = s + (e - s) / 2;
		let c = mid.div_euclid(ms) - start_col;
		if (0..n).contains(&c) && point_in(open, mid) {
			cols[c as usize].merge(st);
		}
	} else {
		let c0 = (s.div_euclid(ms) - start_col).max(0);
		let c1 = ((e - 1).div_euclid(ms) - start_col).min(n - 1);
		for c in c0..=c1 {
			let mid = (start_col + c) * ms + ms / 2;
			if mid >= s && mid < e && point_in(open, mid) {
				cols[c as usize].merge(st);
			}
		}
	}
}

// ----- Building summaries -----

/// Combines pings or buckets into buckets, keyed by host (in its slot) and row, with addresses as IPs.
#[derive(Default)]
pub struct Accumulator {
	hosts: Vec<HostDesc>,
	/// (host, ttl) -> bucket index -> statistics (addresses as indexes into `addrs`).
	series: BTreeMap<(usize, u8), BTreeMap<i64, Stats>>,
	addrs: AddrTable,
}

impl Accumulator {
	/// Registers a host (its latest description wins) and returns its index for [`add_ping`](Self::add_ping).
	pub fn host(&mut self, d: &HostDesc) -> usize {
		match host_index(&self.hosts, d) {
			Some(i) => {
				if self.hosts[i] != *d {
					self.hosts[i] = d.clone();
				}
				i
			}
			None => {
				self.hosts.push(d.clone());
				self.hosts.len() - 1
			}
		}
	}

	pub fn add_summary(&mut self, b: &SummaryBatch, from: i64, to: i64, bucket_ms: i64) {
		let hosts: Vec<usize> = b.hosts.iter().map(|h| self.host(h)).collect();
		let addr_map: Vec<u32> = b.addrs.iter().map(|a| self.addrs.id(a.ip, Some(&a.host))).collect();
		for s in &b.series {
			let target = self.series.entry((hosts[s.host], s.ttl)).or_default();
			for (i, st) in &s.buckets {
				let (bs, be) = b.span(*i, from, to);
				if be <= bs {
					continue;
				}
				let mut st = *st;
				if st.addr != NO_ADDR {
					st.addr = addr_map[st.addr as usize];
				}
				target.entry(bs.div_euclid(bucket_ms)).or_default().merge(&st);
			}
		}
	}

	/// Adds the pings of a full-resolution frame sent in [from, to).
	pub fn add_raw_clipped(&mut self, b: &RawBatch, from: i64, to: i64, bucket_ms: i64) {
		let hosts: Vec<usize> = b.hosts.iter().map(|h| self.host(h)).collect();
		let addr_map: Vec<u32> = b.addrs.iter().map(|a| self.addrs.id(a.ip, Some(&a.host))).collect();
		for s in &b.series {
			let target = self.series.entry((hosts[s.host], s.ttl)).or_default();
			for p in s.pings.iter().filter(|p| p.time >= from && p.time < to) {
				target.entry(p.time.div_euclid(bucket_ms)).or_default().add(p.rtt, if p.addr == NO_ADDR { NO_ADDR } else { addr_map[p.addr as usize] });
			}
		}
	}

	/// Adds one ping of host `h` (from [`host`](Self::host)).
	pub fn add_ping(&mut self, h: usize, ttl: u8, time: i64, rtt: u16, addr: Option<(IpAddr, Option<&str>)>, bucket_ms: i64) {
		let a = addr.map_or(NO_ADDR, |(ip, name)| self.addrs.id(ip, name));
		self.series.entry((h, ttl)).or_default().entry(time.div_euclid(bucket_ms)).or_default().add(rtt, a);
	}

	/// The batch, with only the addresses it uses.
	pub fn finish(self, bucket_ms: i64) -> SummaryBatch {
		let mut used = AddrTable::default();
		let mut series = Vec::new();
		for ((host, ttl), buckets) in self.series {
			let buckets: Vec<(i64, Stats)> = buckets
				.into_iter()
				.filter(|(_, s)| !s.is_empty())
				.map(|(i, mut s)| {
					if s.addr != NO_ADDR {
						let a = &self.addrs.entries[s.addr as usize];
						s.addr = used.id(a.ip, Some(&a.host));
					}
					(i, s)
				})
				.collect();
			if !buckets.is_empty() {
				series.push(SummarySeries { host, ttl, buckets });
			}
		}
		SummaryBatch { bucket_ms, hosts: self.hosts, addrs: used.entries, series }
	}
}
