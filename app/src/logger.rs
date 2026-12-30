//! The application log: one text file per month in the data folder's `Logs` folder, named like the .NET build's
//! (`PingTracer_2026_12.txt`), kept under a total size limit by deleting the oldest files.
//!
//! This is a few dozen lines of our own rather than a logging crate: no common crate writes monthly files and culls them by
//! total size, so a crate would add size without saving any code.

use crate::clock::local;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};

const PREFIX: &str = "PingTracer";
/// After trimming the current file, it holds about this fraction of the size limit.
const TRIM_TARGET_FRACTION: f64 = 0.75;

struct LogState {
	directory: Option<PathBuf>,
	/// The open file and the month it is for.
	file: Option<(File, i32, u32)>,
}

static STATE: Mutex<LogState> = Mutex::new(LogState { directory: None, file: None });
/// Where a panic is logged: known without the lock, which the thread that panicked may hold.
static PANIC_DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
static SIZE_LIMIT_BYTES: AtomicI64 = AtomicI64::new(100_000_000);

/// Makes the log write to monthly files in `directory` (created when the first line is written).
pub fn init(directory: &Path) {
	let mut st = STATE.lock().unwrap();
	st.directory = Some(directory.to_path_buf());
	st.file = None;
	let _ = PANIC_DIRECTORY.set(directory.to_path_buf());
}

/// Makes a panic (a bug that ends the process) write what happened, where, and the stack to the log.  Without this, a release
/// build leaves no trace: it has no console, and nothing runs after the panic.
pub fn log_panics() {
	let previous = std::panic::take_hook();
	std::panic::set_hook(Box::new(move |panic| {
		let thread = std::thread::current();
		log_panic(&format!(
			"PingTracer {} crashed: thread '{}' {panic}\nStack:\n{}{}",
			env!("CARGO_PKG_VERSION"),
			thread.name().unwrap_or("unnamed"),
			std::backtrace::Backtrace::force_capture(),
			stack_offsets(),
		));
		previous(panic);
	}));
}

/// Appends to the current month's file through a handle of its own, never waiting for the log's lock.
fn log_panic(message: &str) {
	let Some(dir) = PANIC_DIRECTORY.get() else { return };
	let now = local::from_unix_ms(crate::clock::wall_clock_unix_ms());
	let _ = fs::create_dir_all(dir);
	if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(dir.join(file_name(now.year, now.month))) {
		let text = format!("{}\t{}\n", timestamp(), message.trim_end()).replace("\r\n", "\n").replace('\n', "\r\n");
		let _ = f.write_all(text.as_bytes());
		let _ = f.sync_all();
	}
}

/// The stack as offsets into the executable, which the .pdb file of the same build turns into names.  The backtrace itself
/// has names only on the computer that built the program, as the .pdb file is not published.
#[cfg(windows)]
fn stack_offsets() -> String {
	use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
	use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
	let mut frames = [std::ptr::null_mut(); 62];
	// SAFETY: a null name means this executable; `frames` has room for the number of frames asked for.
	let (base, n) = unsafe {
		(GetModuleHandleW(std::ptr::null()) as usize, RtlCaptureStackBackTrace(0, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()))
	};
	let offsets: Vec<String> = frames[..n as usize].iter().map(|&f| format!("{:x}", (f as usize).wrapping_sub(base))).collect();
	format!("Offsets in the executable: {}", offsets.join(" "))
}

#[cfg(not(windows))]
fn stack_offsets() -> String {
	String::new()
}

/// The directory of the log files, if [`init`] was called.
pub fn directory() -> Option<PathBuf> {
	STATE.lock().unwrap().directory.clone()
}

/// Writes a line to the log.
pub fn info(message: impl AsRef<str>) {
	write_line(message.as_ref());
}

/// Writes a line about an error to the log.
pub fn debug(context: &str, error: impl std::fmt::Display) {
	write_line(&format!("{context}: {error}"));
}

fn timestamp() -> String {
	// The same form as .NET's DateTime.Now.ToString() in the en-US culture, e.g. "12/2/2026 3:04:05 PM".
	let t = local::from_unix_ms(crate::clock::wall_clock_unix_ms());
	let (h12, ampm) = match t.hour {
		0 => (12, "AM"),
		1..=11 => (t.hour, "AM"),
		12 => (12, "PM"),
		_ => (t.hour - 12, "PM"),
	};
	format!("{}/{}/{} {}:{:02}:{:02} {}", t.month, t.day, t.year, h12, t.minute, t.second, ampm)
}

fn file_name(year: i32, month: u32) -> String {
	format!("{PREFIX}_{year:04}_{month:02}.txt")
}

fn write_line(message: &str) {
	let line = format!("{}\t{}\r\n", timestamp(), message);
	#[cfg(debug_assertions)]
	eprint!("{line}");
	let mut st = STATE.lock().unwrap();
	let Some(dir) = st.directory.clone() else { return };
	let now = local::from_unix_ms(crate::clock::wall_clock_unix_ms());
	let reopen = !matches!(&st.file, Some((_, y, m)) if *y == now.year && *m == now.month);
	if reopen {
		st.file = None;
		let _ = fs::create_dir_all(&dir);
		if let Ok(f) = OpenOptions::new().create(true).append(true).open(dir.join(file_name(now.year, now.month))) {
			st.file = Some((f, now.year, now.month));
		}
	}
	if let Some((f, _, _)) = &mut st.file {
		if f.write_all(line.as_bytes()).is_err() {
			st.file = None;
		}
	}
}

/// Sets the size limit of all the log files together, in megabytes of 1,000,000 bytes.
pub fn set_size_limit_mb(mb: i32) {
	SIZE_LIMIT_BYTES.store(mb.max(1) as i64 * 1_000_000, Ordering::Relaxed);
}

/// Keeps the log files under the size limit: culls them now and every day at midnight, on a background thread.
pub fn start_culling_thread() {
	std::thread::Builder::new()
		.name("Log culling".into())
		.spawn(|| {
			loop {
				cull();
				// Wait until midnight, checking the clock every minute so that sleep or a clock change does not skip a day.
				let next = local::next_midnight_unix_ms(crate::clock::wall_clock_unix_ms());
				while crate::clock::wall_clock_unix_ms() < next {
					std::thread::sleep(std::time::Duration::from_secs(60));
				}
			}
		})
		.ok();
}

/// Deletes the oldest monthly log files until the rest fit in the size limit, then trims the newest if it alone is too big.
pub fn cull() {
	let limit = SIZE_LIMIT_BYTES.load(Ordering::Relaxed);
	let Some(dir) = directory() else { return };
	let Ok(entries) = fs::read_dir(&dir) else { return };
	let mut files: Vec<(String, u64)> = entries
		.flatten()
		.filter_map(|e| {
			let name = e.file_name().to_string_lossy().into_owned();
			is_log_file_name(&name).then(|| (name, e.metadata().map(|m| m.len()).unwrap_or(0)))
		})
		.collect();
	// The names sort by date because the year and month have fixed widths.
	files.sort_by(|a, b| a.0.to_lowercase().cmp(&b.0.to_lowercase()));
	let mut total: i64 = files.iter().map(|f| f.1 as i64).sum();
	let mut deleted = Vec::new();
	let mut deleted_bytes = 0i64;
	for (name, len) in files.iter().take(files.len().saturating_sub(1)) {
		if total <= limit {
			break;
		}
		if fs::remove_file(dir.join(name)).is_ok() {
			total -= *len as i64;
			deleted_bytes += *len as i64;
			deleted.push(name.clone());
		}
	}
	if !deleted.is_empty() {
		info(format!(
			"Log culling deleted {} old log file{} ({} bytes) to stay under the log size limit of {} bytes: {}",
			deleted.len(),
			if deleted.len() == 1 { "" } else { "s" },
			deleted_bytes,
			limit,
			deleted.join(", ")
		));
	}
	if let Some((newest, _)) = files.last() {
		if deleted.len() == files.len() - 1 {
			let path = dir.join(newest);
			if fs::metadata(&path).map(|m| m.len() as i64 > limit).unwrap_or(false) {
				if let Err(e) = trim(&path, (limit as f64 * TRIM_TARGET_FRACTION) as i64, limit) {
					debug(&format!("Log culling was unable to trim \"{}\"", path.display()), e);
				}
			}
		}
	}
}

fn is_log_file_name(name: &str) -> bool {
	// PingTracer_yyyy_MM.txt
	let lower = name.to_ascii_lowercase();
	let Some(rest) = lower.strip_prefix(&format!("{}_", PREFIX.to_ascii_lowercase())) else { return false };
	let b = rest.as_bytes();
	rest.len() == 11
		&& b[..4].iter().all(u8::is_ascii_digit)
		&& b[4] == b'_'
		&& b[5..7].iter().all(u8::is_ascii_digit)
		&& &rest[7..] == ".txt"
}

/// Keeps the newest whole lines of the current log file, about `target_bytes` of them.  Holds the log's lock throughout, so
/// no line is written meanwhile.
fn trim(path: &Path, target_bytes: i64, limit: i64) -> std::io::Result<()> {
	let mut st = STATE.lock().unwrap();
	st.file = None; // reopened by the next line
	let mut src = File::open(path)?;
	let length = src.metadata()?.len() as i64;
	if length <= target_bytes {
		return Ok(());
	}
	src.seek(SeekFrom::Start((length - target_bytes).max(0) as u64))?;
	let mut kept = Vec::new();
	src.read_to_end(&mut kept)?;
	drop(src);
	// Start at the beginning of a line.
	let start = kept.iter().position(|&b| b == b'\n').map(|i| i + 1).unwrap_or(kept.len());
	let removed = length - (kept.len() - start) as i64;
	let temp = path.with_extension("txt.trim");
	{
		let mut dst = File::create(&temp)?;
		let notice = format!(
			"{}\tLog culling deleted the oldest {} bytes of this log file to stay under the log size limit of {} bytes.\r\n",
			timestamp(),
			removed,
			limit
		);
		dst.write_all(notice.as_bytes())?;
		dst.write_all(&kept[start..])?;
		dst.sync_all()?;
	}
	fs::rename(&temp, path).inspect_err(|_| {
		let _ = fs::remove_file(&temp);
	})
}
