//! PingTracer's window, drawn with egui (immediate mode: every frame, the code below describes the whole window again
//! from the current state; egui works out what changed).  Frames are drawn only when something happens: input, a
//! message from the hub, an animation, or a timer the code asked for, so an idle window uses almost no CPU.
//!
//! - conn.rs: the connection to the hub (in this process, or another PingTracer's), and the clock offset.
//! - model.rs: configurations, statuses, settings, the log: what the hub's JSON messages say.
//! - data.rs: the ping data cache (the browser interface's DataStore.js).
//! - graph/: a configuration's graph.  pane.rs: a graph with its toolbar.  layout.rs: the tree of panes.
//! - flows.rs: the hosts of a monitored program, below its graph.
//! - overview.rs, waterfall.rs: every configuration at a glance, as waterfalls.
//! - dialogs.rs: the configuration editor, settings, log, history, help.  desktop.rs: the web interface and service,
//!   and startup shortcuts.
//! - prefs.rs: what the window remembers (zoom, overview scale, layout).  theme.rs: colors and fonts.
//! - format.rs: numbers, times and spans in words.

pub mod conn;
pub mod data;
pub mod desktop;
pub mod dialogs;
pub mod flows;
pub mod format;
pub mod graph;
pub mod layout;
pub mod model;
pub mod overview;
pub mod pane;
pub mod prefs;
pub mod theme;
pub mod waterfall;

use crate::host::{Host, PageState, lock};
use crate::settings::{WindowParams, WindowState};
use conn::{Connection, Event};
use data::DataStore;
use eframe::egui::{self, Align, Color32, Layout, Pos2, Rect, RichText, Sense, pos2, vec2};
use layout::{Dir, Node, Pane};
use model::Model;
use pane::PaneState;
use prefs::Prefs;
use theme::{Btn, Icon, Tone};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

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
	let out = Arc::clone(&outcome);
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
			Ok(Box::new(App::new(cc, host, out, graphs_only, opening)))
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

#[derive(Clone, PartialEq, Debug)]
pub enum View {
	Overview,
	Panes,
	/// One configuration's graph, opened from the overview.
	Config(String),
}

/// A window option (`-h`) being applied: each host's configuration, found or being created.
enum Wanted {
	Guid(Option<String>),
	/// A request id of a configuration being created (see Model::save_config).
	Saving(String),
}

type Border = (u64, usize, Rect, Dir, f32, Vec<f32>);

pub struct App {
	host: Arc<Host>,
	conn: Connection,
	model: Model,
	data: DataStore,
	prefs: Prefs,
	gl: graph::Gl,
	outcome: Arc<Mutex<Outcome>>,
	view: View,
	/// The views to go back and forward to (the mouse's back and forward buttons), and the view of the last frame.
	history: ViewHistory,
	root: Node,
	/// False while the layout is one the window's command line gave, which is not saved.
	persist_layout: bool,
	/// There was no saved layout: the first pane still needs a configuration.
	layout_is_new: bool,
	panes: HashMap<u64, PaneState>,
	single: (Pane, PaneState),
	active_pane: Option<u64>,
	graphs_only: bool,
	go_bar_until: Option<Instant>,
	dialogs: dialogs::Dialogs,
	overview: overview::Overview,
	server: Option<desktop::ServerDialog>,
	startup: Option<desktop::StartupDialog>,
	/// The window's handle (see window_frame::handle_number).
	hwnd: isize,
	pending_options: bool,
	wanted: Vec<Wanted>,
	last_state: Option<(WindowState, bool)>,
	state_check: Instant,
	/// Placing the window on its first frames (see place_window).
	opening: Opening,
	opening_frames: u32,
	/// When the window was created, and whether it has been checked to be on a monitor since.
	created: Instant,
	checked_on_screen: bool,
	/// Frames the dark title bar was set on (see window_frame::dark_title_bar).
	title_bar_frames: u32,
	/// A pane border being dragged: (split id, index of the border, start sizes, total length, start position).
	border_drag: Option<(u64, usize, Vec<f32>, f32, Pos2)>,
	/// With PINGTRACER_FPS set: frames drawn and the time spent in them, logged every 10 seconds.
	fps: Option<(Instant, u32, Duration)>,
	/// With PINGTRACER_SCREENSHOT set to a .bmp file's path: the window saves a picture of itself there every 3 seconds
	/// (for testing: it works behind other windows, where capturing the screen does not), and when to ask for the next.
	screenshot: Option<(std::path::PathBuf, Instant)>,
}

impl App {
	fn new(cc: &eframe::CreationContext<'_>, host: Arc<Host>, outcome: Arc<Mutex<Outcome>>, graphs_only: bool, opening: Opening) -> App {
		theme::apply(&cc.egui_ctx);
		let conn = Connection::new(Arc::clone(&host), cc.egui_ctx.clone());
		let prefs = Prefs::load(host.folder());
		let saved_layout = prefs.get("layout").and_then(Node::from_json);
		let layout_is_new = saved_layout.is_none();
		let mut app = App {
			conn,
			model: Model::default(),
			data: DataStore::default(),
			prefs,
			gl: Arc::new(Mutex::new(graph::GlShared::default())),
			outcome,
			view: View::Overview,
			history: ViewHistory::default(),
			root: saved_layout.unwrap_or_else(|| Node::pane(None)),
			persist_layout: host.options.hosts.is_empty(),
			layout_is_new,
			panes: HashMap::new(),
			single: (Pane { id: layout::new_id(), guid: None, file: None }, PaneState::default()),
			active_pane: None,
			graphs_only,
			go_bar_until: None,
			dialogs: dialogs::Dialogs::default(),
			overview: overview::Overview::default(),
			server: None,
			startup: None,
			hwnd: 0,
			pending_options: !host.options.hosts.is_empty() && !host.is_reopened,
			wanted: Vec::new(),
			last_state: None,
			state_check: Instant::now(),
			opening,
			opening_frames: 0,
			created: Instant::now(),
			checked_on_screen: false,
			title_bar_frames: 0,
			border_drag: None,
			fps: std::env::var_os("PINGTRACER_FPS").map(|_| (Instant::now(), 0, Duration::ZERO)),
			screenshot: std::env::var_os("PINGTRACER_SCREENSHOT").map(|p| (p.into(), Instant::now())),
			host,
		};
		if app.pending_options {
			// Panes, not the overview, until the configurations are known.
			app.root = Node::pane(None);
			app.persist_layout = false;
			app.view = View::Panes;
		} else if let Some(r) = app.host.restore.clone() {
			if let Some(n) = r.layout.as_deref().and_then(|l| serde_json::from_str::<Value>(l).ok()).and_then(|v| Node::from_json(&v)) {
				app.root = n;
				app.layout_is_new = false;
			}
			app.view = match (r.view.as_str(), r.guid) {
				("panes", _) => View::Panes,
				("config", Some(g)) => View::Config(g),
				_ => View::Overview,
			};
		} else if let Some(v) = app.prefs.get("view").and_then(Value::as_str) {
			app.view = if v == "panes" { View::Panes } else { View::Overview };
		}
		// Opened on another view: back goes to the overview.
		app.history.start(&app.view);
		app
	}

	fn handle_events(&mut self, ctx: &egui::Context) {
		for e in self.conn.begin_frame(ctx) {
			match e {
				Event::Connected => self.model.on_connected(),
				Event::Disconnected => {
					self.model.on_disconnected();
					self.data.clear();
				}
				Event::Json(v) => {
					if !self.data.on_json(&v) {
						let was_loaded = self.model.configurations_loaded;
						let configs = v.get("type").and_then(Value::as_str) == Some("configurations");
						self.model.on_json(&v);
						if configs {
							self.on_configurations();
						}
						if configs && !was_loaded {
							self.apply_options();
						}
					}
				}
				Event::Binary(b) => self.data.on_binary(&b, &self.conn),
			}
		}
		self.resolve_wanted();
	}

	/// The list of configurations changed: panes showing one that was deleted show none.
	fn on_configurations(&mut self) {
		let known: std::collections::HashSet<String> = self.model.configurations.iter().map(|c| c.guid.clone()).collect();
		if let View::Config(g) = &self.view {
			if !known.contains(g) {
				self.view = View::Overview;
			}
		}
		self.root.forget_missing(&|g| known.contains(g));
		// No saved layout: the first pane shows the configuration the server suggests (the last one started).
		if self.layout_is_new && self.model.configurations_loaded {
			self.layout_is_new = false;
			if let Node::Pane(p) = &mut self.root {
				if p.guid.is_none() {
					let m = &self.model;
					p.guid = m
						.default_guid
						.clone()
						.filter(|g| known.contains(g))
						.or_else(|| m.configurations.iter().find(|c| m.status_of(&c.guid).is_running).or(m.configurations.first()).map(|c| c.guid.clone()));
				}
			}
		}
	}

	/// Shows what the window's command line asked for: each `-h` is found by display name or host (preferring one whose
	/// IPv4 / trace route settings match), or created, as PingTracer 2 did.
	fn apply_options(&mut self) {
		if !self.pending_options {
			return;
		}
		self.pending_options = false;
		let same = |a: &str, b: &str| a.trim().eq_ignore_ascii_case(b.trim());
		let hosts = self.host.options.hosts.clone();
		for h in hosts {
			let list = &self.model.configurations;
			let fits = |c: &model::Config| h.prefer_ipv4.is_none_or(|p| c.prefer_ipv4 == p) && h.trace_route.is_none_or(|t| c.do_trace_route == t);
			let by_name = |c: &model::Config| same(&c.display_name, &h.name);
			let by_host = |c: &model::Config| same(&c.hosts.join(", "), &h.name) || same(&c.hosts.join(" "), &h.name);
			let found = list
				.iter()
				.find(|c| by_name(c) && fits(c))
				.or_else(|| list.iter().find(|c| by_host(c) && fits(c)))
				.or_else(|| list.iter().find(|c| by_name(c)))
				.or_else(|| list.iter().find(|c| by_host(c)))
				.map(|c| c.guid.clone());
			if found.is_some() || h.name.trim().is_empty() {
				self.wanted.push(Wanted::Guid(found));
				continue;
			}
			let mut c = model::Config { display_name: h.name.trim().into(), hosts: vec![h.name.trim().into()], ..Default::default() };
			if let Some(p) = h.prefer_ipv4 {
				c.prefer_ipv4 = p;
			}
			if let Some(t) = h.trace_route {
				c.do_trace_route = t;
			}
			match self.model.save_config(&self.conn, &c) {
				Some(rid) => self.wanted.push(Wanted::Saving(rid)),
				None => self.wanted.push(Wanted::Guid(None)),
			}
		}
		self.resolve_wanted();
	}

	fn resolve_wanted(&mut self) {
		if self.wanted.is_empty() {
			return;
		}
		for w in &mut self.wanted {
			if let Wanted::Saving(rid) = w {
				if let Some(g) = self.model.saved.get(rid.as_str()) {
					*w = Wanted::Guid(Some(g.clone()));
				}
			}
		}
		if self.wanted.iter().any(|w| matches!(w, Wanted::Saving(_))) {
			return;
		}
		let guids: Vec<Option<String>> = self.wanted.drain(..).map(|w| if let Wanted::Guid(g) = w { g } else { None }).collect();
		let layout = self.host.options.to_json()["layout"].clone();
		self.root = Node::from_options(&layout, &guids);
		self.persist_layout = false;
		self.view = View::Panes;
		if self.host.options.start {
			let mut started = std::collections::HashSet::new();
			for g in guids.into_iter().flatten() {
				if started.insert(g.clone()) && !self.model.status_of(&g).is_running {
					self.model.start(&self.conn, &g);
				}
			}
		}
	}

	/// Puts the window where `-l` or the saved position says, on its first frames (the first is drawn before the window is
	/// shown; the next ones correct for its borders, which Windows reports only once it is), then maximizes it if it was.
	/// Then makes sure it is on a monitor: if it is not, moves it onto one and logs that.
	fn place_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame, maximized: bool, minimized: bool) {
		if self.opening_frames < 3 {
			self.opening_frames += 1;
			if let Some(r) = self.opening.place {
				crate::window_frame::set_visible_rect(frame, r);
				// Maximized: placed once, before it is shown, so that it is maximized on that monitor.
				if self.opening.maximize {
					self.opening.place = None;
				}
			}
			if self.opening.maximize {
				self.opening.maximize = false;
				ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
			}
			return;
		}
		if self.checked_on_screen {
			return;
		}
		// Once it has been shown and has settled (a move to a monitor of another scale resizes it).
		let wait = Duration::from_millis(500).saturating_sub(self.created.elapsed());
		if !wait.is_zero() || minimized {
			ctx.request_repaint_after(wait.max(Duration::from_millis(100)));
			return;
		}
		self.checked_on_screen = true;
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
	fn track_window(&mut self, ctx: &egui::Context, frame: &eframe::Frame) {
		let (outer, inner, maximized, minimized) = ctx.input(|i| {
			let v = i.viewport();
			(v.outer_rect, v.inner_rect, v.maximized.unwrap_or(false), v.minimized.unwrap_or(false))
		});
		self.place_window(ctx, frame, maximized, minimized);
		// Not while it is being placed (its first frame is before it is shown, where it was created).
		if self.opening_frames >= 3 && !maximized && !minimized {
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
				lock(&self.outcome).params = params;
			}
		}
		if !minimized {
			lock(&self.outcome).maximized = maximized;
		}
		self.hwnd = crate::window_frame::handle_number(frame);
		// The dark title bar, from before the window is first shown until a few frames after.
		if self.title_bar_frames < 3 && crate::window_frame::dark_title_bar(frame) {
			self.title_bar_frames += 1;
		}
		// The window's visible bounds, for shortcuts that open a window in the same place (physical pixels).
		if self.state_check.elapsed() > Duration::from_millis(250) {
			if let Some(r) = crate::window_frame::visible_rect(frame) {
				*lock(&self.host.visible_rect) = Some(r);
			}
		}
	}

	/// What the window shows, for the next window to show the same (see Host::exit).
	fn report_state(&mut self) {
		if self.state_check.elapsed() < Duration::from_millis(300) {
			return;
		}
		self.state_check = Instant::now();
		let state = WindowState {
			view: match &self.view {
				View::Overview => "overview",
				View::Panes => "panes",
				View::Config(_) => "config",
			}
			.into(),
			guid: if let View::Config(g) = &self.view { Some(g.clone()) } else { None },
			layout: Some(self.root.to_json().to_string()),
			graphs_only: self.graphs_only,
			maximized: false,
		};
		let key = (state.clone(), self.model.headless);
		if self.last_state.as_ref() != Some(&key) {
			self.last_state = Some(key);
			if self.persist_layout {
				self.prefs.set("layout", self.root.to_json());
			}
			self.prefs.set(
				"view",
				Value::String(match &self.view {
					View::Panes => "panes".into(),
					_ => "overview".into(),
				}),
			);
			*lock(&self.host.page_state) = Some(PageState { state, host_is_service: self.model.headless });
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

	fn toggle_graphs_only(&mut self, ctx: &egui::Context) {
		self.graphs_only = !self.graphs_only;
		ctx.send_viewport_cmd(egui::ViewportCommand::Decorations(!self.graphs_only));
	}

	fn global_keys(&mut self, ctx: &egui::Context) {
		if ctx.egui_wants_keyboard_input() || self.dialogs.modal_open() || self.server.is_some() || self.startup.is_some() {
			return;
		}
		let (l, g, q, esc) = ctx.input(|i| {
			let plain = !i.modifiers.ctrl && !i.modifiers.alt && !i.modifiers.command;
			(plain && i.key_pressed(egui::Key::L), plain && i.key_pressed(egui::Key::G), plain && i.key_pressed(egui::Key::Questionmark), i.key_pressed(egui::Key::Escape))
		});
		if l {
			self.dialogs.toggle_log(&mut self.model);
		}
		if g {
			self.toggle_graphs_only(ctx);
		}
		if q {
			self.dialogs.help = !self.dialogs.help;
		}
		if esc && self.dialogs.help {
			self.dialogs.help = false;
		} else if esc && self.graphs_only && self.active_graph_focus().is_none() {
			self.toggle_graphs_only(ctx);
		}
	}

	/// The focus marker's time in the graph keys go to (Esc removes it before it ends graphs only).
	fn active_graph_focus(&self) -> Option<f64> {
		let st = match &self.view {
			View::Config(_) => Some(&self.single.1),
			View::Panes => self.active_pane.and_then(|id| self.panes.get(&id)),
			View::Overview => None,
		}?;
		st.graph.as_ref().and_then(|g| g.r.focus_ms)
	}

	fn header(&mut self, ui: &mut egui::Ui) {
		let ctx = ui.ctx().clone();
		let rect = ui.max_rect();
		ui.painter().rect_filled(rect, 0.0, theme::HEADER_BG);
		ui.painter().hline(rect.x_range(), rect.bottom() - 0.5, egui::Stroke::new(1.0, theme::BORDER));
		let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(8.0, 2.0))).layout(Layout::left_to_right(Align::Center)));
		let ui = &mut child;
		ui.spacing_mut().item_spacing.x = 10.0;
		let w = rect.width();
		// Narrow windows: Overview and Panes as icons (they stay out of the menu).
		let icons = w < 330.0;
		let overview_label = if matches!(self.view, View::Config(_)) { "‹ Overview" } else { "Overview" };
		let tab = |ui: &mut egui::Ui, on: bool, text: &str, icon: Icon| {
			let b = if icons { Btn::icon(icon).named(text.trim_start_matches("‹ ")).min_width(30.0) } else { Btn::new(text) };
			let r = ui.add(b.tone(Tone::Tab(on)).size(12.0).height(HDR_BTN_H));
			let r = if icons { r.on_hover_text(text.trim_start_matches("‹ ")) } else { r };
			r.clicked()
		};
		if tab(ui, self.view == View::Overview, overview_label, Icon::Grid) {
			self.view = View::Overview;
		}
		if tab(ui, self.view == View::Panes, "Panes", Icon::Panes) {
			self.view = View::Panes;
		}
		let n = self.model.running_count();
		if w > 470.0 {
			let text = match n {
				0 => "Nothing running".to_string(),
				1 => "1 configuration running".to_string(),
				n => format!("{n} configurations running"),
			};
			let names: Vec<String> = self.model.configurations.iter().filter(|c| self.model.status_of(&c.guid).is_running).map(|c| c.name()).collect();
			ui.label(RichText::new(text).size(12.0).color(if n == 0 { Color32::from_rgb(0x7c, 0x7c, 0x8c) } else { Color32::from_rgb(0x8f, 0xe3, 0x8f) }))
				.on_hover_text(if names.is_empty() { "No configuration is running".to_string() } else { format!("Running: {}", names.join(", ")) });
		}
		ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
			// The connection dot.
			// It opens the main menu too: the top right corner is where many look for it.
			let (r, resp) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::click());
			ui.painter().circle_filled(r.center(), 4.5, if self.model.connected { Color32::from_rgb(0x4c, 0xc0, 0x4c) } else { Color32::from_rgb(0xc0, 0x40, 0x40) });
			let main_menu = egui::Id::unique("main-menu");
			resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, true, "Connection status"));
			if resp.on_hover_text(self.connection_text()).clicked() {
				egui::Popup::toggle_id(&ctx, theme::menu_popup_id(main_menu));
			}
			ui.spacing_mut().item_spacing.x = 6.0;
			// The main menu: its badge is the sum of its items' (the log's unseen events).
			let unread = if self.dialogs.log { 0 } else { self.model.log_unread.min(99) };
			let mut btn = header_btn("Main Menu").with_icon(Icon::Menu);
			if unread > 0 {
				btn = btn.badge(unread.to_string());
			}
			let mut command = None;
			theme::menu_button(ui, main_menu, btn, |ui| {
				use theme::{MenuIcon, menu_entry, menu_separator};
				let icon = Color32::from_rgb(0xb8, 0xbc, 0xd8);
				ui.add_space(4.0);
				if menu_entry(ui, true, MenuIcon::Shape(Icon::Expand, icon), "Show only the graphs", None, Some("G")).clicked() {
					command = Some('g');
				}
				let badge = (unread > 0).then(|| unread.to_string());
				let log = if self.dialogs.log { "Hide the event log" } else { "Event log" };
				if menu_entry(ui, true, MenuIcon::Glyph("≡"), log, badge, Some("L")).clicked() {
					command = Some('l');
				}
				menu_separator(ui);
				if menu_entry(ui, true, MenuIcon::Glyph("⚙"), "Settings…", None, None).clicked() {
					command = Some('s');
				}
				if menu_entry(ui, true, MenuIcon::Glyph("🌐"), "Web interface & service…", None, None).clicked() {
					command = Some('w');
				}
				if menu_entry(ui, true, MenuIcon::Glyph("→"), "Startup options…", None, None).clicked() {
					command = Some('u');
				}
				if menu_entry(ui, true, MenuIcon::Glyph("?"), "Graph controls and legend", None, Some("?")).clicked() {
					command = Some('?');
				}
				ui.add_space(4.0);
				if command.is_some() {
					ui.close();
				}
			});
			match command {
				Some('g') => self.toggle_graphs_only(&ctx),
				Some('l') => self.dialogs.toggle_log(&mut self.model),
				Some('s') => self.dialogs.open_settings(&self.model, &self.prefs),
				Some('w') => self.dialogs.desktop = Some(dialogs::Desktop::Server),
				Some('u') => self.dialogs.desktop = Some(dialogs::Desktop::Startup),
				Some('?') => self.dialogs.help = true,
				_ => {}
			}
		});
	}

	/// Makes the graphs of each group of stacked panes show the same: the view of the one that changed since the last
	/// frame (zoomed, scrolled, went live), else the group's.  A pane new to its group takes the group's view.  True if
	/// a graph changed.
	fn sync_stacked(&mut self, groups: &[Vec<u64>]) -> bool {
		let mut changed = false;
		let now = self.conn.server_now();
		for (id, st) in self.panes.iter_mut() {
			if !groups.iter().any(|g| g.contains(id)) {
				st.synced = None;
			}
		}
		for g in groups {
			let states: Vec<(u64, graph::render::ViewSync, Option<graph::render::ViewSync>)> =
				g.iter().filter_map(|id| self.panes.get(id).and_then(|st| st.graph.as_ref().map(|gr| (*id, gr.r.view_sync(), st.synced)))).collect();
			if states.len() < 2 {
				continue;
			}
			let leader = states[leader_of(&states.iter().map(|(_, v, last)| (*v, *last)).collect::<Vec<_>>())].1;
			for (id, view, _) in &states {
				let Some(st) = self.panes.get_mut(id) else { continue };
				if *view != leader {
					if let Some(gr) = &mut st.graph {
						gr.r.follow(&leader, now);
						changed = true;
					}
				}
				st.synced = Some(leader);
			}
		}
		changed
	}

	fn connection_text(&self) -> &'static str {
		if !self.model.connected {
			return "Not connected to PingTracer. Trying again…";
		}
		if !self.host.is_client() {
			return "Connected. This window does the monitoring: it sends the pings and saves the graphs. Any other PingTracer windows show its graphs, and one of them takes over when this one closes.";
		}
		if self.model.headless {
			return "Connected. The PingTracer background service does the monitoring; this window shows its graphs.";
		}
		"Connected. Another PingTracer window does the monitoring; this window shows its graphs. If that window closes, this one takes over."
	}

	/// Graphs only: a bar at the top edge of the window, to move the window or bring the controls back.
	fn go_bar(&mut self, ui: &mut egui::Ui) {
		let ctx = ui.ctx().clone();
		let screen = ui.max_rect();
		let pointer = ctx.input(|i| i.pointer.hover_pos());
		let bar = Rect::from_min_size(screen.min, vec2(screen.width(), 28.0));
		match pointer {
			Some(p) if p.y <= screen.top() + 10.0 => self.go_bar_until = Some(Instant::now() + Duration::from_secs(3600)),
			Some(p) if self.go_bar_until.is_some() && p.y > bar.bottom() + 90.0 => self.go_bar_until = None,
			None if self.go_bar_until.is_some_and(|t| t > Instant::now() + Duration::from_secs(60)) => self.go_bar_until = Some(Instant::now() + Duration::from_millis(1500)),
			_ => {}
		}
		let Some(until) = self.go_bar_until else { return };
		if Instant::now() >= until {
			self.go_bar_until = None;
			return;
		}
		ctx.request_repaint_after(until - Instant::now());
		egui::Area::new(egui::Id::unique("go-bar")).order(egui::Order::Foreground).fixed_pos(bar.min).show(&ctx, |ui| {
			let (r, resp) = ui.allocate_exact_size(bar.size(), Sense::click_and_drag());
			ui.painter().rect_filled(r, 0.0, Color32::from_rgba_unmultiplied(17, 17, 24, 235));
			ui.painter().text(r.left_center() + vec2(10.0, 0.0), egui::Align2::LEFT_CENTER, "PingTracer", egui::FontId::proportional(13.0), Color32::from_gray(200));
			if resp.drag_started() {
				ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
			}
			let b = Rect::from_min_size(pos2(r.right() - 130.0, r.top() + 3.0), vec2(122.0, 22.0));
			if ui.put(b, egui::Button::new("Show controls")).on_hover_text("Show the title bar, menus and toolbars again (G or Esc)").clicked() {
				self.toggle_graphs_only(&ctx);
				self.go_bar_until = None;
			}
		});
	}

	fn env(&mut self) -> (graph::Env<'_>, &mut Model) {
		(graph::Env { data: &mut self.data, conn: &mut self.conn, prefs: &mut self.prefs, gl: &self.gl }, &mut self.model)
	}

	fn show_single(&mut self, ui: &mut egui::Ui, rect: Rect, guid: String) {
		if self.single.0.guid.as_deref() != Some(guid.as_str()) {
			self.single.0.guid = Some(guid);
			self.single.0.file = None;
		}
		let pane = self.single.0.clone();
		let graphs_only = self.graphs_only;
		let mut st = std::mem::take(&mut self.single.1);
		let actions = {
			let (env, model) = self.env();
			let mut cx = pane::PaneCtx { model, env, graphs_only, multiple: false, active: true, standalone: true };
			pane::show(ui, rect, &pane, &mut st, &mut cx)
		};
		self.single.1 = st;
		for a in actions {
			match a {
				pane::Action::Select(g) => match g {
					Some(g) => self.view = View::Config(g),
					None => self.view = View::Overview,
				},
				pane::Action::CloseHistory => self.single.0.file = None,
				pane::Action::OpenHistory => self.dialogs.open_history(None, &self.conn),
				pane::Action::Edit => self.dialogs.edit(self.model.config(pane.guid.as_deref().unwrap_or("")).cloned(), None),
				pane::Action::New => self.dialogs.edit(None, None),
				pane::Action::Monitor(c) => self.dialogs.monitor(c, None),
				_ => {}
			}
		}
	}

	fn show_panes(&mut self, ui: &mut egui::Ui, rect: Rect) {
		let mut panes: Vec<(Pane, Rect)> = Vec::new();
		let mut borders: Vec<Border> = Vec::new();
		collect(&self.root, rect, &mut panes, &mut borders);
		let multiple = panes.len() > 1;
		if self.active_pane.is_none_or(|a| !panes.iter().any(|(p, _)| p.id == a)) {
			self.active_pane = panes.first().map(|(p, _)| p.id);
		}
		self.panes.retain(|id, _| panes.iter().any(|(p, _)| p.id == *id));
		let mut all_actions: Vec<(u64, pane::Action)> = Vec::new();
		let graphs_only = self.graphs_only;
		// Panes stacked in one column zoom and scroll together; they all leave room for the LIVE strip if one has it.
		let sync = sync_stacked_panes(&self.prefs);
		let groups = if sync { stacked_groups(&panes) } else { Vec::new() };
		let strip_ids: Vec<u64> = groups
			.iter()
			.filter(|g| g.iter().any(|id| self.panes.get(id).and_then(|st| st.graph.as_ref()).is_some_and(|gr| gr.view.live.is_some())))
			.flatten()
			.copied()
			.collect();
		for (p, r) in &panes {
			let mut st = self.panes.remove(&p.id).unwrap_or_default();
			if let Some(g) = &mut st.graph {
				g.reserve_strip = strip_ids.contains(&p.id);
			}
			let active = self.active_pane == Some(p.id);
			let actions = {
				let (env, model) = self.env();
				let mut cx = pane::PaneCtx { model, env, graphs_only, multiple, active, standalone: false };
				pane::show(ui, *r, p, &mut st, &mut cx)
			};
			self.panes.insert(p.id, st);
			all_actions.extend(actions.into_iter().map(|a| (p.id, a)));
		}
		if self.sync_stacked(&groups) {
			ui.ctx().request_repaint();
		}
		// Borders between panes: drag to resize.
		for (split_id, i, r, dir, total, sizes) in borders {
			let id = egui::Id::unique(("border", split_id, i));
			let resp = ui.interact(r.expand(2.0), id, Sense::drag());
			let hot = resp.hovered() || resp.dragged();
			ui.painter().rect_filled(r, 0.0, if hot { theme::ACCENT_DARK } else { theme::BORDER });
			if hot {
				ui.ctx().set_cursor_icon(if dir == Dir::Row { egui::CursorIcon::ResizeHorizontal } else { egui::CursorIcon::ResizeVertical });
			}
			if resp.drag_started() {
				if let Some(p) = resp.interact_pointer_pos() {
					self.border_drag = Some((split_id, i, sizes.clone(), total, p));
				}
			}
			if resp.dragged() {
				if let (Some((sid, bi, start, total, p0)), Some(p)) = (&self.border_drag, resp.interact_pointer_pos()) {
					if *sid == split_id && *bi == i {
						let d = if dir == Dir::Row { p.x - p0.x } else { p.y - p0.y } / total.max(1.0);
						let min = (60.0 / total.max(1.0)).min((start[i] + start[i + 1]) / 2.0);
						let a = (start[i] + d).clamp(min, start[i] + start[i + 1] - min);
						let mut new = start.clone();
						new[i + 1] = start[i] + start[i + 1] - a;
						new[i] = a;
						set_sizes(&mut self.root, split_id, &new);
					}
				}
			}
			if resp.drag_stopped() {
				self.border_drag = None;
			}
		}
		for (pid, a) in all_actions {
			match a {
				pane::Action::Activate => self.active_pane = Some(pid),
				pane::Action::Select(g) => {
					if let Some(p) = self.root.pane_mut(pid) {
						p.guid = g;
						p.file = None;
					}
				}
				pane::Action::CloseHistory => {
					if let Some(p) = self.root.pane_mut(pid) {
						p.file = None;
					}
				}
				pane::Action::OpenHistory => self.dialogs.open_history(Some(pid), &self.conn),
				pane::Action::Split(dir) => {
					// A new pane shows the first configuration no other pane shows, preferring running ones.
					let shown: Vec<Option<String>> = self.root.panes().iter().map(|p| p.guid.clone()).collect();
					let m = &self.model;
					let free = |c: &&model::Config| !shown.contains(&Some(c.guid.clone()));
					let pick = m.configurations.iter().filter(free).find(|c| m.status_of(&c.guid).is_running).or_else(|| m.configurations.iter().find(free)).map(|c| c.guid.clone());
					if let Some(id) = self.root.split(pid, dir, pick) {
						self.active_pane = Some(id);
					}
				}
				pane::Action::Close => self.root.close(pid),
				pane::Action::Edit => {
					let guid = self.root.pane_mut(pid).and_then(|p| p.guid.clone()).unwrap_or_default();
					self.dialogs.edit(self.model.config(&guid).cloned(), Some(pid));
				}
				pane::Action::New => self.dialogs.edit(None, Some(pid)),
				pane::Action::Monitor(c) => self.dialogs.monitor(c, Some(pid)),
			}
		}
	}

	fn toasts(&mut self, ctx: &egui::Context) {
		let now = Instant::now();
		self.model.toasts.retain(|t| t.until > now);
		if self.model.toasts.is_empty() {
			return;
		}
		if let Some(t) = self.model.toasts.iter().map(|t| t.until).min() {
			ctx.request_repaint_after(t - now);
		}
		let screen = ctx.content_rect();
		let mut dismiss = None;
		egui::Area::new(egui::Id::unique("toasts")).order(egui::Order::Tooltip).anchor(egui::Align2::RIGHT_BOTTOM, vec2(-12.0, -12.0)).show(ctx, |ui| {
			ui.set_max_width((screen.width() - 24.0).min(420.0));
			for t in &self.model.toasts {
				let r = egui::Frame::new()
					.fill(Color32::from_rgb(0x4a, 0x18, 0x18))
					.stroke(egui::Stroke::new(1.0, Color32::from_rgb(0xa0, 0x40, 0x40)))
					.corner_radius(4.0)
					.inner_margin(8.0)
					.show(ui, |ui| ui.label(RichText::new(&t.message).color(Color32::WHITE)))
					.response
					.interact(Sense::click())
					.on_hover_text("Click to dismiss");
				if r.clicked() {
					dismiss = Some(t.id);
				}
				ui.add_space(6.0);
			}
		});
		if let Some(id) = dismiss {
			self.model.toasts.retain(|t| t.id != id);
		}
	}
}

/// The header's buttons (`.hbtn`): 12-pixel text on an 18-pixel line.
const HDR_BTN_H: f32 = 22.0;

fn header_btn(text: &str) -> Btn {
	Btn::new(text).tone(Tone::Header).size(12.0).height(HDR_BTN_H).pad(9.0)
}

/// The space between panes (a border that can be dragged).
const GAP: f32 = 4.0;

/// The panes stacked in one column with the same width, whose graphs zoom and scroll as one (Settings): groups of two or
/// more.  A pane split side by side has a different width, so it separates the panes above it from those below; so does
/// a pane showing a saved session (its times are elsewhere).
fn stacked_groups(panes: &[(Pane, Rect)]) -> Vec<Vec<u64>> {
	let list: Vec<(u64, Rect)> = panes.iter().filter(|(p, _)| p.file.is_none()).map(|(p, r)| (p.id, *r)).collect();
	let mut group: Vec<usize> = (0..list.len()).collect();
	fn root(group: &mut [usize], mut i: usize) -> usize {
		while group[i] != i {
			group[i] = group[group[i]];
			i = group[i];
		}
		i
	}
	for (i, (_, a)) in list.iter().enumerate() {
		for (j, (_, b)) in list.iter().enumerate() {
			let gap = b.top() - a.bottom();
			if i != j && (a.left() - b.left()).abs() < 0.5 && (a.right() - b.right()).abs() < 0.5 && (-0.5..=GAP + 1.0).contains(&gap) {
				let (x, y) = (root(&mut group, i), root(&mut group, j));
				group[x] = y;
			}
		}
	}
	let mut out: Vec<Vec<u64>> = Vec::new();
	let mut roots: Vec<usize> = Vec::new();
	for i in 0..list.len() {
		let r = root(&mut group, i);
		match roots.iter().position(|x| *x == r) {
			Some(k) => out[k].push(list[i].0),
			None => {
				roots.push(r);
				out.push(vec![list[i].0]);
			}
		}
	}
	out.retain(|g| g.len() > 1);
	out
}

/// Which graph of a group of stacked panes the others follow, from each one's view now and when the group last matched:
/// the first that changed since, else the first that was in the group then (a new one takes the group's view), else the
/// first.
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

/// Panes one above the other zoom and scroll together (a setting of this computer's windows: the server keeps no
/// such setting, so that a window gets it whatever the version of the PingTracer it connects to).
pub(crate) fn sync_stacked_panes(prefs: &Prefs) -> bool {
	prefs.get("syncStackedPanes").and_then(Value::as_bool).unwrap_or(true)
}

fn leader_of<T: PartialEq + Copy>(views: &[(T, Option<T>)]) -> usize {
	views
		.iter()
		.position(|(now, last)| last.is_some_and(|l| l != *now))
		.or_else(|| views.iter().position(|(_, last)| last.is_some()))
		.unwrap_or(0)
}

/// The rectangles of the panes, and of the borders between them, in `rect`.
fn collect(node: &Node, rect: Rect, panes: &mut Vec<(Pane, Rect)>, borders: &mut Vec<Border>) {
	match node {
		Node::Pane(p) => panes.push((p.clone(), rect)),
		Node::Split { id, dir, sizes, children } => {
			let row = *dir == Dir::Row;
			let total = if row { rect.width() } else { rect.height() } - GAP * (children.len() - 1) as f32;
			let mut pos = if row { rect.left() } else { rect.top() };
			for (i, c) in children.iter().enumerate() {
				let last = i + 1 == children.len();
				let end = if last {
					if row { rect.right() } else { rect.bottom() }
				} else {
					pos + (sizes[i] * total).round()
				};
				let r = if row { Rect::from_min_max(pos2(pos, rect.top()), pos2(end, rect.bottom())) } else { Rect::from_min_max(pos2(rect.left(), pos), pos2(rect.right(), end)) };
				collect(c, r, panes, borders);
				if !last {
					let b = if row { Rect::from_min_max(pos2(end, rect.top()), pos2(end + GAP, rect.bottom())) } else { Rect::from_min_max(pos2(rect.left(), end), pos2(rect.right(), end + GAP)) };
					borders.push((*id, i, b, *dir, total, sizes.clone()));
				}
				pos = end + GAP;
			}
		}
	}
}

fn set_sizes(node: &mut Node, split_id: u64, new: &[f32]) {
	if let Node::Split { id, sizes, children, .. } = node {
		if *id == split_id {
			*sizes = new.to_vec();
			return;
		}
		for c in children {
			set_sizes(c, split_id, new);
		}
	}
}

impl eframe::App for App {
	fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
		let started = Instant::now();
		self.frame(ui, frame);
		if let Some((since, n, busy)) = &mut self.fps {
			*n += 1;
			*busy += started.elapsed();
			if since.elapsed() >= Duration::from_secs(10) {
				let secs = since.elapsed().as_secs_f64();
				crate::logger::info(&format!("{:.1} frames/s, {:.2} ms of interface code each", *n as f64 / secs, busy.as_secs_f64() * 1000.0 / *n as f64));
				*since = Instant::now();
				*n = 0;
				*busy = Duration::ZERO;
			}
		}
		if let Some((path, next)) = &mut self.screenshot {
			if Instant::now() >= *next {
				*next = Instant::now() + Duration::from_secs(3);
				let path = path.clone();
				ui.ctx().send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
					if let Err(e) = save_bmp(&path, &image) {
						crate::logger::info(&format!("The screenshot could not be saved: {e}"));
					}
				})));
			}
			ui.ctx().request_repaint_after(Duration::from_secs(1));
		}
	}

	fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
		self.state_check = Instant::now() - Duration::from_secs(1);
		self.report_state();
		self.prefs.flush();
	}

	fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
		[0.055, 0.055, 0.078, 1.0]
	}
}

impl App {
	/// The mouse's back and forward buttons (and a keyboard's) go between the views shown: from a graph opened from the
	/// overview back to the overview, and forward to the graph again.  Not while a dialog is open.
	fn back_and_forward(&mut self, ctx: &egui::Context) {
		self.history.record(&self.view);
		let (back, forward) = ctx.input(|i| {
			(
				i.pointer.button_pressed(egui::PointerButton::Extra1) || i.key_pressed(egui::Key::BrowserBack),
				i.pointer.button_pressed(egui::PointerButton::Extra2) || i.key_pressed(egui::Key::BrowserForward),
			)
		});
		if !(back || forward) || self.dialogs.modal_open() || self.server.is_some() || self.startup.is_some() {
			return;
		}
		let model = &self.model;
		let exists = |v: &View| match v {
			View::Config(g) => model.config(g).is_some(),
			_ => true,
		};
		if let Some(v) = self.history.go(&self.view, back, &exists) {
			self.view = v;
			ctx.request_repaint();
		}
	}

	fn frame(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
		let ctx = ui.ctx().clone();
		self.handle_events(&ctx);
		self.track_window(&ctx, frame);
		self.global_keys(&ctx);
		self.back_and_forward(&ctx);
		let full = ui.max_rect();
		ui.painter().rect_filled(full, 0.0, theme::BG);
		let mut body = full;
		if !self.graphs_only {
			let h = Rect::from_min_size(full.min, vec2(full.width(), 28.0));
			body.min.y = h.max.y;
			let mut child = ui.new_child(egui::UiBuilder::new().max_rect(h));
			self.header(&mut child);
		}
		if self.dialogs.log && !self.graphs_only {
			let h = self.dialogs.log_height.min(body.height() - 60.0).max(40.0);
			let log = Rect::from_min_max(pos2(body.left(), body.bottom() - h), body.max);
			body.max.y = log.min.y;
			let mut c = ui.new_child(egui::UiBuilder::new().max_rect(log));
			self.dialogs.log_panel(&mut c, log, &mut self.model);
		}
		let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
		child.set_clip_rect(body);
		match self.view.clone() {
			View::Overview => {
				let cx = overview::Ctx { model: &mut self.model, data: &mut self.data, conn: &mut self.conn, prefs: &mut self.prefs };
				for a in self.overview.show(&mut child, cx) {
					match a {
						overview::Action::Open(g) => self.view = View::Config(g),
						overview::Action::Edit(g) => self.dialogs.edit(self.model.config(&g).cloned(), None),
						overview::Action::New => self.dialogs.edit(None, None),
					}
				}
			}
			View::Panes => {
				self.overview.hide(&mut self.data);
				self.show_panes(&mut child, body)
			}
			View::Config(g) => {
				self.overview.hide(&mut self.data);
				self.show_single(&mut child, body, g)
			}
		}
		if self.graphs_only {
			self.go_bar(ui);
		}
		let created = self.dialogs.show(&ctx, &mut self.model, &mut self.conn, &mut self.prefs);
		match self.dialogs.desktop.take() {
			Some(dialogs::Desktop::Server) => self.server = Some(desktop::ServerDialog::new(&self.host)),
			Some(dialogs::Desktop::Startup) => self.startup = Some(desktop::StartupDialog::new(&ctx, &self.shown(), &self.model)),
			None => {}
		}
		if let Some(d) = &mut self.server {
			if !d.show(&ctx, &mut self.model, &self.conn, &self.host, self.hwnd) {
				self.server = None;
			}
		}
		if self.startup.is_some() {
			let shown = self.shown();
			if !self.startup.as_mut().unwrap().show(&ctx, &self.model, &self.host, &shown) {
				self.startup = None;
			}
		}
		if let Some(dialogs::Created { guid, pane, monitor: true }) = &created {
			// A host chosen in a graph's context menu: monitored at once, in a new pane below that graph's (or on the
			// one-graph page).
			self.model.start(&self.conn, guid);
			match pane.and_then(|pid| self.root.split(pid, Dir::Column, Some(guid.clone()))) {
				Some(id) => self.active_pane = Some(id),
				None => self.view = View::Config(guid.clone()),
			}
		} else if let Some(dialogs::Created { guid, pane, .. }) = created {
			// A new configuration is shown in the pane it was made in.
			match pane {
				Some(pid) => {
					if let Some(p) = self.root.pane_mut(pid) {
						p.guid = Some(guid);
						p.file = None;
					}
				}
				None => self.view = View::Config(guid),
			}
		}
		if let Some((pane, file)) = self.dialogs.take_opened_history() {
			match pane {
				Some(pid) => {
					if let Some(p) = self.root.pane_mut(pid) {
						p.file = Some(file);
					}
				}
				None => self.single.0.file = Some(file),
			}
		}
		// The configuration editor previews its changes in the graph of the pane it was opened from.
		let preview = self.dialogs.preview();
		for (id, st) in self.panes.iter_mut() {
			st.preview = preview.as_ref().filter(|(p, _)| *p == Some(*id)).map(|(_, c)| c.clone());
		}
		self.single.1.preview = preview.filter(|(p, _)| p.is_none()).map(|(_, c)| c);
		self.toasts(&ctx);
		for channel in self.conn.end_frame(&ctx) {
			self.data.reset_channel(&channel);
		}
		self.report_state();
		if let Some(d) = self.prefs.tick() {
			ctx.request_repaint_after(d);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn pane(id: u64, file: bool) -> Pane {
		Pane { id, guid: Some(format!("g{id}")), file: file.then(|| "f".to_string()) }
	}

	fn r(x0: f32, y0: f32, x1: f32, y1: f32) -> Rect {
		Rect::from_min_max(pos2(x0, y0), pos2(x1, y1))
	}

	#[test]
	fn stacked_panes_group() {
		// Three panes stacked in one column: one group, top to bottom.
		let panes = vec![(pane(1, false), r(0.0, 0.0, 800.0, 296.0)), (pane(2, false), r(0.0, 300.0, 800.0, 596.0)), (pane(3, false), r(0.0, 600.0, 800.0, 900.0))];
		assert_eq!(stacked_groups(&panes), vec![vec![1, 2, 3]]);
	}

	#[test]
	fn a_side_by_side_split_separates() {
		// The middle pane split in two: the top and bottom panes are no longer adjacent, and the halves have another width.
		let panes = vec![
			(pane(1, false), r(0.0, 0.0, 800.0, 296.0)),
			(pane(2, false), r(0.0, 300.0, 398.0, 596.0)),
			(pane(4, false), r(402.0, 300.0, 800.0, 596.0)),
			(pane(3, false), r(0.0, 600.0, 800.0, 900.0)),
		];
		assert!(stacked_groups(&panes).is_empty());
		// Two columns of two: two groups.
		let panes = vec![
			(pane(1, false), r(0.0, 0.0, 398.0, 446.0)),
			(pane(2, false), r(0.0, 450.0, 398.0, 900.0)),
			(pane(3, false), r(402.0, 0.0, 800.0, 446.0)),
			(pane(4, false), r(402.0, 450.0, 800.0, 900.0)),
		];
		assert_eq!(stacked_groups(&panes), vec![vec![1, 2], vec![3, 4]]);
	}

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

	#[test]
	fn the_pane_that_changed_leads() {
		// The second was zoomed.
		assert_eq!(leader_of(&[(1, Some(1)), (2, Some(1)), (1, Some(1))]), 1);
		// A new pane (no last view) takes the group's.
		assert_eq!(leader_of(&[(5, None), (1, Some(1))]), 1);
		// All new: the top one.
		assert_eq!(leader_of(&[(5, None), (1, None)]), 0);
		// Nothing changed.
		assert_eq!(leader_of(&[(1, Some(1)), (1, Some(1))]), 0);
	}

	#[test]
	fn a_saved_session_is_on_its_own() {
		let panes = vec![(pane(1, false), r(0.0, 0.0, 800.0, 296.0)), (pane(2, true), r(0.0, 300.0, 800.0, 596.0)), (pane(3, false), r(0.0, 600.0, 800.0, 900.0))];
		assert!(stacked_groups(&panes).is_empty());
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
