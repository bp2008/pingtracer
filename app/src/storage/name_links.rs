//! The `by-name` folder in the data directory: a link to each configuration's data directory, named for the
//! configuration.  The data directories are named for configuration GUIDs (`data/by-guid/<guid>/`), which say nothing
//! to a person looking for a configuration's files; `data/by-name/Home Internet/` leads to the same files.
//!
//! - **Windows:** directory junctions, which need no special rights (symbolic links do) and which every program follows
//!   like a folder.  A junction holds an absolute path, so a data folder that has moved (portable mode) has its
//!   junctions made again at the next [`sync`].  Where a junction cannot be made (FAT32 and exFAT drives, network
//!   shares), a shortcut (`Name.lnk`) is made instead, which Explorer opens like the folder.
//! - **Linux and other Unix systems:** symbolic links to `../by-guid/<guid>`, which stay correct when the data folder
//!   moves.
//!
//! The folder is PingTracer's: [`sync`] removes every link and shortcut in it that is not the one it wants, and leaves
//! anything else alone (and its names unused).  Only configurations whose data directory exists are linked: a link to
//! nothing would only mislead.
//!
//! Names are made from the configuration's name with the characters the platform does not allow in file names replaced
//! ([`safe_name`]), shortened to leave room in paths, and numbered when they would be the same: "Home", "Home (2)".
//! Names are compared without regard to case on every platform, so a data folder copied from Linux to Windows has no
//! names that clash.  A link keeps its name as long as it is still a name for its configuration, so numbers do not move
//! from one configuration to another when others are added or removed.

use super::config_data::{BY_GUID_FOLDER, config_dir, is_valid_guid};
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// The folder, in the data directory, holding the links.
pub const FOLDER_NAME: &str = "by-name";
/// The longest name made from a configuration's name, in characters, before a " (2)" that makes it unique.  Short enough
/// that paths through the links (the data directory, this folder, the name, a data file's name) stay well inside
/// Windows' 260-character limit for programs that have it, even when the data directory's own path is long.
pub const MAX_NAME_CHARS: usize = 60;
/// The longest name in bytes of UTF-8, for file systems that count bytes (most Linux file systems allow 255).
const MAX_NAME_BYTES: usize = 180;

/// Which platform's file name rules to follow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rules {
	Windows,
	Unix,
}

impl Rules {
	/// The rules of the platform PingTracer was built for.
	pub const NATIVE: Rules = if cfg!(windows) { Rules::Windows } else { Rules::Unix };
}

/// A configuration name made into a file name that `rules` allow, at most [`MAX_NAME_CHARS`] characters long (one more
/// if a reserved name needs a prefix).
///
/// - Control characters, and `/` (and on Windows `< > : " \ | ? *`), become `_`.
/// - Spaces are trimmed from both ends; on Windows, dots from the end too (Windows drops them).
/// - Windows: device names (CON, NUL, COM1 and so on, also with an extension) get a `_` in front.
/// - Unix: a leading dot (which would hide the link, or make "." or "..") becomes `_`.
/// - A name left empty becomes "Untitled".
pub fn safe_name(name: &str, rules: Rules) -> String {
	let bad = |c: char| c.is_control() || c == '/' || (rules == Rules::Windows && r#"<>:"\|?*"#.contains(c));
	let replaced: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
	let mut s = tidy(&replaced, rules).to_string();
	if s.chars().count() > MAX_NAME_CHARS || s.len() > MAX_NAME_BYTES {
		let mut short = String::new();
		for (i, c) in s.chars().enumerate() {
			if i == MAX_NAME_CHARS || short.len() + c.len_utf8() > MAX_NAME_BYTES {
				break;
			}
			short.push(c);
		}
		s = tidy(&short, rules).to_string();
	}
	if s.is_empty() {
		return "Untitled".into();
	}
	match rules {
		Rules::Windows if is_windows_device_name(&s) => s.insert(0, '_'),
		Rules::Unix if s.starts_with('.') => s.replace_range(..1, "_"),
		_ => {}
	}
	s
}

fn tidy(s: &str, rules: Rules) -> &str {
	match rules {
		Rules::Windows => s.trim().trim_end_matches(|c: char| c == '.' || c.is_whitespace()),
		Rules::Unix => s.trim(),
	}
}

/// True if Windows reserves `name` for a device ("CON", "nul.txt", "COM1", "LPT²" ...).
fn is_windows_device_name(name: &str) -> bool {
	let stem = name.split('.').next().unwrap_or("").trim_end().to_uppercase();
	let numbered = (stem.starts_with("COM") || stem.starts_with("LPT"))
		&& stem.chars().count() == 4
		&& matches!(stem.chars().nth(3), Some('0'..='9' | '¹' | '²' | '³'));
	numbered || matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
}

/// The key names are compared by: case is ignored on every platform.
fn key(name: &str) -> String {
	name.to_lowercase()
}

/// `base`, or `base (n)` from 2 on.
fn numbered(base: &str, n: u32) -> String {
	if n <= 1 { base.to_string() } else { format!("{base} ({n})") }
}

/// The n for which `name` is `numbered(base, n)` (case ignored), if it is one.
fn number_of(name: &str, base: &str) -> Option<u32> {
	let rest = key(name).strip_prefix(&key(base))?.to_string();
	if rest.is_empty() {
		return Some(1);
	}
	let digits = rest.strip_prefix(" (")?.strip_suffix(')')?;
	if digits.is_empty() || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
		return None;
	}
	digits.parse().ok().filter(|n| *n >= 2)
}

/// What [`sync`] did.
#[derive(Debug, Default)]
pub struct Outcome {
	pub created: usize,
	pub removed: usize,
	/// What could not be done, one message each.
	pub errors: Vec<String>,
}

/// A link or shortcut in the folder.
struct Link {
	path: PathBuf,
	/// Its name as shown: the file name, without `.lnk` for a shortcut.
	name: String,
	/// The configuration whose data directory (in this data directory) it leads to, if it leads to one.
	guid: Option<String>,
}

/// Serializes syncs in this process.  Another PingTracer instance using the same data folder may sync at the same time:
/// every step tolerates what that one does, and the next sync settles anything left.
static SYNC: Mutex<()> = Mutex::new(());

/// Makes the `by-name` folder in `data_root` hold one link for each configuration whose data directory exists, and
/// nothing else of its own.  `configs` gives each configuration's GUID and name; it is called once the sync has the
/// folder to itself in this process, so that the newest list wins.  Creates the folder only if there is something to
/// link, and removes it once it is empty.
pub fn sync(data_root: &Path, configs: impl FnOnce() -> Vec<(String, String)>) -> Outcome {
	let _guard = SYNC.lock().unwrap_or_else(|e| e.into_inner());
	let mut out = Outcome::default();
	let root = match std::path::absolute(data_root) {
		Ok(r) => r,
		Err(e) => {
			out.errors.push(format!("{}: {e}", data_root.display()));
			return out;
		}
	};
	// (GUID, name) of each configuration to link, in a fixed order for giving out numbers.
	let mut wanted: Vec<(String, String)> = Vec::new();
	for (guid, name) in configs() {
		if is_valid_guid(&guid) && !wanted.iter().any(|(g, _)| g.eq_ignore_ascii_case(&guid)) && config_dir(&root, &guid).is_dir() {
			wanted.push((guid, safe_name(&name, Rules::NATIVE)));
		}
	}
	wanted.sort_by(|a, b| key(&a.1).cmp(&key(&b.1)).then_with(|| a.0.cmp(&b.0)));

	let dir = root.join(FOLDER_NAME);
	if wanted.is_empty() && !dir.exists() {
		return out;
	}
	if let Err(e) = std::fs::create_dir_all(&dir) {
		out.errors.push(format!("{}: {e}", dir.display()));
		return out;
	}
	let entries = match std::fs::read_dir(&dir) {
		Ok(rd) => rd,
		Err(e) => {
			out.errors.push(format!("{}: {e}", dir.display()));
			return out;
		}
	};
	// Names in use (as keys): links kept, and anything that is not a link.
	let mut taken: HashSet<String> = HashSet::new();
	let mut links: Vec<Link> = Vec::new();
	for e in entries.flatten() {
		let path = e.path();
		match platform::inspect(&path) {
			Some((name, target)) => {
				let guid = target.and_then(|t| platform::guid_of(&t, &root));
				links.push(Link { path, name, guid });
			}
			None => {
				taken.insert(key(&e.file_name().to_string_lossy()));
			}
		}
	}

	// Keep each configuration's link if it has one with a name that is still its own (the lowest number, if several).
	let mut keep = vec![false; links.len()];
	let mut linked = vec![false; wanted.len()];
	for (w, (guid, base)) in wanted.iter().enumerate() {
		let best = links
			.iter()
			.enumerate()
			.filter(|(i, l)| !keep[*i] && l.guid.as_deref().is_some_and(|g| g.eq_ignore_ascii_case(guid)) && !taken.contains(&key(&l.name)))
			.filter_map(|(i, l)| number_of(&l.name, base).map(|n| (n, i)))
			.min();
		if let Some((_, i)) = best {
			keep[i] = true;
			linked[w] = true;
			taken.insert(key(&links[i].name));
		}
	}
	// Remove the rest, freeing their names.
	for (_, l) in links.iter().enumerate().filter(|(i, _)| !keep[*i]) {
		match platform::remove(&l.path) {
			Ok(()) => out.removed += 1,
			Err(e) => {
				out.errors.push(format!("Unable to remove {}: {e}", l.path.display()));
				taken.insert(key(&l.name));
			}
		}
	}
	// Link the configurations that have no link, each with the lowest free number.
	for ((guid, base), _) in wanted.iter().zip(&linked).filter(|(_, linked)| !**linked) {
		for n in 1.. {
			let name = numbered(base, n);
			if taken.contains(&key(&name)) {
				continue;
			}
			match platform::create(&dir, &name, &root, guid) {
				Ok(()) => {
					taken.insert(key(&name));
					out.created += 1;
					break;
				}
				// Made meanwhile, by another instance or a person: try the next number.
				Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 1000 => {
					taken.insert(key(&name));
				}
				Err(e) => {
					out.errors.push(format!("Unable to link {} to {guid}: {e}", dir.join(&name).display()));
					break;
				}
			}
		}
	}
	if wanted.is_empty() {
		// Fails, harmlessly, if anything is left in it.
		let _ = std::fs::remove_dir(&dir);
	}
	out
}

#[cfg(windows)]
mod platform {
	use super::*;

	/// The name and target of a junction, symbolic link or shortcut, or None for anything else.
	pub fn inspect(path: &Path) -> Option<(String, Option<PathBuf>)> {
		// Rust counts junctions as symbolic links (both are "name surrogates").
		let file_type = std::fs::symlink_metadata(path).ok()?.file_type();
		if file_type.is_symlink() {
			let name = path.file_name()?.to_string_lossy().into_owned();
			return Some((name, std::fs::read_link(path).ok()));
		}
		if file_type.is_file() && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")) {
			let name = path.file_stem()?.to_string_lossy().into_owned();
			return Some((name, read_shortcut(path)));
		}
		None
	}

	/// The GUID of the data directory `target` is, if it is one in `root`.
	pub fn guid_of(target: &Path, root: &Path) -> Option<String> {
		let guid = target.file_name()?.to_str()?;
		(is_valid_guid(guid) && comparable(target.parent()?) == comparable(&root.join(BY_GUID_FOLDER))).then(|| guid.to_string())
	}

	/// A path in a form for comparing: without a `\\?\` prefix, final backslash or case.
	fn comparable(p: &Path) -> String {
		let s = p.to_string_lossy().replace('/', "\\");
		let s = match s.strip_prefix(r"\\?\UNC\") {
			Some(rest) => format!(r"\\{rest}"),
			None => s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or(s),
		};
		s.trim_end_matches('\\').to_lowercase()
	}

	pub fn create(dir: &Path, name: &str, root: &Path, guid: &str) -> io::Result<()> {
		let target = config_dir(root, guid);
		let junction_error = match create_junction(&dir.join(name), &target) {
			Ok(()) => return Ok(()),
			Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(e),
			Err(e) => e,
		};
		let shortcut = dir.join(format!("{name}.lnk"));
		if shortcut.exists() {
			return Err(io::ErrorKind::AlreadyExists.into());
		}
		write_shortcut(&shortcut, &target).map_err(|e| io::Error::other(format!("{e} (and as a junction: {junction_error})")))
	}

	pub fn remove(path: &Path) -> io::Result<()> {
		// A junction (or a symbolic link to a directory) is removed as a directory, without touching its target.
		std::fs::remove_dir(path).or_else(|_| std::fs::remove_file(path))
	}

	const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
	const FSCTL_SET_REPARSE_POINT: u32 = 0x0009_00A4;
	const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
	const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
	/// The most a reparse point may hold (MAXIMUM_REPARSE_DATA_BUFFER_SIZE).
	const MAX_REPARSE_DATA: usize = 16 * 1024;

	/// Makes `link` a directory junction to `target`, which must be on a local drive (`X:\...`).
	pub fn create_junction(link: &Path, target: &Path) -> io::Result<()> {
		use std::os::windows::ffi::OsStrExt;
		use std::os::windows::fs::OpenOptionsExt;
		use std::os::windows::io::AsRawHandle;

		// The path as Windows shows it ("print name"), and as the file system follows it (NT form: \??\X:\...).
		let mut print: Vec<u16> = target.as_os_str().encode_wide().collect();
		if print.starts_with(&wide(r"\\?\")) {
			print.drain(..4);
		}
		let on_drive = print.len() >= 3 && print[1] == u16::from(b':') && print[2] == u16::from(b'\\') && char::from_u32(u32::from(print[0])).is_some_and(|c| c.is_ascii_alphabetic());
		if !on_drive {
			return Err(io::Error::new(io::ErrorKind::Unsupported, "a junction can only lead to a local drive"));
		}
		let substitute: Vec<u16> = wide(r"\??\").into_iter().chain(print.iter().copied()).collect();
		let (sub_bytes, print_bytes) = (substitute.len() * 2, print.len() * 2);
		// REPARSE_DATA_BUFFER for a mount point: tag, data length, reserved, then the offsets and lengths of the two
		// names (in bytes, without their terminating nulls), then the names, each null-terminated.
		let data_len = 8 + sub_bytes + 2 + print_bytes + 2;
		if 8 + data_len > MAX_REPARSE_DATA {
			return Err(io::Error::new(io::ErrorKind::InvalidInput, "the path is too long for a junction"));
		}
		let mut buf: Vec<u8> = Vec::with_capacity(8 + data_len);
		buf.extend(IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes());
		buf.extend((data_len as u16).to_le_bytes());
		buf.extend(0u16.to_le_bytes());
		for v in [0, sub_bytes, sub_bytes + 2, print_bytes] {
			buf.extend((v as u16).to_le_bytes());
		}
		for c in substitute.iter().chain(&[0]).chain(&print).chain(&[0]) {
			buf.extend(c.to_le_bytes());
		}

		std::fs::create_dir(link)?;
		let result = std::fs::OpenOptions::new()
			.write(true)
			.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS)
			.open(link)
			.and_then(|dir| {
				let mut returned = 0u32;
				// SAFETY: the buffer outlives the call, and no output buffer or overlapped I/O is used.
				let ok = unsafe {
					windows_sys::Win32::System::IO::DeviceIoControl(
						dir.as_raw_handle(),
						FSCTL_SET_REPARSE_POINT,
						buf.as_ptr().cast(),
						buf.len() as u32,
						std::ptr::null_mut(),
						0,
						&mut returned,
						std::ptr::null_mut(),
					)
				};
				if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
			});
		if result.is_err() {
			let _ = std::fs::remove_dir(link);
		}
		result
	}

	fn wide(s: &str) -> Vec<u16> {
		s.encode_utf16().collect()
	}

	pub fn write_shortcut(path: &Path, target: &Path) -> Result<(), String> {
		use windows::core::{HSTRING, PCWSTR};
		crate::startup::with_com(|| {
			let (link, file) = crate::startup::new_link()?;
			let (target, path) = (HSTRING::from(target.as_os_str()), HSTRING::from(path.as_os_str()));
			// SAFETY: the strings live until the calls return.
			unsafe {
				link.SetPath(PCWSTR(target.as_ptr()))?;
				file.Save(PCWSTR(path.as_ptr()), true)?;
			}
			Ok(())
		})
	}

	fn read_shortcut(path: &Path) -> Option<PathBuf> {
		use windows::Win32::System::Com::STGM_READ;
		use windows::core::HSTRING;
		let target = crate::startup::with_com(|| {
			let (link, file) = crate::startup::new_link()?;
			let mut buf = vec![0u16; 2048];
			// SAFETY: a buffer for the path; no find data is asked for.
			unsafe {
				file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)?;
				link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
			}
			Ok(crate::startup::text(&buf))
		});
		target.ok().filter(|t| !t.is_empty()).map(PathBuf::from)
	}
}

#[cfg(unix)]
mod platform {
	use super::*;
	use std::path::Component;

	/// The name and target of a symbolic link, or None for anything else.
	pub fn inspect(path: &Path) -> Option<(String, Option<PathBuf>)> {
		if !std::fs::symlink_metadata(path).ok()?.file_type().is_symlink() {
			return None;
		}
		Some((path.file_name()?.to_string_lossy().into_owned(), std::fs::read_link(path).ok()))
	}

	/// The GUID of the data directory `target` is, if it is `../by-guid/<guid>` (the form [`create`] makes).
	pub fn guid_of(target: &Path, _root: &Path) -> Option<String> {
		let mut parts = target.components();
		let (Some(Component::ParentDir), Some(Component::Normal(folder)), Some(Component::Normal(guid)), None) = (parts.next(), parts.next(), parts.next(), parts.next()) else { return None };
		let guid = guid.to_str()?;
		(folder == BY_GUID_FOLDER && is_valid_guid(guid)).then(|| guid.to_string())
	}

	pub fn create(dir: &Path, name: &str, _root: &Path, guid: &str) -> io::Result<()> {
		std::os::unix::fs::symlink(Path::new("..").join(BY_GUID_FOLDER).join(guid), dir.join(name))
	}

	pub fn remove(path: &Path) -> io::Result<()> {
		std::fs::remove_file(path)
	}
}

#[cfg(not(any(windows, unix)))]
mod platform {
	use super::*;

	pub fn inspect(_: &Path) -> Option<(String, Option<PathBuf>)> {
		None
	}

	pub fn guid_of(_: &Path, _: &Path) -> Option<String> {
		None
	}

	pub fn create(_: &Path, _: &str, _: &Path, _: &str) -> io::Result<()> {
		Err(io::ErrorKind::Unsupported.into())
	}

	pub fn remove(_: &Path) -> io::Result<()> {
		Err(io::ErrorKind::Unsupported.into())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	struct TempDir(PathBuf);

	impl TempDir {
		fn new(name: &str) -> TempDir {
			use std::sync::atomic::{AtomicU32, Ordering};
			static N: AtomicU32 = AtomicU32::new(0);
			let d = std::env::temp_dir().join(format!("pt-names-{name}-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
			let _ = std::fs::remove_dir_all(&d);
			std::fs::create_dir_all(&d).unwrap();
			TempDir(d)
		}
	}

	impl Drop for TempDir {
		fn drop(&mut self) {
			// Removes links without following them.
			let _ = std::fs::remove_dir_all(&self.0);
		}
	}

	const G1: &str = "11111111-1111-4111-8111-111111111111";
	const G2: &str = "22222222-2222-4222-8222-222222222222";
	const G3: &str = "33333333-3333-4333-8333-333333333333";
	const G4: &str = "44444444-4444-4444-8444-444444444444";

	/// A data directory with a configuration data directory (holding a file naming its GUID) for each of `guids`.
	fn data_root(name: &str, guids: &[&str]) -> TempDir {
		let t = TempDir::new(name);
		for g in guids {
			std::fs::create_dir_all(config_dir(&t.0, g)).unwrap();
			std::fs::write(config_dir(&t.0, g).join("which.txt"), g).unwrap();
		}
		t
	}

	fn list(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
		pairs.iter().map(|(g, n)| (g.to_string(), n.to_string())).collect()
	}

	/// The names in the by-name folder (shortcuts with `.lnk`), sorted.
	fn names(root: &Path) -> Vec<String> {
		let mut v: Vec<String> = std::fs::read_dir(root.join(FOLDER_NAME)).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
		v.sort();
		v
	}

	/// The GUID of the data directory the link called `name` leads to, read through the link.
	fn through(root: &Path, name: &str) -> String {
		std::fs::read_to_string(root.join(FOLDER_NAME).join(name).join("which.txt")).unwrap()
	}

	fn sync_ok(root: &Path, pairs: &[(&str, &str)]) -> Outcome {
		let out = sync(root, || list(pairs));
		assert!(out.errors.is_empty(), "{:?}", out.errors);
		out
	}

	#[test]
	fn safe_names_on_windows() {
		let w = |s| safe_name(s, Rules::Windows);
		assert_eq!(w("Home Internet"), "Home Internet");
		assert_eq!(w(r#"a/b\c:d*e?f"g<h>i|j"#), "a_b_c_d_e_f_g_h_i_j");
		assert_eq!(w("tab\there"), "tab_here");
		assert_eq!(w("  Game.exe. . "), "Game.exe");
		assert_eq!(w(" ... "), "Untitled");
		assert_eq!(w(""), "Untitled");
		assert_eq!(w("con"), "_con");
		assert_eq!(w("NUL.txt"), "_NUL.txt");
		assert_eq!(w("com1"), "_com1");
		assert_eq!(w("LPT²"), "_LPT²");
		assert_eq!(w("console"), "console");
		assert_eq!(w("COM10"), "COM10");
		assert_eq!(w("www.google.com ipv6"), "www.google.com ipv6");
	}

	#[test]
	fn safe_names_on_unix() {
		let u = |s| safe_name(s, Rules::Unix);
		assert_eq!(u(r#"a/b\c:d*e?f"g"#), r#"a_b\c:d*e?f"g"#);
		assert_eq!(u("nul\0x"), "nul_x");
		assert_eq!(u("."), "_");
		assert_eq!(u(".."), "_.");
		assert_eq!(u(".hidden"), "_hidden");
		assert_eq!(u("con"), "con");
		assert_eq!(u("ends with dot."), "ends with dot.");
		assert_eq!(u("   "), "Untitled");
	}

	#[test]
	fn long_names_are_shortened() {
		for rules in [Rules::Windows, Rules::Unix] {
			let long = "x".repeat(200);
			assert_eq!(safe_name(&long, rules), "x".repeat(MAX_NAME_CHARS));
			// Cut where it leaves a space or dot at the end: those are trimmed as usual.
			let s = safe_name(&format!("{} tail", "y".repeat(MAX_NAME_CHARS - 1)), rules);
			assert_eq!(s, "y".repeat(MAX_NAME_CHARS - 1));
			// Four-byte characters: limited by bytes, never split.
			let emoji = safe_name(&"🙂".repeat(100), rules);
			assert_eq!(emoji, "🙂".repeat(MAX_NAME_BYTES / 4));
			assert!(emoji.len() <= MAX_NAME_BYTES);
		}
	}

	#[test]
	fn numbers() {
		assert_eq!(numbered("Home", 1), "Home");
		assert_eq!(numbered("Home", 3), "Home (3)");
		assert_eq!(number_of("home", "Home"), Some(1));
		assert_eq!(number_of("HOME (12)", "Home"), Some(12));
		for not in ["Home (1)", "Home (02)", "Home (+2)", "Home ()", "Home (2) ", "Homes", "Hom"] {
			assert_eq!(number_of(not, "Home"), None, "{not}");
		}
	}

	#[test]
	fn links_each_configuration_with_data_once() {
		let t = data_root("basic", &[G1, G2, G3]);
		let out = sync_ok(&t.0, &[(G1, "Home"), (G2, "a/b"), (G3, "home"), (G4, "No data yet")]);
		assert_eq!(out.created, 3);
		assert_eq!(names(&t.0), vec!["Home", "a_b", "home (2)"]);
		assert_eq!(through(&t.0, "Home"), G1);
		assert_eq!(through(&t.0, "home (2)"), G3);
		assert_eq!(through(&t.0, "a_b"), G2);
		// Nothing changed: nothing done.
		let again = sync_ok(&t.0, &[(G1, "Home"), (G2, "a/b"), (G3, "home"), (G4, "No data yet")]);
		assert_eq!((again.created, again.removed), (0, 0));
		// The data directories are untouched by removing the folder.
		std::fs::remove_dir_all(t.0.join(FOLDER_NAME)).unwrap();
		assert!(config_dir(&t.0, G1).join("which.txt").is_file());
	}

	#[test]
	fn renames_and_deletions_follow_the_list() {
		let t = data_root("rename", &[G1, G2, G3]);
		sync_ok(&t.0, &[(G1, "Home"), (G2, "Home"), (G3, "Home")]);
		assert_eq!(names(&t.0), vec!["Home", "Home (2)", "Home (3)"]);
		// Renaming the first frees "Home"; the others keep their numbers.
		let out = sync_ok(&t.0, &[(G1, "Office"), (G2, "Home"), (G3, "Home")]);
		assert_eq!((out.created, out.removed), (1, 1));
		assert_eq!(names(&t.0), vec!["Home (2)", "Home (3)", "Office"]);
		assert_eq!(through(&t.0, "Home (3)"), G3);
		// A configuration that is deleted, or whose data directory is, loses its link.
		std::fs::remove_dir_all(config_dir(&t.0, G2)).unwrap();
		let out = sync_ok(&t.0, &[(G1, "Office"), (G2, "Home")]);
		assert_eq!((out.created, out.removed), (0, 2));
		assert_eq!(names(&t.0), vec!["Office"]);
		// A new configuration with a name in use gets the lowest free number.
		std::fs::create_dir(config_dir(&t.0, G4)).unwrap();
		sync_ok(&t.0, &[(G1, "Office"), (G4, "OFFICE")]);
		assert_eq!(names(&t.0), vec!["OFFICE (2)", "Office"]);
		// Nothing left to link: the folder goes.
		sync_ok(&t.0, &[]);
		assert!(!t.0.join(FOLDER_NAME).exists());
	}

	#[test]
	fn no_folder_without_data() {
		let t = data_root("empty", &[]);
		sync_ok(&t.0, &[(G1, "Home")]);
		assert!(!t.0.join(FOLDER_NAME).exists());
	}

	#[test]
	fn other_files_are_left_alone_and_their_names_avoided() {
		let t = data_root("foreign", &[G1]);
		std::fs::create_dir_all(t.0.join(FOLDER_NAME).join("home")).unwrap();
		std::fs::write(t.0.join(FOLDER_NAME).join("notes.txt"), "mine").unwrap();
		sync_ok(&t.0, &[(G1, "Home")]);
		assert_eq!(names(&t.0), vec!["Home (2)", "home", "notes.txt"]);
		assert_eq!(through(&t.0, "Home (2)"), G1);
		sync_ok(&t.0, &[]);
		assert_eq!(names(&t.0), vec!["home", "notes.txt"]);
	}

	#[test]
	fn links_elsewhere_are_replaced() {
		// As after the data folder has moved: a link with the right name that leads to another folder's data directory.
		let t = data_root("moved", &[G1]);
		let old = data_root("moved-old", &[G1]);
		std::fs::create_dir(t.0.join(FOLDER_NAME)).unwrap();
		#[cfg(windows)]
		platform::create_junction(&t.0.join(FOLDER_NAME).join("Home"), &std::path::absolute(config_dir(&old.0, G1)).unwrap()).unwrap();
		#[cfg(unix)]
		std::os::unix::fs::symlink(config_dir(&old.0, G1), t.0.join(FOLDER_NAME).join("Home")).unwrap();
		// And one in the old form, to the data directory's old place.
		#[cfg(windows)]
		platform::create_junction(&t.0.join(FOLDER_NAME).join("Old"), &std::path::absolute(t.0.join(G1)).unwrap()).unwrap();
		#[cfg(unix)]
		std::os::unix::fs::symlink(Path::new("..").join(G1), t.0.join(FOLDER_NAME).join("Old")).unwrap();
		// And one leading nowhere.
		platform::create(&t.0.join(FOLDER_NAME), "Gone", &t.0, G2).unwrap();
		let out = sync_ok(&t.0, &[(G1, "Home")]);
		assert_eq!((out.created, out.removed), (1, 3));
		assert_eq!(names(&t.0), vec!["Home"]);
		assert_eq!(through(&t.0, "Home"), G1);
		assert!(config_dir(&old.0, G1).join("which.txt").is_file());
	}

	#[cfg(windows)]
	#[test]
	fn shortcuts_are_recognized() {
		// Shortcuts are made where junctions cannot be; a later sync keeps them.
		let t = data_root("shortcut", &[G1, G2]);
		std::fs::create_dir(t.0.join(FOLDER_NAME)).unwrap();
		let root = std::path::absolute(&t.0).unwrap();
		platform::write_shortcut(&root.join(FOLDER_NAME).join("Home.lnk"), &config_dir(&root, G1)).unwrap();
		platform::write_shortcut(&root.join(FOLDER_NAME).join("Stale.lnk"), &config_dir(&root, G2)).unwrap();
		let out = sync_ok(&t.0, &[(G1, "Home"), (G2, "Away")]);
		assert_eq!((out.created, out.removed), (1, 1));
		assert_eq!(names(&t.0), vec!["Away", "Home.lnk"]);
	}

	#[cfg(windows)]
	#[test]
	fn junctions_need_a_local_drive() {
		let t = TempDir::new("unc");
		let e = platform::create_junction(&t.0.join("x"), Path::new(r"\\server\share\data")).unwrap_err();
		assert_eq!(e.kind(), io::ErrorKind::Unsupported);
		assert!(!t.0.join("x").exists());
	}
}
