//! The window's visible bounds on the screen, in physical pixels, for `-l` and for switching to and from graphs only
//! without moving the graphs.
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

	/// Makes the title bar dark once the window is on screen, and repaints it.  eframe creates the window hidden and
	/// gives it egui's dark theme before showing it, and Windows then draws the title bar of the active window light
	/// until it is next deactivated.  False until the window is visible.
	pub fn dark_title_bar(w: &dyn raw_window_handle::HasWindowHandle) -> bool {
		use windows_sys::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
		use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsWindowVisible, SendMessageW, WM_NCACTIVATE};
		let Some(h) = hwnd(w) else { return true };
		// SAFETY: a window handle; DWMWA_USE_IMMERSIVE_DARK_MODE takes a BOOL.
		unsafe {
			if IsWindowVisible(h) == 0 {
				return false;
			}
			let on: i32 = 1;
			DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE as u32, &on as *const i32 as *const _, size_of::<i32>() as u32);
			// Inactive, then active again if it is: Windows repaints the title bar in its new colors.
			SendMessageW(h, WM_NCACTIVATE, 0, 0);
			if GetForegroundWindow() == h {
				SendMessageW(h, WM_NCACTIVATE, 1, 0);
			}
		}
		true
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
}

/// The connected monitors (physical pixels), where the platform can say.
#[cfg(windows)]
pub fn monitors() -> Vec<MonitorRect> {
	use windows_sys::Win32::Foundation::{LPARAM, RECT};
	use windows_sys::Win32::Graphics::Gdi::{EnumDisplayMonitors, HDC, HMONITOR};
	unsafe extern "system" fn each(_m: HMONITOR, _dc: HDC, r: *mut RECT, data: LPARAM) -> i32 {
		// SAFETY: `data` is the Vec passed below, `r` the monitor's rectangle.
		unsafe {
			let list = &mut *(data as *mut Vec<MonitorRect>);
			let r = &*r;
			list.push(MonitorRect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top });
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

/// True if some of the rectangle's top edge is on a connected monitor (so that the window can be grabbed).  True when the
/// monitors are not known.
pub fn is_on_a_monitor(monitors: &[MonitorRect], r: Rect) -> bool {
	if monitors.is_empty() {
		return true;
	}
	let width = if r.w > 0 { r.w } else { 200 };
	monitors.iter().any(|m| r.x < m.x + m.w && r.x + width > m.x && r.y + 5 >= m.y && r.y + 5 < m.y + m.h)
}
