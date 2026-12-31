//! PingTracer's own window: opening it, where it is, the dialogs only it has (see desktop.rs), and going back and forward
//! between views.  In a browser, window_web.rs takes the place of this file.

use super::{App, View, desktop};
use crate::host::{Host, PageState, lock};
use crate::shared::{WindowParams, WindowState};
use eframe::egui;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web_time::Instant;

/// How the window was when it closed, for the next one.
#[derive(Default, Clone, Copy)]
pub struct Outcome {
	/// Where it was while it was last in its normal state: see [`PLACED_IN_PHYSICAL_PIXELS`].
	pub params: Option<WindowParams>,
	pub maximized: bool,
}

/// True where the window's saved position is its visible bounds in physical pixels (the same as `-l`), placed exactly
/// on its first frames (window_frame.rs); false where it is the outer position and inner size in logical pixels, given
/// to egui when the window is created.
///
/// Not logical pixels on Windows: winit converts a new window's logical position to physical pixels with the scale of
/// the monitor the window is created on (the primary one), not the scale of the monitor the position is on, and egui
/// measured it with the scale of the monitor the window was on.  With monitors of different scales, a window closed on
/// a 100% monitor next to a 125% primary opened 25% further from the origin: off the screen.
const PLACED_IN_PHYSICAL_PIXELS: bool = cfg!(windows);

/// What the first frames do (see App::place_window).
#[derive(Clone, Copy)]
struct Opening {
	/// Visible bounds in physical pixels: `-l`, or the saved position where [`PLACED_IN_PHYSICAL_PIXELS`].
	place: Option<crate::window_args::Rect>,
	/// Maximize the window once placed (so that it is maximized on the monitor it was on).
	maximize: bool,
}

/// Opens the window and returns when it has closed.
pub fn run(host: Arc<Host>, saved: Option<WindowParams>) -> Outcome {
	let outcome = Arc::new(Mutex::new(Outcome { params: saved, maximized: false }));
	let title = {
		let name = format!("PingTracer {}", env!("CARGO_PKG_VERSION"));
		match host.options.hosts.len() {
			0 => name,
			_ => format!("{name} - {}", host.options.hosts.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(", ")),
		}
	};
	let graphs_only = (host.options.graphs_only && !host.is_reopened) || host.restore.as_ref().is_some_and(|r| r.graphs_only);
	let mut viewport = egui::ViewportBuilder::default()
		.with_title(&title)
		.with_app_id("pingtracer")
		.with_min_inner_size([160.0, 60.0])
		.with_inner_size([1280.0, 800.0])
		.with_decorations(!graphs_only)
		.with_icon(icon());
	let mut placed = false;
	// Where the first frames put the window, and whether they maximize it (see App::place_window).
	let location = host.options.location.filter(|_| !host.is_reopened);
	let mut opening = Opening { place: location, maximize: false };
	if location.is_none() {
		let maximized = host.restore.as_ref().is_some_and(|r| r.maximized);
		let monitors = crate::window_frame::monitors();
		if let Some(p) = saved {
			let r = crate::window_args::Rect { x: p.x, y: p.y, w: p.w.max(480), h: p.h.max(320) };
			if !crate::window_frame::is_on_a_monitor(&monitors, r) {
				crate::logger::info(format!("The window's saved position ({}, {}, {} x {}) is not on any monitor: it opens in the middle of the screen instead.", p.x, p.y, p.w, p.h));
			} else if PLACED_IN_PHYSICAL_PIXELS {
				opening.place = Some(r);
			} else {
				viewport = viewport.with_position([r.x as f32, r.y as f32]).with_inner_size([r.w as f32, r.h as f32]);
				placed = true;
			}
		}
		if maximized && PLACED_IN_PHYSICAL_PIXELS {
			opening.maximize = true;
		} else if maximized {
			viewport = viewport.with_maximized(true);
		}
	}
	let options = eframe::NativeOptions {
		viewport,
		renderer: eframe::Renderer::Glow,
		centered: !placed,
		// No multisampling or depth buffer: everything is 2D and drawn pixel-exact.
		multisampling: 0,
		depth_buffer: 0,
		..Default::default()
	};
	let window = Window::new(Arc::clone(&outcome), opening);
	let result = eframe::run_native(
		&title,
		options,
		Box::new(move |cc| {
			#[cfg(unix)]
			{
				let ctx = cc.egui_ctx.clone();
				crate::rt::spawn(async move {
					crate::wait_for_stop_signal().await;
					crate::logger::info("Received a stop signal: stopping.");
					ctx.send_viewport_cmd(egui::ViewportCommand::Close);
					crate::wait_for_stop_signal().await;
					crate::logger::info("Received a stop signal again: exiting without waiting.");
					std::process::exit(1);
				});
			}
			Ok(Box::new(App::new(cc, host, graphs_only, window)))
		}),
	);
	if let Err(e) = result {
		crate::show_error(&format!("PingTracer could not open its window: {e}"));
	}
	*lock(&outcome)
}

/// The window's icon: icons/icon.png as raw RGBA pixels (icons/icon-64.rgba), so that no image decoder is needed.
fn icon() -> egui::IconData {
	egui::IconData { rgba: include_bytes!("../../icons/icon-64.rgba").to_vec(), width: 64, height: 64 }
}

/// What [`App`] keeps about its window.
pub struct Window {
	outcome: Arc<Mutex<Outcome>>,
	/// The views to go back and forward to (the mouse's back and forward buttons), and the view of the last frame.
	history: ViewHistory,
	server: Option<desktop::ServerDialog>,
	startup: Option<desktop::StartupDialog>,
	/// The window's handle (see window_frame::handle_number).
	hwnd: isize,
	/// Placing the window on its first frames (see place_window).
	opening: Opening,
	opening_frames: u32,
	/// When the window was created, and whether it has been checked to be on a monitor since.
	created: Instant,
	checked_on_screen: bool,
	/// Frames the dark title bar was set on (see window_frame::dark_title_bar).
	title_bar_frames: u32,
	/// With PINGTRACER_SCREENSHOT set to a .bmp file's path: the window saves a picture of itself there every 3 seconds
	/// (for testing: it works behind other windows, where capturing the screen does not), and when to ask for the next.
	screenshot: Option<(std::path::PathBuf, Instant)>,
}

impl Window {
	fn new(outcome: Arc<Mutex<Outcome>>, opening: Opening) -> Window {
		Window {
			outcome,
			history: ViewHistory::default(),
			server: None,
			startup: None,
			hwnd: 0,
			opening,
			opening_frames: 0,
			created: Instant::now(),
			checked_on_screen: false,
			title_bar_frames: 0,
			screenshot: std::env::var_os("PINGTRACER_SCREENSHOT").map(|p| (p.into(), Instant::now())),
		}
	}

	/// One of desktop.rs's dialogs is open.
	pub fn dialog_open(&self) -> bool {
		self.server.is_some() || self.startup.is_some()
	}
}

/// Whether to log how many frames are drawn, and the time they take.
pub fn counts_frames() -> bool {
	std::env::var_os("PINGTRACER_FPS").is_some()
}

impl App {
	/// Puts the window where `-l` or the saved position says, on its first frames (the first is drawn before the window is
	/// shown; the next ones correct for its borders, which Windows reports only once it is), then maximizes it if it was.
	/// Then makes sure it is on a monitor: if it is not, moves it onto one and logs that.
	fn place_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame, maximized: bool, minimized: bool) {
		if self.window.opening_frames < 3 {
			self.window.opening_frames += 1;
			if let Some(r) = self.window.opening.place {
				crate::window_frame::set_visible_rect(frame, r);
				// Maximized: placed once, before it is shown, so that it is maximized on that monitor.
				if self.window.opening.maximize {
					self.window.opening.place = None;
				}
			}
			if self.window.opening.maximize {
				self.window.opening.maximize = false;
				ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
			}
			return;
		}
		if self.window.checked_on_screen {
			return;
		}
		// Once it has been shown and has settled (a move to a monitor of another scale resizes it).
		let wait = Duration::from_millis(500).saturating_sub(self.window.created.elapsed());
		if !wait.is_zero() || minimized {
			ctx.request_repaint_after(wait.max(Duration::from_millis(100)));
			return;
		}
		self.window.checked_on_screen = true;
		if maximized {
			return;
		}
		if let Some((from, to)) = crate::window_frame::bring_on_screen(frame) {
			crate::logger::info(format!(
				"The window opened off the screen, at ({}, {}, {} x {}); moved it onto a monitor, to ({}, {}, {} x {}).  Monitors: {}.",
				from.x,
				from.y,
				from.w,
				from.h,
				to.x,
				to.y,
				to.w,
				to.h,
				crate::window_frame::monitors().iter().map(|m| format!("({}, {}, {} x {})", m.x, m.y, m.w, m.h)).collect::<Vec<_>>().join(", ")
			));
		}
	}

	/// Remembers the window's position and size while it is in its normal state.
	pub(super) fn track_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
		let (outer, inner, maximized, minimized) = ctx.input(|i| {
			let v = i.viewport();
			(v.outer_rect, v.inner_rect, v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
		});
		self.place_window(ctx, frame, maximized, minimized);
		// Not while it is being placed (its first frame is before it is shown, where it was created).
		if self.window.opening_frames >= 3 && !maximized && !minimized {
			let params = if PLACED_IN_PHYSICAL_PIXELS {
				crate::window_frame::visible_rect(frame).map(|r| WindowParams { x: r.x, y: r.y, w: r.w, h: r.h })
			} else {
				outer.zip(inner).map(|(outer, inner)| WindowParams {
					x: outer.min.x.round() as i32,
					y: outer.min.y.round() as i32,
					w: inner.width().round() as i32,
					h: inner.height().round() as i32,
				})
			};
			if params.is_some() {
				lock(&self.window.outcome).params = params;
			}
		}
		if !minimized {
			lock(&self.window.outcome).maximized = maximized;
		}
		self.window.hwnd = crate::window_frame::handle_number(frame);
		// The dark title bar, from before the window is first shown until a few frames after.
		if self.window.title_bar_frames < 3 && crate::window_frame::dark_title_bar(frame) {
			self.window.title_bar_frames += 1;
		}
		// The window's visible bounds, for shortcuts that open a window in the same place (physical pixels).
		if self.state_check.elapsed() > Duration::from_millis(250) {
			if let Some(r) = crate::window_frame::visible_rect(frame) {
				*lock(&self.host.visible_rect) = Some(r);
			}
		}
	}

	/// What the window shows, for the startup dialog's command line.
	fn shown(&self) -> desktop::Shown {
		let (layout, guids, overview) = match &self.view {
			View::Overview => (None, Vec::new(), true),
			View::Config(g) => (Some(serde_json::json!({ "pane": 1 })), vec![g.clone()], false),
			View::Panes => {
				let (l, g) = self.root.describe();
				(Some(l), g, false)
			}
		};
		desktop::Shown { layout, guids, overview, graphs_only: self.graphs_only }
	}

	/// The main menu's items for desktop.rs's dialogs.
	pub(super) fn open_desktop_dialog(&mut self, ctx: &egui::Context, command: char) {
		match command {
			'w' => self.window.server = Some(desktop::ServerDialog::new(&self.host)),
			'u' => self.window.startup = Some(desktop::StartupDialog::new(ctx, &self.shown(), &self.model)),
			_ => {}
		}
	}

	pub(super) fn show_desktop_dialogs(&mut self, ctx: &egui::Context) {
		if let Some(d) = &mut self.window.server {
			if !d.show(ctx, &mut self.model, &self.conn, &self.host, self.window.hwnd) {
				self.window.server = None;
			}
		}
		if self.window.startup.is_some() {
			let shown = self.shown();
			if !self.window.startup.as_mut().unwrap().show(ctx, &self.model, &self.host, &shown) {
				self.window.startup = None;
			}
		}
	}

	/// What the window shows has changed: noted for the next window (see Host::exit).
	pub(super) fn window_state_changed(&mut self, state: WindowState) {
		*lock(&self.host.page_state) = Some(PageState { state, host_is_service: self.model.headless });
	}

	pub(super) fn take_screenshot(&mut self, ctx: &egui::Context) {
		if let Some((path, next)) = &mut self.window.screenshot {
			if Instant::now() >= *next {
				*next = Instant::now() + Duration::from_secs(3);
				let path = path.clone();
				ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
					if let Err(e) = save_bmp(&path, &image) {
						crate::logger::info(&format!("The screenshot could not be saved: {e}"));
					}
				})));
			}
			ctx.request_repaint_after(Duration::from_secs(1));
		}
	}

	/// The first view: anything but the overview has the overview to go back to.
	pub(super) fn start_navigation(&mut self) {
		self.window.history.start(&self.view);
	}

	/// The mouse's back and forward buttons (and a keyboard's) go between the views shown: from a graph opened from the
	/// overview back to the overview, and forward to the graph again.  Not while a dialog is open.
	pub(super) fn navigate(&mut self, ctx: &egui::Context) {
		self.window.history.record(&self.view);
		let (back, forward) = ctx.input(|i| {
			(
				i.pointer.button_pressed(egui::PointerButton::Extra1) || i.key_pressed(egui::Key::BrowserBack),
				i.pointer.button_pressed(egui::PointerButton::Extra2) || i.key_pressed(egui::Key::BrowserForward),
			)
		});
		if !(back || forward) || self.dialogs.modal_open() || self.window.dialog_open() {
			return;
		}
		let model = &self.model;
		let exists = |v: &View| match v {
			View::Config(g) => model.config(g).is_some(),
			_ => true,
		};
		if let Some(v) = self.window.history.go(&self.view, back, &exists) {
			self.view = v;
			ctx.request_repaint();
		}
	}
}

/// The views gone back and forward between, like a browser's history.
#[derive(Default)]
struct ViewHistory {
	back: Vec<View>,
	forward: Vec<View>,
	last: Option<View>,
}

impl ViewHistory {
	const MAX: usize = 50;

	/// The first view: anything but the overview has the overview to go back to.
	fn start(&mut self, first: &View) {
		if *first != View::Overview {
			self.back = vec![View::Overview];
		}
		self.last = Some(first.clone());
	}

	/// Notes the view shown now: a new one (not gone to by `go`) ends the way forward.
	fn record(&mut self, now: &View) {
		if self.last.as_ref() == Some(now) {
			return;
		}
		if let Some(prev) = self.last.replace(now.clone()) {
			self.back.push(prev);
			if self.back.len() > Self::MAX {
				self.back.remove(0);
			}
			self.forward.clear();
		}
	}

	/// The view to go to, back or forward, skipping views that are gone (a deleted configuration's graph).
	fn go(&mut self, now: &View, back: bool, exists: &dyn Fn(&View) -> bool) -> Option<View> {
		let (from, to) = if back { (&mut self.back, &mut self.forward) } else { (&mut self.forward, &mut self.back) };
		while let Some(v) = from.pop() {
			if &v != now && exists(&v) {
				to.push(now.clone());
				self.last = Some(v.clone());
				return Some(v);
			}
		}
		None
	}
}

/// Saves a picture as a 32-bit BMP file (PINGTRACER_SCREENSHOT).
fn save_bmp(path: &std::path::Path, image: &egui::ColorImage) -> std::io::Result<()> {
	let [w, h] = image.resolution();
	let size = 54 + w * h * 4;
	let mut b = Vec::with_capacity(size);
	b.extend_from_slice(b"BM");
	b.extend_from_slice(&(size as u32).to_le_bytes());
	b.extend_from_slice(&0u32.to_le_bytes());
	b.extend_from_slice(&54u32.to_le_bytes());
	b.extend_from_slice(&40u32.to_le_bytes());
	b.extend_from_slice(&(w as i32).to_le_bytes());
	b.extend_from_slice(&(-(h as i32)).to_le_bytes()); // top-down
	b.extend_from_slice(&1u16.to_le_bytes());
	b.extend_from_slice(&32u16.to_le_bytes());
	b.extend_from_slice(&[0u8; 24]);
	for p in image.pixels() {
		b.extend_from_slice(&[p.b(), p.g(), p.r(), 255]);
	}
	let tmp = path.with_extension("tmp");
	std::fs::write(&tmp, &b)?;
	std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn back_and_forward() {
		let mut h = ViewHistory::default();
		let all = |_: &View| true;
		let graph = View::Config("a".into());
		h.record(&View::Overview);
		h.record(&graph);
		// Back to the overview, forward to the graph, back again.
		assert_eq!(h.go(&graph, true, &all), Some(View::Overview));
		h.record(&View::Overview);
		assert_eq!(h.go(&View::Overview, false, &all), Some(graph.clone()));
		assert_eq!(h.go(&graph, false, &all), None);
		assert_eq!(h.go(&graph, true, &all), Some(View::Overview));
		// A new view ends the way forward.
		h.record(&View::Overview);
		h.record(&View::Panes);
		assert_eq!(h.go(&View::Panes, false, &all), None);
		// A window opened on its panes goes back to the overview.
		let mut h = ViewHistory::default();
		h.start(&View::Panes);
		h.record(&View::Panes);
		assert_eq!(h.go(&View::Panes, true, &all), Some(View::Overview));
		let mut h = ViewHistory::default();
		h.start(&View::Overview);
		assert_eq!(h.go(&View::Overview, true, &all), None);
		let mut h = ViewHistory::default();
		h.record(&View::Overview);
		h.record(&View::Panes);
		// A deleted configuration's graph is skipped.
		assert_eq!(h.go(&View::Panes, true, &|v: &View| *v != View::Overview), None);
	}
}
