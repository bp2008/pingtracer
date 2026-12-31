//! A configuration's graph: the bars (see bars.rs), row labels, the time axis, the live strip, the focus marker and the
//! tooltips, and the mouse and keyboard (a port of the Vue interface's GraphView.vue).
//!
//! - Wheel: a notch zooms one step (animated) about the pointer; Shift+wheel or a horizontal wheel pans.
//! - Drag: pans; pulling on past the newest data goes live when released far enough.
//! - Click: places the focus marker (pausing a live view), which zooming keeps in place; a click on it removes it.
//!   Double-click zooms in there.
//! - Keys: End (live), Esc (remove the marker), Home, PgUp, PgDn, arrows, +/- (zoom), F (fit all).
//! - Right-click: a menu to copy what is there, or monitor that host on its own (menu.rs).
//! - Touch: a tap is a click, holding a finger down a right-click, and two fingers zoom, a step at a time, between them.

pub mod axis;
pub mod bars;
pub mod menu;
pub mod render;

use super::conn::Connection;
use super::data::{ADDR_NONE, DataStore};
use super::format;
use super::model::Config;
use super::prefs::Prefs;
use bars::{GlBars, Layer};
use eframe::egui::{self, Align2, Color32, FontId, Mesh, Pos2, Rect, Sense, Stroke, Vec2, pos2, vec2};
use render::{Renderer, ZOOM_LEVELS};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web_time::Instant;

/// The OpenGL bar painter, shared by every graph, created on the painting thread by the first graph painted.
#[derive(Default)]
pub struct GlShared {
	pub bars: Option<GlBars>,
	/// Why OpenGL cannot be used (then graphs are painted on the CPU).
	pub error: Option<String>,
}

pub type Gl = Arc<Mutex<GlShared>>;

/// What a graph needs from the window.
pub struct Env<'a> {
	pub data: &'a mut DataStore,
	pub conn: &'a mut Connection,
	pub prefs: &'a mut Prefs,
	pub gl: &'a Gl,
}

const PULL_TO_LIVE: f32 = 80.0;
const WHEEL_STEP: f32 = 50.0;
const WHEEL_PULL_FACTOR: f32 = 0.5;
const WHEEL_PULL_END: Duration = Duration::from_millis(250);
const MARKER_HIT: f32 = 5.0;
const MARKER_HIT_TOUCH: f32 = 16.0;
/// Two fingers zoom one step each time their distance changes by this factor.
const PINCH_STEP: f32 = 1.35;
const LAMP_W: f32 = 9.0;
const STRIP_W: f32 = 28.0;

/// How far the live view trails the clock, in ms.  A ping's columns come into view only this long after it was sent, so
/// one answered by then is never seen awaiting its reply: the leading edge does not flicker between the two.
const LIVE_LAG_MS: f64 = 300.0;

/// The time the graph shows as the present (see [`LIVE_LAG_MS`]).
fn graph_now(conn: &crate::gui::conn::Connection) -> f64 {
	conn.server_now() - LIVE_LAG_MS
}const TOAST: Duration = Duration::from_millis(2600);
/// Year labels and ticks on the time axis.
const AXIS_YEAR: Color32 = Color32::from_rgb(0xff, 0xa9, 0x4d);
const LABEL_ROOM: f32 = 15.0;
const COLLAPSED_LABEL_ROOM: f32 = 13.0;
const MIN_TEXT_DEV_PX: f32 = 5.0;
const SESSION_BOUNDARY: Color32 = Color32::from_rgb(0x5d, 0x6f, 0x96);

fn hex(rgb: u32) -> Color32 {
	Color32::from_rgb((rgb >> 16) as u8, (rgb >> 8) as u8, rgb as u8)
}

/// The zoom level for a ping interval, if none was saved: about two columns per ping.
pub fn default_zoom_for_interval(interval_ms: i64, dpr: f32) -> i64 {
	let interval = if interval_ms > 0 { interval_ms as f64 } else { 1000.0 };
	let want = interval / (2.0 * dpr.round().max(1.0) as f64);
	let mut best = ZOOM_LEVELS[0];
	for z in ZOOM_LEVELS {
		if ((z as f64) / want).ln().abs() < ((best as f64) / want).ln().abs() {
			best = z;
		}
	}
	best
}

/// The stars shown where the view extends before the oldest or after the newest data: generated from a fixed seed so
/// that they are the same every time, in a tile of 1024 points that repeats.
fn stars() -> &'static Vec<(f32, f32, u8, Color32, Color32)> {
	static STARS: std::sync::OnceLock<Vec<(f32, f32, u8, Color32, Color32)>> = std::sync::OnceLock::new();
	STARS.get_or_init(|| {
		let mut a: u32 = 0x5EED5EED;
		// mulberry32
		let mut rnd = || {
			a = a.wrapping_add(0x6D2B79F5);
			let mut t = (a ^ (a >> 15)).wrapping_mul(1 | a);
			t = (t.wrapping_add((t ^ (t >> 7)).wrapping_mul(61 | t))) ^ t;
			((t ^ (t >> 14)) as f64 / 4294967296.0) as f32
		};
		(0..700)
			.map(|_| {
				let (x, y, m, hue, k) = (rnd() * 1024.0, rnd() * 1024.0, rnd(), rnd(), rnd());
				let size = if m > 0.97 { 2 } else if m > 0.82 { 1 } else { 0 };
				let alpha = match size {
					2 => 0.8 + k * 0.2,
					1 => 0.45 + k * 0.3,
					_ => 0.18 + k * 0.32,
				};
				let (r, g, b) = if hue < 0.6 {
					(235, 240, 255)
				} else if hue < 0.9 {
					(170, 200, 255)
				} else {
					(255, 225, 190)
				};
				let c = Color32::from_rgba_unmultiplied(r, g, b, (alpha * 255.0) as u8);
				let glow = Color32::from_rgba_unmultiplied(r, g, b, (alpha * 0.35 * 255.0) as u8);
				(x, y, size, c, glow)
			})
			.collect()
	})
}

fn star_mesh(rect: Rect, ppp: f32) -> Mesh {
	let mut mesh = Mesh::default();
	let px = (ppp.round().max(1.0)) / ppp;
	let one = 1.0 / ppp;
	let mut ty = 0.0;
	while ty < rect.height() {
		let mut tx = 0.0;
		while tx < rect.width() {
			for &(x, y, size, c, glow) in stars() {
				let (sx, sy) = (tx + x, ty + y);
				if sx >= rect.width() || sy >= rect.height() {
					continue;
				}
				let p = pos2(rect.left() + (sx * ppp).round() / ppp, rect.top() + (sy * ppp).round() / ppp);
				let s = match size {
					0 => one,
					1 => px,
					_ => 2.0 * px,
				};
				if size == 2 {
					mesh.add_colored_rect(Rect::from_min_size(p - vec2(px, 0.0), vec2(s + 2.0 * px, s)), glow);
					mesh.add_colored_rect(Rect::from_min_size(p - vec2(0.0, px), vec2(s, s + 2.0 * px)), glow);
				}
				mesh.add_colored_rect(Rect::from_min_size(p, vec2(s, s)), c);
			}
			tx += 1024.0;
		}
		ty += 1024.0;
	}
	mesh
}

struct Drag {
	last_x: f32,
	pull: f32,
}

/// What the toolbar shows about the view.
#[derive(Clone, Default)]
pub struct ViewInfo {
	/// Some(true) live, Some(false) paused while monitoring, None not monitoring.
	pub live: Option<bool>,
	pub ms_per_col: i64,
	pub span_ms: f64,
	pub behind_ms: f64,
}

/// What a frame of the graph did, for the window.
#[derive(Default)]
pub struct Outcome {
	/// The pointer pressed on the graph (it becomes the one keys go to).
	pub interacted: bool,
	/// The session whose rows the pointer is on.
	pub hovered_session: Option<u32>,
	/// "Monitor … on its own" was chosen in the context menu: the new configuration to open in the editor.
	pub monitor: Option<Config>,
}

pub struct GraphView {
	pub r: Renderer,
	stars: Option<(Rect, f32, Arc<Mesh>)>,
	cpu_tex: Option<egui::TextureHandle>,
	drag: Option<Drag>,
	/// Two fingers are (or were, until the last is lifted) on the graph: how much further apart they are than at the last
	/// zoom step.
	pinch: Option<f32>,
	/// The last press was a finger's.
	touched: bool,
	wheel_acc: f32,
	wheel_time: Option<Instant>,
	wheel_pull: f32,
	wheel_pull_end: Option<Instant>,
	toast: Option<(Pos2, Instant)>,
	/// The pull towards live view shown now (points).
	pull: f32,
	/// The focus marker's tooltip: when it was made, for which column (column, ms per column), its time and its rows.
	focus_tip: Option<(Instant, (i64, i64), String, Vec<(String, String, String, Color32)>)>,
	/// What the open context menu is about.
	menu: Option<menu::MenuTarget>,
	zoom_set: bool,
	/// The session whose rows are highlighted.
	pub highlight: Option<u32>,
	pub view: ViewInfo,
	/// Not saved as the preferred zoom (a history file's graph).
	pub history: bool,
	/// Leaves room at the right for the LIVE strip even without one, to keep the same width as the graphs it zooms and
	/// scrolls with.
	pub reserve_strip: bool,
}

impl GraphView {
	pub fn new(channel: String, id: u64) -> GraphView {
		GraphView {
			r: Renderer::new(channel, id),
			stars: None,
			cpu_tex: None,
			drag: None,
			pinch: None,
			touched: false,
			wheel_acc: 0.0,
			wheel_time: None,
			wheel_pull: 0.0,
			wheel_pull_end: None,
			toast: None,
			pull: 0.0,
			focus_tip: None,
			menu: None,
			zoom_set: false,
			highlight: None,
			view: ViewInfo::default(),
			history: false,
			reserve_strip: false,
		}
	}

	fn save_zoom(&self, prefs: &mut Prefs) {
		if !self.history {
			prefs.set_ms_per_col(self.r.ms);
		}
	}

	pub fn zoom_in(&mut self, env: &mut Env) {
		let now = graph_now(env.conn);
		self.r.zoom_step(-1, None, true, env.data, now);
		self.save_zoom(env.prefs);
	}

	pub fn zoom_out(&mut self, env: &mut Env) {
		let now = graph_now(env.conn);
		self.r.zoom_step(1, None, true, env.data, now);
		self.save_zoom(env.prefs);
	}

	pub fn fit_all(&mut self, env: &mut Env) {
		let now = graph_now(env.conn);
		self.r.fit_all(env.data, now);
		self.save_zoom(env.prefs);
	}

	pub fn go_live(&mut self, env: &mut Env) {
		let now = graph_now(env.conn);
		self.r.set_live(env.data, now);
	}

	/// Runs an action; if it paused a live view, says so where the pointer is.
	fn pausing(&mut self, data: &DataStore, p: Option<Pos2>, center: Pos2, f: impl FnOnce(&mut Renderer)) {
		let was_live = self.r.live;
		f(&mut self.r);
		if was_live && !self.r.live && self.r.live_state(data) == Some(false) {
			self.toast = Some((p.unwrap_or(center), Instant::now()));
		}
	}

	/// Draws the graph in `rect` and handles its input.  `keys`: keyboard input goes to this graph.
	pub fn show(&mut self, ui: &mut egui::Ui, rect: Rect, env: &mut Env, cfg: &Config, keys: bool) -> Outcome {
		let mut out = Outcome::default();
		let ctx = ui.ctx().clone();
		let ppp = ctx.pixels_per_point();
		let snap = |v: f32| (v * ppp).round() / ppp;
		let rect = Rect::from_min_max(pos2(snap(rect.left()), snap(rect.top())), pos2(snap(rect.right()), snap(rect.bottom())));
		env.conn.want(&self.r.channel.clone());
		if !self.zoom_set {
			self.zoom_set = true;
			let ms = env.prefs.ms_per_col().filter(|m| render::is_valid_zoom(*m)).unwrap_or_else(|| default_zoom_for_interval(cfg.ping_interval_ms, ppp));
			self.r.ms = ms;
		}
		let now = graph_now(env.conn);
		let live_state = self.r.live_state(env.data);
		let strip_w = if live_state.is_some() || self.reserve_strip { STRIP_W } else { 0.0 };
		let plot = Rect::from_min_max(rect.min, pos2(rect.right() - strip_w, rect.bottom()));
		let w_dev = (plot.width() * ppp).round() as i32;
		let h_dev = (plot.height() * ppp).round() as i32;
		self.r.set_device_size(w_dev, h_dev, ppp);
		let axis_h = self.r.axis_h as f32 / ppp;
		let bars_rect = Rect::from_min_max(plot.min, pos2(plot.right(), plot.bottom() - axis_h));
		let id = ui.scope_id().with(("graph", self.r.id));
		let resp = ui.interact(plot, id, Sense::click_and_drag());
		let pointer = resp.hover_pos().filter(|p| bars_rect.contains(*p));
		if resp.is_pointer_button_down_on() || resp.clicked() || resp.drag_started() {
			out.interacted = true;
		}
		self.input(&ctx, &resp, bars_rect, pointer, env, keys);
		// The frame: the data in view, the rows, the column buffer.
		let now = graph_now(env.conn).max(now);
		if self.drag.as_ref().is_some_and(|d| d.pull > 0.0) || self.wheel_pull > 0.0 {
			self.r.hold_at_newest(env.data, now);
		}
		let layers = self.r.frame(env.data, env.conn, cfg, now);
		let data: &DataStore = env.data;
		let painter = ui.painter_at(rect);
		painter.rect_filled(plot, 0.0, Color32::BLACK);
		// Stars behind the columns outside the data.
		let stars = match &self.stars {
			Some((r, p, m)) if *r == bars_rect && *p == ppp => Arc::clone(m),
			_ => {
				let m = Arc::new(star_mesh(bars_rect, ppp));
				self.stars = Some((bars_rect, ppp, Arc::clone(&m)));
				m
			}
		};
		painter.add(egui::Shape::Mesh(stars));
		self.paint_bars(&ctx, &painter, bars_rect, layers, env.gl);
		self.paint_labels(&painter, bars_rect, data, cfg, ppp);
		// The highlighted session's rows.
		if let Some(sid) = self.highlight {
			let (mut y0, mut y1) = (i32::MAX, i32::MIN);
			for row in self.r.rows.iter().filter(|r| r.sid == sid) {
				y0 = y0.min(row.y0);
				y1 = y1.max(row.y0 + row.h);
			}
			if y1 > y0 {
				let r = Rect::from_min_max(pos2(bars_rect.left(), bars_rect.top() + y0 as f32 / ppp), pos2(bars_rect.right(), bars_rect.top() + y1 as f32 / ppp));
				painter.rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(140, 196, 255, 26));
				painter.rect_stroke(r.shrink(1.0), 0.0, Stroke::new(2.0, Color32::from_rgba_unmultiplied(140, 196, 255, 230)), egui::StrokeKind::Inside);
			}
		}
		self.paint_live_edge(&painter, bars_rect, data, now, ppp);
		self.paint_axis(&painter, Rect::from_min_max(pos2(plot.left(), bars_rect.bottom()), plot.max), data, now, ppp);
		self.paint_focus_marker(&ctx, &painter, plot, bars_rect, data, now, ppp, pointer);
		// The context menu, about the row and column right-clicked.
		if resp.secondary_clicked() {
			self.menu = resp.interact_pointer_pos().filter(|p| bars_rect.contains(*p)).and_then(|p| {
				let row = self.r.row_at(((p.y - bars_rect.top()) * ppp).floor() as i32)?;
				menu::target(&self.r, row, self.r.col_at_x(((p.x - bars_rect.left()) * ppp).floor() as i32), data, cfg, now)
			});
		}
		if let Some(m) = &self.menu {
			if resp.context_menu(|ui| out.monitor = menu::show(ui, m)).is_none() {
				self.menu = None;
			}
		}
		if let Some(p) = pointer {
			self.paint_hover(&painter, bars_rect, p, ppp);
			if let Some(row) = self.r.row_at(((p.y - bars_rect.top()) * ppp).floor() as i32) {
				out.hovered_session = Some(row.sid);
			}
			if self.drag.is_none() && self.menu.is_none() {
				self.tooltip(&ctx, p, bars_rect, data, ppp, live_state == Some(false));
			}
		}
		let mut go_live = false;
		if live_state.is_some() {
			let strip = Rect::from_min_max(pos2(plot.right(), rect.top()), rect.max);
			go_live = self.paint_strip(ui, &painter, strip, bars_rect, data, cfg, now, ppp);
		}
		self.paint_pull(&painter, plot, bars_rect);
		if go_live {
			self.r.set_live(data, now);
		}
		if let Some((p, at)) = self.toast {
			if at.elapsed() > TOAST {
				self.toast = None;
			} else {
				let t = (at.elapsed().as_secs_f32() / TOAST.as_secs_f32()).min(1.0);
				let alpha = if t > 0.85 { (1.0 - t) / 0.15 } else { 1.0 };
				let size = vec2(300.0, 46.0);
				let x = p.x.clamp(bars_rect.left() + size.x / 2.0 + 4.0, (bars_rect.right() - size.x / 2.0 - 4.0).max(bars_rect.left() + size.x / 2.0 + 4.0));
				let y = if p.y - size.y - 14.0 >= bars_rect.top() + 4.0 { p.y - size.y - 14.0 } else { (p.y + 22.0).min(bars_rect.bottom() - size.y - 4.0) };
				let r = Rect::from_min_size(pos2(x - size.x / 2.0, y), size);
				painter.rect_filled(r, 6.0, Color32::from_rgba_unmultiplied(20, 24, 36, (235.0 * alpha) as u8));
				painter.rect_stroke(r, 6.0, Stroke::new(1.0, Color32::from_rgba_unmultiplied(208, 122, 16, (255.0 * alpha) as u8)), egui::StrokeKind::Inside);
				let white = Color32::from_white_alpha((255.0 * alpha) as u8);
				painter.text(r.left_top() + vec2(14.0, 8.0), Align2::LEFT_TOP, "⏸  Live view paused", FontId::proportional(13.0), white);
				painter.text(r.left_top() + vec2(14.0, 26.0), Align2::LEFT_TOP, "GO LIVE (right edge) or End to resume", FontId::proportional(11.0), Color32::from_gray(190).gamma_multiply(alpha));
				ctx.request_repaint_after(Duration::from_millis(30));
			}
		}
		// The view for the toolbar.
		let (start, end) = self.r.visible_range(now);
		self.view = ViewInfo {
			live: self.r.live_state(data),
			ms_per_col: self.r.ms,
			span_ms: end - start,
			behind_ms: if self.r.live_state(data) == Some(false) { (now - end).max(0.0) } else { 0.0 },
		};
		// The next frame: animations at once, otherwise when the next column starts.
		if let Some(t) = self.r.next_tick_ms(data, now) {
			if t <= 0.0 {
				ctx.request_repaint();
			} else {
				ctx.request_repaint_after(Duration::from_secs_f64(t / 1000.0));
			}
		}
		if self.r.live_state(data) == Some(false) {
			// The GO LIVE label flashes once a second.
			ctx.request_repaint_after(Duration::from_millis(1000 - (crate::gui::conn::local_now_ms() as u64 % 1000)));
		}
		out
	}

	fn input(&mut self, ctx: &egui::Context, resp: &egui::Response, bars: Rect, pointer: Option<Pos2>, env: &mut Env, keys: bool) {
		let ppp = ctx.pixels_per_point();
		let now = graph_now(env.conn);
		let center = bars.center();
		// Two fingers zoom; the ones left after that do nothing.
		let (fingers, touches) = ctx.input(|i| (i.any_touches(), i.multi_touch()));
		if resp.is_pointer_button_down_on() {
			self.touched = fingers;
		}
		if let Some(t) = touches.filter(|_| self.pinch.is_some() || resp.is_pointer_button_down_on()) {
			self.drag = None;
			self.pull = 0.0;
			let mut ratio = self.pinch.unwrap_or(1.0) * t.zoom_delta;
			let x = ((t.center_pos.x - bars.left()).clamp(0.0, bars.width()) * ppp) as f64;
			while ratio >= PINCH_STEP {
				self.r.zoom_step(-1, Some(x), false, env.data, now);
				ratio /= PINCH_STEP;
			}
			while ratio > 0.0 && ratio <= 1.0 / PINCH_STEP {
				self.r.zoom_step(1, Some(x), false, env.data, now);
				ratio *= PINCH_STEP;
			}
			self.pinch = Some(ratio);
			self.save_zoom(env.prefs);
		} else if !fingers {
			self.pinch = None;
		}
		if self.pinch.is_some() {
			return;
		}
		// Clicks: the focus marker.  (Where the click was, not `pointer`: a lifted finger is nowhere.)
		let clicked = resp.interact_pointer_pos().filter(|p| bars.contains(*p));
		if resp.double_clicked() {
			if let Some(p) = clicked {
				let t = self.r.time_at_x(((p.x - bars.left()) * ppp) as f64, now);
				self.r.set_focus(Some(t), now);
				self.r.zoom_step(-1, None, true, env.data, now);
				self.save_zoom(env.prefs);
			}
		} else if resp.clicked() {
			if let Some(p) = clicked {
				let fx = self.r.focus_ms.map(|f| bars.left() + (self.r.x_of_time(f, now) as f32 + if self.r.zooming() { 0.0 } else { 0.5 }) / ppp);
				if fx.is_some_and(|fx| (p.x - fx).abs() <= if self.touched { MARKER_HIT_TOUCH } else { MARKER_HIT }) {
					self.r.set_focus(None, now);
				} else {
					let t = self.r.time_at_x(((p.x - bars.left()) * ppp) as f64, now);
					self.pausing(env.data, Some(p), center, |r| r.set_focus(Some(t), now));
				}
			}
		}
		// Dragging pans; pulling on past the newest data goes live.
		if resp.drag_started_by(egui::PointerButton::Primary) {
			if let Some(p) = resp.interact_pointer_pos() {
				self.drag = Some(Drag { last_x: p.x, pull: 0.0 });
			}
		}
		if let (Some(d), Some(p)) = (&mut self.drag, resp.interact_pointer_pos()) {
			if resp.dragged() {
				let mut dx_dev = ((p.x - d.last_x) * ppp).round();
				if dx_dev != 0.0 {
					d.last_x += dx_dev / ppp;
					if d.pull > 0.0 && dx_dev > 0.0 {
						let back = d.pull.min(dx_dev / ppp);
						d.pull -= back;
						dx_dev -= (back * ppp).round();
					}
					let over = if d.pull > 0.0 && dx_dev < 0.0 {
						-dx_dev as i64
					} else if dx_dev != 0.0 {
						let was_live = self.r.live;
						let o = self.r.pan_by(dx_dev as f64, env.data, now);
						if was_live && !self.r.live && self.r.live_state(env.data) == Some(false) {
							self.toast = Some((p, Instant::now()));
						}
						o
					} else {
						0
					};
					if over > 0 {
						d.pull += over as f32 / ppp;
					}
				}
				self.pull = d.pull;
			}
		}
		if resp.drag_stopped() {
			if let Some(d) = self.drag.take() {
				if d.pull >= PULL_TO_LIVE {
					self.r.set_live(env.data, now);
				}
			}
			self.pull = 0.0;
		}
		// The wheel.
		if resp.hovered() {
			let events = ctx.input(|i| i.events.clone());
			for e in events {
				let (unit, delta, modifiers) = match e {
					egui::Event::MouseWheel { unit, delta, modifiers, .. } => (unit, delta, modifiers),
					// Pinching a touchpad, and in browsers Ctrl+wheel: as much as eframe made the factor from.
					egui::Event::Zoom(factor) if factor > 0.0 => (egui::MouseWheelUnit::Point, vec2(0.0, factor.ln() * 200.0), egui::Modifiers::NONE),
					_ => continue,
				};
				let scale = match unit {
					egui::MouseWheelUnit::Line => 50.0,
					egui::MouseWheelUnit::Page => 800.0,
					egui::MouseWheelUnit::Point => 1.0,
				};
				// egui reports scrolling down as negative; the browser's deltaY is positive.
				let (dx, dy) = (-delta.x * scale, -delta.y * scale);
				let p = pointer.unwrap_or(center);
				if modifiers.shift || dx.abs() > dy.abs() {
					// Horizontal scrolling pans, and pulls out the go-live indicator like a drag.
					let mut d = if dx.abs() > dy.abs() { dx } else { dy };
					if self.wheel_pull > 0.0 && d < 0.0 {
						let back = (self.wheel_pull / WHEEL_PULL_FACTOR).min(-d);
						self.wheel_pull = (self.wheel_pull - back * WHEEL_PULL_FACTOR).max(0.0);
						d += back;
					}
					let mut over = 0;
					if d != 0.0 {
						let was_live = self.r.live;
						over = self.r.pan_by((-d * ppp) as f64, env.data, now);
						if was_live && !self.r.live && self.r.live_state(env.data) == Some(false) {
							self.toast = Some((p, Instant::now()));
						}
					}
					if over > 0 {
						self.wheel_pull += over as f32 / ppp * WHEEL_PULL_FACTOR;
					}
					if self.wheel_pull > 0.0 {
						self.wheel_pull_end = Some(Instant::now() + WHEEL_PULL_END);
						self.pull = self.wheel_pull;
					}
					continue;
				}
				if dy == 0.0 {
					continue;
				}
				// A wheel notch is one zoom step, animated; touchpads send many small deltas, added up.
				let t = Instant::now();
				if self.wheel_time.is_none_or(|w| t - w > Duration::from_millis(400)) || dy.signum() != self.wheel_acc.signum() {
					self.wheel_acc = 0.0;
				}
				self.wheel_time = Some(t);
				let notch = dy.abs() >= WHEEL_STEP;
				if !notch {
					self.wheel_acc += dy;
					if self.wheel_acc.abs() < WHEEL_STEP {
						continue;
					}
				}
				self.wheel_acc = 0.0;
				let x = ((p.x - bars.left()).min(bars.width()) * ppp) as f64;
				self.r.zoom_step(if dy > 0.0 { 1 } else { -1 }, Some(x), notch, env.data, now);
				self.save_zoom(env.prefs);
			}
		}
		if let Some(end) = self.wheel_pull_end {
			if Instant::now() >= end {
				if self.wheel_pull >= PULL_TO_LIVE {
					self.r.set_live(env.data, now);
				}
				self.wheel_pull = 0.0;
				self.wheel_pull_end = None;
				self.pull = 0.0;
			} else {
				ctx.request_repaint_after(end - Instant::now());
			}
		}
		// Keys.
		if keys && !ctx.egui_wants_keyboard_input() {
			let w = self.r.w as f64;
			let pressed = ctx.input(|i| {
				use egui::Key::*;
				[End, Escape, Home, PageUp, PageDown, ArrowLeft, ArrowRight, Plus, Equals, Minus, F].into_iter().filter(|k| i.key_pressed(*k)).collect::<Vec<_>>()
			});
			for k in pressed {
				use egui::Key::*;
				let p = pointer;
				match k {
					End => self.r.set_live(env.data, now),
					Escape => self.r.set_focus(None, now),
					Home => self.r.go_home(env.data, now),
					PageUp => self.pausing(env.data, p, center, |r| {
						r.pan_by(w * 0.9, env.data, now);
					}),
					PageDown => self.pan_forward(w * 0.9, env.data, now),
					ArrowLeft => self.pausing(env.data, p, center, |r| {
						r.pan_by(w * 0.1, env.data, now);
					}),
					ArrowRight => self.pan_forward(w * 0.1, env.data, now),
					Plus | Equals => self.zoom_in(env),
					Minus => self.zoom_out(env),
					F => self.fit_all(env),
					_ => {}
				}
			}
		}
	}

	/// Pans towards newer data; at the newest data already, this goes live instead.
	fn pan_forward(&mut self, dx: f64, data: &DataStore, now: f64) {
		if self.r.at_newest(data, now) {
			self.r.set_live(data, now);
		} else {
			self.r.pan_by(-dx, data, now);
		}
	}

	fn paint_bars(&mut self, ctx: &egui::Context, painter: &egui::Painter, rect: Rect, layers: Vec<Layer>, gl: &Gl) {
		if layers.is_empty() {
			return;
		}
		let failed = crate::host::lock(gl).error.is_some();
		if !failed {
			let shared = Arc::clone(gl);
			let cb = eframe::egui_glow::CallbackFn::new(move |info, p| {
				let mut g = crate::host::lock(&shared);
				if g.bars.is_none() && g.error.is_none() {
					match GlBars::new(p.gl()) {
						Ok(b) => g.bars = Some(b),
						Err(e) => {
							crate::logger::info(format!("Drawing graphs without OpenGL 3: {e}"));
							g.error = Some(e);
						}
					}
				}
				if let Some(b) = &mut g.bars {
					b.paint(p.gl(), &info, &layers);
				}
			});
			painter.add(egui::PaintCallback { rect, callback: Arc::new(cb) });
			if self.cpu_tex.is_some() {
				self.cpu_tex = None;
			}
			return;
		}
		// Without OpenGL 3: the same pixels, painted here and shown as an image.
		let (w, h) = (layers[0].fp.w, layers[0].fp.h);
		let mut px = vec![Color32::TRANSPARENT; (w * h) as usize];
		for l in &layers {
			bars::paint_cpu(l, &mut px);
		}
		let image = egui::ColorImage::new([w as usize, h as usize], px);
		let opts = egui::TextureOptions::NEAREST;
		match &mut self.cpu_tex {
			Some(t) => t.set(image, opts),
			None => self.cpu_tex = Some(ctx.load_texture(format!("bars{}", self.r.id), image, opts)),
		}
		if let Some(t) = &self.cpu_tex {
			painter.image(t.id(), rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
		}
	}

	fn row_name(&self, row: &render::Row, data: &DataStore, cfg: &Config) -> String {
		let Some(s) = data.sessions.get(&row.sid) else { return String::new() };
		// The slot's host may have changed: name the one whose data is in view (the newest of it), else the one there now.
		if row.direct {
			let name = s.meta.name_at(row.seen_ms);
			// A host saved by its address alone (a program's host, saved before its name was found): its name, if known now.
			if let Some(a) = s.addresses.get(&row.label_addr).filter(|a| a.ip == name && !a.host.is_empty() && cfg.draw_server_names) {
				return a.label();
			}
			return name.to_string();
		}
		if row.unreached {
			return format!("* no reply: {} not reached", s.meta.host_at(row.seen_ms));
		}
		let a = if row.label_addr != ADDR_NONE { s.addresses.get(&row.label_addr) } else { None };
		match a {
			None => {
				if row.collapsed || row.stats.n > 0 {
					"* no reply".into()
				} else {
					String::new()
				}
			}
			Some(a) => {
				if cfg.draw_server_names && !a.host.is_empty() {
					format!("{} [{}]", a.host, a.ip)
				} else {
					a.ip.clone()
				}
			}
		}
	}

	fn row_stats_text(&self, row: &render::Row, cfg: &Config) -> String {
		let st = &row.stats;
		let mut parts: Vec<String> = Vec::new();
		if cfg.draw_packet_loss && st.n > 0 {
			parts.push(format!("{} loss", format::pct(st.lost as f64 / st.n as f64 * 100.0)));
		}
		let mut ints: Vec<String> = Vec::new();
		if cfg.draw_last_ping {
			if let Some(l) = st.last {
				ints.push(format!("last {}", l.round()));
			}
		}
		if cfg.draw_average && st.succ > 0 {
			ints.push(format!("avg {}", (st.sum / st.succ as f64).round()));
		}
		if cfg.draw_jitter && st.jitter_n > 0 {
			ints.push(format!("jitter {}", (st.jitter_sum / st.jitter_n as f64).round()));
		}
		if cfg.draw_min_max && st.succ > 0 {
			ints.push(format!("min {}", st.min));
			ints.push(format!("max {}", st.max));
		}
		if !ints.is_empty() {
			parts.push(ints.join("  "));
		}
		parts.join("   ")
	}

	/// The row labels and statistics.  Text shrinks in rows too short for it; rows of a kind share one size.
	fn paint_labels(&mut self, painter: &egui::Painter, rect: Rect, data: &DataStore, cfg: &Config, ppp: f32) {
		let (mut full_room, mut strip_room, mut collapsed_room) = (f32::INFINITY, f32::INFINITY, f32::INFINITY);
		for r in &self.r.target_rows {
			if r.collapsed {
				collapsed_room = collapsed_room.min(r.plot_h as f32 / ppp);
			} else if r.strip > 0 {
				strip_room = strip_room.min((r.plot_h - r.strip) as f32 / ppp);
			} else {
				full_room = full_room.min(r.plot_h as f32 / ppp);
			}
		}
		if full_room == f32::INFINITY {
			full_room = strip_room;
		}
		let scale_for = |room: f32, full: f32, shared: f32| {
			let s = (room / full).min(shared / full).min(1.0);
			let s = (s * 32.0).floor() / 32.0;
			if s * 12.0 * ppp < MIN_TEXT_DEV_PX { 0.0 } else { s }
		};
		self.r.shrunk_stats.clear();
		let w = rect.width();
		let rows = self.r.rows.clone();
		for (i, row) in rows.iter().enumerate() {
			let y = rect.top() + row.y0 as f32 / ppp;
			let plot_h = row.plot_h as f32 / ppp;
			let clip = painter.with_clip_rect(Rect::from_min_size(pos2(rect.left(), y), vec2(w, plot_h)).intersect(rect));
			if row.collapsed {
				let k = scale_for(plot_h, COLLAPSED_LABEL_ROOM, collapsed_room);
				if k > 0.0 {
					let name = self.row_name(row, data, cfg);
					let text = format!("{}  {}", row.ttl, if name.is_empty() { "* no reply".into() } else { name });
					clip.text(pos2(rect.left() + 5.0 * k, y + ((plot_h - 11.0 * k) / 2.0).max(0.0)), Align2::LEFT_TOP, text, FontId::proportional(10.5 * k), hex(0x6c6c78));
				}
				continue;
			}
			let stats = self.row_stats_text(row, cfg);
			let strip = row.strip as f32 / ppp;
			let k = scale_for(plot_h - strip, LABEL_ROOM, full_room);
			if k < 1.0 && !stats.is_empty() {
				self.r.shrunk_stats.insert(row.key, stats.clone());
			}
			if k == 0.0 {
				continue;
			}
			let font = FontId::proportional(12.0 * k);
			let prefix = if row.direct { String::new() } else { format!("{}  ", row.ttl) };
			let others = row.votes.len().saturating_sub(1);
			let others_text = if others > 0 { format!("  +{others}") } else { String::new() };
			let measure = |t: &str| painter.layout_no_wrap(t.to_string(), font.clone(), Color32::WHITE).size().x;
			let stats_w = if stats.is_empty() { 0.0 } else { measure(&stats) };
			let others_w = if others_text.is_empty() { 0.0 } else { measure(&others_text) };
			let swatch = if row.strip > 0 && row.label_addr != ADDR_NONE {
				data.sessions.get(&row.sid).map(|s| bars::ADDRESS_PALETTE[s.address_index_at_hop(row.ttl, row.label_addr) % bars::ADDRESS_PALETTE.len()])
			} else {
				None
			};
			let swatch_w = if swatch.is_some() { 12.0 * k } else { 0.0 };
			let gap = 16.0 * k;
			let name_room = w - 14.0 * k - swatch_w - others_w - if stats.is_empty() { 0.0 } else { stats_w + gap } - measure(&prefix);
			let name = fit_text(&self.row_name(row, data, cfg), name_room.max(40.0 * k), &measure);
			let head = format!("{prefix}{name}");
			let head_w = measure(&head);
			let ty = y + strip + 2.0 * k;
			let bg_w = head_w + others_w + if stats.is_empty() { 0.0 } else { stats_w + gap } + 8.0 * k + swatch_w;
			clip.rect_filled(Rect::from_min_size(pos2(rect.left() + 1.0, ty - k), vec2(bg_w, 16.0 * k)), 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 158));
			let mut x = rect.left() + 5.0 * k;
			if let Some(c) = swatch {
				clip.rect_filled(Rect::from_min_size(pos2(x, ty + 3.0 * k), vec2(8.0 * k, 8.0 * k)), 0.0, c);
				x += 12.0 * k;
			}
			let dim = row.stats.n == 0;
			clip.text(pos2(x, ty), Align2::LEFT_TOP, &head, font.clone(), if dim { hex(0x9a9aa6) } else { hex(0xf0f0f0) });
			x += head_w;
			if !others_text.is_empty() {
				clip.text(pos2(x, ty), Align2::LEFT_TOP, &others_text, font.clone(), hex(0x8fd8ff));
				x += others_w;
			}
			if !stats.is_empty() {
				let lossy = row.stats.n > 0 && row.stats.lost > 0;
				clip.text(pos2(x + gap, ty), Align2::LEFT_TOP, &stats, font.clone(), if lossy { hex(0xff9a9a) } else { hex(0xb8c4b8) });
			}
			if cfg.draw_limit_text {
				let small = FontId::proportional(10.5 * k);
				clip.text(pos2(rect.right() - 4.0, ty), Align2::RIGHT_TOP, format!("{}", row.hi.round()), small.clone(), hex(0xc0c0c0));
				clip.text(pos2(rect.right() - 4.0, y + plot_h - 1.0), Align2::RIGHT_BOTTOM, format!("{}", row.lo.round()), small, hex(0xc0c0c0));
			}
			// Where a traced route's rows begin or end (hosts pinged directly, one row each, follow each other without).
			if i > 0 && rows[i - 1].sid != row.sid && !(rows[i - 1].direct && row.direct) {
				let lh = (ppp.round().max(1.0)) / ppp;
				painter.rect_filled(Rect::from_min_size(pos2(rect.left(), y - lh), vec2(w, lh)), 0.0, SESSION_BOUNDARY);
			}
		}
		if !self.r.empty_message.is_empty() {
			painter.text(rect.center(), Align2::CENTER_CENTER, &self.r.empty_message, FontId::proportional(14.0), Color32::from_gray(0x77));
		}
	}

	fn paint_hover(&self, painter: &egui::Painter, rect: Rect, p: Pos2, ppp: f32) {
		let x_dev = ((p.x - rect.left()) * ppp).floor();
		let x = rect.left() + (x_dev + 0.5) / ppp;
		let stroke = Stroke::new(1.0 / ppp, Color32::from_rgba_unmultiplied(255, 255, 255, 115));
		painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], stroke);
		let y_dev = ((p.y - rect.top()) * ppp).floor() as i32;
		let Some(row) = self.r.row_at(y_dev) else { return };
		if row.collapsed {
			return;
		}
		let (top, bottom) = (row.y0 + row.strip, row.y0 + row.plot_h);
		if y_dev < top || y_dev >= bottom {
			return;
		}
		let y = rect.top() + (y_dev as f32 + 0.5) / ppp;
		painter.line_segment([pos2(rect.left(), y), pos2(rect.right(), y)], stroke);
		let text = format!("{} ms", row.value_at(y_dev).round());
		let font = FontId::proportional(10.5);
		let galley = painter.layout_no_wrap(text, font, Color32::WHITE);
		let tw = galley.size().x;
		let lx = if p.x + 8.0 + tw > rect.right() { p.x - tw - 8.0 } else { p.x + 8.0 };
		// Above the line, or below it where the graph's top edge would cut it off.
		let top = if y - 14.0 < rect.top() { y + 1.0 } else { y - 14.0 };
		painter.rect_filled(Rect::from_min_size(pos2(lx - 2.0, top), vec2(tw + 4.0, 13.0)), 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 178));
		painter.galley(pos2(lx, top + 0.5), galley, Color32::WHITE);
	}

	fn tooltip(&self, ctx: &egui::Context, p: Pos2, rect: Rect, data: &DataStore, ppp: f32, paused: bool) {
		let x_dev = ((p.x - rect.left()) * ppp).floor() as i32;
		let y_dev = ((p.y - rect.top()) * ppp).floor() as i32;
		let Some(row) = self.r.row_at(y_dev) else { return };
		let Some(info) = self.r.cell_info(row, self.r.col_at_x(x_dev), data) else { return };
		let title = if info.direct {
			info.session_name.clone()
		} else if info.unreached {
			format!("Hop {} and beyond: {} has not answered", info.ttl, info.target)
		} else {
			format!("Hop {}", info.ttl)
		};
		let time = format::column_range(info.start_ms, info.end_ms, info.ms_per_col as f64, crate::gui::conn::local_now_ms());
		let (value, color) = cell_result(&info, " · ", "");
		let swatch = if info.address.is_some() && row.strip > 0 {
			data.sessions.get(&row.sid).map(|s| bars::ADDRESS_PALETTE[s.address_index_at_hop(info.ttl, info.addr_id) % bars::ADDRESS_PALETTE.len()])
		} else {
			None
		};
		let row_stats = self.r.shrunk_stats.get(&row.key).map(|s| s.split("  ").map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · "));
		let row_lossy = row.stats.n > 0 && row.stats.lost > 0;
		egui::Area::new(egui::Id::unique(("graph-tip", self.r.id)))
			.order(egui::Order::Tooltip)
			.fixed_pos(p + vec2(16.0, 16.0))
			.constrain(true)
			.interactable(false)
			.show(ctx, |ui| {
				egui::Frame::popup(ui.style()).show(ui, |ui| {
					ui.set_max_width(380.0);
					ui.label(egui::RichText::new(title).strong().color(Color32::WHITE));
					ui.label(egui::RichText::new(time).small().color(Color32::from_gray(170)));
					if let Some(a) = &info.address {
						ui.horizontal(|ui| {
							if let Some(c) = swatch {
								let (r, _) = ui.allocate_exact_size(vec2(9.0, 9.0), Sense::hover());
								ui.painter().rect_filled(r, 1.0, c);
							}
							let dest = if info.is_destination && !info.direct { "  (destination)" } else { "" };
							ui.label(egui::RichText::new(format!("{a}{dest}")).color(hex(0x8fd8ff)));
							if !info.host.is_empty() {
								ui.label(egui::RichText::new(&info.host).color(Color32::from_gray(170)));
							}
						});
					}
					if info.multi {
						ui.label(egui::RichText::new("Several addresses answered in this interval (load balancing)").small().color(Color32::from_gray(160)));
					}
					ui.label(egui::RichText::new(value).color(color));
					for e in &info.events {
						ui.label(egui::RichText::new(format!("⟂ {e}")).color(bars::c::MARKER));
					}
					if let Some(s) = row_stats {
						ui.label(egui::RichText::new(format!("In view: {s}")).small().color(if row_lossy { hex(0xff9a9a) } else { Color32::from_gray(180) }));
					}
					if paused {
						ui.label(egui::RichText::new("⏸ Paused: GO LIVE (right edge) or End to resume").small().color(hex(0xd8a040)));
					}
				});
			});
	}

	fn paint_live_edge(&self, painter: &egui::Painter, rect: Rect, data: &DataStore, now: f64, ppp: f32) {
		let Some(x_dev) = self.r.live_edge_x(data, now) else { return };
		let x = rect.left() + x_dev as f32 / ppp;
		if x >= rect.right() - 0.5 || x < rect.left() - 40.0 {
			return;
		}
		let glow = Rect::from_min_max(pos2(x + 2.0, rect.top()), pos2((x + 26.0).min(rect.right()), rect.bottom()));
		if glow.width() > 0.0 {
			let mut mesh = Mesh::default();
			let c0 = Color32::from_rgba_unmultiplied(90, 160, 255, 102);
			let c1 = Color32::from_rgba_unmultiplied(90, 160, 255, 0);
			let i = mesh.vertices.len() as u32;
			mesh.colored_vertex(glow.left_top(), c0);
			mesh.colored_vertex(glow.right_top(), c1);
			mesh.colored_vertex(glow.right_bottom(), c1);
			mesh.colored_vertex(glow.left_bottom(), c0);
			mesh.add_triangle(i, i + 1, i + 2);
			mesh.add_triangle(i, i + 2, i + 3);
			painter.add(egui::Shape::mesh(mesh));
		}
		painter.rect_filled(Rect::from_min_max(pos2(x, rect.top()), pos2((x + 2.0).min(rect.right()), rect.bottom())), 0.0, Color32::from_rgba_unmultiplied(200, 228, 255, 242));
	}

	fn paint_axis(&self, painter: &egui::Painter, rect: Rect, data: &DataStore, now: f64, ppp: f32) {
		painter.rect_filled(rect, 0.0, hex(0x0b0b10));
		painter.rect_filled(Rect::from_min_size(rect.min, vec2(rect.width(), 1.0 / ppp)), 0.0, hex(0x3a3a48));
		let v = self.r.shown_view(now);
		let (start, ms) = (v.t0, v.ms);
		let w = rect.width() * ppp;
		let end = start + w as f64 * ms;
		let ticks = axis::ticks(start, end, axis::pick_step(ms, ppp as f64));
		let font = FontId::proportional(11.0);
		// Years: larger, drawn twice a hair apart (bold), in their own color.
		let year_font = FontId::proportional(12.0);
		let bold = (1.0 / ppp).max(0.5);
		let is_year = |k: axis::Kind| k >= axis::Kind::OffStepYear;
		let xs: Vec<f32> = ticks.iter().map(|t| ((t.t - start) / ms).floor() as f32 / ppp).collect();
		for (t, x) in ticks.iter().zip(&xs) {
			let (h, c) = if is_year(t.kind) { (8.0, AXIS_YEAR) } else { (5.0, hex(0x5a5a6a)) };
			painter.rect_filled(Rect::from_min_size(pos2(rect.left() + x, rect.top() + 1.0 / ppp), vec2(1.0 / ppp, h)), 0.0, c);
		}
		let font_of = |k: axis::Kind| if is_year(k) { year_font.clone() } else { font.clone() };
		let widths: Vec<f32> = ticks.iter().map(|t| painter.layout_no_wrap(t.label.clone(), font_of(t.kind), Color32::WHITE).size().x + if is_year(t.kind) { bold } else { 0.0 }).collect();
		let lefts: Vec<f32> = xs.iter().map(|x| x + 3.0).collect();
		// Labels that fit before the right edge, then those that do not overlap (years win).
		let fits: Vec<usize> = (0..ticks.len()).filter(|i| lefts[*i] + widths[*i] <= rect.width()).collect();
		let placed = axis::place(&fits.iter().map(|i| lefts[*i]).collect::<Vec<_>>(), &fits.iter().map(|i| widths[*i]).collect::<Vec<_>>(), &fits.iter().map(|i| ticks[*i].kind).collect::<Vec<_>>(), 4.0);
		let shown: Vec<usize> = fits.iter().zip(placed).filter(|(_, k)| *k).map(|(i, _)| *i).collect();
		let first_date_x = shown.iter().filter(|i| ticks[**i].kind != axis::Kind::Time).map(|i| lefts[*i]).fold(f32::INFINITY, f32::min);
		// The date of the leftmost ping in view, as the WinForms interface showed it.
		let pad = 4.0;
		let mut date_end = f32::NEG_INFINITY;
		let first = data.sessions_of(&self.r.channel).iter().map(|s| s.meta.start_ms).reduce(f64::min);
		let t_date = first.filter(|f| *f > start && *f < end).unwrap_or(start);
		let date_label = format::date_iso(t_date);
		let dw = painter.layout_no_wrap(date_label.clone(), font.clone(), Color32::WHITE).size().x;
		let show_date = pad + dw + pad * 2.0 <= first_date_x && pad + dw <= rect.width();
		if show_date {
			date_end = pad + dw + pad;
		}
		let cy = rect.center().y + 0.5;
		for i in shown {
			let (t, lx) = (&ticks[i], lefts[i]);
			if t.kind == axis::Kind::Time && lx < date_end + pad {
				continue;
			}
			let p = pos2(rect.left() + lx, cy);
			match t.kind {
				axis::Kind::Time => {
					painter.text(p, Align2::LEFT_CENTER, &t.label, font.clone(), hex(0xb4b4c0));
				}
				axis::Kind::Date => {
					painter.text(p, Align2::LEFT_CENTER, &t.label, font.clone(), hex(0xe6e6a0));
				}
				axis::Kind::Year | axis::Kind::OffStepYear => {
					painter.text(p, Align2::LEFT_CENTER, &t.label, year_font.clone(), AXIS_YEAR);
					painter.text(p + vec2(bold, 0.0), Align2::LEFT_CENTER, &t.label, year_font.clone(), AXIS_YEAR);
				}
			}
		}
		if show_date {
			painter.text(pos2(rect.left() + pad, cy), Align2::LEFT_CENTER, date_label, font.clone(), hex(0xe6e6a0));
		}
		// Route change ticks.
		for s in data.sessions_of(&self.r.channel) {
			for e in &s.route_events {
				if e.initial || e.t < start || e.t >= end {
					continue;
				}
				let x = rect.left() + ((e.t - start) / ms).floor() as f32 / ppp;
				let configured = e.kind == crate::gui::data::RouteKind::Host && e.value & crate::gui::data::HOST_CONFIGURED != 0;
				let c = match e.kind {
					crate::gui::data::RouteKind::Addr => bars::c::MARKER,
					_ if configured => bars::c::HOST_MARKER,
					_ => bars::c::DEST_MARKER,
				};
				let tri = if configured { 5.5 } else { 4.0 };
				painter.add(egui::Shape::convex_polygon(
					vec![pos2(x - tri, rect.top() + 1.0), pos2(x + tri + 1.0 / ppp, rect.top() + 1.0), pos2(x + 0.5 / ppp, rect.top() + 1.0 + tri * 1.5)],
					c,
					Stroke::NONE,
				));
			}
		}
	}

	#[allow(clippy::too_many_arguments)]
	fn paint_focus_marker(&mut self, ctx: &egui::Context, painter: &egui::Painter, plot: Rect, bars_rect: Rect, data: &DataStore, now: f64, ppp: f32, pointer: Option<Pos2>) {
		let Some(f) = self.r.focus_ms else {
			self.focus_tip = None;
			return;
		};
		let x = plot.left() + (self.r.x_of_time(f, now) as f32 + if self.r.zooming() { 0.0 } else { 0.5 }) / ppp;
		if x < plot.left() - 2.0 || x > plot.right() + 2.0 {
			self.focus_tip = None;
			return;
		}
		painter.rect_filled(Rect::from_min_max(pos2(x - 1.0, plot.top()), pos2(x + 1.0, plot.bottom())), 0.0, Color32::from_rgba_unmultiplied(120, 180, 255, 191));
		let fine = self.r.ms < 1000;
		let date = match format::day_label(f, crate::gui::conn::local_now_ms()) {
			d if d.is_empty() => d,
			d => format!("{d} "),
		};
		let label = format!("{date}{}", format::clock(f, fine));
		let font = FontId::proportional(11.0);
		let galley = painter.layout_no_wrap(label, font, Color32::WHITE);
		let lw = galley.size().x + 10.0;
		let off = (-lw / 2.0).min(plot.right() - 2.0 - lw - x).max(plot.left() + 2.0 - x);
		let lr = Rect::from_min_size(pos2(x + off, plot.bottom() - 3.0 - 16.0), vec2(lw, 16.0));
		painter.rect_filled(lr, 3.0, hex(0x2a62b8));
		painter.galley(lr.min + vec2(5.0, (16.0 - galley.size().y) / 2.0), galley, Color32::WHITE);
		// The tooltip of the marker's column: every row.  Made again when the marker moves to another column (or the zoom
		// changes), and a few times a second for new data.
		const TIP_REFRESH: Duration = Duration::from_millis(250);
		let col = ((f / self.r.ms as f64).floor() as i64, self.r.ms);
		let age = self.focus_tip.as_ref().filter(|(_, k, _, _)| *k == col).map(|(t, _, _, _)| t.elapsed());
		if let Some(age) = age.filter(|a| *a < TIP_REFRESH) {
			// A later frame's requests replace this one's, so ask again every frame.
			ctx.request_repaint_after(TIP_REFRESH - age);
		} else {
			let c = col.0;
			let ms = self.r.ms as f64;
			let mut rows = Vec::new();
			for row in self.r.rows.iter().filter(|r| !r.collapsed) {
				let Some(info) = self.r.cell_info(row, c, data) else { continue };
				let succ = info.n - info.lost.min(info.n);
				let (value, color) = if info.n == 0 {
					(
						if info.pending {
							"waiting"
						} else if info.outside {
							"not monitored"
						} else {
							"no data"
						}
						.to_string(),
						Color32::from_gray(140),
					)
				} else if succ == 0 {
					(if info.n == 1 { "lost".into() } else { format!("{}/{} lost", info.n, info.n) }, hex(0xff7070))
				} else {
					let avg = info.avg.unwrap_or(0.0);
					let mut v = format!("{} ms", avg.round());
					if info.n > 1 && info.max.unwrap_or(0.0) > avg + 0.5 {
						v += &format!(" (max {})", info.max.unwrap_or(0.0));
					}
					let mut c = Color32::WHITE;
					if info.lost > 0 {
						v += &format!(" · {}% lost", (info.lost as f64 / info.n as f64 * 100.0).round());
						c = hex(0xffb060);
					}
					(v, c)
				};
				let name = if info.direct {
					info.session_name.clone()
				} else if info.unreached {
					"and beyond".into()
				} else if !info.host.is_empty() {
					info.host.clone()
				} else {
					info.address.clone().unwrap_or_default()
				};
				rows.push((if info.direct { String::new() } else { info.ttl.to_string() }, name, value, color));
			}
			let time = format::column_range(c as f64 * ms, (c + 1) as f64 * ms, ms, crate::gui::conn::local_now_ms());
			self.focus_tip = Some((Instant::now(), col, time, rows));
			ctx.request_repaint_after(TIP_REFRESH);
		}
		let Some((_, _, time, rows)) = &self.focus_tip else { return };
		// At the top of the graph, or at the bottom while the pointer is in the top half.
		let below = pointer.is_some_and(|p| p.y < bars_rect.top() + bars_rect.height() * 0.5);
		let id = egui::Id::unique(("focus-tip", self.r.id));
		let size = ctx.memory(|m| m.area_rect(id)).map_or(vec2(240.0, 60.0), |r| r.size());
		let mut left = x + 12.0;
		if left + size.x > plot.right() - 4.0 {
			left = x - 12.0 - size.x;
		}
		left = left.max(plot.left() + 4.0);
		let top = if below { (bars_rect.bottom() - 6.0 - size.y).max(bars_rect.top() + 6.0) } else { bars_rect.top() + 6.0 };
		egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(pos2(left, top)).interactable(false).show(ctx, |ui| {
			egui::Frame::popup(ui.style()).fill(Color32::from_rgba_unmultiplied(16, 20, 32, 235)).show(ui, |ui| {
				ui.set_max_width(340.0);
				ui.label(egui::RichText::new(time).small().color(Color32::from_gray(190)));
				egui::Grid::new(("ft", self.r.id)).num_columns(3).spacing(vec2(8.0, 1.0)).show(ui, |ui| {
					for (hop, name, value, color) in rows {
						ui.label(egui::RichText::new(hop).small().color(Color32::from_gray(140)));
						ui.label(egui::RichText::new(name).small().color(Color32::from_gray(220)));
						ui.label(egui::RichText::new(value).small().color(*color));
						ui.end_row();
					}
				});
			});
		});
	}

	/// The live strip: each row's recent health beside it, and LIVE or GO LIVE.
	#[allow(clippy::too_many_arguments)]
	fn paint_strip(&mut self, ui: &mut egui::Ui, painter: &egui::Painter, strip: Rect, bars_rect: Rect, data: &DataStore, cfg: &Config, now: f64, ppp: f32) -> bool {
		let live = self.r.live_state(data) == Some(true);
		let id = ui.scope_id().with(("strip", self.r.id));
		let resp = ui.interact(strip, id, Sense::click());
		let go_live = !live && resp.clicked();
		if !live && resp.hovered() {
			ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
		}
		let label_rect = Rect::from_min_max(pos2(strip.left() + 2.0 + LAMP_W, strip.top()), strip.max);
		if live {
			let mut mesh = Mesh::default();
			let (c0, c1) = (hex(0x12305e), hex(0x2a62b8));
			let i = 0;
			mesh.colored_vertex(strip.left_top(), c0);
			mesh.colored_vertex(strip.right_top(), c1);
			mesh.colored_vertex(strip.right_bottom(), c1);
			mesh.colored_vertex(strip.left_bottom(), c0);
			mesh.add_triangle(i, i + 1, i + 2);
			mesh.add_triangle(i, i + 2, i + 3);
			painter.add(egui::Shape::mesh(mesh));
			painter.rect_filled(Rect::from_min_size(strip.min, vec2(2.0, strip.height())), 0.0, hex(0x8cc4ff));
		} else {
			let flash = (crate::gui::conn::local_now_ms() as u64 / 1000) % 2 == 0 && !resp.hovered();
			painter.rect_filled(strip, 0.0, if resp.hovered() { hex(0x1d2a44) } else { hex(0x15151e) });
			if flash {
				painter.rect_filled(label_rect, 0.0, hex(0xd07a10));
			}
			if self.pull > 0.0 {
				painter.rect_filled(label_rect, 0.0, hex(0x2a62b8).gamma_multiply((self.pull / PULL_TO_LIVE).min(1.0)));
			}
			painter.rect_filled(Rect::from_min_size(strip.min, vec2(2.0, strip.height())), 0.0, if resp.hovered() { hex(0x8cc4ff) } else { hex(0x3c3c54) });
		}
		// Lamps.
		let lamp_x = strip.left() + 2.0;
		painter.rect_filled(Rect::from_min_max(pos2(lamp_x, bars_rect.top()), pos2(lamp_x + LAMP_W, bars_rect.bottom())), 0.0, Color32::from_rgba_unmultiplied(0, 0, 0, 140));
		for row in &self.r.rows {
			let Some(s) = data.sessions.get(&row.sid) else { continue };
			let probed = s.meta.running && !(s.meta.mode == "trace" && s.meta.dest_ttl > 0 && row.ttl > s.meta.dest_ttl);
			if row.collapsed || !probed {
				continue;
			}
			let top = bars_rect.top() + (row.y0 + row.strip) as f32 / ppp;
			let bottom = bars_rect.top() + (row.y0 + row.plot_h) as f32 / ppp;
			let h = bottom - top;
			if h <= 0.0 {
				continue;
			}
			let (color, lost) = lamp(s.recent_health(row.ttl, now), cfg);
			let red = if lost > 0.0 { (lost * h).max(2.0).min(h) } else { 0.0 };
			if red < h {
				painter.rect_filled(Rect::from_min_max(pos2(lamp_x, top + red), pos2(lamp_x + LAMP_W, bottom)), 0.0, color);
			}
			if red > 0.0 {
				painter.rect_filled(Rect::from_min_max(pos2(lamp_x, top), pos2(lamp_x + LAMP_W, top + red)), 0.0, bars::c::LOST);
			}
		}
		// The label, written downwards.
		let font = FontId::proportional(10.0);
		let color = if live || resp.hovered() { Color32::WHITE } else { hex(0xc4c4d8) };
		let cx = label_rect.center().x;
		let mut y = label_rect.top() + 8.0;
		if live {
			// A steady dot: the browser's pulsing one would cost ten repaints of the whole window a second here.
			painter.circle_filled(pos2(cx, y + 3.5), 3.5, hex(0xe8f3ff));
			y += 15.0;
			vertical_text(painter, pos2(cx, y), "LIVE", font, color);
		} else {
			painter.text(pos2(cx, y), Align2::CENTER_TOP, "⇥", FontId::proportional(13.0), color);
			y += 20.0;
			let lag = if self.view.behind_ms >= 1000.0 { format!("  {} behind", format::span(self.view.behind_ms)) } else { String::new() };
			vertical_text(painter, pos2(cx, y), &format!("GO LIVE{lag}"), font, color);
		}
		if resp.hovered() {
			resp.on_hover_text(if live {
				"Live: showing the latest data as it arrives. Colors: recent health of each row."
			} else {
				"Paused. Click to go live (End). Colors: recent health of each row."
			});
		}
		go_live
	}

	/// The go-live indicator, pulled out of the live strip by panning on past the newest data.
	fn paint_pull(&self, painter: &egui::Painter, plot: Rect, bars_rect: Rect) {
		if self.pull <= 0.0 {
			return;
		}
		let armed = self.pull >= PULL_TO_LIVE;
		let w = 18.0 + self.pull.min(PULL_TO_LIVE) * 1.5 + (0.3 * (self.pull - PULL_TO_LIVE).max(0.0)).min(60.0);
		let r = Rect::from_min_max(pos2(plot.right() - w, bars_rect.top()), pos2(plot.right(), bars_rect.bottom()));
		let mut mesh = Mesh::default();
		let (a, b) = if armed { (Color32::from_rgba_unmultiplied(60, 130, 230, 0), Color32::from_rgba_unmultiplied(60, 130, 230, 230)) } else { (Color32::from_rgba_unmultiplied(42, 98, 184, 0), Color32::from_rgba_unmultiplied(42, 98, 184, 178)) };
		mesh.colored_vertex(r.left_top(), a);
		mesh.colored_vertex(r.right_top(), b);
		mesh.colored_vertex(r.right_bottom(), b);
		mesh.colored_vertex(r.left_bottom(), a);
		mesh.add_triangle(0, 1, 2);
		mesh.add_triangle(0, 2, 3);
		painter.add(egui::Shape::mesh(mesh));
		let c = pos2(r.left() - 22.0, bars_rect.center().y);
		let prog = (self.pull / PULL_TO_LIVE).min(1.0);
		painter.circle_filled(c, 22.0, if armed { hex(0x2a62b8) } else { hex(0x10182a) });
		painter.circle_stroke(c, 18.0, Stroke::new(3.0, hex(0x2c3650)));
		// The ring fills as the pull nears the distance that goes live.
		let n = 40;
		let pts: Vec<Pos2> = (0..=((n as f32 * prog) as usize))
			.map(|i| {
				let a = -std::f32::consts::FRAC_PI_2 + i as f32 / n as f32 * std::f32::consts::TAU;
				c + Vec2::angled(a) * 18.0
			})
			.collect();
		if pts.len() > 1 {
			painter.add(egui::Shape::line(pts, Stroke::new(3.0, if armed { Color32::WHITE } else { hex(0x8cc4ff) })));
		}
		painter.text(c, Align2::CENTER_CENTER, "⇥", FontId::proportional(18.0), if armed { Color32::WHITE } else { hex(0x8cc4ff) });
		let text = if armed { "Release to go live" } else { "Pull to go live" };
		let galley = painter.layout_no_wrap(text.into(), FontId::proportional(11.0), Color32::WHITE);
		let tr = Rect::from_center_size(c + vec2(0.0, 22.0 + 6.0 + galley.size().y / 2.0 + 2.0), galley.size() + vec2(14.0, 4.0));
		painter.rect_filled(tr, 3.0, if armed { hex(0x2a62b8) } else { Color32::from_rgba_unmultiplied(10, 16, 30, 217) });
		painter.galley(tr.min + vec2(7.0, 2.0), galley, hex(0xcfe6ff));
	}
}

/// Text written downwards (rotated a quarter turn), with its top center at `top`.
/// What a cell's pings were, as the tooltip says it, and its color: `sep` between the figures, `unit` after min and max.
fn cell_result(info: &render::CellInfo, sep: &str, unit: &str) -> (String, Color32) {
	let succ = info.n - info.lost.min(info.n);
	if info.n == 0 {
		let text = if info.pending {
			"Waiting for a reply…"
		} else if info.collapsed {
			"This hop does not answer pings"
		} else if info.outside {
			"Not monitored at this time"
		} else {
			"No data"
		};
		(text.to_string(), Color32::from_gray(150))
	} else if succ == 0 {
		(if info.n == 1 { "Lost (no reply)".to_string() } else { format!("All {} pings lost", info.n) }, hex(0xff7070))
	} else if info.n == 1 {
		(format!("{} ms", info.avg.unwrap_or(0.0).round()), Color32::WHITE)
	} else {
		let mut v = format!(
			"avg {} ms{sep}min {}{unit}{sep}max {}{unit}{sep}{} pings",
			info.avg.unwrap_or(0.0).round(),
			info.min.unwrap_or(0.0),
			info.max.unwrap_or(0.0),
			info.n
		);
		let mut c = Color32::WHITE;
		if info.lost > 0 {
			let f = info.lost as f64 / info.n as f64;
			v += &format!("{sep}{} lost ({:.*}%)", info.lost, if f < 0.1 { 1 } else { 0 }, f * 100.0);
			c = hex(0xffb060);
		}
		(v, c)
	}
}

fn vertical_text(painter: &egui::Painter, top: Pos2, text: &str, font: FontId, color: Color32) {
	let galley = painter.layout_no_wrap(text.to_string(), font, color);
	let h = galley.size().y;
	// Rotated clockwise about its top left corner, which goes to the right of the column.
	let pos = pos2(top.x + h / 2.0, top.y);
	painter.add(egui::epaint::TextShape::new(pos, galley, color).with_angle(std::f32::consts::FRAC_PI_2));
}

/// Shortens text with an ellipsis so that it fits in `max` points.
fn fit_text(text: &str, max: f32, measure: &dyn Fn(&str) -> f32) -> String {
	if text.is_empty() || measure(text) <= max {
		return text.to_string();
	}
	let chars: Vec<char> = text.chars().collect();
	let (mut lo, mut hi) = (0usize, chars.len());
	while lo < hi {
		let mid = (lo + hi).div_ceil(2);
		let s: String = chars[..mid].iter().collect::<String>() + "…";
		if measure(&s) <= max {
			lo = mid;
		} else {
			hi = mid - 1;
		}
	}
	chars[..lo].iter().collect::<String>().trim_end().to_string() + "…"
}

/// A lamp's color for a host's recent health (see the live strip), and the fraction of its pings lost, which hangs
/// from the top in red.
pub fn lamp(health: Option<crate::gui::data::Health>, cfg: &Config) -> (Color32, f32) {
	let (bad, worse) = (cfg.bad_threshold as f64, cfg.worse_threshold as f64);
	match health {
		None => (hex(0x24242e), 0.0),
		Some(hl) if hl.n == 0 && hl.replies == 0 => (hex(0x24242e), 0.0),
		Some(hl) => (
			match hl.avg {
				Some(a) if !hl.overdue => {
					if a >= worse {
						bars::c::WORSE
					} else if a >= bad {
						bars::c::BAD
					} else {
						bars::c::GOOD
					}
				}
				_ => hex(0x4a4a58),
			},
			if hl.lost > 0 { hl.lost as f32 / hl.n.max(1) as f32 } else { 0.0 },
		),
	}
}
