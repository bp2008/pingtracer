//! One pane: a configuration's graph (or a saved session's) with its own toolbar (a port of PingPane.vue and ToolBar.vue).

use super::graph::{Env, GraphView};
use super::layout::{Dir, Pane};
use super::model::{Config, Model};
use super::theme::{Btn, Icon, Tone};
use super::{format, theme};
use eframe::egui::{self, Align, Color32, Layout, Rect, RichText, pos2, vec2};

/// What a pane asks the window to do.
pub enum Action {
	Select(Option<String>),
	CloseHistory,
	OpenHistory,
	Split(Dir),
	Close,
	Edit,
	New,
	Activate,
}

/// What a pane keeps between frames.
#[derive(Default)]
pub struct PaneState {
	pub graph: Option<GraphView>,
	/// The configuration being edited, shown in the graph while the editor is open.
	pub preview: Option<Config>,
	/// The first sessions to appear choose a zoom that suits their interval (unless one was chosen before).
	zoom_defaulted: bool,
	fit_pending: bool,
	was_running: bool,
	/// The session whose rows the pointer is on in the graph.
	pub hovered_session: Option<u32>,
	flows: super::flows::FlowsState,
	/// The session of the host the pointer is on in the list of the program's hosts (its rows are highlighted).
	flow_hover: Option<u32>,
	/// The view shared with the panes stacked with this one, when last made the same (None: not in such a group, or a
	/// new graph, which takes the group's view).
	pub synced: Option<super::graph::render::ViewSync>,
}

pub struct PaneCtx<'a> {
	pub model: &'a mut Model,
	pub env: Env<'a>,
	pub graphs_only: bool,
	/// More than one pane is on screen.
	pub multiple: bool,
	pub active: bool,
	/// The one-graph page (opened from the overview), not part of the layout of panes: it cannot be split or closed.
	pub standalone: bool,
}

pub const TOOLBAR_H: f32 = 30.0;
/// The toolbar's buttons: `.btn`'s 16-pixel line, 4-pixel padding and border.
const BTN_H: f32 = 24.0;

pub fn channel_of(p: &Pane) -> String {
	if let Some(f) = &p.file {
		format!("file:{f}")
	} else if let Some(g) = &p.guid {
		format!("cfg:{g}")
	} else {
		String::new()
	}
}

pub fn show(ui: &mut egui::Ui, rect: Rect, pane: &Pane, st: &mut PaneState, cx: &mut PaneCtx) -> Vec<Action> {
	let mut actions = Vec::new();
	let channel = channel_of(pane);
	if st.graph.as_ref().map(|g| g.r.channel.as_str()) != Some(channel.as_str()) {
		st.graph = if channel.is_empty() { None } else { Some(GraphView::new(channel.clone(), super::layout::new_id())) };
		st.zoom_defaulted = false;
		st.synced = None;
		// A saved session opens fitted to the screen.
		st.fit_pending = pane.file.is_some();
		if let Some(g) = &mut st.graph {
			g.history = pane.file.is_some();
		}
	}
	let guid = pane.guid.clone().unwrap_or_default();
	let status = cx.model.status_of(&guid);
	let viewing_history = pane.file.is_some();
	let config = cx.model.config(&guid).cloned();
	let painter = ui.painter_at(rect);
	painter.rect_filled(rect, 0.0, Color32::BLACK);
	let mut body = rect;
	if !cx.graphs_only {
		let bar = Rect::from_min_size(rect.min, vec2(rect.width(), TOOLBAR_H));
		body.min.y = bar.max.y;
		toolbar(ui, bar, pane, st, cx, &config, &status, viewing_history, &mut actions);
	}
	if viewing_history {
		let banner = Rect::from_min_size(body.min, vec2(body.width(), 24.0));
		body.min.y = banner.max.y;
		let mut child = ui.new_child(egui::UiBuilder::new().max_rect(banner).layout(Layout::left_to_right(Align::Center)));
		child.painter().rect_filled(banner, 0.0, Color32::from_rgb(0x2a, 0x24, 0x10));
		child.add_space(8.0);
		let sessions = cx.env.data.sessions_of(&channel);
		let title = sessions.first().map_or(pane.file.clone().unwrap_or_default(), |s| format!("{} — {}", s.meta.display_name, format::date_time(s.meta.start_ms)));
		child.label(RichText::new("Viewing saved session").color(Color32::from_gray(200)));
		child.label(RichText::new(title).strong().color(Color32::WHITE));
		if child.button("Close").clicked() {
			actions.push(Action::CloseHistory);
		}
	}
	// The hosts of a monitored program, below the graph.
	let mut flows_rect = None;
	if let Some(c) = config.as_ref().filter(|c| !c.process_name.is_empty() && !viewing_history && !cx.graphs_only) {
		let collapsed = cx.env.prefs.get("processFlowsCollapsed").and_then(|v| v.as_bool()).unwrap_or(false);
		let h = super::flows::height(cx.model, c, collapsed, body.height());
		let r = Rect::from_min_max(egui::pos2(body.left(), body.bottom() - h), body.max);
		body.max.y = r.min.y;
		flows_rect = Some((r, collapsed));
	}
	let graph_cfg = st.preview.clone().or(config.clone()).unwrap_or_default();
	let sessions: Vec<(f64, bool)> = cx.env.data.sessions_of(&channel).iter().map(|s| (s.meta.interval_ms, s.meta.running)).collect();
	if let Some(g) = &mut st.graph {
		if !sessions.is_empty() {
			if st.fit_pending {
				st.fit_pending = false;
				g.fit_all(&mut cx.env);
			} else if !viewing_history && !st.zoom_defaulted {
				st.zoom_defaulted = true;
				if cx.env.prefs.ms_per_col().is_none() {
					g.r.ms = super::graph::default_zoom_for_interval(sessions[0].0 as i64, ui.ctx().pixels_per_point());
				}
			}
		}
		if status.is_running && !st.was_running && !viewing_history {
			g.go_live(&mut cx.env);
		}
		let keys = cx.active;
		g.highlight = st.flow_hover;
		let out = g.show(ui, body, &mut cx.env, &graph_cfg, keys);
		st.hovered_session = out.hovered_session;
		if out.interacted {
			actions.push(Action::Activate);
		}
	}
	st.was_running = status.is_running;
	st.flow_hover = None;
	if let (Some((r, mut collapsed)), Some(c)) = (flows_rect, &config) {
		let was = collapsed;
		let now = cx.env.conn.server_now();
		let out = super::flows::show(ui, r, cx.model, cx.env.data, c, status.is_running, &mut collapsed, &mut st.flows, st.hovered_session, now);
		st.flow_hover = out.hovered_session;
		if collapsed != was {
			cx.env.prefs.set("processFlowsCollapsed", collapsed.into());
		}
	}
	if let Some(p) = placeholder(cx, &channel, pane, &config, viewing_history) {
		let r = Rect::from_center_size(body.center(), vec2(body.width().min(420.0), 140.0));
		let mut child = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(Layout::top_down(Align::Center)));
		egui::Frame::new().fill(Color32::from_rgba_unmultiplied(20, 20, 28, 235)).corner_radius(6.0).inner_margin(16.0).show(&mut child, |ui| {
			ui.set_width(r.width() - 32.0);
			ui.label(RichText::new(p.title).size(16.0).color(Color32::WHITE));
			if let Some(t) = p.text {
				ui.label(RichText::new(t).color(Color32::from_gray(170)));
			}
			if let Some((label, a)) = p.action {
				ui.add_space(6.0);
				let btn = match a {
					PlaceholderAction::Start => Btn::new(label).with_icon(Icon::Play).tone(Tone::Start),
					PlaceholderAction::New => Btn::new(label).tone(Tone::Accept),
					PlaceholderAction::CloseHistory => Btn::new(label).tone(Tone::Dialog),
				};
				if ui.add(btn.size(14.0).height(30.0).pad(14.0)).clicked() {
					match a {
						PlaceholderAction::New => actions.push(Action::New),
						PlaceholderAction::Start => cx.model.start(cx.env.conn, &guid),
						PlaceholderAction::CloseHistory => actions.push(Action::CloseHistory),
					}
				}
			}
		});
	}
	// The pane that keys go to is outlined.
	if cx.active && cx.multiple && !cx.graphs_only {
		ui.painter().rect_stroke(rect.shrink(0.5), 0.0, egui::Stroke::new(1.0, theme::ACCENT), egui::StrokeKind::Inside);
	}
	if ui.input(|i| i.pointer.any_pressed()) && ui.rect_contains_pointer(rect) {
		actions.push(Action::Activate);
	}
	actions
}

enum PlaceholderAction {
	New,
	Start,
	CloseHistory,
}

struct Placeholder {
	title: String,
	text: Option<String>,
	action: Option<(String, PlaceholderAction)>,
}

fn placeholder(cx: &PaneCtx, channel: &str, pane: &Pane, config: &Option<Config>, history: bool) -> Option<Placeholder> {
	let p = |title: &str, text: Option<&str>| Placeholder { title: title.into(), text: text.map(Into::into), action: None };
	if !cx.model.connected {
		return Some(p("Connecting to PingTracer…", Some("Trying again…")));
	}
	if !channel.is_empty() && !cx.env.data.sessions_of(channel).is_empty() {
		return None;
	}
	if let Some(e) = cx.model.channel_errors.get(channel) {
		let mut x = p("Unable to show this", Some(e));
		if history {
			x.action = Some(("Close".into(), PlaceholderAction::CloseHistory));
		}
		return Some(x);
	}
	if history {
		return Some(p("Opening saved session…", None));
	}
	if cx.model.configurations.is_empty() {
		let mut x = p("Welcome to PingTracer", Some("Create a configuration to choose which host to monitor."));
		x.action = Some(("New configuration".into(), PlaceholderAction::New));
		return Some(x);
	}
	let Some(guid) = &pane.guid else { return Some(p("Choose a configuration", Some("Select a configuration from the list above."))) };
	let status = cx.model.status_of(guid);
	if status.is_running {
		if let Some(c) = config.as_ref().filter(|c| c.is_process()) {
			let name = &c.process_name;
			let running = cx.model.process_flows.get(guid).and_then(|f| f.get("running")).and_then(|v| v.as_bool());
			if running == Some(false) {
				return Some(Placeholder { title: format!("Waiting for {name} to start"), text: Some("Its connections are monitored as soon as it runs.".into()), action: None });
			}
			return Some(Placeholder { title: format!("Waiting for {name} to communicate"), text: Some("Each remote host it uses is monitored as soon as it is found.".into()), action: None });
		}
	}
	if status.is_running || status.starting {
		return Some(p("Starting…", None));
	}
	if status.loading {
		return Some(p("Loading saved data…", None));
	}
	Some(Placeholder {
		title: config.as_ref().map_or("Ready".into(), |c| c.name()),
		text: Some("Press Start to begin monitoring.".into()),
		action: Some(("Start".into(), PlaceholderAction::Start)),
	})
}

#[allow(clippy::too_many_arguments)]
fn toolbar(ui: &mut egui::Ui, bar: Rect, pane: &Pane, st: &mut PaneState, cx: &mut PaneCtx, config: &Option<Config>, status: &super::model::Status, history: bool, actions: &mut Vec<Action>) {
	ui.painter().rect_filled(bar, 0.0, theme::BAR_BG);
	ui.painter().hline(bar.x_range(), bar.bottom() - 0.5, egui::Stroke::new(1.0, theme::BORDER));
	let w = bar.width();
	let inner = bar.shrink2(vec2(4.0, 2.0));
	let connected = cx.model.connected;
	let guid = pane.guid.clone().unwrap_or_default();
	// The menu, always at the right: everything but the configuration, Edit and Start / Stop.
	let mut right = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(Layout::right_to_left(Align::Center)));
	pane_menu(&mut right, pane, st, cx, status, history, actions);
	let menu_left = right.min_rect().left();
	let mut child = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(inner.min, pos2(menu_left - 6.0, inner.max.y))).layout(Layout::left_to_right(Align::Center)));
	let ui = &mut child;
	ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
	ui.spacing_mut().button_padding = vec2(6.0, 1.0);
	// The combo box as tall as the buttons beside it (its border adds 2 pixels to this).
	ui.spacing_mut().interact_size.y = BTN_H - 2.0;
	// Start and Stop lose their label in narrow panes; the configuration list takes what the buttons leave.
	let compact_run = w < 330.0;
	let run_w = if compact_run { 30.0 } else { 66.0 };
	// Room for the list: what Edit and Start / Stop leave (the list's arrow adds 26 pixels to its width).
	let room = menu_left - 6.0 - inner.left() - (4.0 + 28.0 + 4.0 + run_w + 6.0);
	let combo_w = (w * 0.45).clamp(90.0, 260.0).min(room - 26.0).max(40.0);
	let selected = config.as_ref().map(|c| format!("{}{}", if status.is_running { "● " } else { "" }, c.name())).unwrap_or_else(|| "Select a configuration…".into());
	ui.add_enabled_ui(connected, |ui| {
		// The width given is the list's least: its text is cut only where the room in the row ends, so limit the room.
		ui.set_max_width(combo_w + 26.0);
		theme::combo(ui, egui::ComboBox::from_id_salt(("cfg", pane.id)).selected_text(RichText::new(selected).color(Color32::WHITE)).width(combo_w).truncate(), |ui| {
			for c in &cx.model.configurations {
				let running = cx.model.status_of(&c.guid).is_running;
				let text = format!("{}{}", if running { "● " } else { "   " }, c.name());
				if ui.selectable_label(pane.guid.as_deref() == Some(c.guid.as_str()), text).clicked() {
					actions.push(Action::Select(Some(c.guid.clone())));
				}
			}
		})
	})
	.response
	.on_hover_text("Configuration shown in this pane");
	if ui.add_enabled(config.is_some(), Btn::new("✎").named("Edit configuration").height(BTN_H).min_width(28.0).pad(6.0)).on_hover_text("Edit configuration").clicked() {
		actions.push(Action::Edit);
	}
	if !status.is_running {
		let enabled = config.is_some() && connected && !history && !status.starting;
		let b = Btn::new(if compact_run { "" } else { "Start" }).with_icon(Icon::Play).named("Start").tone(Tone::Start).height(BTN_H).min_width(30.0);
		if ui.add_enabled(enabled, b).on_hover_text(if history { "Close the saved session first" } else { "Start monitoring" }).clicked() {
			cx.model.start(cx.env.conn, &guid);
		}
	} else {
		let b = Btn::new(if compact_run { "" } else { "Stop" }).with_icon(Icon::Square).named("Stop").tone(Tone::Stop).height(BTN_H).min_width(30.0);
		if ui.add(b).on_hover_text("Stop monitoring").clicked() {
			cx.model.stop(cx.env.conn, &guid);
		}
	}
	// The status, where it fits (it is in the menu too).
	if !guid.is_empty() && !status.status.is_empty() {
		let galley = ui.painter().layout_no_wrap(status.status.clone(), egui::FontId::proportional(13.0), Color32::WHITE);
		if ui.available_width() >= galley.size().x + 4.0 {
			ui.add_space(2.0);
			status_label(ui, status);
		}
	}
}

/// The status text ("Running", "Idle", …) in its color.
fn status_label(ui: &mut egui::Ui, status: &super::model::Status) {
	let paused = status.is_running && status.status == "Paused";
	let color = if paused {
		Color32::from_rgb(0xe0, 0xb0, 0x40)
	} else if status.is_running {
		Color32::from_rgb(0x7c, 0xd0, 0x7c)
	} else {
		Color32::from_gray(150)
	};
	let r = ui.add(egui::Label::new(RichText::new(&status.status).color(color)).selectable(false));
	if paused {
		r.on_hover_text("Running, but sending no pings: the ping rate is 0. Edit the configuration to raise it.");
	}
}

/// The pane's menu (`.tb-menu`): the counts, the zoom, a new configuration, saved sessions and the layout.
fn pane_menu(ui: &mut egui::Ui, pane: &Pane, st: &mut PaneState, cx: &mut PaneCtx, status: &super::model::Status, history: bool, actions: &mut Vec<Action>) {
	use super::graph::render::ZOOM_LEVELS;
	use theme::{MenuIcon, menu_item, menu_separator};
	let btn = Btn::icon(Icon::Menu).named("Pane menu").height(BTN_H).min_width(30.0);
	let view = st.graph.as_ref().map(|g| g.view.clone()).unwrap_or_default();
	let ppp = ui.ctx().pixels_per_point();
	let guid = pane.guid.clone().unwrap_or_default();
	theme::menu_button(ui, egui::Id::unique(("pane-menu", pane.id)), btn, "Zoom, counts, new configuration, saved sessions and layout", |ui| {
		// `.m-info`: the status and the counts.
		if !guid.is_empty() && (!status.status.is_empty() || status.sent > 0) {
			ui.add_space(4.0);
			ui.horizontal(|ui| {
				ui.add_space(12.0);
				ui.spacing_mut().item_spacing.x = 10.0;
				if !status.status.is_empty() {
					status_label(ui, status);
				}
				if status.sent > 0 {
					ui.spacing_mut().item_spacing.x = 4.0;
					ui.add(egui::Label::new(RichText::new(format!("{} sent ·", group(status.sent))).color(Color32::from_gray(170))).selectable(false))
						.on_hover_text(format!("{} pings sent, {} lost", status.sent, status.lost));
					ui.add(egui::Label::new(RichText::new(format!("{} lost", group(status.lost))).color(if status.lost > 0 { Color32::from_rgb(0xff, 0x80, 0x80) } else { Color32::from_gray(170) })).selectable(false));
				}
			});
			ui.add_space(2.0);
		}
		// `.m-row`: the zoom.
		if st.graph.is_some() {
			ui.add_space(4.0);
			ui.horizontal(|ui| {
				ui.add_space(10.0);
				ui.spacing_mut().item_spacing.x = 4.0;
				let ms = view.ms_per_col;
				let (can_out, can_in) = (ms < ZOOM_LEVELS[ZOOM_LEVELS.len() - 1], ms > ZOOM_LEVELS[0]);
				if ui.add_enabled(can_out, Btn::icon(Icon::Minus).named("Zoom out").height(BTN_H).min_width(28.0)).on_hover_text("Zoom out (−, mouse wheel)").clicked() {
					if let Some(g) = &mut st.graph {
						g.zoom_out(&mut cx.env);
					}
				}
				let span = egui::Label::new(RichText::new(format::span(view.span_ms)).color(Color32::from_gray(210))).selectable(false);
				ui.add_sized(vec2(62.0, BTN_H), span).on_hover_text(format!("Visible span. Each pixel is {}.", format::span(ms as f64 * ppp as f64)));
				if ui.add_enabled(can_in, Btn::icon(Icon::Plus).named("Zoom in").height(BTN_H).min_width(28.0)).on_hover_text("Zoom in (+, mouse wheel)").clicked() {
					if let Some(g) = &mut st.graph {
						g.zoom_in(&mut cx.env);
					}
				}
				ui.add_space(4.0);
				if ui.add(Btn::new("Fit").height(BTN_H)).on_hover_text("Show everything (F)").clicked() {
					if let Some(g) = &mut st.graph {
						g.fit_all(&mut cx.env);
					}
				}
				// No live edge to go to in a saved session: its end instead.
				if history && ui.add(Btn::new("End ⇥").height(BTN_H)).on_hover_text("Jump to the end of the data (End)").clicked() {
					if let Some(g) = &mut st.graph {
						g.go_live(&mut cx.env);
					}
				}
				ui.add_space(10.0);
			});
			ui.add_space(4.0);
		}
		if ui.min_rect().height() > 0.0 {
			menu_separator(ui);
		} else {
			ui.add_space(4.0);
		}
		let mut chosen = None;
		if menu_item(ui, true, MenuIcon::Shape(Icon::Plus, Color32::from_rgb(0xb8, 0xbc, 0xd8)), "New configuration…").clicked() {
			chosen = Some(Action::New);
		}
		menu_separator(ui);
		if menu_item(ui, true, MenuIcon::Glyph("⟲"), "History…").clicked() {
			chosen = Some(Action::OpenHistory);
		}
		if !cx.standalone {
			if menu_item(ui, true, MenuIcon::Glyph("◫"), "Split: add a pane to the right").clicked() {
				chosen = Some(Action::Split(Dir::Row));
			}
			if menu_item(ui, true, MenuIcon::Glyph("⊟"), "Split: add a pane below").clicked() {
				chosen = Some(Action::Split(Dir::Column));
			}
			if cx.multiple && menu_item(ui, true, MenuIcon::Shape(Icon::Cross, Color32::from_rgb(0xb8, 0xbc, 0xd8)), "Close this pane").clicked() {
				chosen = Some(Action::Close);
			}
		}
		ui.add_space(4.0);
		if let Some(a) = chosen {
			actions.push(a);
			ui.close();
		}
	});
}

/// 12345 -> "12,345".
pub fn group(n: u64) -> String {
	let s = n.to_string();
	let mut out = String::new();
	for (i, ch) in s.chars().enumerate() {
		if i > 0 && (s.len() - i) % 3 == 0 {
			out.push(',');
		}
		out.push(ch);
	}
	out
}
