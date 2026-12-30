//! Tests of graph data kept in memory while saving is off, over long times: the full resolution gives way to 1-minute
//! summaries, those to 15-minute and 1-hour ones, and all of it can be saved at any time.  On a simulated clock, against
//! the all-in-memory reference of `tests.rs`: whatever a session answers must equal what its twin, which keeps every ping,
//! answers.

use super::config_data::{self, ConfigDataSet, LOCK_FILE_NAME, RunLock};
use super::convert::Hints;
use super::store::*;
use super::tests::*;
use super::writer::RunWriter;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

const GUID: &str = "test-guid";

fn no_log(_: String) {}

/// The data files under a folder: none may appear while saving is off.
fn data_files(dir: &Path) -> Vec<String> {
	files_in(dir).into_iter().filter(|n| n != LOCK_FILE_NAME).collect()
}

/// A configuration that is running, driven by hand as [`crate::ping_session::PingSession`] drives it.
struct Run {
	root: TempDir,
	set: Arc<ConfigDataSet>,
	writer: Option<Arc<RunWriter>>,
	_lock: Option<RunLock>,
	sims: Vec<Sim>,
	now: i64,
	/// The times between runs.
	pauses: Vec<(i64, i64)>,
	retention_ms: i64,
	last_retention: i64,
	/// How often the retention is applied.
	retention_every: i64,
	log: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Run {
	fn new(name: &str, saving: bool, start: i64, sims: Vec<Sim>, retention_ms: i64) -> Run {
		let root = TempDir::new(name);
		let set = Arc::new(ConfigDataSet::new(&root.0, GUID, "Test", saving).unwrap());
		for s in &sims {
			set.add(Arc::clone(&s.live));
		}
		let mut r = Run { root, set, writer: None, _lock: None, sims, now: start, pauses: Vec::new(), retention_ms, last_retention: start, retention_every: MIN, log: Default::default() };
		r.start();
		r
	}

	fn dir(&self) -> PathBuf {
		config_data::config_dir(&self.root.0, GUID)
	}

	fn start(&mut self) {
		self._lock = Some(self.set.try_acquire_run_lock().unwrap().expect("not running elsewhere"));
		self.set.begin_run(self.now);
		self.retain();
		let w = RunWriter::new_at(self.set.store(), 0, Arc::new(no_log), self.now);
		for s in &mut self.sims {
			s.next = self.now;
			w.add_session(&s.live);
		}
		self.writer = Some(w);
	}

	fn stop(&mut self) {
		self.writer.take().unwrap().close_at(self.now);
		// (Not `end_run`, which goes by the real clock.)
		self.set.cancel_run();
		self._lock = None;
	}

	fn save(&self, on: bool, have_run_lock: bool) -> std::io::Result<bool> {
		self.set.set_saving_at(on, have_run_lock, self.now)
	}

	/// Starts again after a pause.
	fn restart_after(&mut self, pause: i64) {
		self.pauses.push((self.now, self.now + pause));
		self.now += pause;
		self.start();
	}

	fn retain(&mut self) {
		let log = Arc::clone(&self.log);
		self.set.apply_retention(self.retention_ms, self.now, &move |m| log.lock().unwrap().push(m));
		self.last_retention = self.now;
	}

	/// Pings for `ms`, taking what was pinged every `flush_every`.
	fn go(&mut self, ms: i64, flush_every: i64) {
		let end = self.now + ms;
		while self.now < end {
			self.now = (self.now + flush_every).min(end);
			for s in &mut self.sims {
				s.feed_until(self.now);
			}
			self.writer.as_ref().unwrap().flush_at(self.now);
			if self.now - self.last_retention >= self.retention_every {
				self.retain();
			}
		}
	}

	/// The first time a tier has.
	fn tier_start(&self, tier: Tier) -> i64 {
		self.set.store().coverage(tier).first().map_or(i64::MAX, |c| c.0)
	}

	/// The times that a tier has everything of, `margin` away from times whose data was discarded.  (The columns there also
	/// hold pings that only wider summaries tell of.)
	fn complete(&self, tier: Tier, margin: i64) -> Intervals {
		let begin = self.sims[0].live.start_unix_ms;
		// Nor is what is not in the store yet missing.
		let mut all: Intervals = self.set.store().coverage(tier).to_vec();
		all.push((self.sims.iter().map(|s| s.live.lock().disk_floor_unix).min().unwrap().min(self.now), self.now));
		all.extend(&self.pauses);
		let merged = config_data::merge_intervals(all, 5000);
		merged.iter().map(|&(a, b)| (if a <= begin { a } else { a + margin }, if b >= self.now { b } else { b - margin })).filter(|i| i.0 < i.1).collect()
	}

	/// Compares every graph with its twin, at every width whose data is still kept: columns of seconds as far back as the
	/// full resolution goes, of minutes as far as the 1-minute summaries go, and so on.  Hours go back to the beginning.
	fn check(&self, what: &str) {
		self.check_since(i64::MIN, what);
	}

	/// [`Run::check`], from a time on.
	fn check_since(&self, since: i64, what: &str) {
		// Not rolled up yet, the last days have no quarter hours; the minutes stand in for them, which are complete there.
		let quarters = config_data::merge_intervals([self.complete(Tier::M15, 2 * HOUR), self.complete(Tier::M1, HOUR)].concat(), 0);
		let parts: [(&str, Intervals, &[i64]); 4] = [
			("seconds", self.complete(Tier::Raw, 2 * MIN), &[1000, 7000, 10_000]),
			("minutes", self.complete(Tier::M1, HOUR), &[MIN, 5 * MIN]),
			("quarter hours", quarters, &[15 * MIN]),
			("hours", vec![(self.sims[0].live.start_unix_ms, self.now)], &[HOUR, 4 * HOUR, 24 * HOUR]),
		];
		for (name, times, widths) in &parts {
			assert!(times.last().is_some_and(|t| t.1 == self.now), "{what}: {name}: {times:?}");
			for (a, b) in times.iter().map(|t| (t.0.max(since), t.1)).filter(|t| t.0 < t.1) {
				for sim in &self.sims {
					compare(sim, a, b, widths, &format!("{what}: {name}"));
				}
			}
		}
	}
}

/// Fifteen months with saving off, long enough for every kind of summary to take over from the one before it, and for all
/// but the hourly ones to be discarded.
#[test]
fn fifteen_months_in_memory() {
	let start = utc_ms(2025, 11, 20) + 7 * HOUR + 1234;
	let end = utc_ms(2027, 2, 12);
	let sims = vec![Sim::in_slot("a.example", 1, start, 5 * MIN, 3, 11), Sim::in_slot("b.example", 2, start, 7 * MIN, 1, 12)];
	let mut r = Run::new("months", false, start, sims, DAY_MS);
	r.retention_every = 6 * HOUR;
	let mut usage = Vec::new();
	let mut next_check = start + 5 * DAY_MS;
	while r.now < end {
		r.go(DAY_MS, HOUR);
		// Full resolution: a day of it, to the frame (not whole days, as on disk).
		let raw = r.now - r.tier_start(Tier::Raw);
		assert!(raw <= DAY_MS + 8 * HOUR, "{} h of full resolution", raw / HOUR);
		assert!(raw >= DAY_MS.min(r.now - start) - HOUR, "{} h of full resolution", raw / HOUR);
		// Summaries by the minute: 31 days, and the rest of a month.
		let m1 = r.now - r.tier_start(Tier::M1);
		assert!(m1 <= 63 * DAY_MS && m1 >= (31 * DAY_MS).min(r.now - start), "{} days by the minute", m1 / DAY_MS);
		// The sessions themselves hold only what is not in the store yet.
		for s in &r.sims {
			assert!(s.live.lock().hops().all(|h| h.count <= 4096 + 100));
		}
		usage.push(r.set.memory_usage());
		if r.now >= next_check {
			r.check(&format!("day {}", (r.now - start) / DAY_MS));
			next_check += 62 * DAY_MS;
		}
	}
	assert!(data_files(&r.dir()).is_empty(), "nothing is written: {:?}", files_in(&r.dir()));
	// The quarter hours of 2025 are gone, and the hours are not.
	assert!(r.tier_start(Tier::M15) >= utc_ms(2026, 1, 1));
	assert_eq!(r.tier_start(Tier::H1), start);
	r.check("at the end");
	// It does not go on growing: a year later, only the coarse summaries have added to it.
	let most = |d: std::ops::Range<usize>| *usage[d].iter().max().unwrap();
	assert!(most(380..440) < most(60..120) + 1_500_000, "{} then {}", most(60..120), most(380..440));
	assert!(most(0..usage.len()) < 6_000_000, "{}", most(0..usage.len()));

	// Stopped, it is all still there; saved, it is all on disk.
	r.stop();
	r.check("stopped");
	assert!(r.set.has_memory());
	assert!(r.save(true, false).unwrap());
	assert!(!r.set.has_memory());
	assert!(!data_files(&r.dir()).is_empty());
	r.check("saved");
	let loaded = load(&r);
	loaded.check("loaded");
}

/// The configuration's data as PingTracer loads it when it starts again, compared with the same twins.
fn load(r: &Run) -> Run {
	let set = Arc::new(ConfigDataSet::load(&r.root.0, GUID, "Test", &Hints::default(), &|m| panic!("{m}")).unwrap());
	let sims = r
		.sims
		.iter()
		.map(|s| {
			let live = set.slot(s.live.slot).expect("the slot is loaded");
			assert_eq!(live.lock().display_name, s.live.lock().display_name);
			let mut sim = Sim::in_slot("unused", s.live.slot, s.live.start_unix_ms, MIN, 1, 1);
			(sim.live, sim.twin) = (live, Arc::clone(&s.twin));
			sim
		})
		.collect();
	// (The folder stays the original's.)
	let root = TempDir::new("unused");
	Run { root, set, writer: None, _lock: None, sims, now: r.now, pauses: r.pauses.clone(), retention_ms: r.retention_ms, last_retention: r.now, retention_every: MIN, log: Default::default() }
}

/// Four days at the rate PingTracer really runs at: a ping a second, taken every minute, with the retention applied every
/// minute, stopping and starting.  A day of full resolution is there throughout, in little memory.
#[test]
fn four_days_at_full_rate() {
	let start = start_time();
	let mut r = Run::new("days", false, start, vec![Sim::new("a.example", start, 1000, 4, 21)], DAY_MS);
	for step in 0..8 {
		r.go(12 * HOUR, MIN);
		r.check(&format!("after {} hours", 12 * (step + 1)));
		if step % 3 == 1 {
			r.stop();
			r.check("stopped");
			assert!(r.set.has_memory());
			r.restart_after(47 * MIN);
		}
	}
	assert!(data_files(&r.dir()).is_empty());
	// Retention counts monitoring time, so the pauses do not count.
	let raw: i64 = r.set.store().coverage(Tier::Raw).iter().map(|c| c.1 - c.0).sum();
	assert!((DAY_MS - 2 * MIN..=DAY_MS + 2 * MIN).contains(&raw), "{raw}");
	// Four rows for a day: 345,600 pings, which would be 2.8 MB as records.
	let usage = r.set.memory_usage();
	assert!(usage < 1_400_000, "{usage}");
}

/// Saving is turned on and off over and over while running, stopped, and with the disk failing now and then.  Every graph is
/// right all along, and in the end everything is on disk.
#[test]
fn switching_between_memory_and_disk_1() {
	switching(1);
}

#[test]
fn switching_between_memory_and_disk_2() {
	switching(2);
}

#[test]
fn switching_between_memory_and_disk_3() {
	switching(3);
}

fn switching(seed: u64) {
	let start = start_time();
	let sims = vec![Sim::in_slot("a.example", 1, start, 5000, 3, 30 + seed), Sim::in_slot("b.example", 2, start, 9000, 2, 40 + seed)];
	let mut r = Run::new("switching", seed == 2, start, sims, 2 * DAY_MS);
	let mut rng = Rng(seed * 7919);
	let mut saving = seed == 2;
	let (mut failed, mut switched) = (0, 0);
	for step in 0..45 {
		r.go((1 + rng.below(240) as i64) * MIN, MIN);
		let files = data_files(&r.dir());
		let stop = rng.below(3) == 0;
		if stop {
			r.stop();
		}
		if rng.below(3) > 0 {
			saving = !saving;
			switched += 1;
			// Sometimes the disk is full just then.
			if saving && rng.below(2) == 0 {
				r.set.store().fail_after.store(rng.below(3) as i64, Ordering::SeqCst);
			}
			match r.save(saving, !stop) {
				Ok(changed) => assert!(changed),
				Err(_) => {
					failed += 1;
					assert!(r.set.has_memory() || r.set.store().has_unsaved(), "what could not be written is kept");
				}
			}
			r.check_since(r.now - 6 * HOUR, &format!("seed {seed}, step {step}, just switched to saving: {saving}"));
			r.set.store().fail_after.store(-1, Ordering::SeqCst);
		} else if !saving {
			assert_eq!(files, data_files(&r.dir()), "no files are made or deleted while saving is off");
		}
		if stop {
			r.restart_after(rng.below(90) as i64 * MIN);
		}
		if saving {
			// (With the disk working again.)
			r.retain();
			assert!(!r.set.has_memory() && !r.set.store().has_unsaved(), "saved when tried again");
		}
		if step % 9 == 8 {
			r.check(&format!("seed {seed}, step {step}"));
		}
	}
	assert!(failed > 2 && switched > 20, "{failed} {switched}");
	r.stop();
	let _ = r.save(true, false);
	r.check(&format!("seed {seed}, saved at the end"));
	let loaded = load(&r);
	loaded.check(&format!("seed {seed}, loaded"));
	// Nothing twice, and nothing missing.
	for (s, l) in r.sims.iter().zip(&loaded.sims) {
		assert_eq!(count_live(&l.live, start - DAY_MS, r.now + DAY_MS, HOUR), s.fed, "seed {seed}");
	}
}

/// What was kept in memory and saved in the end is what would have been saved all along: the same frames, hosts, addresses
/// and route events.
#[test]
fn memory_saved_later_equals_saved_all_along() {
	let start = start_time();
	let make = |name: &str, saving: bool| {
		let mut r = Run::new(name, saving, start, vec![Sim::in_slot("a.example", 1, start, 2000, 3, 51), Sim::in_slot("b.example", 2, start, 3000, 2, 52)], 30 * DAY_MS);
		r.retention_every = 10 * MIN;
		let ip = |n: u8| std::net::IpAddr::from([10, 99, 0, n]);
		for step in 0..9u8 {
			r.go(7 * HOUR, 5 * MIN);
			// Other hosts in the slots, now and then.
			let s = &r.sims[step as usize % 2].live;
			let key = format!("host{step}.example");
			assert!(s.set_occupant_at(&key, super::session::SessionMode::TraceRoute, &key, ip(step), true, r.now - start));
		}
		// (This one is recorded by the real clock; closing saves it all the same.)
		let s = Arc::clone(&r.sims[0].live);
		s.set_destination_ttl(&mut s.lock(), 3, true);
		r.stop();
		r
	};
	let (saved, memory) = std::thread::scope(|sc| {
		let a = sc.spawn(|| make("all-along", true));
		let b = make("later", false);
		(a.join().unwrap(), b)
	});
	assert!(data_files(&memory.dir()).is_empty());
	assert!(memory.save(true, false).unwrap());
	assert_eq!(data_files(&saved.dir()), data_files(&memory.dir()));
	let (a, b) = (ConfigStore::open(&saved.dir(), GUID, "Test"), ConfigStore::open(&memory.dir(), GUID, "Test"));
	for tier in TIERS {
		let (fa, fb) = (a.frame_contents(tier), b.frame_contents(tier));
		assert!(!fa.is_empty(), "{tier:?}");
		assert!(fa == fb, "{tier:?}: {} and {} frames", fa.len(), fb.len());
	}
	assert!(!a.events().is_empty());
	assert_eq!(a.events(), b.events());
	let hosts = |s: &ConfigStore| {
		let mut v: Vec<_> = s.catalog().into_iter().map(|c| (c.desc.slot, c.desc.key.clone(), c.desc.display_name.clone(), c.desc.dest_ttl, c.desc.replied.clone())).collect();
		v.sort();
		v
	};
	assert_eq!(hosts(&a), hosts(&b));
	assert!(hosts(&b).iter().any(|h| h.1 == "host8.example"));
	let slots = |s: &ConfigStore| {
		let mut v: Vec<_> = s.slots_seen().into_iter().map(|c| (c.desc.slot, c.desc.key.clone(), c.last_seen)).collect();
		v.sort();
		v
	};
	assert_eq!(slots(&a), slots(&b));
}

/// Data saved before saving was turned off stays on disk, whatever its age, and is there again when saving is turned on.
#[test]
fn files_are_left_alone_while_saving_is_off() {
	let start = start_time();
	let mut r = Run::new("left-alone", true, start, vec![Sim::new("a.example", start, 5000, 2, 61)], 2 * DAY_MS);
	r.go(3 * DAY_MS, 5 * MIN);
	r.stop();
	let before: Vec<(String, u64)> = files_with_sizes(&r.dir());
	assert!(before.iter().filter(|f| f.0.starts_with("raw-")).count() >= 2);
	r.save(false, false).unwrap();
	// A day's retention, for more than two months: the 1-minute file on disk is due for deletion by then, too.
	r.retention_ms = DAY_MS;
	r.retention_every = HOUR;
	r.start();
	r.go(70 * DAY_MS, HOUR);
	assert_eq!(files_with_sizes(&r.dir()), before);
	assert!(!r.set.is_stale(), "the files on disk are not in use, so nothing there makes the data stale");
	r.check("saving off, with older data on disk");
	r.save(true, true).unwrap();
	r.check("saving on again");
	r.stop();
	load(&r).check("loaded");
}

fn files_with_sizes(dir: &Path) -> Vec<(String, u64)> {
	data_files(dir).into_iter().map(|n| (n.clone(), std::fs::metadata(dir.join(&n)).unwrap().len())).collect()
}

/// A set that never loaded what an earlier session saved (PingTracer started with saving off) adds to it when saving is
/// turned on.
#[test]
fn earlier_files_are_added_to() {
	let start = start_time();
	let mut r = Run::new("earlier", true, start, vec![Sim::new("a.example", start, 5000, 2, 71)], 30 * DAY_MS);
	r.go(20 * HOUR, 5 * MIN);
	r.stop();
	// PingTracer starts again, with saving off: an empty set, whose session begins now.
	let mut set = ConfigDataSet::new(&r.root.0, GUID, "Test", false).unwrap();
	std::mem::swap(Arc::get_mut(&mut r.set).unwrap(), &mut set);
	drop(set);
	r.now += HOUR;
	let second = r.now;
	let first = std::mem::replace(&mut r.sims, vec![Sim::new("a.example", second, 5000, 2, 72)]).remove(0);
	r.set.add(Arc::clone(&r.sims[0].live));
	r.start();
	r.go(30 * HOUR, 5 * MIN);
	assert!(count_live(&r.sims[0].live, start, second - HOUR, HOUR) == 0, "nothing was loaded");
	r.save(true, true).unwrap();
	r.go(2 * HOUR, 5 * MIN);
	// (The earlier data is there too now, which the twin does not know: from the next day on, no column holds any.)
	r.check_since(second + 8 * HOUR, "saving on");
	assert!(count_live(&r.sims[0].live, start, second - HOUR, HOUR) > 0);
	r.stop();
	let set = ConfigDataSet::load(&r.root.0, GUID, "Test", &Hints::default(), &|m| panic!("{m}")).unwrap();
	assert_eq!(set.sessions().len(), 1);
	assert_eq!(count_live(&set.sessions()[0], start - DAY_MS, r.now + DAY_MS, HOUR), first.fed + r.sims[0].fed);
}

/// Another PingTracer instance runs the configuration: what is in memory stays there, rather than going into its files.
#[test]
fn nothing_is_written_while_another_instance_runs_it() {
	let start = start_time();
	let mut r = Run::new("elsewhere", false, start, vec![Sim::new("a.example", start, 5000, 2, 81)], DAY_MS);
	r.go(5 * HOUR, 5 * MIN);
	r.stop();
	let other = ConfigDataSet::new(&r.root.0, GUID, "Test", true).unwrap();
	let lock = other.try_acquire_run_lock().unwrap().unwrap();
	assert!(r.save(true, false).is_err());
	assert!(r.set.has_memory() && data_files(&r.dir()).is_empty());
	r.check("kept");
	drop(lock);
	// The next start holds the lock, and saves it.
	r.start();
	r.save(true, true).unwrap();
	assert!(!r.set.has_memory() && !data_files(&r.dir()).is_empty());
	r.check("saved");
}

/// A full disk is reported once, not every minute, and so is its recovery.
#[test]
fn failing_to_save_memory_is_logged_once() {
	let start = start_time();
	let mut r = Run::new("logged", false, start, vec![Sim::new("a.example", start, 5000, 2, 91)], DAY_MS);
	r.go(2 * HOUR, MIN);
	let store = r.set.store();
	store.fail_appends.store(100_000, Ordering::SeqCst);
	assert!(r.save(true, true).is_err());
	r.go(HOUR, MIN);
	r.check("the disk is full");
	assert_eq!(r.log.lock().unwrap().len(), 1, "{:?}", r.log.lock().unwrap());
	store.fail_appends.store(0, Ordering::SeqCst);
	r.go(5 * MIN, MIN);
	assert_eq!(r.log.lock().unwrap().len(), 2, "{:?}", r.log.lock().unwrap());
	assert!(!r.set.has_memory());
	r.check("the disk works again");
}

/// Graphs asked for at the very moment data moves between memory and disk (another thread) never miss any of it.
#[test]
fn queries_while_switching() {
	let start = start_time();
	let mut r = Run::new("queries", false, start, vec![Sim::new("a.example", start, 5000, 2, 101)], 30 * DAY_MS);
	r.go(28 * HOUR, 5 * MIN);
	let settled = (start + HOUR, (r.now - HOUR).div_euclid(HOUR) * HOUR);
	let live = Arc::clone(&r.sims[0].live);
	let widths = [10_000, MIN, 15 * MIN, HOUR];
	let query = |ms: i64| query_live(&live, settled.0.div_euclid(ms) + 1, ms, ((settled.1 - settled.0) / ms - 1) as usize);
	let want = widths.map(query);
	let (done, queries) = (AtomicBool::new(false), AtomicU64::new(0));
	std::thread::scope(|sc| {
		for _ in 0..2 {
			sc.spawn(|| {
				while !done.load(Ordering::SeqCst) {
					for (ms, want) in widths.iter().zip(&want) {
						if query(*ms) != *want {
							done.store(true, Ordering::SeqCst);
							panic!("columns of {ms} ms changed");
						}
						queries.fetch_add(1, Ordering::SeqCst);
					}
				}
			});
		}
		for i in 0..40 {
			if done.load(Ordering::SeqCst) {
				break;
			}
			r.save(i % 2 == 0, true).unwrap();
			r.go(20 * MIN, 5 * MIN);
		}
		done.store(true, Ordering::SeqCst);
	});
	assert!(queries.load(Ordering::SeqCst) > 20);
	r.check("after switching");
}

/// The storage readout counts the files once: not the run lock, nor the second path to them in the by-name folder.
#[test]
fn storage_usage_counts_data_files() {
	let start = start_time();
	let mut r = Run::new("usage", true, start, vec![Sim::new("a.example", start, 5000, 2, 111)], DAY_MS);
	assert_eq!(config_data::storage_usage(&r.root.0), (0, 0));
	r.go(2 * HOUR, 5 * MIN);
	let files = files_with_sizes(&r.dir());
	let want = (files.iter().map(|f| f.1).sum::<u64>(), files.len());
	assert!(want.0 > 1000);
	// While the files are open for writing, too.
	assert_eq!(config_data::storage_usage(&r.root.0), want);
	assert_eq!(config_data::storage_usage(&r.root.0.join("missing")), (0, 0));
	// A folder an older version left counts; others do not.
	for (folder, counted) in [("0f8fad5b-d9cb-469f-a165-70867728950e", true), ("by-name", false)] {
		std::fs::create_dir_all(r.root.0.join(folder)).unwrap();
		std::fs::write(r.root.0.join(folder).join("x.ptrc"), [0; 500]).unwrap();
		let extra = config_data::storage_usage(&r.root.0).0 - want.0;
		assert_eq!(extra, 500, "{folder}: {counted}");
	}
	r.stop();
}
