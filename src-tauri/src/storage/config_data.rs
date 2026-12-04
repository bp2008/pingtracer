//! The graph data of one ping configuration: a session per host, rebuilt from the segment files in the configuration's data
//! directory (`data/{configuration guid}/`) and kept across runs, so that Stop followed by Start, or closing and reopening
//! PingTracer, continues the same graphs.
//!
//! **Retention** is measured in monitoring time, not calendar time: the newest `retention` worth of time during which the
//! configuration was running is kept, however long ago that was.  Whole segment files are deleted once all of their data is
//! older than the cutoff, and files are only deleted while the configuration runs (from Start on), never when it is merely
//! loaded.

use super::data_file::{self, FileInfoSummary};
use super::reader;
use super::session::{MonitoringSession, SessionMode};
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// Name of the lock file held while a configuration runs.
pub const LOCK_FILE_NAME: &str = "running.lock";
/// Breaks between runs shorter than this are not shown as gaps.
pub const MIN_GAP_MS: i64 = 5000;

/// Information from a segment's header.
struct Segment {
	path: PathBuf,
	size: u64,
	start_unix_ms: i64,
	end_unix_ms: i64,
	host_key: String,
	mode: SessionMode,
}

struct Inner {
	sessions: Vec<Arc<MonitoringSession>>,
	/// Monitoring periods (Unix ms), merged and ascending, excluding the current run.
	runs: Vec<(i64, i64)>,
	current_run_start: Option<i64>,
	/// Segment files this instance knows about (from loading, or that it wrote), with their sizes.  Keys are lower-cased
	/// full paths.
	known_files: HashMap<String, u64>,
	cutoff_unix_ms: i64,
}

pub struct ConfigDataSet {
	pub config_guid: String,
	/// The configuration's data directory.
	pub directory: PathBuf,
	inner: Mutex<Inner>,
}

fn path_key(p: &Path) -> String {
	std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().to_lowercase()
}

/// True if `guid` is safe to use as a directory name.
pub fn is_valid_guid(guid: &str) -> bool {
	!guid.trim().is_empty() && !guid.contains("..") && !guid.chars().any(|c| matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control())
}

impl ConfigDataSet {
	pub fn new(data_root: &Path, config_guid: &str) -> Result<ConfigDataSet, String> {
		if !is_valid_guid(config_guid) {
			return Err("Invalid configuration id.".into());
		}
		Ok(ConfigDataSet {
			config_guid: config_guid.to_string(),
			directory: data_root.join(config_guid),
			inner: Mutex::new(Inner { sessions: Vec::new(), runs: Vec::new(), current_run_start: None, known_files: HashMap::new(), cutoff_unix_ms: i64::MIN }),
		})
	}

	pub fn sessions(&self) -> Vec<Arc<MonitoringSession>> {
		self.inner.lock().unwrap().sessions.clone()
	}

	pub fn find(&self, host_key: &str, mode: SessionMode) -> Option<Arc<MonitoringSession>> {
		self.inner.lock().unwrap().sessions.iter().find(|s| s.host_key == host_key && s.mode == mode).cloned()
	}

	pub fn add(&self, session: Arc<MonitoringSession>) {
		let mut inner = self.inner.lock().unwrap();
		inner.sessions.push(Arc::clone(&session));
		push_history(&inner, &session);
	}

	/// This configuration's readable segment files, oldest first.
	fn list_segments(&self) -> Vec<Segment> {
		let mut list: Vec<Segment> = data_file::data_files_in(&self.directory)
			.iter()
			.filter_map(|p| data_file::describe(p, None))
			.filter(|f: &FileInfoSummary| f.version == data_file::CURRENT_VERSION && f.config_guid.eq_ignore_ascii_case(&self.config_guid))
			.map(|f| Segment { path: f.full_path, size: f.size_bytes, start_unix_ms: f.start_unix_ms, end_unix_ms: f.end_unix_ms, host_key: f.host_key, mode: f.mode })
			.collect();
		list.sort_by_key(|s| s.start_unix_ms);
		list
	}

	/// Reads the saved data for the given hosts, or with `all_of_mode`, for every host saved in that mode (a configuration
	/// that monitors a process finds its hosts as it runs).  Only the newest `retention_ms` of monitoring time is loaded;
	/// nothing is deleted.  Data saved for hosts that are not loaded still counts toward the monitoring time.
	pub fn load(
		data_root: &Path,
		config_guid: &str,
		hosts: &[(String, SessionMode)],
		all_of_mode: Option<SessionMode>,
		retention_ms: i64,
		log: &dyn Fn(String),
	) -> Result<ConfigDataSet, String> {
		let set = ConfigDataSet::new(data_root, config_guid)?;
		let segments = set.list_segments();
		let intervals = merge_intervals(segments.iter().map(|s| (s.start_unix_ms, s.end_unix_ms)).collect(), 0);
		let cutoff = compute_cutoff(&intervals, retention_ms);
		let found: Vec<(String, SessionMode)>;
		let hosts = match all_of_mode {
			Some(mode) => {
				// In the order they were first monitored.
				let mut keys: Vec<(String, SessionMode)> = Vec::new();
				for s in segments.iter().filter(|s| s.mode == mode && s.end_unix_ms >= cutoff) {
					if !keys.iter().any(|(k, _)| *k == s.host_key) {
						keys.push((s.host_key.clone(), mode));
					}
				}
				found = keys;
				&found[..]
			}
			None => hosts,
		};
		let mut sessions = Vec::new();
		let mut seen = Vec::new();
		for (host_key, mode) in hosts {
			if seen.contains(&(host_key, mode)) {
				continue;
			}
			seen.push((host_key, mode));
			let mine: Vec<&Segment> = segments.iter().filter(|s| &s.host_key == host_key && s.mode == *mode && s.end_unix_ms >= cutoff).collect();
			let Some(last) = mine.last() else { continue };
			let newest = match data_file::read_header_of(&last.path) {
				Ok(h) => h,
				Err(e) => {
					log(format!("Unable to read {}: {e}", file_name(&last.path)));
					continue;
				}
			};
			let origin = mine.iter().map(|s| s.start_unix_ms).min().unwrap();
			let target = newest.target.unwrap_or(std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED));
			let session = MonitoringSession::new(target, &newest.display_name, *mode, newest.interval_ms, newest.timeout_ms, origin, false, Some(host_key));
			for seg in &mine {
				match reader::load_into(&session, &seg.path) {
					Ok(r) if r.truncated => log(format!(
						"Saved data file {} ends with an incomplete block (PingTracer may have been closed unexpectedly). Everything before it was loaded.",
						file_name(&seg.path)
					)),
					Ok(_) => {}
					Err(e) => log(format!("Unable to read saved data file {}: {e}", file_name(&seg.path))),
				}
			}
			session.prune_before_unix(cutoff);
			sessions.push(session);
		}
		{
			let mut inner = set.inner.lock().unwrap();
			for s in &segments {
				inner.known_files.insert(path_key(&s.path), s.size);
			}
			inner.cutoff_unix_ms = cutoff;
			inner.runs = clip_intervals(&intervals, cutoff);
			inner.sessions = sessions;
			for s in &inner.sessions {
				push_history(&inner, s);
			}
		}
		Ok(set)
	}

	/// True if the directory holds segments this instance has not loaded or written, or that changed size: another
	/// PingTracer instance ran the configuration since it was loaded.
	pub fn is_stale(&self) -> bool {
		if !self.directory.is_dir() {
			return false;
		}
		let inner = self.inner.lock().unwrap();
		for path in data_file::data_files_in(&self.directory) {
			match inner.known_files.get(&path_key(&path)) {
				None => {
					// Ignore files that are not this configuration's segments.
					if let Some(f) = data_file::describe(&path, None) {
						if f.version == data_file::CURRENT_VERSION && f.config_guid.eq_ignore_ascii_case(&self.config_guid) {
							return true;
						}
					}
				}
				Some(&size) => {
					if std::fs::metadata(&path).map(|m| m.len() != size).unwrap_or(false) {
						return true;
					}
				}
			}
		}
		false
	}

	/// Records that a run is starting.
	pub fn begin_run(&self, now_unix_ms: i64) {
		self.inner.lock().unwrap().current_run_start = Some(now_unix_ms);
	}

	/// Records that the run ended (at the latest data time, or now).
	pub fn end_run(&self, end_unix_ms: i64) {
		let mut inner = self.inner.lock().unwrap();
		let Some(start) = inner.current_run_start else { return };
		let mut all = inner.runs.clone();
		all.push((start, start.max(end_unix_ms)));
		inner.runs = clip_intervals(&merge_intervals(all, 0), inner.cutoff_unix_ms);
		inner.current_run_start = None;
		for s in &inner.sessions {
			push_history(&inner, s);
		}
	}

	/// Forgets a run that failed to start.
	pub fn cancel_run(&self) {
		self.inner.lock().unwrap().current_run_start = None;
	}

	/// Records the final size of a segment this instance wrote, so it is not mistaken for another instance's work.
	pub fn note_segment_closed(&self, path: Option<&Path>) {
		let Some(path) = path else { return };
		if let Ok(m) = std::fs::metadata(path) {
			self.inner.lock().unwrap().known_files.insert(path_key(path), m.len());
		}
	}

	/// Discards data beyond the newest `retention_ms` of monitoring time from memory and, if `delete_files`, deletes segment
	/// files whose data is all older than that.  Returns the number of files deleted.
	pub fn apply_retention(&self, retention_ms: i64, now_unix_ms: i64, delete_files: bool, log: &dyn Fn(String)) -> usize {
		let segments = if delete_files { self.list_segments() } else { Vec::new() };
		let (cutoff, list) = {
			let mut inner = self.inner.lock().unwrap();
			let mut all = inner.runs.clone();
			all.extend(segments.iter().map(|s| (s.start_unix_ms, s.end_unix_ms)));
			if let Some(start) = inner.current_run_start {
				all.push((start, start.max(now_unix_ms)));
			}
			let merged = merge_intervals(all, 0);
			// Recomputed every time (not only advanced), so that raising the retention while running stops deleting files.
			let cutoff = compute_cutoff(&merged, retention_ms);
			inner.cutoff_unix_ms = cutoff;
			inner.runs = clip_intervals(&merge_intervals(inner.runs.clone(), 0), cutoff);
			(cutoff, inner.sessions.clone())
		};
		for s in &list {
			s.prune_before_unix(cutoff);
		}
		let mut deleted = 0;
		for seg in segments.iter().filter(|s| s.end_unix_ms < cutoff) {
			match std::fs::remove_file(&seg.path) {
				Ok(()) => {
					deleted += 1;
					self.inner.lock().unwrap().known_files.remove(&path_key(&seg.path));
				}
				Err(e) => log(format!("Unable to delete old data file {}: {e}", file_name(&seg.path))),
			}
		}
		let inner = self.inner.lock().unwrap();
		for s in &list {
			push_history(&inner, s);
		}
		deleted
	}

	/// Takes the run lock, or returns None if another PingTracer instance holds it.
	pub fn try_acquire_run_lock(&self) -> std::io::Result<Option<RunLock>> {
		try_acquire_run_lock(&self.directory)
	}
}

/// Gives a session its data start and the gaps between runs.
fn push_history(inner: &Inner, s: &MonitoringSession) {
	let interval = s.lock().interval_ms as i64;
	let tolerance = MIN_GAP_MS.max(2 * interval);
	let merged = merge_intervals(inner.runs.clone(), tolerance);
	let mut gaps = Vec::new();
	for w in merged.windows(2) {
		gaps.push((w[0].1, w[1].0));
	}
	if let (Some(start), Some(last)) = (inner.current_run_start, merged.last()) {
		if start - last.1 > tolerance {
			gaps.push((last.1, start));
		}
	}
	let mut data_start = match (merged.first(), inner.current_run_start) {
		(Some(f), _) => f.0,
		(None, Some(start)) => start,
		(None, None) => s.start_unix_ms,
	};
	if inner.cutoff_unix_ms > data_start {
		data_start = inner.cutoff_unix_ms;
	}
	s.set_history(data_start.max(s.start_unix_ms), gaps);
}

fn file_name(p: &Path) -> String {
	p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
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

fn clip_intervals(merged: &[(i64, i64)], cutoff: i64) -> Vec<(i64, i64)> {
	merged.iter().filter(|i| i.1 >= cutoff).map(|&(s, e)| (s.max(cutoff), e)).collect()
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
	let dir = data_root.join(config_guid);
	if !dir.is_dir() {
		return Ok(true);
	}
	{
		let Some(_lock) = try_acquire_run_lock(&dir)? else { return Ok(false) };
		for f in data_file::data_files_in(&dir) {
			std::fs::remove_file(f)?;
		}
	}
	let _ = std::fs::remove_dir_all(&dir);
	Ok(true)
}
