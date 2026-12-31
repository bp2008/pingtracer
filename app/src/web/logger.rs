//! The browser's console, in place of the program's log file.

pub fn info(message: impl AsRef<str>) {
	web_sys::console::log_1(&message.as_ref().into());
}
