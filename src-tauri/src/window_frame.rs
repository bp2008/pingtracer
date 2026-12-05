//! The window's visible bounds on the screen, in physical pixels, for `-l` and for switching to and from graphs only
//! without moving the graphs.
//!
//! On Windows, a window's rectangle includes invisible borders (for resizing) on its left, right and bottom; the visible
//! bounds leave them out, as PingTracer 2 did, so that two windows given adjoining bounds touch.

use crate::window_args::Rect;
use tauri::WebviewWindow;

#[cfg(windows)]
mod platform {
	use super::*;
	use windows_sys::Win32::Foundation::{HWND, RECT};
	use windows_sys::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
	use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOOWNERZORDER, SWP_NOZORDER, SetWindowPos};

	fn hwnd(w: &WebviewWindow) -> Option<HWND> {
		w.hwnd().ok().map(|h| h.0 as HWND)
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

	pub fn visible_rect(w: &WebviewWindow) -> Option<Rect> {
		let r = frame_rect(hwnd(w)?)?;
		Some(Rect { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top })
	}

	pub fn set_visible_rect(w: &WebviewWindow, target: Rect) {
		let Some(h) = hwnd(w) else { return };
		// Twice: moving to a monitor with another scale makes the window resize itself (and its borders change).
		for _ in 0..2 {
			let (Some(wr), Some(fr)) = (window_rect(h), frame_rect(h)) else { return };
			let (l, t, r, b) = (fr.left - wr.left, fr.top - wr.top, wr.right - fr.right, wr.bottom - fr.bottom);
			let width = if target.w > 0 { target.w + l + r } else { wr.right - wr.left };
			let height = if target.h > 0 { target.h + t + b } else { wr.bottom - wr.top };
			// SAFETY: a window handle; no z-order change.
			unsafe { SetWindowPos(h, std::ptr::null_mut(), target.x - l, target.y - t, width, height, SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE) };
		}
	}
}

#[cfg(not(windows))]
mod platform {
	use super::*;
	use tauri::{PhysicalPosition, PhysicalSize};

	pub fn visible_rect(w: &WebviewWindow) -> Option<Rect> {
		let p = w.outer_position().ok()?;
		let s = w.outer_size().ok()?;
		Some(Rect { x: p.x, y: p.y, w: s.width as i32, h: s.height as i32 })
	}

	pub fn set_visible_rect(w: &WebviewWindow, target: Rect) {
		let _ = w.set_position(PhysicalPosition::new(target.x, target.y));
		if target.w > 0 || target.h > 0 {
			let (Ok(outer), Ok(inner)) = (w.outer_size(), w.inner_size()) else { return };
			let (dw, dh) = (outer.width as i32 - inner.width as i32, outer.height as i32 - inner.height as i32);
			let width = if target.w > 0 { target.w - dw } else { inner.width as i32 };
			let height = if target.h > 0 { target.h - dh } else { inner.height as i32 };
			let _ = w.set_size(PhysicalSize::new(width.max(100) as u32, height.max(60) as u32));
		}
	}
}

pub use platform::{set_visible_rect, visible_rect};

/// True if some of the rectangle's top edge is on a connected monitor (so that the window can be grabbed).
pub fn is_on_a_monitor(monitors: &[tauri::Monitor], r: Rect) -> bool {
	let width = if r.w > 0 { r.w } else { 200 };
	monitors.iter().any(|m| {
		let (mx, my) = (m.position().x, m.position().y);
		let (mw, mh) = (m.size().width as i32, m.size().height as i32);
		r.x < mx + mw && r.x + width > mx && r.y + 5 >= my && r.y + 5 < my + mh
	})
}

/// Shows only the graphs (no title bar) or the whole window, keeping the visible bounds where they are.
pub fn set_graphs_only(w: &WebviewWindow, on: bool) {
	let before = visible_rect(w);
	let _ = w.set_decorations(!on);
	if let Some(r) = before {
		set_visible_rect(w, r);
	}
}
