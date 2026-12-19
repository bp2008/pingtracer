//! Windows that open when the user signs in: shortcuts in the Startup folder on Windows, autostart entries
//! (`~/.config/autostart/*.desktop`) on Linux.  Each shortcut runs PingTracer with a window's arguments (see
//! window_args.rs), so a layout of several windows is several shortcuts.
//!
//! Only shortcuts that run a PingTracer executable are listed, including those made for PingTracer 2, whose arguments
//! this version understands too.

use serde_json::{Value, json};
use std::path::{Path, PathBuf};

/// A shortcut in the startup folder.
pub struct Entry {
	/// Its file name in the startup folder.
	pub file: String,
	pub name: String,
	pub exe: String,
	/// Its arguments as one command line (see window_args::join).
	pub args: String,
	pub working_dir: String,
}

impl Entry {
	pub fn to_json(&self, this_exe: &str) -> Value {
		json!({
			"file": self.file,
			"name": self.name,
			"exe": self.exe,
			"args": self.args,
			"workingDir": self.working_dir,
			"thisExe": crate::service::same_path(&self.exe, this_exe),
		})
	}
}

/// A file name for a shortcut called `name`, without the characters file names may not have.
fn file_stem(name: &str) -> String {
	let s: String = name.chars().filter(|c| !c.is_control() && !"<>:\"/\\|?*".contains(*c)).collect();
	let s = s.trim().trim_end_matches('.').trim();
	let s: String = s.chars().take(80).collect();
	if s.is_empty() { "PingTracer".into() } else { s }
}

/// The path of an existing shortcut, given its file name (never a path outside the startup folder).
fn existing(folder: &Path, file: &str, ext: &str) -> Result<PathBuf, String> {
	if file.contains(['/', '\\']) || file.starts_with('.') || !file.to_ascii_lowercase().ends_with(ext) {
		return Err("Not a shortcut in the startup folder.".into());
	}
	let p = folder.join(file);
	if !p.is_file() {
		return Err(format!("{file} is no longer in the startup folder."));
	}
	Ok(p)
}

/// A path for a new shortcut that is not taken: "name.ext", or "name (2).ext" and so on.
fn unused(folder: &Path, name: &str, ext: &str) -> PathBuf {
	let stem = file_stem(name);
	let mut p = folder.join(format!("{stem}{ext}"));
	let mut n = 2;
	while p.exists() {
		p = folder.join(format!("{stem} ({n}){ext}"));
		n += 1;
	}
	p
}

fn is_pingtracer(exe: &str) -> bool {
	Path::new(exe.trim()).file_stem().is_some_and(|s| s.to_string_lossy().to_ascii_lowercase().starts_with("pingtracer"))
}

/// For other shortcuts PingTracer makes (storage::name_links).
#[cfg(windows)]
pub(crate) use platform::{new_link, text, with_com};

#[cfg(windows)]
mod platform {
	use super::*;
	use windows::Win32::System::Com::{
		CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, STGM_READ,
	};
	use windows::Win32::UI::Shell::{FOLDERID_Startup, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellLink};
	use windows::core::{HSTRING, Interface, PCWSTR};

	const EXT: &str = ".lnk";

	pub fn system_folder() -> Result<PathBuf, String> {
		// SAFETY: the returned string is freed with CoTaskMemFree, as the function requires.
		unsafe {
			let p = SHGetKnownFolderPath(&FOLDERID_Startup, KF_FLAG_DEFAULT, None).map_err(|e| format!("The startup folder is unknown: {e}"))?;
			let s = p.to_string().unwrap_or_default();
			CoTaskMemFree(Some(p.0 as *const _));
			Ok(PathBuf::from(s))
		}
	}

	/// Runs `f` with COM initialized on this thread.
	pub(crate) fn with_com<T>(f: impl FnOnce() -> windows::core::Result<T>) -> Result<T, String> {
		// SAFETY: balanced by CoUninitialize when it succeeded (S_FALSE too: already initialized here).
		let init = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
		let r = f().map_err(|e| e.message().to_string());
		if init.is_ok() {
			unsafe { CoUninitialize() };
		}
		r
	}

	/// A new shell shortcut object, and its file interface.
	pub(crate) fn new_link() -> windows::core::Result<(IShellLinkW, IPersistFile)> {
		// SAFETY: creating the shell's own shortcut object.
		let link: IShellLinkW = unsafe { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)? };
		let file: IPersistFile = link.cast()?;
		Ok((link, file))
	}

	/// The text before the first null in `buf`.
	pub(crate) fn text(buf: &[u16]) -> String {
		let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
		String::from_utf16_lossy(&buf[..end])
	}

	fn read(path: &Path) -> windows::core::Result<Entry> {
		let (link, file) = new_link()?;
		let mut path_buf = vec![0u16; 2048];
		let mut args_buf = vec![0u16; 8192];
		let mut dir_buf = vec![0u16; 2048];
		// SAFETY: buffers for the strings; no find data is asked for.
		unsafe {
			file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
			let _ = link.GetPath(&mut path_buf, std::ptr::null_mut(), 0);
			let _ = link.GetArguments(&mut args_buf);
			let _ = link.GetWorkingDirectory(&mut dir_buf);
		}
		Ok(Entry {
			file: path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
			name: path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
			exe: text(&path_buf),
			args: text(&args_buf),
			working_dir: text(&dir_buf),
		})
	}

	fn write(path: &Path, existing: bool, exe: &str, args: Option<&str>, working_dir: &str) -> windows::core::Result<()> {
		let (link, file) = new_link()?;
		let (exe, dir) = (HSTRING::from(exe), HSTRING::from(working_dir));
		let target = HSTRING::from(path.as_os_str());
		// SAFETY: the strings live until the calls return.
		unsafe {
			if existing {
				file.Load(&target, STGM_READ)?;
			}
			link.SetPath(PCWSTR(exe.as_ptr()))?;
			if let Some(a) = args {
				let a = HSTRING::from(a);
				link.SetArguments(PCWSTR(a.as_ptr()))?;
			}
			link.SetWorkingDirectory(PCWSTR(dir.as_ptr()))?;
			if !existing {
				let d = HSTRING::from("PingTracer");
				link.SetDescription(PCWSTR(d.as_ptr()))?;
			}
			file.Save(PCWSTR(target.as_ptr()), true)?;
		}
		Ok(())
	}

	pub fn list() -> Result<Vec<Entry>, String> {
		let folder = super::folder()?;
		let Ok(dir) = std::fs::read_dir(&folder) else { return Ok(Vec::new()) };
		let paths: Vec<PathBuf> = dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("lnk"))).collect();
		with_com(|| {
			let mut out = Vec::new();
			for p in paths {
				match read(&p) {
					Ok(e) if is_pingtracer(&e.exe) => out.push(e),
					Ok(_) => {}
					Err(e) => crate::logger::debug(&format!("Unable to read {}", p.display()), e.message()),
				}
			}
			Ok(out)
		})
	}

	pub fn add(name: &str, exe: &str, args: &str, working_dir: &str) -> Result<String, String> {
		let path = unused(&super::folder()?, name, EXT);
		with_com(|| write(&path, false, exe, Some(args), working_dir))?;
		Ok(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
	}

	/// Points a shortcut at `exe` (with its folder as the working folder), with new arguments if given.
	pub fn update(file: &str, exe: &str, args: Option<&str>, working_dir: &str) -> Result<(), String> {
		let path = existing(&super::folder()?, file, EXT)?;
		with_com(|| write(&path, true, exe, args, working_dir))
	}

	/// Moves a shortcut to the Recycle Bin.
	pub fn remove(file: &str) -> Result<(), String> {
		use windows_sys::Win32::UI::Shell::{FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW, SHFileOperationW};
		let path = existing(&super::folder()?, file, EXT)?;
		// The list of files ends with two zeros.
		let from: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0, 0]).collect();
		let mut op = SHFILEOPSTRUCTW {
			hwnd: std::ptr::null_mut(),
			wFunc: FO_DELETE,
			pFrom: from.as_ptr(),
			pTo: std::ptr::null(),
			fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
			fAnyOperationsAborted: 0,
			hNameMappings: std::ptr::null_mut(),
			lpszProgressTitle: std::ptr::null(),
		};
		// SAFETY: the structure and its strings are valid for the call.
		let r = unsafe { SHFileOperationW(&mut op) };
		if r != 0 || path.exists() { Err(format!("Unable to remove {file} (error {r}).")) } else { Ok(()) }
	}

	/// Opens the shortcut, as signing in will.
	pub fn launch(file: &str) -> Result<(), String> {
		let path = existing(&super::folder()?, file, EXT)?;
		crate::host::shell_open(&path.to_string_lossy())
	}
}

#[cfg(target_os = "linux")]
mod platform {
	use super::*;
	use crate::window_args::{join, quote, split};

	const EXT: &str = ".desktop";

	pub fn system_folder() -> Result<PathBuf, String> {
		let config = std::env::var_os("XDG_CONFIG_HOME")
			.map(PathBuf::from)
			.filter(|p| p.is_absolute())
			.or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
			.ok_or("The home folder is unknown.")?;
		Ok(config.join("autostart"))
	}

	/// A desktop entry's value with its escapes (\s, \n, \t, \r, \\) undone.
	fn unescape(v: &str) -> String {
		let mut out = String::new();
		let mut it = v.chars();
		while let Some(c) = it.next() {
			if c != '\\' {
				out.push(c);
				continue;
			}
			match it.next() {
				Some('s') => out.push(' '),
				Some('n') => out.push('\n'),
				Some('t') => out.push('\t'),
				Some('r') => out.push('\r'),
				Some(o) => out.push(o),
				None => out.push('\\'),
			}
		}
		out
	}

	fn escape(v: &str) -> String {
		v.replace('\\', "\\\\").replace('\n', "\\n").replace('\t', "\\t").replace('\r', "\\r")
	}

	fn value<'a>(text: &'a str, key: &str) -> Option<&'a str> {
		text.lines().find_map(|l| l.strip_prefix(key).and_then(|r| r.trim_start().strip_prefix('=')).map(str::trim))
	}

	fn read(path: &Path) -> Option<Entry> {
		let text = std::fs::read_to_string(path).ok()?;
		let exec = split(&unescape(value(&text, "Exec")?));
		let (exe, rest) = exec.split_first()?;
		Some(Entry {
			file: path.file_name()?.to_string_lossy().into_owned(),
			name: value(&text, "Name").map(unescape).unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()),
			exe: exe.clone(),
			args: join(rest),
			working_dir: value(&text, "Path").map(unescape).unwrap_or_default(),
		})
	}

	fn exec_line(exe: &str, args: &str) -> String {
		escape(&format!("{} {}", quote(exe), args).trim().to_string())
	}

	pub fn list() -> Result<Vec<Entry>, String> {
		let Ok(dir) = std::fs::read_dir(super::folder()?) else { return Ok(Vec::new()) };
		Ok(dir.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "desktop")).filter_map(|p| read(&p)).filter(|e| is_pingtracer(&e.exe)).collect())
	}

	pub fn add(name: &str, exe: &str, args: &str, working_dir: &str) -> Result<String, String> {
		let folder = super::folder()?;
		std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
		let path = unused(&folder, name, EXT);
		let text = format!(
			"[Desktop Entry]\nType=Application\nName={}\nComment=PingTracer\nExec={}\nPath={}\nTerminal=false\nX-GNOME-Autostart-enabled=true\n",
			escape(name),
			exec_line(exe, args),
			escape(working_dir)
		);
		std::fs::write(&path, text).map_err(|e| e.to_string())?;
		Ok(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())
	}

	pub fn update(file: &str, exe: &str, args: Option<&str>, working_dir: &str) -> Result<(), String> {
		let path = existing(&super::folder()?, file, EXT)?;
		let old = read(&path).ok_or("Unable to read the shortcut.")?;
		let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
		let exec = exec_line(exe, args.unwrap_or(&old.args));
		let mut has_path = false;
		let mut lines: Vec<String> = text
			.lines()
			.map(|l| {
				if value(l, "Exec").is_some() {
					format!("Exec={exec}")
				} else if value(l, "Path").is_some() {
					has_path = true;
					format!("Path={}", escape(working_dir))
				} else {
					l.to_string()
				}
			})
			.collect();
		if !has_path {
			lines.push(format!("Path={}", escape(working_dir)));
		}
		std::fs::write(&path, lines.join("\n") + "\n").map_err(|e| e.to_string())
	}

	pub fn remove(file: &str) -> Result<(), String> {
		std::fs::remove_file(existing(&super::folder()?, file, EXT)?).map_err(|e| e.to_string())
	}

	pub fn launch(file: &str) -> Result<(), String> {
		let e = read(&existing(&super::folder()?, file, EXT)?).ok_or("Unable to read the shortcut.")?;
		let mut cmd = std::process::Command::new(&e.exe);
		cmd.args(split(&e.args));
		if !e.working_dir.is_empty() {
			cmd.current_dir(&e.working_dir);
		}
		cmd.spawn().map(|_| ()).map_err(|err| format!("Unable to start {}: {err}", e.exe))
	}
}

#[cfg(not(any(windows, target_os = "linux")))]
mod platform {
	use super::*;
	const UNSUPPORTED: &str = "Opening windows at sign-in is not supported on this platform yet.";
	pub fn system_folder() -> Result<PathBuf, String> {
		Err(UNSUPPORTED.into())
	}
	pub fn list() -> Result<Vec<Entry>, String> {
		Err(UNSUPPORTED.into())
	}
	pub fn add(_: &str, _: &str, _: &str, _: &str) -> Result<String, String> {
		Err(UNSUPPORTED.into())
	}
	pub fn update(_: &str, _: &str, _: Option<&str>, _: &str) -> Result<(), String> {
		Err(UNSUPPORTED.into())
	}
	pub fn remove(_: &str) -> Result<(), String> {
		Err(UNSUPPORTED.into())
	}
	pub fn launch(_: &str) -> Result<(), String> {
		Err(UNSUPPORTED.into())
	}
}

pub use platform::{add, launch, list, remove, update};

/// The startup folder, or for testing, the folder in the environment variable PINGTRACER_STARTUP_FOLDER.
pub fn folder() -> Result<PathBuf, String> {
	match std::env::var_os("PINGTRACER_STARTUP_FOLDER").filter(|f| !f.is_empty()) {
		Some(f) => Ok(PathBuf::from(f)),
		None => platform::system_folder(),
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn makes_file_names() {
		assert_eq!(file_stem("PingTracer: a/b?"), "PingTracer ab");
		assert_eq!(file_stem("  ..  "), "PingTracer");
		assert!(is_pingtracer(r"C:\x\PingTracer.exe"));
		assert!(is_pingtracer("/opt/PingTracer"));
		assert!(!is_pingtracer(r"C:\x\OpenRGB.exe"));
	}
}
