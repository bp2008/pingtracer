//! What a browser has in place of the program's window (window.rs): the page's address, which says what it shows (so that
//! the browser's back and forward buttons, bookmarks and links work), and its title.
//!
//! - `#/`: the overview.  `#/panes`: the panes.  `#/config/<guid>`: one configuration's graph.

use super::{App, View};
use crate::host::Host;
use crate::shared::WindowState;
use eframe::egui;
use std::sync::Arc;

#[derive(Default)]
pub struct Window {
	/// The part of the address after `#` when last looked at.  Another one now: the browser went back or forward, or
	/// someone edited it.
	hash: String,
	title: String,
	/// The view the address was last made for.
	view: Option<View>,
}

impl Window {
	pub fn dialog_open(&self) -> bool {
		false
	}
}

/// Whether to log how many frames are drawn, and the time they take: `?fps` in the address.
pub fn counts_frames() -> bool {
	location().and_then(|l| l.search().ok()).is_some_and(|s| s.trim_start_matches('?').split('&').any(|p| p == "fps"))
}

fn location() -> Option<web_sys::Location> {
	Some(web_sys::window()?.location())
}

fn current_hash() -> String {
	location().and_then(|l| l.hash().ok()).unwrap_or_default()
}

fn hash_of(view: &View) -> String {
	match view {
		View::Overview => "#/".into(),
		View::Panes => "#/panes".into(),
		View::Config(g) => format!("#/config/{g}"),
	}
}

fn view_of(hash: &str) -> Option<View> {
	match hash.trim_start_matches(['#', '/']) {
		"" => Some(View::Overview),
		"panes" => Some(View::Panes),
		h => h.strip_prefix("config/").filter(|g| !g.is_empty()).map(|g| View::Config(g.to_string())),
	}
}

impl App {
	/// The page's interface.
	pub fn for_page(cc: &eframe::CreationContext<'_>, host: Arc<Host>) -> App {
		App::new(cc, host, false, Window::default())
	}

	/// An address that names a view is opened on it; otherwise the page opens on the view it showed last.
	pub(super) fn start_navigation(&mut self) {
		let hash = current_hash();
		if hash.len() > 1 {
			if let Some(v) = view_of(&hash) {
				self.view = v;
			}
		}
		self.set_address(true);
	}

	/// Makes the address say what the page shows.  `replace`: without a step in the browser's history.
	fn set_address(&mut self, replace: bool) {
		let hash = hash_of(&self.view);
		self.window.view = Some(self.view.clone());
		if current_hash() != hash {
			if let Some(history) = web_sys::window().and_then(|w| w.history().ok()) {
				let null = wasm_bindgen::JsValue::NULL;
				let _ = if replace { history.replace_state_with_url(&null, "", Some(&hash)) } else { history.push_state_with_url(&null, "", Some(&hash)) };
			}
		}
		self.window.hash = current_hash();
	}

	/// Follows the browser's back and forward buttons, and makes the address and the title follow the view.
	pub(super) fn navigate(&mut self, _ctx: &egui::Context) {
		let exists = |app: &App, v: &View| match v {
			View::Config(g) => !app.model.configurations_loaded || app.model.config(g).is_some(),
			_ => true,
		};
		let hash = current_hash();
		if hash != self.window.hash {
			let to = view_of(&hash).filter(|v| exists(self, v));
			let known = to.is_some();
			if let Some(v) = to {
				self.view = v;
			}
			self.window.hash = hash;
			self.window.view = Some(self.view.clone());
			if !known {
				self.set_address(true);
			}
		} else if self.window.view.as_ref() != Some(&self.view) {
			// A configuration that was deleted while shown leaves no step to go back to.
			let gone = self.window.view.as_ref().is_some_and(|v| !exists(self, v));
			self.set_address(gone);
		}
		let title = match &self.view {
			View::Config(g) => self.model.config(g).map(|c| format!("{} - PingTracer", c.name())),
			_ => None,
		}
		.unwrap_or_else(|| "PingTracer".into());
		if title != self.window.title {
			if let Some(d) = web_sys::window().and_then(|w| w.document()) {
				d.set_title(&title);
			}
			self.window.title = title;
		}
	}

	pub(super) fn track_window(&mut self, _ctx: &egui::Context, _frame: &eframe::Frame) {}

	pub(super) fn open_desktop_dialog(&mut self, _ctx: &egui::Context, _command: char) {}

	pub(super) fn show_desktop_dialogs(&mut self, _ctx: &egui::Context) {}

	pub(super) fn window_state_changed(&mut self, _state: WindowState) {}

	pub(super) fn take_screenshot(&mut self, _ctx: &egui::Context) {}
}
