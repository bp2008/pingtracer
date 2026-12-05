//! The first run of PingTracer 3 in its `pt3` folder (see [`settings::PT3_FOLDER`]): imports from the data folder of
//! PingTracer 1.x and 2.x around it.
//!
//! settings.cfg and hosts.cfg are copied, and the older versions' files are left as they were, so that 1.x and 2.x keep
//! working beside PingTracer 3.  The copies are then converted as usual (1.x host history to configurations, 2.x ping
//! rates to intervals).  Graph data (`data`) and the instance lock, which only development builds of PingTracer 3 left in
//! the older versions' folder, are moved.

use crate::{logger, settings, storage};
use std::fs;
use std::path::Path;

/// Imports from the older versions' folder if `folder` is PingTracer 3's folder inside one and has neither settings nor
/// configurations yet.  Call while holding `folder`'s instance lock, before loading the settings.
pub fn import(folder: &Path) {
	let Some(legacy) = settings::legacy_folder(folder) else { return };
	if folder.join("settings.cfg").exists() || folder.join("hosts.cfg").exists() {
		return;
	}
	let mut imported = Vec::new();
	for name in ["settings.cfg", "hosts.cfg"] {
		let from = legacy.join(name);
		if !from.is_file() {
			continue;
		}
		match copy_file(&from, &folder.join(name)) {
			Ok(()) => imported.push(name),
			Err(e) => logger::debug(&format!("Unable to import \"{}\"", from.display()), e),
		}
	}
	if move_data(legacy, folder) {
		imported.push("data");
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

/// Moves the graph data a development build of PingTracer 3 saved in the older versions' folder.  True if it moved.
fn move_data(legacy: &Path, folder: &Path) -> bool {
	let from = legacy.join("data");
	let to = folder.join("data");
	if !from.is_dir() || to.exists() {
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
		fs::create_dir_all(legacy.join("data").join("guid")).unwrap();
		fs::write(legacy.join("data").join("guid").join("x.ptrc"), "data").unwrap();
		let pt3 = legacy.join(settings::PT3_FOLDER);
		fs::create_dir_all(&pt3).unwrap();

		import(&pt3);
		// The older versions' files stay; their copies and the graph data are in pt3.
		assert!(legacy.join("settings.cfg").is_file() && legacy.join("hosts.cfg").is_file());
		assert_eq!(fs::read_to_string(pt3.join("settings.cfg")).unwrap(), fs::read_to_string(legacy.join("settings.cfg")).unwrap());
		assert!(pt3.join("hosts.cfg").is_file());
		assert!(pt3.join("data").join("guid").join("x.ptrc").is_file());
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
		fs::create_dir_all(legacy.join("data")).unwrap();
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

	#[test]
	fn picks_the_data_folder() {
		let dir = temp_folder("default");
		let usual = settings::default_data_folder(&dir);
		assert!(usual.ends_with(Path::new("PingTracer").join(settings::PT3_FOLDER)));
		// An older version's portable folder: its pt3 folder.
		fs::write(dir.join("settings.cfg"), "<Settings />").unwrap();
		assert_eq!(settings::default_data_folder(&dir), dir.join(settings::PT3_FOLDER));
		// PingTracer 3's portable folder, even without the older version's settings.
		fs::remove_file(dir.join("settings.cfg")).unwrap();
		fs::create_dir_all(dir.join(settings::PT3_FOLDER)).unwrap();
		assert_eq!(settings::default_data_folder(&dir), dir.join(settings::PT3_FOLDER));
		// Started in the pt3 folder itself.
		let pt3 = dir.join(settings::PT3_FOLDER);
		fs::write(pt3.join("settings.cfg"), "<Settings />").unwrap();
		assert_eq!(settings::default_data_folder(&pt3), pt3);
		let _ = fs::remove_dir_all(&dir);
	}
}
