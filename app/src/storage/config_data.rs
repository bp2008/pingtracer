//! The graph data of one ping configuration: a session per graph slot, kept across runs, so that Stop followed by Start,
//! or closing and reopening PingTracer, continues the same graphs, whatever hosts the slots have.  The data is saved in the
//! configuration's data directory (`data/{configuration guid}/`) by a [`ConfigStore`] (format version 6; see
//! `docs/storage.md`); sessions hold only what is not saved yet, and read the rest from disk when the graphs ask for it.
//!
//! While saving is off, the store keeps in memory what it would write (see [`super::store`]); everything else works the same.
//!
//! **Retention** applies to the full-resolution data and is measured in monitoring time, not calendar time: the newest
//! `retention` worth of time during which the configuration was running is kept, however long ago that was.  Whole day
//! files are deleted once all of their data is older than the cutoff, only while the configuration runs (from Start on),
//! never when it is merely loaded.  Summaries are kept for fixed times (see [`super::store`]).

use super::convert::{self, Hints};
use super::migrate;
use super::records::{HOST_CONFIGURED, RouteEvent, RouteEventKind};
use super::session::{MonitoringSession, Occupant};
use super::store::{ConfigStore, Intervals, StoredEvent};
use super::writer::{LogFn, RunWriter};
use crate::clock;
use std::fs::{File, OpenOptions};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// Name of the lock file held while a configuration runs.
pub const LOCK_FILE_NAME: &str = "running.lock";
/// Breaks between runs shorter than this are not shown as gaps.
pub const MIN_GAP_MS: i64 = 5000;

struct Inner {
	sessions: Vec<Arc<MonitoringSession>>,
	current_run_start: Option<i64>,
	/// Takes the data of the run in progress to the store.
	writer: Option<Arc<RunWriter>>,
}

pub struct ConfigDataSet {
	pub config_guid: String,
	/// The configuration's data directory.
	pub directory: PathBuf,
	config_name: String,
	/// Opened by loading, or when a run starts.
	store: OnceLock<Arc<ConfigStore>>,
	/// Whether data is saved to disk, or only kept in memory.
	saving: AtomicBool,
	/// Writing what was in memory failed, and that was logged.
	unsaved_logged: AtomicBool,
	inner: Mutex<Inner>,
}

/// The folder, in the data directory, holding each configuration's data directory (named for its GUID).  Version
/// 3.0.0-a5 and earlier kept them in the data directory itself; [`move_into_by_guid`] moves them.
pub const BY_GUID_FOLDER: &str = "by-guid";

/// A configuration's data directory: `<data root>/by-guid/<guid>`.
pub fn config_dir(data_root: &Path, config_guid: &str) -> PathBuf {
	data_root.join(BY_GUID_FOLDER).join(config_guid)
}

/// True if `name` has the form of a GUID: hex digits in groups of 8, 4, 4, 4 and 12, separated by dashes.
pub fn looks_like_guid(name: &str) -> bool {
	let groups: Vec<&str> = name.split('-').collect();
	groups.len() == 5 && groups.iter().zip([8, 4, 4, 4, 12]).all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// Moves the data directories that version 3.0.0-a5 and earlier kept in the data directory itself (`<data root>/<guid>`)
/// into `by-guid`: each folder named like a GUID, or named for one of `known` (the configurations' GUIDs).  Call while
/// holding the data folder's instance lock, before the configurations' data is opened.  A folder that cannot be moved
/// now (a program has a file in it open) is moved when its configuration's data is next opened.
///
/// Returns the GUIDs of the folders left where they are because `by-guid` has one of the same name: an older version run
/// after the move made them.  Merging the two is not attempted; see [`delete_old_dir`].
pub fn move_into_by_guid(data_root: &Path, known: &[String], log: &dyn Fn(String)) -> Vec<String> {
	let Ok(entries) = std::fs::read_dir(data_root) else { return Vec::new() };
	let (mut moved, mut left) = (0, Vec::new());
	for e in entries.flatten() {
		// Not links: file_type does not follow them.
		if !e.file_type().is_ok_and(|t| t.is_dir()) {
			continue;
		}
		let Some(name) = e.file_name().to_str().map(str::to_string) else { continue };
		if !(looks_like_guid(&name) || known.iter().any(|k| *k == name)) {
			continue;
		}
		match move_old_dir(data_root, &name) {
			OldDir::Moved => moved += 1,
			OldDir::Duplicate => left.push(name),
			OldDir::Failed(m) => log(m),
			OldDir::None => {}
		}
	}
	if moved > 0 {
		log(format!("Moved {moved} configuration data directories into {}.", data_root.join(BY_GUID_FOLDER).display()));
	}
	left
}

/// What [`move_old_dir`] found.
#[derive(Debug, PartialEq)]
pub enum OldDir {
	/// Nothing at the old place.
	None,
	Moved,
	/// Left at the old place, because `by-guid` has a folder for the configuration already.
	Duplicate,
	/// Unable to move it: why.
	Failed(String),
}

/// The place version 3.0.0-a5 and earlier kept a configuration's data directory: `<data root>/<guid>`.
pub fn old_config_dir(data_root: &Path, config_guid: &str) -> PathBuf {
	data_root.join(config_guid)
}

/// How much storage the saved session data takes: (bytes, files), of every configuration, including those deleted from the
/// list and the folders an older version left (see [`move_into_by_guid`]).
pub fn storage_usage(data_root: &Path) -> (u64, usize) {
	// Not links: the "by-name" folder has a second path to everything.
	let folders = |dir: &Path| -> Vec<PathBuf> {
		let entries = std::fs::read_dir(dir).into_iter().flatten().flatten();
		entries.filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path()).collect()
	};
	let mut dirs = folders(&data_root.join(BY_GUID_FOLDER));
	dirs.extend(folders(data_root).into_iter().filter(|d| d.file_name().is_some_and(|n| looks_like_guid(&n.to_string_lossy()))));
	let mut total = (0, 0);
	while let Some(d) = dirs.pop() {
		dirs.extend(folders(&d));
		for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
			if e.file_name() == LOCK_FILE_NAME {
				continue;
			}
			// Asked of the file itself: Windows updates the size in a directory listing only when a file is closed.
			if let Ok(m) = std::fs::symlink_metadata(e.path()).map_err(|_| ()).and_then(|m| if m.is_file() { Ok(m) } else { Err(()) }) {
				total.0 += m.len();
				total.1 += 1;
			}
		}
	}
	total
}

/// Moves a configuration's data directory from where 3.0.0-a5 and earlier kept it into `by-guid`, if it is there.
pub fn move_old_dir(data_root: &Path, config_guid: &str) -> OldDir {
	let from = old_config_dir(data_root, config_guid);
	let special = [BY_GUID_FOLDER, super::name_links::FOLDER_NAME].iter().any(|f| config_guid.eq_ignore_ascii_case(f));
	if !is_valid_guid(config_guid) || special || !std::fs::symlink_metadata(&from).is_ok_and(|m| m.is_dir()) {
		return OldDir::None;
	}
	let to = config_dir(data_root, config_guid);
	if to.exists() {
		return OldDir::Duplicate;
	}
	match std::fs::create_dir_all(data_root.join(BY_GUID_FOLDER)).and_then(|_| std::fs::rename(&from, &to)) {
		Ok(()) => OldDir::Moved,
		Err(e) => OldDir::Failed(format!("Unable to move {} to {}: {e}", from.display(), to.display())),
	}
}

/// Deletes a data directory an older version left at the old place (see [`move_into_by_guid`]).  Ok(false) (and nothing
/// deleted) if a PingTracer is running the configuration from it.
pub fn delete_old_dir(data_root: &Path, config_guid: &str) -> std::io::Result<bool> {
	if !is_valid_guid(config_guid) {
		return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid configuration id."));
	}
	delete_dir(&old_config_dir(data_root, config_guid))
}

/// True if `guid` is safe to use as a directory name.
pub fn is_valid_guid(guid: &str) -> bool {
	!guid.trim().is_empty() && !guid.contains("..") && !guid.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

impl ConfigDataSet {
	/// An empty data set (nothing read from disk).  `saving`: whether what is added to it is saved to disk.
	pub fn new(data_root: &Path, config_guid: &str, config_name: &str, saving: bool) -> Result<ConfigDataSet, String> {
		if !is_valid_guid(config_guid) {
			return Err("Invalid configuration id.".into());
		}
		// Where an older version left it, if moving it at startup failed.
		if let OldDir::Failed(m) = move_old_dir(data_root, config_guid) {
			crate::logger::info(m);
		}
		Ok(ConfigDataSet {
			config_guid: config_guid.to_string(),
			directory: config_dir(data_root, config_guid),
			config_name: config_name.to_string(),
			store: OnceLock::new(),
			saving: AtomicBool::new(saving),
			unsaved_logged: AtomicBool::new(false),
			inner: Mutex::new(Inner { sessions: Vec::new(), current_run_start: None, writer: None }),
		})
	}

	/// The saved data (opened, and the directory indexed, when first needed), or while saving is off, what is kept in memory.
	pub fn store(&self) -> Arc<ConfigStore> {
		Arc::clone(self.store.get_or_init(|| {
			let open = if self.saving.load(Ordering::SeqCst) { ConfigStore::open } else { ConfigStore::in_memory };
			Arc::new(open(&self.directory, &self.config_guid, &self.config_name))
		}))
	}

	/// Whether any of the data is only in memory, and would be lost by unloading it.
	pub fn has_memory(&self) -> bool {
		self.store.get().is_some_and(|s| s.has_memory())
	}

	/// How much memory the data takes (bytes, about).
	pub fn memory_usage(&self) -> u64 {
		let sessions: u64 = self.sessions().iter().map(|s| s.lock().hops().map(|h| h.count.max(0) as u64 * 8).sum::<u64>()).sum();
		sessions + self.store.get().map_or(0, |s| s.memory_usage())
	}

	/// Turns saving to disk on or off, whether or not the configuration is running.  Turning it on saves what was kept in
	/// memory; what cannot be written stays in memory, and [`ConfigDataSet::apply_retention`] tries again.  `have_run_lock`:
	/// the caller holds the run lock (else it is taken while writing).  Returns whether this changed anything.  Blocks.
	pub fn set_saving(&self, on: bool, have_run_lock: bool) -> std::io::Result<bool> {
		self.set_saving_at(on, have_run_lock, clock::now_unix_ms())
	}

	pub fn set_saving_at(&self, on: bool, have_run_lock: bool, now: i64) -> std::io::Result<bool> {
		let changed = self.saving.swap(on, Ordering::SeqCst) != on;
		let store = self.store();
		let _lock = if on && !have_run_lock && store.has_memory() {
			match self.try_acquire_run_lock()? {
				Some(l) => Some(l),
				None => return Err(std::io::Error::other("another PingTracer instance is running it")),
			}
		} else {
			None
		};
		let result = store.set_saving(on, now);
		if lock(&self.inner).writer.is_none() {
			store.close_files(true, now);
		}
		if changed && on {
			let runs = self.runs(now);
			let inner = lock(&self.inner);
			for s in &inner.sessions {
				push_history(&inner, &runs, s);
			}
		}
		result.map(|_| changed)
	}

	/// The sessions, by slot.
	pub fn sessions(&self) -> Vec<Arc<MonitoringSession>> {
		lock(&self.inner).sessions.clone()
	}

	/// The session of a slot.
	pub fn slot(&self, slot: u32) -> Option<Arc<MonitoringSession>> {
		lock(&self.inner).sessions.iter().find(|s| s.slot == slot).cloned()
	}

	pub fn add(&self, session: Arc<MonitoringSession>) {
		let runs = self.runs(clock::now_unix_ms());
		let mut inner = lock(&self.inner);
		let i = inner.sessions.partition_point(|s| s.slot <= session.slot);
		inner.sessions.insert(i, Arc::clone(&session));
		push_history(&inner, &runs, &session);
	}

	/// Opens the saved data: a session for every slot that ever had data.  Data saved in an older format (version 4 or 5)
	/// is converted first (`hints` says what the configuration is now, for assigning slots to older data), unless the
	/// configuration is running in another PingTracer instance.  Nothing is deleted (but converted files).
	pub fn load(data_root: &Path, config_guid: &str, config_name: &str, hints: &Hints, log: &dyn Fn(String)) -> Result<ConfigDataSet, String> {
		let set = ConfigDataSet::new(data_root, config_guid, config_name, true)?;
		let now = clock::now_unix_ms();
		let v4 = set.directory.is_dir() && !migrate::v4_segments(&set.directory, config_guid).is_empty();
		let v5 = set.directory.is_dir() && !convert::v5_files(&set.directory).is_empty();
		if v4 || v5 {
			match try_acquire_run_lock(&set.directory) {
				Ok(Some(_lock)) => {
					// To the log file as well as the window: a service has no window, and a conversion takes a while.
					let both = |m: String| {
						crate::logger::info(&m);
						log(m);
					};
					let log = &both;
					let store = set.store();
					if v5 {
						let started = std::time::Instant::now();
						log(format!("Converting the saved data of {config_name} to the new format."));
						match convert::convert_v5(&set.directory, &store, hints, now, log) {
							Ok(r) => log(format!(
								"Converted the saved data of {config_name} to the new format: {} pings from {} files in {:.1} s.",
								r.pings,
								r.files,
								started.elapsed().as_secs_f64()
							)),
							Err(e) => log(format!("Unable to convert the saved data of {config_name} (the old files are kept and shown no more until it succeeds): {e}")),
						}
					}
					if v4 {
						let started = std::time::Instant::now();
						log(format!("Converting the saved data of {config_name} to the new format."));
						let r = migrate::migrate(&set.directory, config_guid, &store, hints, now, log);
						log(format!(
							"Converted the saved data of {config_name} to the new format: {} pings of {} days from {} files in {:.1} s.{}",
							r.pings,
							r.days,
							r.files,
							started.elapsed().as_secs_f64(),
							if r.failed_days > 0 { format!(" {} days could not be converted; their old files are kept.", r.failed_days) } else { String::new() }
						));
					}
					if let Err(e) = store.rollup(now) {
						log(format!("Unable to summarize the converted data: {e}"));
					}
					store.close_files(true, now);
				}
				Ok(None) => log(format!("The saved data of {config_name} is in an old format and is not shown while another PingTracer instance runs it.")),
				Err(e) => log(format!("Unable to convert the saved data of {config_name}: {e}")),
			}
		}
		if !set.directory.is_dir() {
			return Ok(set);
		}
		let store = set.store();
		for p in store.take_problems() {
			log(p);
		}
		let runs = store.runs();
		let origin = runs.first().map_or(now, |r| r.0);
		let events = store.events();
		let catalog = store.catalog();
		let mut sessions = Vec::new();
		for c in store.slots_seen() {
			let d = &c.desc;
			let target = d.targets.last().copied().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
			let session = MonitoringSession::new(target, &d.display_name, d.mode, d.interval_ms, d.timeout_ms, origin, false, Some(&d.key), d.slot);
			session.attach_disk(&store);
			session.load_descriptor(d, c.last_seen);
			let mut occupants = Vec::new();
			for e in events.iter().filter(|e| e.slot == d.slot) {
				load_event(&session, e);
				// (A conversion that was interrupted and done again may have saved a change twice.)
				if e.kind == RouteEventKind::Host && occupants.last().is_none_or(|o: &Occupant| o.key != e.key || o.mode != e.mode) {
					occupants.push(Occupant {
						since_unix_ms: e.time,
						key: e.key.clone(),
						mode: e.mode,
						display_name: e.display_name.clone(),
						configured: e.value & HOST_CONFIGURED != 0,
					});
				}
			}
			if let Some(first) = occupants.first() {
				// The host before the first change: of the slot's hosts, the one whose data ended last before it.
				let before = catalog
					.iter()
					.filter(|c| c.desc.slot == d.slot && !(c.desc.key == first.key && c.desc.mode == first.mode))
					.max_by_key(|c| (c.last_seen <= first.since_unix_ms + 60_000, if c.last_seen <= first.since_unix_ms + 60_000 { c.last_seen } else { -c.last_seen }));
				if let Some(c) = before {
					let o = Occupant { since_unix_ms: origin, key: c.desc.key.clone(), mode: c.desc.mode, display_name: c.desc.display_name.clone(), configured: false };
					occupants.insert(0, o);
				}
				session.set_occupants(occupants);
			}
			// Where the events end with a change of host, the newest description tells its route.
			if d.mode != super::session::SessionMode::Direct && session.lock().destination_ttl == 0 {
				session.load_destination_ttl(d.dest_ttl);
			}
			session.set_disk_floor(i64::MAX);
			sessions.push(session);
		}
		{
			let mut inner = lock(&set.inner);
			inner.sessions = sessions;
			for s in &inner.sessions {
				push_history(&inner, &runs, s);
			}
		}
		Ok(set)
	}

	/// True if another PingTracer instance ran the configuration since it was loaded.
	pub fn is_stale(&self) -> bool {
		self.store.get().is_some_and(|s| s.is_stale())
	}

	/// When the configuration was monitoring (merged, Unix ms), including the run in progress.
	fn runs(&self, now: i64) -> Intervals {
		let mut all = self.store.get().map(|s| s.runs()).unwrap_or_default();
		if let Some(start) = lock(&self.inner).current_run_start {
			all.push((start, start.max(now)));
		}
		merge_intervals(all, 0)
	}

	/// Records that a run is starting.
	pub fn begin_run(&self, now_unix_ms: i64) {
		lock(&self.inner).current_run_start = Some(now_unix_ms);
	}

	/// Records that the run ended.
	pub fn end_run(&self, _end_unix_ms: i64) {
		let now = clock::now_unix_ms();
		let runs = self.runs(now);
		let mut inner = lock(&self.inner);
		inner.current_run_start = None;
		for s in &inner.sessions {
			push_history(&inner, &runs, s);
		}
	}

	/// Forgets a run that failed to start.
	pub fn cancel_run(&self) {
		lock(&self.inner).current_run_start = None;
	}

	// ----- Saving -----

	/// The writer taking the run's data to the store, made if needed (with the run lock held).
	pub fn writer(&self, flush_interval_seconds: i32, log: LogFn) -> Arc<RunWriter> {
		let mut inner = lock(&self.inner);
		if let Some(w) = &inner.writer {
			return Arc::clone(w);
		}
		let store = self.store();
		// After a crash, the full-resolution data written after the last summaries.
		match store.recover_summaries(clock::now_unix_ms() - super::store::KEEP_1M_MS) {
			Ok(0) => {}
			Ok(n) => log(format!("Made {n} missing summaries from the saved data.")),
			Err(e) => log(format!("Unable to make missing summaries: {e}")),
		}
		for p in store.take_problems() {
			log(p);
		}
		let w = RunWriter::new(store, flush_interval_seconds, log);
		inner.writer = Some(Arc::clone(&w));
		w
	}

	pub fn current_writer(&self) -> Option<Arc<RunWriter>> {
		lock(&self.inner).writer.clone()
	}

	/// Stops the writer, if any, once the monitors have stopped.  Blocks.
	pub fn close_writer(&self) {
		let w = lock(&self.inner).writer.take();
		if let Some(w) = w {
			w.close();
		}
	}

	/// Applies the retention: rolls up summaries, and deletes what is past its keeping time (while saving is off, only from
	/// memory).  Returns the number of files deleted.  Call with the run lock held.
	pub fn apply_retention(&self, retention_ms: i64, now_unix_ms: i64, log: &dyn Fn(String)) -> usize {
		let runs = self.runs(now_unix_ms);
		// Recomputed every time (not only advanced), so that raising the retention while running stops deleting files.
		let cutoff = compute_cutoff(&runs, retention_ms);
		let store = self.store();
		if store.has_unsaved() {
			match store.write_memory(now_unix_ms) {
				Ok(()) => {
					if self.unsaved_logged.swap(false, Ordering::SeqCst) {
						log("Saved the graph data that was kept in memory.".into());
					}
				}
				Err(e) => {
					if !self.unsaved_logged.swap(true, Ordering::SeqCst) {
						log(format!("Unable to save the graph data that was kept in memory (it stays in memory, and saving it is tried again every minute): {e}"));
					}
				}
			}
		}
		if let Err(e) = store.rollup(now_unix_ms) {
			log(format!("Unable to summarize graph data: {e}"));
		}
		let (files, problems) = store.delete_old(cutoff, now_unix_ms);
		let deleted = files.len();
		for p in problems.into_iter().chain(store.take_problems()) {
			log(p);
		}
		let list = self.sessions();
		for s in &list {
			s.prune_before_unix(cutoff);
		}
		let runs = self.runs(now_unix_ms);
		let inner = lock(&self.inner);
		for s in &list {
			push_history(&inner, &runs, s);
		}
		deleted
	}

	/// Takes the run lock, or returns None if another PingTracer instance holds it.
	pub fn try_acquire_run_lock(&self) -> std::io::Result<Option<RunLock>> {
		try_acquire_run_lock(&self.directory)
	}
}

/// Gives a loaded session a route event read from disk.
fn load_event(s: &MonitoringSession, e: &StoredEvent) {
	let value = match e.ip {
		Some(ip) => {
			let id = s.load_address(ip);
			if !e.host_name.is_empty() {
				s.load_hostname(id, &e.host_name);
			}
			id as u32
		}
		None => e.value,
	};
	s.load_route_event(RouteEvent { time_ms: e.time - s.start_unix_ms, kind: e.kind, ttl: e.ttl, value, initial: e.initial });
}

/// Gives a session its data start and the gaps between runs.
fn push_history(inner: &Inner, runs: &[(i64, i64)], s: &MonitoringSession) {
	let interval = s.lock().interval_ms as i64;
	let tolerance = MIN_GAP_MS.max(2 * interval);
	let merged = merge_intervals(runs.to_vec(), tolerance);
	let gaps: Vec<(i64, i64)> = merged.windows(2).map(|w| (w[0].1, w[1].0)).collect();
	let data_start = match (merged.first(), inner.current_run_start) {
		(Some(f), _) => f.0,
		(None, Some(start)) => start,
		(None, None) => s.start_unix_ms,
	};
	s.set_history(data_start.max(s.start_unix_ms), gaps);
}

/// Sorts intervals and merges those that overlap or are separated by at most `tolerance`.
pub fn merge_intervals(mut intervals: Vec<(i64, i64)>, tolerance: i64) -> Vec<(i64, i64)> {
	for i in intervals.iter_mut() {
		i.1 = i.1.max(i.0);
	}
	intervals.sort_by_key(|i| i.0);
	let mut merged: Vec<(i64, i64)> = Vec::new();
	for (s, e) in intervals {
		match merged.last_mut() {
			Some(last) if s <= last.1 + tolerance => last.1 = last.1.max(e),
			_ => merged.push((s, e)),
		}
	}
	merged
}

/// The time after which the newest `retention_ms` of monitoring time lies, given merged, ascending monitoring periods;
/// i64::MIN if all of them fit.
pub fn compute_cutoff(merged: &[(i64, i64)], retention_ms: i64) -> i64 {
	if retention_ms <= 0 {
		return i64::MIN;
	}
	let mut remaining = retention_ms;
	for &(s, e) in merged.iter().rev() {
		let len = e - s;
		if len >= remaining {
			return e - remaining;
		}
		remaining -= len;
	}
	i64::MIN
}

/// Exclusive ownership of a configuration's data while it runs, held as a lock file that no other process can open (on
/// Windows) or lock (elsewhere), compatible with the .NET build.  The operating system releases it if PingTracer exits or
/// crashes.  Dropping it releases the lock.
pub struct RunLock {
	_file: File,
}

/// Opens a lock file exclusively.  Ok(None) if another process holds it.
pub fn open_exclusive(path: &Path, delete_on_close: bool) -> std::io::Result<Option<File>> {
	let mut opts = OpenOptions::new();
	opts.read(true).write(true).create(true);
	#[cfg(windows)]
	{
		use std::os::windows::fs::OpenOptionsExt;
		// No sharing: like .NET's FileShare.None, so the .NET build and this one exclude each other.
		opts.share_mode(0);
		if delete_on_close {
			const DELETE: u32 = 0x0001_0000;
			const GENERIC_READ: u32 = 0x8000_0000;
			const GENERIC_WRITE: u32 = 0x4000_0000;
			const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
			opts.access_mode(GENERIC_READ | GENERIC_WRITE | DELETE).custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
		}
		match opts.open(path) {
			Ok(f) => Ok(Some(f)),
			// ERROR_SHARING_VIOLATION (32) and ERROR_ACCESS_DENIED (5, while another process deletes it on close).
			Err(e) if matches!(e.raw_os_error(), Some(32) | Some(5)) => Ok(None),
			Err(e) => Err(e),
		}
	}
	#[cfg(not(windows))]
	{
		let _ = delete_on_close;
		let f = opts.open(path)?;
		match f.try_lock() {
			Ok(()) => Ok(Some(f)),
			Err(std::fs::TryLockError::WouldBlock) => Ok(None),
			Err(std::fs::TryLockError::Error(e)) => Err(e),
		}
	}
}

pub fn try_acquire_run_lock(directory: &Path) -> std::io::Result<Option<RunLock>> {
	std::fs::create_dir_all(directory)?;
	Ok(open_exclusive(&directory.join(LOCK_FILE_NAME), false)?.map(|f| RunLock { _file: f }))
}

/// Deletes a configuration's data directory.  Ok(false) (and nothing deleted) if the configuration is running in another
/// PingTracer instance.
pub fn delete_data(data_root: &Path, config_guid: &str) -> std::io::Result<bool> {
	if !is_valid_guid(config_guid) {
		return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "Invalid configuration id."));
	}
	// And any copy an older version left at the old place, which would otherwise be moved into by-guid at the next start.
	Ok(delete_dir(&old_config_dir(data_root, config_guid))? && delete_dir(&config_dir(data_root, config_guid))?)
}

/// Deletes a configuration's data directory, unless a PingTracer is running the configuration (Ok(false)).
fn delete_dir(dir: &Path) -> std::io::Result<bool> {
	let dir = dir.to_path_buf();
	if !dir.is_dir() {
		return Ok(true);
	}
	{
		let Some(_lock) = try_acquire_run_lock(&dir)? else { return Ok(false) };
		for e in std::fs::read_dir(&dir)?.flatten() {
			let p = e.path();
			if p.is_file() && !p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(LOCK_FILE_NAME)) {
				std::fs::remove_file(p)?;
			}
		}
	}
	let _ = std::fs::remove_dir_all(&dir);
	Ok(true)
}
