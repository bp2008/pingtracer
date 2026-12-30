//! Replacing the installed program (an upgrade or a downgrade) without the user having to close or open anything, and
//! removing it.  The installer (installer/PingTracer.iss) runs this executable with one of the [`COMMANDS`]:
//!
//! 1. [`PREPARE`], from the new version, before any file is replaced: closes the PingTracer windows and stops the service,
//!    and writes down what ran, in the `update` folder of the shared data folder.
//! 2. The installer replaces the program.
//! 3. [`FINISH`], from the installed new version: points the service at it (moving the data folder of earlier versions),
//!    and starts it if it ran.
//! 4. [`REOPEN`], as the person who runs the installer rather than as administrator: opens the windows again.
//!
//! If the installer stops halfway, [`CANCEL`] and [`REOPEN`] put back what ran.  [`REMOVE`] is for the uninstaller.
//!
//! A window that closes while an update is under way (the [`CLOSING`] file is there) writes down where it is and what it
//! shows, and the one opened in its place reads that ([`reopened`]).  Versions before this one do not: their windows open
//! again with the arguments they had.
//!
//! Commands never show a window, as the installer may be silent.  They write errors to the file they are given.  Exit codes:
//! 0 done, 1 failed, 2 (only [`REMOVE`]) everything but the data was removed.

use crate::settings::{self, WindowParams, WindowState};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

pub const PREPARE: &str = "--prepare-update";
pub const FINISH: &str = "--finish-update";
pub const CANCEL: &str = "--cancel-update";
pub const REOPEN: &str = "--reopen-windows";
pub const REMOVE: &str = "--remove-installation";
pub const COMMANDS: [&str; 5] = [PREPARE, FINISH, CANCEL, REOPEN, REMOVE];

/// The argument of a window opened again: the file its predecessor wrote.
pub const REOPENED: &str = "reopened";

const FOLDER: &str = "update";
/// There while windows are being closed for an update.
const CLOSING: &str = "closing";
/// There if the service ran.
#[cfg_attr(not(windows), allow(dead_code))]
const SERVICE_RAN: &str = "service-ran";
const WINDOW_EXT: &str = "window";
const STATE_EXT: &str = "state";

fn folder() -> PathBuf {
	settings::shared_folder().join(FOLDER)
}

/// What a window that closed for an update showed, and where it was.
#[derive(Debug, Default, PartialEq)]
pub struct Reopened {
	pub state: Option<WindowState>,
	pub params: Option<WindowParams>,
}

/// Called when a window has closed: writes down how it was, if an update is why.
pub fn window_closed(state: Option<WindowState>, params: Option<WindowParams>, maximized: bool) {
	window_closed_in(&folder(), state, params, maximized);
}

fn window_closed_in(folder: &Path, state: Option<WindowState>, params: Option<WindowParams>, maximized: bool) {
	if !cfg!(windows) || !folder.join(CLOSING).is_file() {
		return;
	}
	let state = state.map(|mut s| {
		s.maximized = maximized;
		s.to_json()
	});
	let v = json!({ "state": state, "rect": params.map(|p| [p.x, p.y, p.w, p.h]) });
	if let Err(e) = fs::write(folder.join(format!("{}.{STATE_EXT}", std::process::id())), v.to_string()) {
		crate::logger::debug("Unable to save the window's state for the update", e);
	}
}

/// How the window that this one replaces was.  The file is used once.
pub fn reopened(file: &str) -> Option<Reopened> {
	let text = fs::read_to_string(file).ok()?;
	let _ = fs::remove_file(file);
	// The last window removes the folder.
	let _ = Path::new(file).parent().map(fs::remove_dir);
	let v: Value = serde_json::from_str(&text).ok()?;
	let rect: Vec<i32> = v["rect"].as_array().map(|a| a.iter().filter_map(|n| n.as_i64().map(|n| n as i32)).collect()).unwrap_or_default();
	Some(Reopened {
		state: v.get("state").filter(|s| s.is_object()).map(WindowState::from_json),
		params: if let [x, y, w, h] = rect[..] { Some(WindowParams { x, y, w, h }) } else { None },
	})
}

/// A window that was closed: its executable, and its arguments as they were on its command line.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Debug, PartialEq)]
struct ClosedWindow {
	exe: String,
	args: String,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl ClosedWindow {
	fn save(&self, folder: &Path, pid: u32) -> std::io::Result<()> {
		fs::write(folder.join(format!("{pid}.{WINDOW_EXT}")), json!({ "exe": self.exe, "args": self.args }).to_string())
	}

	/// The windows to open again, each with the file it wrote if it did.  Removes the list, so that they are only opened once.
	fn take_all(folder: &Path) -> Vec<(ClosedWindow, Option<PathBuf>)> {
		let mut out = Vec::new();
		let _ = fs::remove_file(folder.join(CLOSING));
		for e in fs::read_dir(folder).into_iter().flatten().flatten() {
			let p = e.path();
			if p.extension().is_none_or(|x| x != WINDOW_EXT) {
				continue;
			}
			let v = fs::read_to_string(&p).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).unwrap_or_default();
			let _ = fs::remove_file(&p);
			if let (Some(exe), Some(args)) = (v["exe"].as_str(), v["args"].as_str()) {
				let state = Some(p.with_extension(STATE_EXT)).filter(|s| s.is_file());
				out.push((ClosedWindow { exe: exe.into(), args: args.into() }, state));
			}
		}
		out
	}

	/// The arguments to open it with, without those that an earlier update gave it.
	fn arguments(&self, state: Option<&Path>) -> String {
		let mut args = self.args.clone();
		let flag = format!("--{REOPENED} ");
		if let Some(i) = args.find(&flag) {
			let rest = args[i + flag.len()..].to_string();
			let end = match rest.strip_prefix('"') {
				Some(r) => r.find('"').map(|n| n + 2),
				None => rest.find(' '),
			};
			args = format!("{}{}", &args[..i], end.map_or("", |n| &rest[n..]));
		}
		if let Some(s) = state {
			args = format!("{} {flag}{}", args.trim(), crate::service::quote_arg(&s.to_string_lossy()));
		}
		args.trim().to_string()
	}
}

/// Runs a command with its arguments; returns the exit code.
#[cfg(not(windows))]
pub fn run_command(command: &str, _args: &[String]) -> i32 {
	eprintln!("{command} is for the Windows installer.");
	1
}

#[cfg(windows)]
pub use platform::run_command;

#[cfg(windows)]
mod platform {
	use super::*;
	use crate::service;
	use std::os::windows::process::CommandExt;
	use std::time::{Duration, Instant};
	use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, UNICODE_STRING, WAIT_OBJECT_0};
	use windows_sys::Win32::System::Threading::{
		OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
	};
	use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};

	const CLOSE_TIMEOUT: Duration = Duration::from_secs(30);

	/// `prepare <installed exe> <error file>`, `finish <error file>`, `cancel <error file>`, `reopen [original]`,
	/// `remove <keep|delete> <error file>`.
	pub fn run_command(command: &str, args: &[String]) -> i32 {
		let arg = |i: usize| args.get(i).map(String::as_str).unwrap_or("");
		let mut code = 1;
		let (result, errors) = match command {
			PREPARE => (prepare(arg(0)), arg(1)),
			FINISH => (finish(), arg(0)),
			CANCEL => (cancel(), arg(0)),
			REOPEN => (reopen(arg(0) == "original"), ""),
			REMOVE => (remove(arg(0) == "delete", &mut code), arg(1)),
			_ => (Err(format!("Unknown command {command}")), ""),
		};
		let Err(e) = result else { return 0 };
		if !errors.is_empty() {
			// The mark at the start tells the installer that it is UTF-8.
			let _ = fs::write(errors, format!("\u{feff}{e}"));
		}
		code
	}

	fn prepare(installed: &str) -> Result<(), String> {
		let shared = settings::shared_folder();
		crate::data_move::create_shared(&shared).map_err(|e| format!("Unable to create {}: {e}", shared.display()))?;
		let folder = folder();
		let _ = fs::remove_dir_all(&folder);
		fs::create_dir_all(&folder).and_then(|_| fs::write(folder.join(CLOSING), "")).map_err(|e| format!("Unable to write to {}: {e}", folder.display()))?;
		// The windows first: when the service stops, a window that is open would begin to monitor.
		close_windows(installed, Some(&folder))?;
		let ran = service::stop_if_running().map_err(|e| format!("Unable to stop the PingTracer service: {e}"))?;
		if ran {
			let _ = fs::write(folder.join(SERVICE_RAN), "");
		}
		wait_until_unused(installed)
	}

	fn finish() -> Result<(), String> {
		let ran = service_ran();
		if service::query().state != service::State::NotInstalled {
			service::update(None, ran, true).map_err(|e| format!("Unable to update the PingTracer service: {e}"))?;
		}
		Ok(())
	}

	fn cancel() -> Result<(), String> {
		if service_ran() { service::start_installed().map_err(|e| format!("Unable to start the PingTracer service again: {e}")) } else { Ok(()) }
	}

	/// Whether the service ran before the update (true only once).
	fn service_ran() -> bool {
		fs::remove_file(folder().join(SERVICE_RAN)).is_ok()
	}

	/// Opens the windows that were closed again: with this executable, or with their own (`original`).
	fn reopen(original: bool) -> Result<(), String> {
		let folder = folder();
		let this = crate::host::this_exe();
		let mut failed = Vec::new();
		for (w, state) in ClosedWindow::take_all(&folder) {
			let exe = if original { w.exe.as_str() } else { this.as_str() };
			let mut c = std::process::Command::new(exe);
			if let Some(dir) = Path::new(exe).parent() {
				c.current_dir(dir);
			}
			if let Err(e) = c.raw_arg(w.arguments(state.as_deref())).spawn() {
				failed.push(format!("Unable to open {exe}: {e}"));
			}
		}
		// If no window is left that will.
		let _ = fs::remove_dir(&folder);
		if failed.is_empty() { Ok(()) } else { Err(failed.join("\n")) }
	}

	/// Removes what PingTracer put on this computer besides its program files, and with `delete_data` also its data.
	fn remove(delete_data: bool, code: &mut i32) -> Result<(), String> {
		let this = crate::host::this_exe();
		close_windows(&this, None)?;
		service::uninstall_if_runs(&this).map_err(|e| format!("Unable to uninstall the PingTracer service: {e}"))?;
		for e in crate::startup::list().unwrap_or_default().iter().filter(|e| service::same_path(&e.exe, &this)) {
			let _ = crate::startup::remove(&e.file);
		}
		wait_until_unused(&this)?;
		let _ = fs::remove_dir_all(folder());
		if delete_data {
			*code = 2;
			// The per-user folder: where the data is if it could not be moved.
			for f in [settings::shared_folder(), settings::per_user_folder()] {
				delete_data_folder(&f)?;
			}
		}
		Ok(())
	}

	fn delete_data_folder(folder: &Path) -> Result<(), String> {
		if !folder.is_dir() {
			return Ok(());
		}
		let failed = |e: &dyn std::fmt::Display| format!("Unable to delete PingTracer's data in {}: {e}", folder.display());
		// Another copy of PingTracer may be using it.
		let lock = crate::storage::config_data::open_exclusive(&folder.join("PingTracer.lock"), true).map_err(|e| failed(&e))?;
		if lock.is_none() {
			return Err(failed(&"another copy of PingTracer is using it"));
		}
		// A data directory that the settings put elsewhere: only what PingTracer made in it.
		let doc = crate::xml::load_file(&folder.join("settings.cfg")).ok().flatten();
		if let Some(d) = doc.and_then(|s| s.get_string("dataDirectory")).filter(|d| Path::new(d).is_absolute()) {
			use crate::storage::{config_data::BY_GUID_FOLDER, name_links};
			for sub in [name_links::FOLDER_NAME, BY_GUID_FOLDER] {
				let _ = fs::remove_dir_all(Path::new(&d).join(sub));
			}
		}
		drop(lock);
		// (Links in it are deleted, never what they lead to.)
		fs::remove_dir_all(folder).map_err(|e| failed(&e))?;
		let _ = folder.parent().filter(|_| settings::PT3_FOLDER == folder.file_name().unwrap_or_default().to_string_lossy()).map(fs::remove_dir);
		Ok(())
	}

	// ----- Windows and processes -----

	struct Process(HANDLE);
	impl Drop for Process {
		fn drop(&mut self) {
			// SAFETY: a handle from OpenProcess.
			unsafe { CloseHandle(self.0) };
		}
	}

	impl Process {
		fn open(pid: u32, access: u32) -> Option<Process> {
			// SAFETY: no pointers.
			let h = unsafe { OpenProcess(access, 0, pid) };
			(!h.is_null()).then_some(Process(h))
		}

		fn exe(&self) -> Option<String> {
			let mut buf = vec![0u16; 32768];
			let mut len = buf.len() as u32;
			// SAFETY: a valid handle and a buffer of the given size.
			let ok = unsafe { QueryFullProcessImageNameW(self.0, 0, buf.as_mut_ptr(), &mut len) };
			(ok != 0).then(|| String::from_utf16_lossy(&buf[..len as usize]))
		}

		fn command_line(&self) -> Option<String> {
			#[link(name = "ntdll")]
			unsafe extern "system" {
				fn NtQueryInformationProcess(process: HANDLE, class: i32, info: *mut core::ffi::c_void, len: u32, needed: *mut u32) -> i32;
			}
			const PROCESS_COMMAND_LINE_INFORMATION: i32 = 60; // Windows 8.1 and later
			let mut buf = vec![0u64; 8200]; // a UNICODE_STRING and its text, up to 65534 bytes
			let mut needed = 0;
			// SAFETY: a valid handle and an aligned buffer of the given size.
			let r = unsafe { NtQueryInformationProcess(self.0, PROCESS_COMMAND_LINE_INFORMATION, buf.as_mut_ptr() as _, (buf.len() * 8) as u32, &mut needed) };
			if r < 0 {
				return None;
			}
			// SAFETY: the function wrote the structure, whose text is in the same buffer.
			unsafe {
				let s = &*(buf.as_ptr() as *const UNICODE_STRING);
				Some(String::from_utf16_lossy(std::slice::from_raw_parts(s.Buffer, s.Length as usize / 2)))
			}
		}

		fn wait(&self, timeout: Duration) -> bool {
			// SAFETY: a valid handle with SYNCHRONIZE access.
			unsafe { WaitForSingleObject(self.0, timeout.as_millis() as u32) == WAIT_OBJECT_0 }
		}
	}

	/// The visible windows of PingTracer 3 on this desktop, with their processes.
	fn pingtracer_windows() -> Vec<(isize, u32)> {
		unsafe extern "system" fn each(h: HWND, out: LPARAM) -> i32 {
			let text = |n: i32, buf: &[u16]| String::from_utf16_lossy(&buf[..n.max(0) as usize]);
			let (mut class, mut title) = ([0u16; 64], [0u16; 64]);
			// SAFETY: a window handle from EnumWindows, buffers of the given sizes, and the vector passed below.
			unsafe {
				// The class that winit gives its windows (those of PingTracer 1.x and 2.x have another).
				if IsWindowVisible(h) != 0
					&& text(GetClassNameW(h, class.as_mut_ptr(), 64), &class) == "Window Class"
					&& text(GetWindowTextW(h, title.as_mut_ptr(), 64), &title).starts_with("PingTracer ")
				{
					let mut pid = 0;
					GetWindowThreadProcessId(h, &mut pid);
					(*(out as *mut Vec<(isize, u32)>)).push((h as isize, pid));
				}
			}
			1
		}
		let mut out: Vec<(isize, u32)> = Vec::new();
		// SAFETY: the callback only uses the vector during the call.
		unsafe { EnumWindows(Some(each), &mut out as *mut _ as LPARAM) };
		out
	}

	/// The arguments on a command line: what follows the executable, as it is.
	pub(super) fn arguments_of(command_line: &str) -> &str {
		let c = command_line.trim_start();
		match c.strip_prefix('"') {
			Some(r) => r.find('"').map_or("", |i| &r[i + 1..]),
			None => c.find(' ').map_or("", |i| &c[i..]),
		}
		.trim()
	}

	/// Whether an installed PingTracer replaces the window: it runs the installed program, or another copy (not a portable
	/// one) with the installed one's data.
	pub(super) fn is_replaced(exe: &str, data_folder: Option<&str>, installed: &str) -> bool {
		let ours = |f: &str| [settings::shared_folder(), settings::per_user_folder()].iter().any(|o| service::same_path(f, &o.to_string_lossy()));
		service::same_path(exe, installed) || (!settings::is_portable(Path::new(exe)) && data_folder.is_none_or(ours))
	}

	/// Closes the windows the way a person would, so that they save everything, and waits for them.  With `record`, writes
	/// each down there, to be opened again.  When uninstalling (without), only windows of `installed` are closed.
	fn close_windows(installed: &str, record: Option<&Path>) -> Result<(), String> {
		let mut closing: Vec<Process> = Vec::new();
		let mut seen = Vec::new();
		for (hwnd, pid) in pingtracer_windows() {
			let Some(p) = Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE) else { continue };
			let (Some(exe), Some(command_line)) = (p.exe(), p.command_line()) else { continue };
			let data = service::data_folder_of(&command_line);
			let wanted = if record.is_some() { is_replaced(&exe, data.as_deref(), installed) } else { service::same_path(&exe, installed) };
			if !wanted {
				continue;
			}
			if let Some(folder) = record.filter(|_| !seen.contains(&pid)) {
				let w = ClosedWindow { exe, args: arguments_of(&command_line).to_string() };
				w.save(folder, pid).map_err(|e| format!("Unable to write to {}: {e}", folder.display()))?;
			}
			seen.push(pid);
			// SAFETY: a window handle; if the window is gone, this fails harmlessly.
			unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
			closing.push(p);
		}
		let deadline = Instant::now() + CLOSE_TIMEOUT;
		if closing.iter().all(|p| p.wait(deadline.saturating_duration_since(Instant::now()))) {
			Ok(())
		} else {
			Err("A PingTracer window did not close.  Close it, then try again.".into())
		}
	}

	/// Waits until no process runs `exe` (besides this one): the service's ends a moment after it has stopped.
	fn wait_until_unused(exe: &str) -> Result<(), String> {
		let deadline = Instant::now() + Duration::from_secs(10);
		let name = Path::new(exe).file_name().unwrap_or_default().to_string_lossy().into_owned();
		loop {
			let used = crate::process_net::processes().into_iter().any(|(pid, n)| {
				n.eq_ignore_ascii_case(&name)
					&& pid != std::process::id()
					&& Process::open(pid, PROCESS_QUERY_LIMITED_INFORMATION).and_then(|p| p.exe()).is_some_and(|e| service::same_path(&e, exe))
			});
			if !used {
				return Ok(());
			}
			if Instant::now() >= deadline {
				return Err("PingTracer is still running, perhaps for another person who is signed in to this computer.  Close it, then try again.".into());
			}
			std::thread::sleep(Duration::from_millis(100));
		}
	}
}

#[cfg(all(test, windows))]
mod tests {
	use super::platform::{arguments_of, is_replaced};
	use super::*;

	fn temp(name: &str) -> PathBuf {
		let d = std::env::temp_dir().join(format!("pt-update-{name}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&d);
		fs::create_dir_all(&d).unwrap();
		d
	}

	#[test]
	fn a_window_is_opened_again_as_it_was() {
		let d = temp("state");
		let state = WindowState { view: "panes".into(), guid: None, layout: Some(r#"{"type":"pane","guid":"a \"b\""}"#.into()), graphs_only: true, maximized: false };
		let params = WindowParams { x: -1200, y: 40, w: 900, h: 700 };
		// No update under way: nothing is written.
		window_closed_in(&d, Some(state.clone()), Some(params), true);
		assert_eq!(fs::read_dir(&d).unwrap().count(), 0);

		fs::write(d.join(CLOSING), "").unwrap();
		let pid = std::process::id();
		let w = ClosedWindow { exe: r"C:\Old\PingTracer.exe".into(), args: r#"-h "my host" -s"#.into() };
		w.save(&d, pid).unwrap();
		window_closed_in(&d, Some(state.clone()), Some(params), true);
		let all = ClosedWindow::take_all(&d);
		assert_eq!(all.len(), 1);
		assert_eq!(all[0].0, w);
		let file = all[0].1.clone().unwrap();
		assert_eq!(reopened(&file.to_string_lossy()), Some(Reopened { state: Some(WindowState { maximized: true, ..state }), params: Some(params) }));
		// Everything is used once, and the folder is gone.
		assert!(ClosedWindow::take_all(&d).is_empty() && !d.exists());
	}

	#[test]
	fn arguments_for_the_new_window() {
		let w = |args: &str| ClosedWindow { exe: String::new(), args: args.into() };
		let file = Path::new(r"C:\Program Data\1.state");
		assert_eq!(w("").arguments(None), "");
		assert_eq!(w("-h a -s").arguments(None), "-h a -s");
		assert_eq!(w("-h a").arguments(Some(file)), r#"-h a --reopened "C:\Program Data\1.state""#);
		// Updated before: that update's file is no longer there.
		assert_eq!(w(r#"-h a --reopened "C:\Program Data\0.state""#).arguments(Some(file)), r#"-h a --reopened "C:\Program Data\1.state""#);
		assert_eq!(w(r"--reopened C:\0.state -h a").arguments(None), "-h a");
	}

	#[test]
	fn reads_command_lines() {
		assert_eq!(arguments_of(r#""C:\Program Files\PingTracer\PingTracer.exe" -h "a b" -s"#), r#"-h "a b" -s"#);
		assert_eq!(arguments_of(r"C:\PingTracer.exe"), "");
		assert_eq!(arguments_of(r"C:\PingTracer.exe  -m "), "-m");
	}

	#[test]
	fn replaces_the_right_windows() {
		let installed = r"C:\Program Files\PingTracer\PingTracer.exe";
		let shared = settings::shared_folder().to_string_lossy().into_owned();
		assert!(is_replaced(&installed.to_lowercase(), Some(r"D:\elsewhere"), installed));
		assert!(is_replaced(r"C:\Downloads\PingTracer.exe", None, installed));
		assert!(is_replaced(r"C:\Downloads\PingTracer.exe", Some(&shared), installed));
		assert!(!is_replaced(r"C:\Downloads\PingTracer.exe", Some(r"D:\elsewhere"), installed));
		assert!(!is_replaced(r"E:\PingTracer-Portable.exe", None, installed));
	}
}
