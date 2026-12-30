//! The application log: one text file per month in the data folder's `Logs` folder, named like the .NET build's
//! (`PingTracer_2026_12.txt`), kept with the event logs under a total size limit (see log_budget.rs).
//!
//! This is a few dozen lines of our own rather than a logging crate: no common crate writes monthly files and culls them by
//! total size, so a crate would add size without saving any code.

use crate::clock::local;
use crate::log_budget::{self, LogFile};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

const PREFIX: &str = "PingTracer";

static DIRECTORY: OnceLock<PathBuf> = OnceLock::new();
/// Held while writing to the current file or replacing it.
static WRITING: Mutex<()> = Mutex::new(());

/// Makes the log write to monthly files in `directory` (created when the first line is written).
pub fn init(directory: &Path) {
	let _ = DIRECTORY.set(directory.to_path_buf());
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
	let Some(dir) = DIRECTORY.get() else { return };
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
pub fn directory() -> Option<&'static Path> {
	DIRECTORY.get().map(PathBuf::as_path)
}

/// Keeps lines from being written while the current file is replaced.
pub fn lock_file() -> MutexGuard<'static, ()> {
	WRITING.lock().unwrap_or_else(PoisonError::into_inner)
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
	let Some(dir) = directory() else { return };
	let now = local::from_unix_ms(crate::clock::wall_clock_unix_ms());
	let path = dir.join(file_name(now.year, now.month));
	{
		let _writing = lock_file();
		// Opened for each line (they are few): another PingTracer that logs here too may have trimmed the file, by replacing it.
		let open = || OpenOptions::new().create(true).append(true).open(&path);
		let file = open().or_else(|_| {
			let _ = fs::create_dir_all(dir);
			open()
		});
		if file.and_then(|mut f| f.write_all(line.as_bytes())).is_err() {
			return;
		}
	}
	log_budget::grew(line.len());
}

/// The log files in `directory`, oldest first.
pub fn find_files(directory: &Path) -> Vec<LogFile> {
	let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
	let mut files: Vec<(String, LogFile)> = entries
		.flatten()
		.filter_map(|e| {
			let name = e.file_name().to_string_lossy().to_lowercase();
			let m = e.metadata().ok().filter(|m| m.is_file() && is_log_file_name(&name))?;
			Some((name, LogFile::new(e.path(), m.len())))
		})
		.collect();
	// The names sort by date because the year and month have fixed widths.
	files.sort_by(|a, b| a.0.cmp(&b.0));
	files.into_iter().map(|(_, f)| f).collect()
}

/// The first line of a log file whose oldest lines were deleted.
pub fn trim_notice(removed: u64, limit: u64) -> String {
	format!("{}\tLog culling deleted the oldest {removed} bytes of this log file to keep all logs under the log size limit of {limit} bytes.\r\n", timestamp())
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
