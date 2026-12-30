//! Keeps all of PingTracer's text logs together under the "Log size limit" setting: the application log (logger.rs) and
//! the event logs of every configuration (event_log/).
//!
//! The logs share one budget.  The application log's monthly files are one group of files, and each configuration's event
//! log is another.  When everything together exceeds the limit, a cap is found that brings the total to three quarters of
//! it, and only the groups larger than the cap lose their oldest lines.  So a configuration that logs little keeps its
//! whole history, however much another one writes, and the free quarter means that files are rewritten rarely.
//!
//! Only the PingTracer that monitors culls (it holds the data folder's instance lock).  Its culling thread runs when
//! monitoring starts, at midnight, when the limit is changed, and as soon as enough was written to exceed the limit.

use crate::clock::{self, local};
use crate::{event_log, logger};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Mutex, MutexGuard, Once, OnceLock, PoisonError};
use std::thread::Thread;
use std::time::Duration;

/// Room for the line that says older lines were deleted.
const NOTICE_BYTES: u64 = 256;

static LIMIT_BYTES: AtomicI64 = AtomicI64::new(25_000_000);
/// Bytes this process wrote to the logs since the last culling began.
static GROWN: AtomicI64 = AtomicI64::new(0);
/// The logs are culled once GROWN exceeds this.
static ALLOWANCE: AtomicI64 = AtomicI64::new(i64::MAX);
static MONITORING: AtomicBool = AtomicBool::new(false);
static REQUESTED: AtomicBool = AtomicBool::new(false);
static THREAD: OnceLock<Thread> = OnceLock::new();
/// Held while culling, so that [`stop`] can wait for it.
static CULLING: Mutex<()> = Mutex::new(());

/// A log file.
pub struct LogFile {
	pub path: PathBuf,
	pub size: u64,
	/// It could not be deleted this time.
	stuck: bool,
}

impl LogFile {
	pub fn new(path: PathBuf, size: u64) -> LogFile {
		LogFile { path, size, stuck: false }
	}
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
	Application,
	Event,
}

/// The files of one log, oldest first.  Only the last one is still written to.
struct Group {
	kind: Kind,
	files: Vec<LogFile>,
}

impl Group {
	fn size(&self) -> u64 {
		self.files.iter().map(|f| f.size).sum()
	}

	/// The oldest file that may be deleted whole.
	fn deletable(&self) -> Option<usize> {
		(0..self.files.len().saturating_sub(1)).find(|&i| !self.files[i].stuck)
	}
}

/// Sets the size limit of all the logs together, in megabytes of 1,000,000 bytes, and culls them if they exceed it.
pub fn set_limit_mb(mb: i32) {
	LIMIT_BYTES.store(mb.max(1) as i64 * 1_000_000, Ordering::Relaxed);
	request();
}

/// Called after writing to a log: wakes the culling thread if the logs may now exceed the limit.
pub fn grew(bytes: usize) {
	let before = GROWN.fetch_add(bytes as i64, Ordering::Relaxed);
	let allowance = ALLOWANCE.load(Ordering::Relaxed);
	if before <= allowance && before + bytes as i64 > allowance {
		request();
	}
}

fn request() {
	REQUESTED.store(true, Ordering::Relaxed);
	if let Some(t) = THREAD.get() {
		t.unpark();
	}
}

/// Begins to keep the logs under the limit.  For the process that holds the instance lock.
pub fn start() {
	MONITORING.store(true, Ordering::Relaxed);
	static SPAWNED: Once = Once::new();
	SPAWNED.call_once(|| {
		let _ = std::thread::Builder::new().name("Log culling".into()).spawn(run);
	});
	request();
}

/// Stops culling, before the instance lock is released.  A file being trimmed is left as it was.
pub fn stop() {
	MONITORING.store(false, Ordering::Relaxed);
	drop(CULLING.lock().unwrap_or_else(PoisonError::into_inner));
}

fn run() {
	let _ = THREAD.set(std::thread::current());
	let mut failed = HashSet::new();
	let mut midnight = i64::MAX;
	loop {
		let requested = REQUESTED.swap(false, Ordering::Relaxed);
		let now = clock::wall_clock_unix_ms();
		if requested || now >= midnight || GROWN.load(Ordering::Relaxed) > ALLOWANCE.load(Ordering::Relaxed) {
			midnight = local::next_midnight_unix_ms(now);
			cull(&mut failed);
		}
		// Checks the clock every minute, so that sleep or a clock change does not skip a day.
		std::thread::park_timeout(Duration::from_secs(60));
	}
}

fn cull(failed: &mut HashSet<PathBuf>) {
	let proceed = || MONITORING.load(Ordering::Relaxed);
	let messages = {
		let _culling = CULLING.lock().unwrap_or_else(PoisonError::into_inner);
		if !proceed() {
			return;
		}
		let limit = LIMIT_BYTES.load(Ordering::Relaxed);
		// What is written from here on may be counted twice, which only makes the next culling earlier.
		GROWN.store(0, Ordering::Relaxed);
		let groups = find_groups(logger::directory(), &event_log::directory());
		let (total, messages) = cull_groups(groups, limit as u64, failed, &proceed);
		// Still over the limit (a file is in use): not tried again until the logs have grown a little.
		ALLOWANCE.store(if total as i64 <= limit { limit - total as i64 } else { limit / 20 }, Ordering::Relaxed);
		messages
	};
	for m in messages {
		logger::info(m);
	}
}

fn find_groups(application: Option<&Path>, events: &Path) -> Vec<Group> {
	let mut groups: Vec<Group> = event_log::find_files(events).into_iter().map(|files| Group { kind: Kind::Event, files }).collect();
	if let Some(files) = application.map(logger::find_files).filter(|f| !f.is_empty()) {
		groups.push(Group { kind: Kind::Application, files });
	}
	// Copies that a crash or power loss left unfinished.
	for f in groups.iter().flat_map(|g| &g.files) {
		let _ = fs::remove_file(temp_path(&f.path));
	}
	groups
}

/// The size to which groups larger than it must shrink for all of them to add up to `target`.
fn cap(sizes: impl Iterator<Item = u64>, target: u64) -> u64 {
	let mut sizes: Vec<u64> = sizes.collect();
	sizes.sort_unstable();
	let mut left = target;
	for (i, &size) in sizes.iter().enumerate() {
		let share = left / (sizes.len() - i) as u64;
		if size > share {
			return share;
		}
		left -= size;
	}
	u64::MAX
}

/// Shrinks the groups if together they exceed `limit`.  Returns their total size after that, and messages for the log.
/// `failed`: the files that could not be shrunk the last time, which were reported then.
fn cull_groups(mut groups: Vec<Group>, limit: u64, failed: &mut HashSet<PathBuf>, proceed: &dyn Fn() -> bool) -> (u64, Vec<String>) {
	let target = limit / 4 * 3;
	let total = |groups: &[Group]| groups.iter().map(Group::size).sum::<u64>();
	let before = total(&groups);
	let mut messages = Vec::new();
	let mut done = Vec::new();
	let mut report = |path: &Path, action: &str, r: Result<(), io::Error>, messages: &mut Vec<String>| match r {
		Ok(()) => {
			failed.remove(path);
			done.push(format!("{action} \"{}\"", path.display()));
		}
		Err(e) => {
			if failed.insert(path.to_path_buf()) {
				messages.push(format!("Log culling was unable to shorten or delete \"{}\" and will try again later: {e}", path.display()));
			}
		}
	};

	// Whole older files first, from the largest group over the cap: that rewrites nothing, and may be enough.
	while total(&groups) > limit && proceed() {
		let cap = cap(groups.iter().map(Group::size), target);
		let Some((g, i)) = groups.iter_mut().filter(|g| g.size() > cap).filter_map(|g| g.deletable().map(|i| (g, i))).max_by_key(|(g, _)| g.size()) else { break };
		let r = fs::remove_file(&g.files[i].path);
		g.files[i].stuck = r.is_err();
		report(&g.files[i].path, "deleted", r, &mut messages);
		if !g.files[i].stuck {
			g.files.remove(i);
		}
	}
	if total(&groups) > limit {
		let cap = cap(groups.iter().map(Group::size), target);
		for g in &mut groups {
			let kind = g.kind;
			// Older files that are left could not be deleted.  The newest does not make up for them: it could lose everything.
			let Some(f) = g.files.last_mut().filter(|f| f.size > cap) else { continue };
			match trim(&f.path, cap, kind, limit, proceed) {
				Ok(size) if size < f.size => {
					f.size = size;
					report(&f.path, "trimmed", Ok(()), &mut messages);
				}
				Ok(size) => f.size = size,
				Err(_) if !proceed() => break,
				Err(e) => report(&f.path, "", Err(e), &mut messages),
			}
		}
	}
	let after = total(&groups);
	if !done.is_empty() {
		messages.push(format!(
			"Log culling: the logs had {before} bytes, over the log size limit of {limit} bytes, and now have {after} bytes: {}",
			done.join(", ")
		));
	}
	(after, messages)
}

fn temp_path(path: &Path) -> PathBuf {
	path.with_extension("txt.trim")
}

/// Deletes the oldest lines of a log file, so that at most `target` bytes remain, and returns its new size.  An event log
/// keeps its header.
fn trim(path: &Path, target: u64, kind: Kind, limit: u64, proceed: &dyn Fn() -> bool) -> io::Result<u64> {
	let mut src = File::open(path)?;
	let length = src.metadata()?.len();
	// What stays at the top, and where the lines begin.
	let (header, body) = match kind {
		Kind::Application => (Vec::new(), 0),
		Kind::Event => event_log::read_header(&mut src)?,
	};
	let from = length.saturating_sub(target.saturating_sub(header.len() as u64 + NOTICE_BYTES));
	if from <= body {
		return Ok(length);
	}
	let start = line_start(&mut src, from)?.unwrap_or(length);
	let notice = match kind {
		Kind::Application => logger::trim_notice(start, limit),
		Kind::Event => event_log::trim_notice(limit),
	};
	let lock = match kind {
		Kind::Application => logger::lock_file,
		Kind::Event => event_log::lock_files,
	};
	src.seek(SeekFrom::Start(start))?;
	let temp = temp_path(path);
	let r = replace_with_rest(path, &temp, src, &[&header, notice.as_bytes()], lock, proceed);
	if r.is_err() {
		let _ = fs::remove_file(&temp);
	}
	r
}

/// Makes `path` contain `top` and the rest of `src` (the same file), by writing `temp` and renaming it.  Nearly all of it is
/// copied while the log may still be written to: the lock is only held to add the lines written meanwhile and rename.
fn replace_with_rest(path: &Path, temp: &Path, mut src: File, top: &[&[u8]], lock: fn() -> MutexGuard<'static, ()>, proceed: &dyn Fn() -> bool) -> io::Result<u64> {
	let mut dst = File::create(temp)?;
	for t in top {
		dst.write_all(t)?;
	}
	copy(&mut src, &mut dst, proceed)?;
	dst.sync_all()?;
	let _writing = lock();
	if copy(&mut src, &mut dst, proceed)? > 0 {
		dst.sync_all()?;
	}
	let size = dst.metadata()?.len();
	drop((src, dst));
	fs::rename(temp, path)?;
	Ok(size)
}

/// Copies up to the end of `src`, or fails when `proceed` says to stop.
fn copy(src: &mut File, dst: &mut File, proceed: &dyn Fn() -> bool) -> io::Result<u64> {
	let mut buf = vec![0u8; 256 * 1024];
	let mut copied = 0;
	loop {
		if !proceed() {
			return Err(io::Error::other("PingTracer is closing"));
		}
		let n = src.read(&mut buf)?;
		if n == 0 {
			return Ok(copied);
		}
		dst.write_all(&buf[..n])?;
		copied += n as u64;
	}
}

/// Where the first line that begins at or after `from` (more than 0) begins, if there is one.
fn line_start(src: &mut File, from: u64) -> io::Result<Option<u64>> {
	// From the byte before: if that ends a line, the next one begins exactly at `from`.
	let mut at = from - 1;
	src.seek(SeekFrom::Start(at))?;
	let mut buf = [0u8; 4096];
	loop {
		let n = src.read(&mut buf)?;
		if n == 0 {
			return Ok(None);
		}
		if let Some(i) = buf[..n].iter().position(|&b| b == b'\n') {
			return Ok(Some(at + i as u64 + 1));
		}
		at += n as u64;
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::sync::atomic::AtomicU32;

	/// A folder for one test, with `Logs` and `Event Logs` in it.
	struct Folder(PathBuf);

	impl Folder {
		fn new() -> Folder {
			static N: AtomicU32 = AtomicU32::new(0);
			let d = std::env::temp_dir().join(format!("pt-log-budget-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
			let _ = fs::remove_dir_all(&d);
			fs::create_dir_all(d.join("Logs")).unwrap();
			fs::create_dir_all(d.join("Event Logs")).unwrap();
			Folder(d)
		}

		/// An event log of about `size` bytes, as PingTracer writes it; returns its path.
		fn event_log(&self, name: &str, id: &str, size: usize) -> PathBuf {
			event_log::appender(&self.0.join("Event Logs"), name, id)(&lines(size)).unwrap();
			self.0.join("Event Logs").join(format!("{name}.txt"))
		}

		fn application_log(&self, month: u32, size: usize) -> PathBuf {
			let p = self.0.join("Logs").join(format!("PingTracer_2026_{month:02}.txt"));
			fs::write(&p, lines(size)).unwrap();
			p
		}

		fn cull(&self, limit: u64, failed: &mut HashSet<PathBuf>) -> (u64, Vec<String>) {
			cull_groups(find_groups(Some(&self.0.join("Logs")), &self.0.join("Event Logs")), limit, failed, &|| true)
		}

		/// The size of everything that counts, from the disk.
		fn total(&self) -> u64 {
			find_groups(Some(&self.0.join("Logs")), &self.0.join("Event Logs")).iter().map(Group::size).sum()
		}
	}

	impl Drop for Folder {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	/// Numbered lines of 20 bytes.
	fn lines(size: usize) -> String {
		(0..size / 20).map(|i| format!("line {i:013}.\n")).collect()
	}

	fn read(p: &Path) -> String {
		fs::read_to_string(p).unwrap()
	}

	/// The file's lines that are not comments, checking that they are whole and are the newest of `size` bytes of [`lines`].
	fn check_lines(p: &Path, size: usize) -> usize {
		let kept: Vec<String> = read(p).lines().filter(|l| l.starts_with("line ")).map(str::to_string).collect();
		let all = lines(size);
		let all: Vec<&str> = all.lines().collect();
		assert!(!kept.is_empty());
		assert_eq!(kept, all[all.len() - kept.len()..]);
		kept.len()
	}

	#[test]
	fn caps() {
		let c = |sizes: &[u64], target| cap(sizes.iter().copied(), target);
		assert_eq!(c(&[], 75), u64::MAX);
		assert_eq!(c(&[10, 20], 75), u64::MAX);
		assert_eq!(c(&[200], 75), 75);
		assert_eq!(c(&[100, 100, 100], 75), 25);
		// The small ones leave their unused share to the others.
		assert_eq!(c(&[500, 5, 100, 10], 75), 30);
		assert_eq!(c(&[500, 5, 25, 10], 75), 35);
		for sizes in [&[7u64, 91, 33, 60][..], &[1, 1, 1000], &[40, 41, 42, 43, 44]] {
			let cap = c(sizes, 75);
			let sum: u64 = sizes.iter().map(|s| *s.min(&cap)).sum();
			assert!(sum <= 75 && sum + sizes.len() as u64 > 75, "{sizes:?}: {cap} gives {sum}");
		}
	}

	#[test]
	fn under_the_limit_nothing_changes() {
		let f = Folder::new();
		let (e, a) = (f.event_log("Home", "id-1", 40_000), f.application_log(11, 40_000));
		let before = (read(&e), read(&a));
		assert_eq!(f.cull(100_000, &mut HashSet::new()), (f.total(), vec![]));
		assert_eq!((read(&e), read(&a)), before);
	}

	#[test]
	fn only_large_logs_are_trimmed() {
		let f = Folder::new();
		let (big, quiet) = (f.event_log("Big", "id-1", 200_000), f.event_log("Quiet", "id-2", 4_000));
		let app = f.application_log(12, 10_000);
		let before = (read(&quiet), read(&app));
		let header: String = read(&big).lines().take_while(|l| l.starts_with('#')).map(|l| format!("{l}\n")).collect();
		let (total, messages) = f.cull(100_000, &mut HashSet::new());
		assert_eq!(total, f.total());
		assert!((70_000..=75_000).contains(&total), "{total}");
		assert_eq!(messages.len(), 1);
		assert_eq!((read(&quiet), read(&app)), before);
		check_lines(&big, 200_000);
		let text = read(&big).replace("\r\n", "\n");
		assert!(text.starts_with(&format!("{header}# Older lines were deleted on ")), "{}", &text[..800]);
		assert!(text[..512].contains("id-1"));
		// The configuration goes on with the same file, without another header.
		event_log::appender(&f.0.join("Event Logs"), "Big", "id-1")("the end\n").unwrap();
		assert!(read(&big).ends_with(".\nthe end\n"));
		assert_eq!(read(&big).matches("# PingTracer event log").count(), 1);
	}

	#[test]
	fn the_application_log_is_trimmed_too() {
		let f = Folder::new();
		let app = f.application_log(12, 200_000);
		let quiet = f.event_log("Quiet", "id-2", 4_000);
		let before = read(&quiet);
		let (total, _) = f.cull(100_000, &mut HashSet::new());
		assert!((70_000..=75_000).contains(&total), "{total}");
		assert_eq!(read(&quiet), before);
		assert!(read(&app).lines().next().unwrap().contains("Log culling deleted the oldest"));
		check_lines(&app, 200_000);
	}

	#[test]
	fn repeated_trims_keep_one_notice() {
		let f = Folder::new();
		let p = f.event_log("Big", "id-1", 150_000);
		for _ in 0..3 {
			assert!(f.cull(100_000, &mut HashSet::new()).0 <= 75_000);
			assert_eq!(read(&p).matches("# Older lines were deleted").count(), 1);
			assert_eq!(read(&p).matches("# PingTracer event log").count(), 1);
			event_log::appender(&f.0.join("Event Logs"), "Big", "id-1")(&lines(60_000)).unwrap();
		}
	}

	#[test]
	fn older_files_go_first() {
		let f = Folder::new();
		let (october, november, december) = (f.application_log(10, 30_000), f.application_log(11, 30_000), f.application_log(12, 30_000));
		let log = f.event_log("Home", "id-1", 20_000);
		let older = f.0.join("Event Logs").join("Home (older).txt");
		fs::rename(&log, &older).unwrap();
		let log = f.event_log("Home", "id-1", 5_000);
		let before = (read(&november), read(&december), read(&older), read(&log));
		// One file is enough, so nothing is rewritten.
		assert!(f.cull(100_000, &mut HashSet::new()).0 <= 100_000);
		assert!(!october.exists());
		assert_eq!((read(&november), read(&december), read(&older), read(&log)), before);
		assert!(f.cull(16_000, &mut HashSet::new()).0 <= 16_000);
		assert!(!november.exists() && !older.exists());
		assert_eq!(read(&log), before.3);
		check_lines(&december, 30_000);
	}

	#[test]
	fn an_older_file_of_another_configuration_is_its_own_log() {
		let f = Folder::new();
		f.event_log("Home", "id-1", 1_000);
		f.event_log("Home (older)", "id-2", 1_000);
		assert!(find_groups(None, &f.0.join("Event Logs")).iter().map(|g| g.files.len()).eq([1, 1]));
	}

	#[test]
	fn other_files_are_left_alone() {
		let f = Folder::new();
		f.event_log("Big", "id-1", 200_000);
		let others: Vec<PathBuf> =
			["Event Logs/README.txt", "Event Logs/My notes.txt", "Event Logs/Big.csv", "Event Logs/Notes.txt.trim", "Logs/PingTracer-Log-2026-05.txt", "Logs/PingTracer_2026_05 copy.txt"]
				.iter()
				.map(|n| f.0.join(n))
				.collect();
		for o in &others {
			fs::write(o, lines(500_000)).unwrap();
		}
		let (total, _) = f.cull(100_000, &mut HashSet::new());
		assert!((70_000..=75_000).contains(&total), "{total}");
		for o in &others {
			assert_eq!(read(o), lines(500_000), "{}", o.display());
		}
	}

	#[test]
	fn unfinished_copies_are_removed() {
		let f = Folder::new();
		let temp = temp_path(&f.event_log("chrome.exe", "id-1", 1_000));
		assert_eq!(temp.file_name().unwrap(), "chrome.exe.txt.trim");
		fs::write(&temp, "half").unwrap();
		f.cull(100_000, &mut HashSet::new());
		assert!(!temp.exists());
	}

	#[test]
	fn closing_leaves_the_file_whole() {
		let f = Folder::new();
		let p = f.event_log("Big", "id-1", 200_000);
		let before = read(&p);
		let copying = temp_path(&p);
		let mut failed = HashSet::new();
		// Told to stop once the copy has begun.
		let stopped = AtomicBool::new(false);
		let proceed = || !stopped.fetch_or(copying.exists(), Ordering::Relaxed) && !copying.exists();
		let (total, messages) = cull_groups(find_groups(None, &f.0.join("Event Logs")), 100_000, &mut failed, &proceed);
		assert!(stopped.load(Ordering::Relaxed));
		assert_eq!((total, messages), (before.len() as u64, vec![]));
		assert_eq!(read(&p), before);
		assert!(failed.is_empty() && !copying.exists());
	}

	#[cfg(windows)]
	#[test]
	fn a_file_in_use_is_reported_once_and_tried_again() {
		use std::os::windows::fs::OpenOptionsExt;
		let f = Folder::new();
		let (p, other) = (f.event_log("Big", "id-1", 200_000), f.event_log("Other", "id-2", 20_000));
		let old = f.application_log(11, 50_000);
		let new = f.application_log(12, 1_000);
		let before = (read(&p), read(&other), read(&new));
		let mut failed = HashSet::new();
		// Others may read and write, but not replace or delete.
		let open = |p: &Path| fs::OpenOptions::new().read(true).share_mode(3).open(p).unwrap();
		let handles = (open(&p), open(&old));
		assert_eq!(f.cull(100_000, &mut failed).1.len(), 2);
		assert_eq!(f.cull(100_000, &mut failed).1.len(), 0);
		assert_eq!((read(&p), read(&other), read(&new)), before);
		assert!(old.exists() && !temp_path(&p).exists());
		drop(handles);
		assert!(f.cull(100_000, &mut failed).0 <= 100_000);
		assert!(failed.is_empty() && !old.exists());
		check_lines(&p, 200_000);
	}

	#[test]
	fn lines_written_during_a_trim_are_kept() {
		let f = Folder::new();
		let p = f.event_log("Big", "id-1", 0);
		let done = AtomicBool::new(false);
		let mut trims = 0;
		const COUNT: usize = 5_000;
		std::thread::scope(|s| {
			s.spawn(|| {
				let mut append = event_log::appender(&f.0.join("Event Logs"), "Big", "id-1");
				for i in 0..COUNT {
					append(&format!("line {i:013}.\n")).unwrap();
				}
				done.store(true, Ordering::Relaxed);
			});
			while !done.load(Ordering::Relaxed) {
				trims += f.cull(20_000, &mut HashSet::new()).1.len();
			}
		});
		assert!(trims > 1, "{trims}");
		// Whole, in order, none missing up to the last.
		check_lines(&p, COUNT * 20);
	}
}
