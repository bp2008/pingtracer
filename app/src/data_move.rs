//! Moves the data folder from the person's own application data (`%APPDATA%\PingTracer\pt3`), where versions up to
//! 3.0.0-dev6 kept it, to the one that everyone on the computer shares (`%ProgramData%\PingTracer`).  PingTracer's settings
//! are for the whole computer: it monitors as a service, and serves a web interface.
//!
//! The move happens when a window starts, or, if the service uses the folder, when the installer updates the service, whose
//! command line names the folder.  It needs the folder to itself: while another PingTracer uses the old folder, it stays in use.

use crate::storage::config_data::open_exclusive;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// In the new folder while things are being moved there, so that a move that was interrupted is continued.
const MOVING: &str = "moving-data.txt";
/// Held while moving, so that windows opened together do not disturb each other.
const MOVE_LOCK: &str = "moving-data.lock";
const INSTANCE_LOCK: &str = "PingTracer.lock";
/// Moved last: a folder without them is not in use yet.
const CONFIG_FILES: [&str; 2] = ["hosts.cfg", "settings.cfg"];

fn has_config(folder: &Path) -> bool {
	CONFIG_FILES.iter().any(|f| folder.join(f).is_file())
}

fn is_needed(old: &Path, new: &Path) -> bool {
	(has_config(old) && !has_config(new)) || (new.join(MOVING).is_file() && old.is_dir())
}

/// The data folder to use: `new`, after moving what is in `old` there if need be; or `old`, if it cannot be moved now.
/// `keep_old`: whether something needs the old folder to stay (the service is installed for it).  Returns messages for the
/// log, which is in that folder.
pub fn choose(old: &Path, new: &Path, keep_old: impl FnOnce() -> bool) -> (PathBuf, Vec<String>) {
	if !is_needed(old, new) {
		return (new.to_path_buf(), Vec::new());
	}
	if keep_old() {
		let m = format!("The data folder stays at \"{}\", because the PingTracer service uses it there.  Installing PingTracer with its installer moves it.", old.display());
		return (old.to_path_buf(), vec![m]);
	}
	match move_folder(old, new) {
		Ok(messages) => (new.to_path_buf(), messages),
		Err(e) => (old.to_path_buf(), vec![format!("Unable to move the data folder from \"{}\" to \"{}\" now: {e}", old.display(), new.display())]),
	}
}

/// Moves the contents of `old` to `new`, or leaves everything as it was and says why.  Does nothing if that is done
/// already.  Returns messages for the log.
pub fn move_folder(old: &Path, new: &Path) -> io::Result<Vec<String>> {
	create_shared(new)?;
	let deadline = Instant::now() + Duration::from_secs(60);
	let _moving = loop {
		if let Some(f) = open_exclusive(&new.join(MOVE_LOCK), true)? {
			break f;
		}
		if Instant::now() >= deadline {
			return Err(io::Error::other("another PingTracer is still moving it"));
		}
		std::thread::sleep(Duration::from_millis(100));
	};
	// Another PingTracer may have moved it meanwhile.
	if !is_needed(old, new) {
		return Ok(Vec::new());
	}
	let Some(lock) = open_exclusive(&old.join(INSTANCE_LOCK), true)? else {
		return Err(io::Error::other("another PingTracer is using it"));
	};
	fs::write(new.join(MOVING), format!("PingTracer is moving its data here from {}\r\n", old.display()))?;
	let result = move_entries(old, new);
	if !matches!(result, Err(ref e) if e.kind() == io::ErrorKind::Interrupted) {
		let _ = fs::remove_file(new.join(MOVING));
	}
	let copied = result?;
	drop(lock);
	let mut messages = Vec::new();
	if copied {
		messages.push(format!("Copied the data folder from \"{}\", which is on another drive, to \"{}\".  The old one is no longer used.", old.display(), new.display()));
	} else {
		// Only if they are empty: PingTracer 1.x and 2.x keep their files in the parent folder.
		let _ = fs::remove_dir(old).and_then(|_| old.parent().map_or(Ok(()), fs::remove_dir));
		messages.push(format!("Moved the data folder from \"{}\" to \"{}\".", old.display(), new.display()));
	}
	if let Err(e) = reset_permissions(new) {
		messages.push(format!("Unable to set the permissions of the files in \"{}\": {e}", new.display()));
	}
	Ok(messages)
}

/// Moves everything, the graph data first (the likeliest to fail, if a program has a file in it open) and the
/// configuration files last.  After a failure, moves back what was moved.  True if the files had to be copied instead.
fn move_entries(old: &Path, new: &Path) -> io::Result<bool> {
	let mut names: Vec<String> = fs::read_dir(old)?.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != INSTANCE_LOCK).collect();
	names.sort_by_key(|n| (CONFIG_FILES.iter().position(|c| c == n).map_or(0, |i| i + 1), n != "data"));
	let mut moved = Vec::new();
	for name in &names {
		let (from, to) = (old.join(name), new.join(name));
		let r = set_aside(&to).and_then(|_| fs::rename(&from, &to));
		let Err(e) = r else {
			moved.push((from, to));
			continue;
		};
		for (from, to) in moved.iter().rev() {
			if let Err(back) = fs::rename(to, from) {
				// What was moved stays there, and the next start continues.
				return Err(io::Error::new(io::ErrorKind::Interrupted, format!("{e}; and \"{}\" could not be moved back: {back}", to.display())));
			}
		}
		if e.kind() == io::ErrorKind::CrossesDevices {
			return copy_entries(old, new, &names).map(|_| true);
		}
		return Err(io::Error::new(e.kind(), format!("\"{}\": {e}", from.display())));
	}
	Ok(false)
}

/// For folders on different drives: copies everything, or nothing.
fn copy_entries(old: &Path, new: &Path, names: &[String]) -> io::Result<()> {
	for (i, name) in names.iter().enumerate() {
		if let Err(e) = copy(&old.join(name), &new.join(name)) {
			for n in &names[..=i] {
				let p = new.join(n);
				let _ = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
			}
			return Err(io::Error::new(e.kind(), format!("copying \"{}\": {e}", old.join(name).display())));
		}
	}
	Ok(())
}

fn copy(from: &Path, to: &Path) -> io::Result<()> {
	let kind = fs::symlink_metadata(from)?.file_type();
	if kind.is_dir() {
		fs::create_dir_all(to)?;
		for e in fs::read_dir(from)? {
			let e = e?;
			copy(&e.path(), &to.join(e.file_name()))?;
		}
	} else if kind.is_file() {
		fs::copy(from, to)?;
	}
	// Links (data/by-name) are made again where they are needed.
	Ok(())
}

/// Renames what is already in the way in the new folder (nothing, normally).
fn set_aside(path: &Path) -> io::Result<()> {
	if fs::symlink_metadata(path).is_err() {
		return Ok(());
	}
	let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
	let aside = (1..1000).map(|i| path.with_file_name(format!("{name}.before-move-{i}"))).find(|p| fs::symlink_metadata(p).is_err());
	fs::rename(path, aside.ok_or_else(|| io::Error::other("too many earlier copies"))?)
}

/// Creates the shared folder, if it does not exist, so that everyone who uses this computer may change what is in it.
/// (By default they could not change each other's files, nor the service's.)
#[cfg(windows)]
pub fn create_shared(folder: &Path) -> io::Result<()> {
	use windows_sys::Win32::Foundation::{ERROR_ALREADY_EXISTS, LocalFree};
	use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
	use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
	use windows_sys::Win32::Storage::FileSystem::CreateDirectoryW;
	// Full control for SYSTEM and administrators, and "modify" for users; inherited by everything in the folder.
	const SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1301bf;;;BU)";
	if folder.is_dir() {
		return Ok(());
	}
	if let Some(p) = folder.parent() {
		fs::create_dir_all(p)?;
	}
	let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
	let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
	// SAFETY: a zero-terminated string; the function allocates the descriptor, freed below.
	if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide(SDDL).as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
		return Err(io::Error::last_os_error());
	}
	let sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
	// SAFETY: a zero-terminated path and valid security attributes.
	let ok = unsafe { CreateDirectoryW(wide(&folder.to_string_lossy()).as_ptr(), &sa) };
	let e = io::Error::last_os_error();
	unsafe { LocalFree(sd) };
	if ok == 0 && e.raw_os_error() != Some(ERROR_ALREADY_EXISTS as i32) { Err(e) } else { Ok(()) }
}

#[cfg(not(windows))]
pub fn create_shared(folder: &Path) -> io::Result<()> {
	fs::create_dir_all(folder)
}

/// Makes everything in the shared folder have the permissions of the folder: moved files keep those they had.
#[cfg(windows)]
pub fn reset_permissions(folder: &Path) -> io::Result<()> {
	icacls(&[&format!("{}\\*", folder.display()), "/reset", "/T", "/C", "/L", "/Q"])
}

#[cfg(not(windows))]
pub fn reset_permissions(_folder: &Path) -> io::Result<()> {
	Ok(())
}

/// Runs Windows' own tool for file permissions.
#[cfg(windows)]
pub fn icacls(args: &[&str]) -> io::Result<()> {
	use std::os::windows::process::CommandExt;
	const CREATE_NO_WINDOW: u32 = 0x0800_0000;
	let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
	let out = std::process::Command::new(Path::new(&root).join(r"System32\icacls.exe")).args(args).creation_flags(CREATE_NO_WINDOW).output()?;
	if out.status.success() {
		return Ok(());
	}
	let text = String::from_utf8_lossy(&out.stderr).trim().to_string();
	Err(io::Error::other(if text.is_empty() { format!("icacls failed ({})", out.status) } else { text }))
}

#[cfg(test)]
mod tests {
	use super::*;

	struct Folders(PathBuf);

	impl Folders {
		/// An old data folder with PingTracer 2's settings beside it, and the path of the new one.
		fn new(name: &str) -> Folders {
			let d = std::env::temp_dir().join(format!("pt-data-move-{name}-{}", std::process::id()));
			let _ = fs::remove_dir_all(&d);
			let f = Folders(d);
			let old = f.old();
			fs::create_dir_all(old.join("data").join("by-guid").join("g")).unwrap();
			fs::create_dir_all(old.join("Logs")).unwrap();
			for (p, text) in [("data/by-guid/g/x", "graph"), ("Logs/PingTracer_2026_12.txt", "log"), ("hosts.cfg", "hosts"), ("settings.cfg", "settings")] {
				fs::write(old.join(p), text).unwrap();
			}
			fs::write(f.0.join("roaming").join("PingTracer").join("settings.cfg"), "version 2").unwrap();
			f
		}
		fn old(&self) -> PathBuf {
			self.0.join("roaming").join("PingTracer").join("pt3")
		}
		fn new_folder(&self) -> PathBuf {
			self.0.join("programdata").join("PingTracer")
		}
		fn is_whole(folder: &Path) -> bool {
			[("data/by-guid/g/x", "graph"), ("Logs/PingTracer_2026_12.txt", "log"), ("hosts.cfg", "hosts"), ("settings.cfg", "settings")]
				.iter()
				.all(|(p, text)| fs::read_to_string(folder.join(p)).is_ok_and(|t| t == *text))
		}
	}

	impl Drop for Folders {
		fn drop(&mut self) {
			let _ = fs::remove_dir_all(&self.0);
		}
	}

	#[test]
	fn moves_once() {
		let f = Folders::new("once");
		let (old, new) = (f.old(), f.new_folder());
		let (used, messages) = choose(&old, &new, || false);
		assert_eq!(used, new);
		assert_eq!(messages.len(), 1, "{messages:?}");
		assert!(Folders::is_whole(&new) && !old.exists() && !new.join(MOVING).exists() && !new.join(MOVE_LOCK).exists());
		assert_eq!(fs::read_to_string(old.with_file_name("settings.cfg")).unwrap(), "version 2");
		// Another person's old folder is left alone.
		fs::create_dir_all(&old).unwrap();
		fs::write(old.join("settings.cfg"), "someone else's").unwrap();
		assert_eq!(choose(&old, &new, || false), (new.clone(), vec![]));
		assert!(old.join("settings.cfg").is_file() && Folders::is_whole(&new));
	}

	#[test]
	fn windows_opened_together_agree() {
		let f = Folders::new("together");
		let used: Vec<PathBuf> = std::thread::scope(|s| {
			let t: Vec<_> = (0..8).map(|_| s.spawn(|| choose(&f.old(), &f.new_folder(), || false).0)).collect();
			t.into_iter().map(|t| t.join().unwrap()).collect()
		});
		assert!(used.iter().all(|u| *u == f.new_folder()), "{used:?}");
		assert!(Folders::is_whole(&f.new_folder()));
	}

	#[test]
	fn stays_while_in_use() {
		let f = Folders::new("in-use");
		let (old, new) = (f.old(), f.new_folder());
		assert_eq!(choose(&old, &new, || true).0, old);
		let lock = open_exclusive(&old.join(INSTANCE_LOCK), true).unwrap().unwrap();
		assert_eq!(choose(&old, &new, || false).0, old);
		assert!(Folders::is_whole(&old) && !has_config(&new));
		drop(lock);
		assert_eq!(choose(&old, &new, || false).0, new);
		assert!(Folders::is_whole(&new));
	}

	/// A program that has one of the files open (without sharing deletion) keeps its folder from moving: nothing moves.
	#[cfg(windows)]
	#[test]
	fn a_failure_leaves_everything_as_it_was() {
		use std::os::windows::fs::OpenOptionsExt;
		let f = Folders::new("failure");
		let (old, new) = (f.old(), f.new_folder());
		let open = fs::OpenOptions::new().read(true).share_mode(1).open(old.join("hosts.cfg")).unwrap();
		let (used, messages) = choose(&old, &new, || false);
		assert_eq!(used, old, "{messages:?}");
		assert!(Folders::is_whole(&old) && !has_config(&new) && !new.join("data").exists() && !new.join(MOVING).exists());
		drop(open);
		assert_eq!(choose(&old, &new, || false).0, new);
	}

	#[test]
	fn continues_an_interrupted_move() {
		let f = Folders::new("interrupted");
		let (old, new) = (f.old(), f.new_folder());
		create_shared(&new).unwrap();
		fs::write(new.join(MOVING), "").unwrap();
		for n in ["data", "hosts.cfg"] {
			fs::rename(old.join(n), new.join(n)).unwrap();
		}
		assert_eq!(choose(&old, &new, || false).0, new);
		assert!(Folders::is_whole(&new) && !old.exists() && !new.join(MOVING).exists());
	}

	#[test]
	fn copies_between_drives_and_keeps_what_was_there() {
		let f = Folders::new("copy");
		let (old, new) = (f.old(), f.new_folder());
		create_shared(&new).unwrap();
		copy_entries(&old, &new, &["data".into(), "Logs".into(), "hosts.cfg".into(), "settings.cfg".into()]).unwrap();
		assert!(Folders::is_whole(&new) && Folders::is_whole(&old));
		// Something at the new place already is renamed, never overwritten.
		set_aside(&new.join("Logs")).unwrap();
		assert!(new.join("Logs.before-move-1").join("PingTracer_2026_12.txt").is_file() && !new.join("Logs").exists());
	}
}
