//! The first run of PingTracer 3 in its data folder: imports from the data folder of PingTracer 1.x and 2.x (the one around
//! a `pt3` folder, see [`settings::PT3_FOLDER`], or the person's `%APPDATA%\PingTracer` for the shared folder).
//!
//! settings.cfg and hosts.cfg are copied, and the older versions' files are left as they were, so that 1.x and 2.x keep
//! working beside PingTracer 3.  The copies are then converted as usual (1.x host history to configurations, 2.x ping
//! rates to intervals).  Graph data (`data`) and the instance lock, which only development builds of PingTracer 3 left in
//! the older versions' folder, are moved.
//!
//! The portable version's `pt3` folder is beside the executable, which may be anywhere, such as in Downloads.  So files
//! there are only taken for an older PingTracer's if their contents say so.

use crate::{logger, settings, storage};
use std::fs;
use std::path::Path;

/// Imports from the older versions' folder if `folder` has one (see [`settings::legacy_folder`]) and has neither settings nor
/// configurations yet.  Call while holding `folder`'s instance lock, before loading the settings.
pub fn import(folder: &Path) {
	let Some(legacy) = settings::legacy_folder(folder) else { return };
	let legacy = legacy.as_path();
	if folder.join("settings.cfg").exists() || folder.join("hosts.cfg").exists() {
		return;
	}
	let mut imported = Vec::new();
	for (name, root) in [("settings.cfg", "Settings"), ("hosts.cfg", "PingConfigurations")] {
		let from = legacy.join(name);
		// Not another program's file of the same name.
		if !matches!(crate::xml::load_file(&from), Ok(Some(doc)) if doc.name == root) {
			continue;
		}
		match copy_file(&from, &folder.join(name)) {
			Ok(()) => imported.push(name),
			Err(e) => logger::debug(&format!("Unable to import \"{}\"", from.display()), e),
		}
	}
	if !imported.is_empty() && move_data(legacy, folder) {
		imported.push("data");
		if settings::is_shared_folder(folder) {
			if let Err(e) = crate::data_move::reset_permissions(folder) {
				logger::debug("Unable to set the permissions of the imported files", e);
			}
		}
	}
	if !imported.is_empty() {
		logger::info(format!("Imported {} from \"{}\" (PingTracer's earlier data folder).", imported.join(", "), legacy.display()));
	}
}

/// Copies a file through a temporary file, so that `to` never exists half written.
fn copy_file(from: &Path, to: &Path) -> std::io::Result<()> {
	let mut temp = to.as_os_str().to_owned();
	temp.push(".importing");
	fs::copy(from, &temp)?;
	fs::rename(&temp, to).inspect_err(|_| {
		let _ = fs::remove_file(&temp);
	})
}

/// True if `data` holds directories named like configurations' (by GUID), as PingTracer's does.
fn has_graph_data(data: &Path) -> bool {
	let is_guid = |n: &str| n.len() == 36 && n.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() });
	fs::read_dir(data).is_ok_and(|entries| entries.flatten().any(|e| e.path().is_dir() && is_guid(&e.file_name().to_string_lossy())))
}

/// Moves the graph data a development build of PingTracer 3 saved in the older versions' folder.  True if it moved.
fn move_data(legacy: &Path, folder: &Path) -> bool {
	let from = legacy.join("data");
	let to = folder.join("data");
	if to.exists() || !has_graph_data(&from) {
		return false;
	}
	// Settings naming their own data directory keep using it.
	let own_directory = crate::xml::load_file(&folder.join("settings.cfg"))
		.ok()
		.flatten()
		.and_then(|doc| doc.get_string("dataDirectory"))
		.is_some_and(|d| !d.trim().is_empty());
	if own_directory {
		return false;
	}
	// A development build still monitoring the older folder holds its lock and has data files open.
	let lock_path = legacy.join("PingTracer.lock");
	let lock = match storage::config_data::open_exclusive(&lock_path, true) {
		Ok(Some(f)) => f,
		Ok(None) => {
			logger::info(format!("Graph data in \"{}\" was not imported: another PingTracer is using it.", from.display()));
			return false;
		}
		Err(e) => {
			logger::debug(&format!("Unable to lock \"{}\"; its graph data was not imported", legacy.display()), e);
			return false;
		}
	};
	let moved = match fs::rename(&from, &to) {
		Ok(()) => true,
		Err(e) => {
			logger::debug(&format!("Unable to move \"{}\" to \"{}\"", from.display(), to.display()), e);
			false
		}
	};
	// On Windows the lock file is deleted when it closes; elsewhere, delete it and the local link's socket.
	drop(lock);
	#[cfg(not(windows))]
	{
		let _ = fs::remove_file(&lock_path);
		let _ = fs::remove_file(legacy.join("PingTracer.sock"));
	}
	moved
}

#[cfg(test)]
mod tests {
	use super::*;
	use std::path::PathBuf;

	/// A new, empty folder for one test.
	fn temp_folder(name: &str) -> PathBuf {
		let dir = std::env::temp_dir().join(format!("pingtracer-legacy-test-{name}-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		fs::create_dir_all(&dir).unwrap();
		dir
	}

	#[test]
	fn copies_settings_and_moves_data_once() {
		let legacy = temp_folder("import");
		fs::write(legacy.join("settings.cfg"), "<Settings><pingPayloadSizeBytes>64</pingPayloadSizeBytes></Settings>").unwrap();
		fs::write(legacy.join("hosts.cfg"), "<PingConfigurations />").unwrap();
		const GUID: &str = "8497a185-bf9e-4a11-8912-67d5b1e8afc4";
		fs::create_dir_all(legacy.join("data").join(GUID)).unwrap();
		fs::write(legacy.join("data").join(GUID).join("x.ptrc"), "data").unwrap();
		let pt3 = legacy.join(settings::PT3_FOLDER);
		fs::create_dir_all(&pt3).unwrap();

		import(&pt3);
		// The older versions' files stay; their copies and the graph data are in pt3.
		assert!(legacy.join("settings.cfg").is_file() && legacy.join("hosts.cfg").is_file());
		assert_eq!(fs::read_to_string(pt3.join("settings.cfg")).unwrap(), fs::read_to_string(legacy.join("settings.cfg")).unwrap());
		assert!(pt3.join("hosts.cfg").is_file());
		assert!(pt3.join("data").join(GUID).join("x.ptrc").is_file());
		assert!(!legacy.join("data").exists());
		assert!(!legacy.join("PingTracer.lock").exists());
		assert!(!pt3.join("settings.cfg.importing").exists());

		// Once pt3 has settings, nothing is imported again.
		fs::write(legacy.join("hosts.cfg"), "<PingConfigurations><changed /></PingConfigurations>").unwrap();
		fs::remove_file(pt3.join("hosts.cfg")).unwrap();
		import(&pt3);
		assert!(!pt3.join("hosts.cfg").exists());
		let _ = fs::remove_dir_all(&legacy);
	}

	#[test]
	fn leaves_data_named_by_the_settings() {
		let legacy = temp_folder("own-data");
		fs::write(legacy.join("settings.cfg"), r"<Settings><dataDirectory>D:\Graphs</dataDirectory></Settings>").unwrap();
		fs::create_dir_all(legacy.join("data").join("8497a185-bf9e-4a11-8912-67d5b1e8afc4")).unwrap();
		let pt3 = legacy.join(settings::PT3_FOLDER);
		fs::create_dir_all(&pt3).unwrap();
		import(&pt3);
		assert!(pt3.join("settings.cfg").is_file());
		assert!(legacy.join("data").is_dir() && !pt3.join("data").exists());
		let _ = fs::remove_dir_all(&legacy);
	}

	#[test]
	fn imports_only_into_a_pt3_folder() {
		let legacy = temp_folder("not-pt3");
		fs::write(legacy.join("settings.cfg"), "<Settings />").unwrap();
		let other = legacy.join("other");
		fs::create_dir_all(&other).unwrap();
		import(&other);
		assert!(!other.join("settings.cfg").exists());
		let _ = fs::remove_dir_all(&legacy);
	}

	/// The portable version may be beside another program's files.
	#[test]
	fn leaves_other_programs_files() {
		let dir = temp_folder("others");
		fs::write(dir.join("settings.cfg"), "volume=7").unwrap();
		fs::write(dir.join("hosts.cfg"), "<Hosts />").unwrap();
		fs::create_dir_all(dir.join("data").join("photos")).unwrap();
		let pt3 = dir.join(settings::PT3_FOLDER);
		fs::create_dir_all(&pt3).unwrap();
		import(&pt3);
		assert_eq!(fs::read_dir(&pt3).unwrap().count(), 0);
		// Not even beside an older PingTracer's settings.
		fs::write(dir.join("settings.cfg"), "<Settings />").unwrap();
		import(&pt3);
		assert!(pt3.join("settings.cfg").is_file() && !pt3.join("hosts.cfg").exists());
		assert!(dir.join("data").join("photos").is_dir() && !pt3.join("data").exists());
		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn picks_the_data_folder() {
		let dir = temp_folder("default-portable");
		// Files beside the executable, and the folder's name, do not matter: only the executable's name does.
		fs::write(dir.join("settings.cfg"), "<Settings />").unwrap();
		fs::create_dir_all(dir.join(settings::PT3_FOLDER)).unwrap();
		let usual = settings::default_data_folder(&dir.join("PingTracer.exe"));
		assert_eq!(usual, if cfg!(windows) { settings::shared_folder() } else { settings::per_user_folder() });
		for name in ["PingTracer-Portable.exe", "pingtracer-portable", "PingTracer-Portable (1).exe", "PORTABLE.EXE"] {
			assert_eq!(settings::default_data_folder(&dir.join(name)), dir.join(settings::PT3_FOLDER), "{name}");
		}
		let _ = fs::remove_dir_all(&dir);
	}
}
