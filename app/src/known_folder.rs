//! Windows' own folders, asked of Windows rather than taken from environment variables (which whatever started PingTracer
//! may have changed) or assumed to be on drive C.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_Fonts, FOLDERID_ProgramData, FOLDERID_Startup, KF_FLAG_DEFAULT, SHGetKnownFolderPath};
use windows::core::GUID;

/// `C:\ProgramData`, usually.
pub fn program_data() -> windows::core::Result<PathBuf> {
	known_folder(&FOLDERID_ProgramData)
}

/// `C:\Windows\Fonts`, usually.
pub fn fonts() -> windows::core::Result<PathBuf> {
	known_folder(&FOLDERID_Fonts)
}

/// The person's own Startup folder, in the Start menu.
pub fn startup() -> windows::core::Result<PathBuf> {
	known_folder(&FOLDERID_Startup)
}

fn known_folder(id: &GUID) -> windows::core::Result<PathBuf> {
	// SAFETY: the returned string is null-terminated, and freed with CoTaskMemFree, as the function requires.
	unsafe {
		let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
		let folder = PathBuf::from(OsString::from_wide(p.as_wide()));
		CoTaskMemFree(Some(p.0 as *const _));
		Ok(folder)
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn finds_the_folders() {
		for f in [program_data().unwrap(), fonts().unwrap()] {
			assert!(f.is_absolute() && f.is_dir(), "{}", f.display());
		}
		assert_eq!(crate::settings::shared_folder(), program_data().unwrap().join("PingTracer"));
		for font in ["segoeui.ttf", "consola.ttf"] {
			assert!(fonts().unwrap().join(font).is_file(), "{font}");
		}
	}
}
