//! The window's visible bounds on the screen, in physical pixels, for `-l`, for the saved position, and for switching to
//! and from graphs only without moving the graphs.  And the monitors, to keep the window on one.
//!
//! On Windows, a window's rectangle includes invisible borders (for resizing) on its left, right and bottom; the visible
//! bounds leave them out, as PingTracer 2 did, so that two windows given adjoining bounds touch.  Elsewhere the window is
//! placed with egui's viewport commands instead (see gui/mod.rs).

use crate::window_args::Rect;

#[cfg(windows)]
mod platform {
	use super::*;
	use windows_sys::Win32::Foundation::{HWND, RECT};
	use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
	use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos};

	/// The window's handle (eframe's `Frame` provides one).
	pub fn hwnd(w: &dyn raw_window_handle::HasWindowHandle) -> Option<HWND> {
		match w.window_handle().ok()?.as_raw() {
			raw_window_handle::RawWindowHandle::Win32(h) => Some(h.hwnd.get() as HWND),
			_ => None,
		}
	}

	fn window_rect(h: HWND) -> Option<RECT> {
		let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: a window handle and a RECT to fill.
		(unsafe { GetWindowRect(h, &mut r) } != 0).then_some(r)
	}

	/// The visible frame, or the window rectangle where DWM does not know it.
	fn frame_rect(h: HWND) -> Option<RECT> {
		let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
		// SAFETY: DWMWA_EXTENDED_FRAME_BOUNDS fills a RECT of the size given.
		let hr = unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS as u32, &mut r as *mut RECT as *mut _, size_of::<RECT>() as u32) };
		if hr >= 0 && r.right > r.left { Some(r) } else { window_rect(h) }
	}

	pub fn visible_rect(w: &dyn raw_window_handle::HasWindowHandle) -> Option<Rect> {
		let r = frame_rect(hwnd(w)?)?;
		Some(Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top })
	}

	/// Places the window so that its visible bounds are `target` (width and height 0 keep the size).  True if it could.
	pub fn set_visible_rect(w: &dyn raw_window_handle::HasWindowHandle, target: Rect) -> bool {
		let Some(h) = hwnd(w) else { return false };
		// Twice: moving to a monitor with another scale makes the window resize itself (and its borders change).
		for _ in 0..2 {
			let (Some(wr), Some(fr)) = (window_rect(h), frame_rect(h)) else { return false };
			let (l, t, r, b) = (fr.left - wr.left, fr.top - wr.top, wr.right - fr.right, wr.bottom - fr.bottom);
			let width = if target.w > 0 { target.w + l + r } else { wr.right - wr.left };
			let height = if target.h > 0 { target.h + t + b } else { wr.bottom - wr.top };
			// SAFETY: a window handle; no z-order change.
			unsafe { SetWindowPos(h, std::ptr::null_mut(), target.x - l, target.y - t, width, height, SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE) };
		}
		true
	}

	/// Makes the title bar dark.  winit creates the window in the system's theme (light, on a light Windows) and egui
	/// switches it to dark only after the first frame, by which time Windows has drawn the active window's title bar
	/// light; it stays light until the window is next deactivated.  eframe shows the window after the first frame, so
	/// this, called from the first frame, sets dark mode before the title bar is ever drawn.  True once the window is
	/// visible (and so the setting was in place when it appeared).
	pub fn dark_title_bar(w: &dyn raw_window_handle::HasWindowHandle) -> bool {
		use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
		use windows_sys::Win32::UI::WindowsAndMessaging::IsWindowVisible;
		let Some(h) = hwnd(w) else { return true };
		let on: i32 = 1;
		// SAFETY: a window handle; DWMWA_USE_IMMERSIVE_DARK_MODE takes a BOOL.
		unsafe {
			DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const i32 as *const _, size_of::<i32>() as u32);
			IsWindowVisible(h) != 0
		}
	}
}

#[cfg(not(windows))]
mod platform {
	use super::*;

	/// Not known here: the window uses the outer rectangle egui reports instead.
	pub fn visible_rect(_w: &dyn raw_window_handle::HasWindowHandle) -> Option<Rect> {
		None
	}

	/// Not possible here: the window is placed with egui's viewport commands instead.
	pub fn set_visible_rect(_w: &dyn raw_window_handle::HasWindowHandle, _target: Rect) -> bool {
		false
	}

	/// Nothing to do: egui sets the window's theme.
	pub fn dark_title_bar(_w: &dyn raw_window_handle::HasWindowHandle) -> bool {
		true
	}
}

#[cfg(windows)]
#[allow(unused_imports)]
pub use platform::hwnd;

/// The window's handle as a number (0 where there is none, or off Windows): the owner of the UAC prompt.
pub fn handle_number(w: &dyn raw_window_handle::HasWindowHandle) -> isize {
	#[cfg(windows)]
	return platform::hwnd(w).map_or(0, |h| h as isize);
	#[cfg(not(windows))]
	{
		let _ = w;
		0
	}
}
pub use platform::{dark_title_bar, set_visible_rect, visible_rect};

/// A monitor's rectangle in physical pixels.
#[derive(Clone, Copy, Debug)]
pub struct MonitorRect {
	pub x: i32,
	pub y: i32,
	pub w: i32,
	pub h: i32,
	/// The part that windows are placed in (without the task bar).
	pub work: Rect,
}

/// The connected monitors (physical pixels), where the platform can say.
#[cfg(windows)]
pub fn monitors() -> Vec<MonitorRect> {
	use windows_sys::Win32::Foundation::{LPARAM, RECT};
	use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
	unsafe extern "system" fn each(m: HMONITOR, _dc: HDC, r: *mut RECT, data: LPARAM) -> i32 {
		// SAFETY: `data` is the Vec passed below, `r` the monitor's rectangle, `m` the monitor.
		unsafe {
			let list = &mut *(data as *mut Vec<MonitorRect>);
			let r = &*r;
			let rect = |r: &RECT| Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top };
			let mut info: MONITORINFO = std::mem::zeroed();
			info.cbSize = size_of::<MONITORINFO>() as u32;
			let work = if GetMonitorInfoW(m, &mut info) != 0 { rect(&info.rcWork) } else { rect(r) };
			list.push(MonitorRect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top, work });
		}
		1
	}
	let mut list: Vec<MonitorRect> = Vec::new();
	// SAFETY: the callback only runs during the call, while `list` lives.
	unsafe { EnumDisplayMonitors(std::ptr::null_mut(), std::ptr::null(), Some(each), &mut list as *mut _ as LPARAM) };
	list
}

#[cfg(not(windows))]
pub fn monitors() -> Vec<MonitorRect> {
	Vec::new()
}

/// True if enough of the rectangle's top edge (its title bar) is on a connected monitor for the window to be grabbed.  True
/// when the monitors are not known.
pub fn is_on_a_monitor(monitors: &[MonitorRect], r: Rect) -> bool {
	if monitors.is_empty() {
		return true;
	}
	let width = if r.w > 0 { r.w } else { 200 };
	let enough = width.min(40);
	monitors.iter().any(|m| (r.x + width).min(m.x + m.w) - r.x.max(m.x) >= enough && r.y + 5 >= m.y && r.y + 5 < m.y + m.h)
}

/// Where a window at `r` should go to be on screen: None if it already is (see [`is_on_a_monitor`]), otherwise `r` moved
/// (and shrunk if it must be) into the work area of the monitor it overlaps most, or of the nearest one.
pub fn on_screen_rect(monitors: &[MonitorRect], r: Rect) -> Option<Rect> {
	if is_on_a_monitor(monitors, r) {
		return None;
	}
	// Overlap (positive area) or, for a monitor it does not touch, minus the gap's length.
	let closeness = |m: &MonitorRect| {
		let dx = (r.x + r.w).min(m.x + m.w) - r.x.max(m.x);
		let dy = (r.y + r.h).min(m.y + m.h) - r.y.max(m.y);
		if dx > 0 && dy > 0 { dx as i64 * dy as i64 } else { -((dx.min(0) as i64).pow(2) + (dy.min(0) as i64).pow(2)) }
	};
	let a = monitors.iter().max_by_key(|m| closeness(m))?.work;
	let (w, h) = (r.w.clamp(1, a.w.max(1)), r.h.clamp(1, a.h.max(1)));
	Some(Rect { x: r.x.clamp(a.x, a.x + a.w - w), y: r.y.clamp(a.y, a.y + a.h - h), w, h })
}

/// Moves the window onto a monitor if it is not on one (see [`on_screen_rect`]).  Returns where it was and where it went
/// (visible bounds, physical pixels), or None if it did not move.
pub fn bring_on_screen(w: &dyn raw_window_handle::HasWindowHandle) -> Option<(Rect, Rect)> {
	let from = visible_rect(w)?;
	let to = on_screen_rect(&monitors(), from)?;
	set_visible_rect(w, to).then_some((from, to))
}

#[cfg(test)]
mod tests {
	use super::*;

	fn monitor(x: i32, y: i32, w: i32, h: i32) -> MonitorRect {
		MonitorRect { x, y, w, h, work: Rect { x, y, w, h: h - 30 } }
	}

	/// The user's monitors on 2026-12-17: a 5120x2160 primary, a 3840x2160 one to its right and a 2560x1080 one above that.
	fn three() -> Vec<MonitorRect> {
		vec![monitor(5120, -1080, 2560, 1080), monitor(5120, 0, 3840, 2160), monitor(0, 0, 5120, 2160)]
	}

	#[test]
	fn on_a_monitor() {
		let m = three();
		assert!(is_on_a_monitor(&m, Rect { x: 7180, y: -1080, w: 500, h: 1000 }));
		// Spanning two monitors.
		assert!(is_on_a_monitor(&m, Rect { x: 4900, y: 100, w: 500, h: 500 }));
		// Unknown monitors: assume it is.
		assert!(is_on_a_monitor(&[], Rect { x: -50000, y: 0, w: 10, h: 10 }));
	}

	#[test]
	fn off_screen() {
		let m = three();
		// Where the window opened: the saved logical position scaled by 125%.
		assert!(!is_on_a_monitor(&m, Rect { x: 8975, y: -1350, w: 623, h: 1311 }));
		// Only a sliver of the title bar on a monitor, or the title bar above every monitor.
		assert!(!is_on_a_monitor(&m, Rect { x: 8950, y: 100, w: 500, h: 500 }));
		assert!(!is_on_a_monitor(&m, Rect { x: 100, y: -40, w: 500, h: 500 }));
		// Minimized windows are at -32000.
		assert!(!is_on_a_monitor(&m, Rect { x: -32000, y: -32000, w: 160, h: 28 }));
	}

	#[test]
	fn moved_on_screen() {
		let m = three();
		assert_eq!(on_screen_rect(&m, Rect { x: 7180, y: -1080, w: 500, h: 1000 }), None);
		// Where the window opened, touching no monitor: into the nearest one (the 3840x2160 one, 15 pixels left and 39 down).
		assert_eq!(on_screen_rect(&m, Rect { x: 8975, y: -1350, w: 623, h: 1311 }), Some(Rect { x: 8960 - 623, y: 0, w: 623, h: 1311 }));
		// Mostly on the 2560x1080 monitor but with the title bar above it: into that one, shrunk to its work area.
		assert_eq!(on_screen_rect(&m, Rect { x: 6000, y: -1200, w: 600, h: 1100 }), Some(Rect { x: 6000, y: -1080, w: 600, h: 1050 }));
		// Far away, touching nothing: the nearest monitor.
		assert_eq!(on_screen_rect(&m, Rect { x: -5000, y: 500, w: 800, h: 600 }), Some(Rect { x: 0, y: 500, w: 800, h: 600 }));
		assert_eq!(on_screen_rect(&m, Rect { x: 9500, y: 3000, w: 800, h: 600 }), Some(Rect { x: 8960 - 800, y: 2130 - 600, w: 800, h: 600 }));
		// Bigger than any monitor.
		assert_eq!(on_screen_rect(&m, Rect { x: 0, y: -3000, w: 9000, h: 9000 }), Some(Rect { x: 0, y: 0, w: 5120, h: 2130 }));
	}
}
