//! The configuration editor, settings, saved sessions, the event log and help (ports of ConfigEditor.vue,
//! SettingsDialog.vue, HistoryDialog.vue, LogViewer.vue and App.vue's help).

use super::conn::Connection;
use super::format::{self, MAX_INTERVAL_MS, MIN_INTERVAL_MS, SLIDER_MAX, SLIDER_MIN};
use super::model::{Config, Model, ServerSettings, StorageUsage};
use super::prefs::Prefs;
use super::theme::{self, Btn, Tone};
use eframe::egui::{self, Color32, RichText, Sense, pos2, vec2};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// A dialog only the window itself can show (see desktop.rs), asked for from the settings.
#[derive(Clone, Copy, PartialEq)]
pub enum Desktop {
	Server,
	Startup,
}

pub struct Dialogs {
	/// Set when the settings ask for a dialog of desktop.rs; the window opens it.
	pub desktop: Option<Desktop>,
	pub log: bool,
	pub log_height: f32,
	log_stick: bool,
	/// Why the log file could not be opened, shown for a few seconds.
	log_error: Option<(String, Instant)>,
	pub help: bool,
	settings: Option<SettingsForm>,
	editor: Option<Editor>,
	history: Option<HistoryState>,
	opened_history: Option<(Option<u64>, String)>,
	/// A configuration the editor saved, waiting for the server to give its guid: (request id, pane, from a graph's menu).
	saving: Option<(String, Option<u64>, bool)>,
	/// The notice of data an older version left (see `show_old_data_folders`): put off until the window next opens.
	old_folders_later: bool,
	old_folders_confirm: bool,
	/// The notice was shown on the last frame.
	old_folders_shown: bool,
}

impl Default for Dialogs {
	fn default() -> Self {
		Dialogs {
			desktop: None,
			log: false,
			log_height: 190.0,
			log_stick: true,
			log_error: None,
			help: false,
			settings: None,
			editor: None,
			history: None,
			opened_history: None,
			saving: None,
			old_folders_later: false,
			old_folders_confirm: false,
			old_folders_shown: false,
		}
	}
}

struct SettingsForm {
	s: ServerSettings,
	/// This computer's windows: panes one above the other zoom and scroll together.
	sync: bool,
	/// As opened, to ask before closing with changes unsaved.
	initial: (ServerSettings, bool),
	confirm_discard: bool,
	/// Asking whether to turn this on or off.
	confirm_switch: Option<Switch>,
	/// When the storage used was last asked for.
	usage_asked: Option<Instant>,
	error: String,
}

/// The settings that have a button of their own in the settings dialog, and take effect once the question is answered.
#[derive(Clone, Copy, PartialEq)]
enum Switch {
	Saving,
	EventLogging,
}

impl Switch {
	/// The question to ask, and its button.
	fn question(self, s: &ServerSettings, usage: Option<StorageUsage>) -> (String, &'static str) {
		let logs = std::path::Path::new(&s.data_folder).join(crate::event_log::FOLDER_NAME);
		match self {
			Switch::Saving if s.save_session_data => {
				let saved = match usage {
					Some(u) if u.session_files > 0 => format!("The data saved until now ({}) stays in the data folder, but is not loaded while saving is off.", format::bytes(u.session_bytes)),
					_ => "Data saved until now stays in the data folder, but is not loaded while saving is off.".into(),
				};
				(format!("Stop saving session data to disk?\n\nGraphs will be kept only in memory from now on, and lost when PingTracer closes.\n\n{saved}"), "Disable saving")
			}
			Switch::Saving => (
				format!(
					"Save session data to disk?\n\nEvery configuration's graphs will be saved while it is monitoring, including what is in memory now, and will still be there after PingTracer closes.\n\nFolder: {}",
					s.data_directory
				),
				"Enable saving",
			),
			Switch::EventLogging if s.event_logging => {
				(format!("Stop writing event logs?\n\nThe event logs written until now stay in {}.", logs.display()), "Disable event logging")
			}
			Switch::EventLogging => (
				format!(
					"Write event logs?\n\nEach configuration gets a text file of its outages, packet loss, latency spikes, route changes and hourly statistics, written while it is monitoring.\n\nFolder: {}",
					logs.display()
				),
				"Enable event logging",
			),
		}
	}
}

/// How often the settings dialog asks for the storage used.
const USAGE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(3);

/// A setting shown as what is the case now, with a button to change it: a colored dot and the state in bold, the button at
/// the right, and an explanation below.  True when the button is clicked.
fn switch_row(ui: &mut egui::Ui, on: bool, state: &str, button: &str, help: &str) -> bool {
	let mut clicked = false;
	ui.horizontal(|ui| {
		let (r, _) = ui.allocate_exact_size(vec2(10.0, 26.0), Sense::hover());
		if on {
			ui.painter().circle_filled(r.center(), 5.0, theme::OK);
		} else {
			ui.painter().circle_stroke(r.center(), 4.25, egui::Stroke::new(1.5, theme::DIM));
		}
		ui.label(RichText::new(state).strong().color(if on { theme::OK } else { theme::TEXT }));
		ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
			clicked = ui.add(dialog_btn(button)).clicked();
		});
	});
	theme::help(ui, help);
	clicked
}

/// A new configuration the server saved, for the window to show.
pub struct Created {
	pub guid: String,
	/// The pane the editor was opened from.
	pub pane: Option<u64>,
	/// Made from a graph's context menu ([`Dialogs::monitor`]): started, and shown beside that pane.
	pub monitor: bool,
}

struct HistoryState {
	pane: Option<u64>,
}

struct Editor {
	pane: Option<u64>,
	form: Config,
	/// The configuration as saved, to undo a previewed ping rate when the editor is closed without saving.
	original: Option<Config>,
	hosts_text: String,
	process_mode: bool,
	slider: i32,
	custom_ms: String,
	error: String,
	confirm_delete: bool,
	confirm_discard: bool,
	initial: String,
	last_list: Option<Instant>,
	/// The ping rate last sent to the running configuration as a preview.
	previewed_interval: i64,
	/// A new configuration filled in from a graph's context menu.
	monitor: bool,
}

impl Editor {
	fn new(config: Option<Config>, pane: Option<u64>) -> Editor {
		let mut form = config.clone().unwrap_or_default();
		let ms = if (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(&form.ping_interval_ms) { form.ping_interval_ms } else { 1000 };
		form.ping_interval_ms = ms;
		form.ping_interval_custom = form.ping_interval_custom || !format::is_slider_interval(ms);
		let mut e = Editor {
			pane,
			hosts_text: form.hosts.join(", "),
			process_mode: !form.process_name.is_empty(),
			slider: format::interval_ms_to_slider(ms),
			custom_ms: ms.to_string(),
			original: config,
			previewed_interval: ms,
			form,
			error: String::new(),
			confirm_delete: false,
			confirm_discard: false,
			initial: String::new(),
			last_list: None,
			monitor: false,
		};
		e.initial = e.snapshot();
		e
	}

	fn snapshot(&self) -> String {
		format!("{:?}|{}|{}|{}", self.form, self.hosts_text, self.process_mode, self.custom_ms)
	}

	fn custom_valid(&self) -> Option<i64> {
		self.custom_ms.trim().parse::<i64>().ok().filter(|ms| (MIN_INTERVAL_MS..=MAX_INTERVAL_MS).contains(ms))
	}
}

impl Dialogs {
	/// A dialog that takes the keyboard is open (the graph and window shortcuts are off).
	pub fn modal_open(&self) -> bool {
		self.settings.is_some() || self.editor.is_some() || self.history.is_some() || self.old_folders_shown
	}

	pub fn toggle_log(&mut self, model: &mut Model) {
		self.log = !self.log;
		model.log_unread = 0;
		model.log_has_problem = false;
		self.log_stick = true;
	}

	pub fn open_settings(&mut self, model: &Model, prefs: &Prefs) {
		if let Some(s) = &model.settings {
			let sync = super::sync_stacked_panes(prefs);
			self.settings = Some(SettingsForm { s: s.clone(), sync, initial: (s.clone(), sync), confirm_discard: false, confirm_switch: None, usage_asked: None, error: String::new() });
		}
	}

	pub fn edit(&mut self, config: Option<Config>, pane: Option<u64>) {
		self.editor = Some(Editor::new(config, pane));
	}

	/// Opens the editor on a new configuration filled in by a graph's context menu (graph/menu.rs), ready to save as it
	/// is.  Once saved, the window starts it and shows it beside the pane it came from.
	pub fn monitor(&mut self, form: Config, pane: Option<u64>) {
		let mut e = Editor::new(Some(form), pane);
		// Nothing saved to preview a ping rate on.
		e.original = None;
		e.monitor = true;
		self.editor = Some(e);
	}

	pub fn open_history(&mut self, pane: Option<u64>, conn: &Connection) {
		conn.send(json!({ "action": "listHistory" }));
		self.history = Some(HistoryState { pane });
	}

	pub fn take_opened_history(&mut self) -> Option<(Option<u64>, String)> {
		self.opened_history.take()
	}

	/// The configuration being edited, for the graph of the pane it was opened from to preview.
	pub fn preview(&self) -> Option<(Option<u64>, Config)> {
		let e = self.editor.as_ref()?;
		e.original.as_ref()?;
		Some((e.pane, e.form.clone()))
	}

	/// Shows the open dialogs.  Returns a new configuration once the server saved it.
	pub fn show(&mut self, ctx: &egui::Context, model: &mut Model, conn: &mut Connection, prefs: &mut Prefs) -> Option<Created> {
		if self.help {
			self.show_help(ctx);
		}
		if self.settings.is_some() {
			self.show_settings(ctx, model, conn, prefs);
		}
		if self.history.is_some() {
			self.show_history(ctx, model);
		}
		if self.editor.is_some() {
			self.show_editor(ctx, model, conn);
		}
		self.old_folders_shown = !model.old_data_folders.is_empty() && !self.old_folders_later && self.settings.is_none() && self.editor.is_none() && self.history.is_none();
		if self.old_folders_shown {
			self.show_old_data_folders(ctx, model, conn);
		}
		if let Some((rid, pane, monitor)) = &self.saving {
			if let Some(g) = model.saved.get(rid) {
				let out = Created { guid: g.clone(), pane: *pane, monitor: *monitor };
				self.saving = None;
				return Some(out);
			}
		}
		None
	}

	/// The event log, at the bottom of the window (its height can be dragged).
	pub fn log_panel(&mut self, ui: &mut egui::Ui, rect: egui::Rect, model: &mut Model) {
		let p = ui.painter();
		p.rect_filled(rect, 0.0, Color32::from_rgb(0x0c, 0x0c, 0x12));
		let grip = egui::Rect::from_min_size(rect.min, vec2(rect.width(), 5.0));
		let resp = ui.interact(grip, egui::Id::unique("log-grip"), Sense::drag());
		p.rect_filled(grip, 0.0, if resp.hovered() || resp.dragged() { theme::ACCENT_DARK } else { theme::BORDER });
		if resp.hovered() || resp.dragged() {
			ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
		}
		if resp.dragged() {
			self.log_height = (self.log_height - resp.drag_delta().y).clamp(80.0, 600.0);
		}
		model.log_unread = 0;
		model.log_has_problem = false;
		// `.log-header`: a slim bar.
		let header = egui::Rect::from_min_max(rect.min + vec2(0.0, 5.0), pos2(rect.right(), rect.top() + 27.0));
		ui.painter().rect_filled(header, 0.0, Color32::from_rgb(0x17, 0x17, 0x1f));
		ui.painter().hline(header.x_range(), header.bottom() - 0.5, egui::Stroke::new(1.0, Color32::from_rgb(0x23, 0x23, 0x2f)));
		let mut bar = ui.new_child(egui::UiBuilder::new().max_rect(header.shrink2(vec2(8.0, 0.0))).layout(egui::Layout::left_to_right(egui::Align::Center)));
		// Narrow windows: shorter labels, and no count.
		let w = header.width();
		let log_dir = model.settings.as_ref().map(|s| s.log_directory.clone()).filter(|d| !d.is_empty()).map(std::path::PathBuf::from).or_else(|| crate::logger::directory().map(std::path::Path::to_path_buf));
		if self.log_error.as_ref().is_some_and(|(_, t)| t.elapsed() > Duration::from_secs(6)) {
			self.log_error = None;
		}
		bar.horizontal_centered(|ui| {
			ui.spacing_mut().item_spacing.x = 10.0;
			ui.label(RichText::new("Event log").size(12.0).strong().color(Color32::from_rgb(0xd0, 0xd0, 0xdc)));
			if let Some((e, _)) = &self.log_error {
				ui.add(egui::Label::new(RichText::new(e).size(12.0).color(theme::ERROR)).truncate()).on_hover_text(e);
			} else if w >= 330.0 {
				ui.label(RichText::new(format!("{} entries", model.log.len())).size(12.0).color(Color32::from_rgb(0x6c, 0x6c, 0x7c)));
			}
			ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
				ui.spacing_mut().item_spacing.x = 4.0;
				if ui.add(Btn::icon(theme::Icon::Cross).named("Close the event log").tone(Tone::Bare).size(14.0).height(20.0).min_width(22.0)).on_hover_text("Close (L)").clicked() {
					self.log = false;
				}
				let label = if w >= 420.0 { "Open log file" } else { "Log file" };
				let hover = "Open this month's log file (all of PingTracer's messages, kept for months) in the text editor";
				if ui.add_enabled(log_dir.is_some(), Btn::new(label).named("Open log file").tone(Tone::Bare).size(12.0).height(20.0)).on_hover_text(hover).clicked() {
					if let Err(e) = log_dir.as_deref().ok_or_else(|| "No log folder.".to_string()).and_then(open_newest_log) {
						self.log_error = Some((e, Instant::now()));
					}
				}
				if ui.add(Btn::new("Copy").tone(Tone::Bare).size(12.0).height(20.0)).on_hover_text("Copy the whole log").clicked() {
					let text: Vec<&str> = model.log.iter().map(String::as_str).collect();
					ui.ctx().copy_text(text.join("\n"));
				}
			});
		});
		// `.log-body`: Consolas 12 px, a pixel between lines, wrapped lines indented past the time (`.log-line`).
		let body = egui::Rect::from_min_max(pos2(rect.left() + 12.0, header.bottom() + 4.0), rect.max - vec2(4.0, 2.0));
		let mut child = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(egui::Layout::top_down(egui::Align::Min)));
		let ui = &mut child;
		let font = egui::FontId::monospace(12.0);
		let stamp_w = ui.fonts_mut(|f| f.glyph_width(&font, '0')) * 21.0;
		egui::ScrollArea::vertical().auto_shrink([false, false]).stick_to_bottom(true).show(ui, |ui| {
			ui.spacing_mut().item_spacing = vec2(0.0, 2.0);
			ui.set_width(ui.available_width() - 8.0);
			// Narrow: the text follows the time and wraps to the left edge (a column for the time would leave it no room).
			let narrow = ui.available_width() < stamp_w * 2.4;
			for line in &model.log {
				let (stamp, text) = split_stamp(line);
				if narrow {
					// One text in two colors, so that its lines are evenly spaced.
					let mut job = egui::text::LayoutJob::default();
					let fmt = |color| egui::TextFormat { font_id: font.clone(), color, ..Default::default() };
					if !stamp.is_empty() {
						job.append(stamp, 0.0, fmt(Color32::from_rgb(0x6c, 0x6c, 0x7c)));
						job.append(" ", 0.0, fmt(Color32::from_rgb(0x6c, 0x6c, 0x7c)));
					}
					job.append(text, 0.0, fmt(log_color(text)));
					ui.add(egui::Label::new(job).wrap());
					continue;
				}
				ui.horizontal_top(|ui| {
					if !stamp.is_empty() {
						ui.allocate_ui_with_layout(vec2(stamp_w, 0.0), egui::Layout::left_to_right(egui::Align::Min), |ui| {
							ui.set_min_width(stamp_w);
							ui.label(RichText::new(stamp).font(font.clone()).color(Color32::from_rgb(0x6c, 0x6c, 0x7c)));
						});
					}
					ui.add(egui::Label::new(RichText::new(text).font(font.clone()).color(log_color(text))).wrap());
				});
			}
		});
	}

	fn show_help(&mut self, ctx: &egui::Context) {
		let close = modal(ctx, "Graph controls", 640.0, |ui, part| {
			if part == Part::Footer {
				return;
			}
			{
				egui::Grid::new("keys").num_columns(2).spacing(vec2(16.0, 6.0)).striped(true).show(ui, |ui| {
					for (k, v) in HELP_KEYS {
						ui.label(RichText::new(*k).color(Color32::WHITE));
						ui.add(egui::Label::new(*v).wrap());
						ui.end_row();
					}
				});
				ui.add_space(8.0);
				ui.heading("Reading the graph");
				for (colors, text) in HELP_LEGEND {
					ui.horizontal_wrapped(|ui| {
						for c in *colors {
							let (r, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
							ui.painter().rect_filled(r, 2.0, *c);
						}
						ui.label(*text);
					});
				}
			}
		});
		if close {
			self.help = false;
		}
	}

	fn show_settings(&mut self, ctx: &egui::Context, model: &mut Model, conn: &Connection, prefs: &mut Prefs) {
		let Some(f) = &mut self.settings else { return };
		// As they are now: the settings with buttons of their own change while the dialog is open.
		let Some(live) = model.settings.clone() else { return };
		let usage = model.storage_usage;
		if f.usage_asked.is_none_or(|t| t.elapsed() >= USAGE_INTERVAL) {
			f.usage_asked = Some(Instant::now());
			conn.send(json!({ "action": "getStorageUsage" }));
		}
		ctx.request_repaint_after(USAGE_INTERVAL);
		let mut cancel = false;
		let mut save = false;
		let mut switch = None;
		let confirming = f.confirm_switch.is_some();
		let close_request = modal(ctx, "Settings", 540.0, |ui, part| {
			if part == Part::Footer {
				if !f.error.is_empty() {
					ui.colored_label(theme::ERROR, &f.error);
				}
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("Save").tone(Tone::Primary)).clicked() {
						save = true;
					}
					if ui.add(dialog_btn("Cancel")).clicked() {
						cancel = true;
					}
				});
				return;
			}
			theme::section(ui, "Data folder");
			ui.horizontal(|ui| {
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("Open data folder")).clicked() {
						f.error = crate::host::shell_open(&live.data_folder).err().unwrap_or_default();
					}
					ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
						ui.add(egui::Label::new(RichText::new(&live.data_folder).monospace()).truncate()).on_hover_text(format!("{}\nSettings, configurations, graph data and logs", live.data_folder));
					});
				});
			});
			if !std::path::Path::new(&live.data_directory).starts_with(&live.data_folder) {
				theme::help(ui, &format!("Session data is in another folder: {}", live.data_directory));
			}
			ui.add_space(8.0);
			let (state, button, about) = if live.save_session_data {
				("Session data is saved to disk", "Disable…", "Every configuration's graphs are saved (compressed) while it is monitoring, so they continue after PingTracer is closed.")
			} else {
				("Session data is kept in memory only", "Enable saving…", "No graph data is written to disk, and the graphs are lost when PingTracer closes.")
			};
			if switch_row(ui, live.save_session_data, state, button, about) {
				switch = Some(Switch::Saving);
			}
			let used = match usage {
				None => "Storage used by session data: …".to_string(),
				Some(u) => {
					let files = if u.session_files == 1 { "1 file".to_string() } else { format!("{} files", u.session_files) };
					let disk = if u.session_files == 0 { "none".to_string() } else { format!("{} in {files}", format::bytes(u.session_bytes)) };
					format!("Storage used by session data: {disk}.  Memory: {}.", format::bytes(u.memory_bytes))
				}
			};
			ui.label(RichText::new(used).color(theme::LABEL));
			ui.add_space(8.0);
			let summaries = "Summaries for the zoomed-out graphs are kept apart from this: by the minute for 31 days, by the quarter hour for a year, and by the hour for good.";
			let (label, keep_help, seconds) = if live.save_session_data {
				(
					"Keep full-resolution data for",
					format!("of monitoring, for every configuration that does not set its own. Time a configuration is not running does not count, so stopping it never loses data; older data is deleted while it runs. {summaries}"),
					&mut f.s.data_retention_seconds,
				)
			} else {
				(
					"Keep full-resolution data in memory for",
					format!("of monitoring, for every configuration. {summaries} All of it is in memory, until PingTracer closes."),
					&mut f.s.memory_retention_seconds,
				)
			};
			theme::field(ui, label, Some(&keep_help), |ui| {
				theme::combo(ui, egui::ComboBox::from_id_salt("retention").selected_text(format::retention(*seconds)), |ui| {
					for v in format::retention_choices(*seconds) {
						ui.selectable_value(seconds, v, format::retention(v));
					}
				});
			});
			let (state, button) = if live.event_logging { ("Event logs are written", "Disable…") } else { ("Event logs are not written", "Enable event logging…") };
			let about = "Plain text files of each configuration's outages, packet loss, latency spikes, route changes and hourly statistics, in the Event Logs folder. A configuration can be left out in its own settings.";
			if switch_row(ui, live.event_logging, state, button, about) {
				switch = Some(Switch::EventLogging);
			}
			ui.add_space(8.0);
			let log_help = "The combined size of PingTracer's own log files (a new one each month, in the Logs folder) and every configuration's event log. When they exceed it, the largest logs lose their oldest lines, so that small ones keep their whole history.";
			theme::field(ui, "Log size limit", Some(log_help), |ui| {
				ui.horizontal(|ui| {
					ui.add(egui::DragValue::new(&mut f.s.log_size_limit_mb).range(1..=1_000_000));
					ui.label("MB");
				});
			});
			theme::section(ui, "Monitoring");
			theme::field(ui, "Ping timeout", Some("A ping with no reply after this long is counted as lost."), |ui| {
				ui.horizontal(|ui| {
					ui.add(egui::DragValue::new(&mut f.s.ping_timeout_ms).range(200..=30000).speed(10));
					ui.label("ms");
				});
			});
			theme::field(ui, "Maximum hops", Some("The largest TTL probed while searching for the destination."), |ui| {
				ui.add(egui::DragValue::new(&mut f.s.max_hops).range(1..=255));
			});
			theme::field(ui, "Ping payload size", None, |ui| {
				ui.horizontal(|ui| {
					ui.add(egui::DragValue::new(&mut f.s.payload_bytes).range(0..=65500));
					ui.label("bytes");
				});
			});
			theme::section(ui, "Graphs");
			theme::check(ui, &mut f.sync, "Zoom and scroll stacked panes together");
			ui.add_space(-2.0);
			theme::help(ui, "Panes one above the other, of the same width, zoom, scroll and select a time as if they were one. A pane split side by side, or showing a saved session, is on its own. For the windows on this computer.");
			ui.add_space(8.0);
			ui.label(RichText::new("Changes apply as soon as you save them, also to configurations that are running. The Enable and Disable buttons apply at once.").color(Color32::from_rgb(0x7c, 0x7c, 0x8c)));
			if !confirming && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
				save = true;
			}
		});
		if let Some(sw) = f.confirm_switch {
			let (question, yes) = sw.question(&live, usage);
			let on = match sw {
				Switch::Saving => live.save_session_data,
				Switch::EventLogging => live.event_logging,
			};
			let answer = confirm_as(ctx, &question, yes, if on { Tone::Stop } else { Tone::Primary });
			if answer == Some(true) {
				let name = match sw {
					Switch::Saving => "saveSessionData",
					Switch::EventLogging => "eventLogging",
				};
				f.error = if model.set_setting(conn, name, (!on).into()) { String::new() } else { "Not connected to PingTracer; the change was not made.".into() };
				f.usage_asked = None;
			}
			if answer.is_some() || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
				f.confirm_switch = None;
			}
			// The question takes the keyboard and clicks: the dialog stays.
			return;
		}
		f.confirm_switch = switch;
		let mut close = false;
		if save {
			if f.s != f.initial.0 {
				model.save_settings(conn, &f.s);
			}
			prefs.set("syncStackedPanes", f.sync.into());
			close = true;
		}
		let changed = (&f.s, f.sync) != (&f.initial.0, f.initial.1);
		close |= cancel || ask_discard(ctx, close_request && changed, &mut f.confirm_discard, "Discard your changes to the settings?");
		if close_request && !changed {
			close = true;
		}
		if close {
			self.settings = None;
		}
	}

	/// Data directories an older version of PingTracer saved at the old place (`data/<guid>`) after this version had moved
	/// them into `data/by-guid`, where the same configurations have data already.  They are not combined: the user may
	/// delete them, or keep them for the older version.
	fn show_old_data_folders(&mut self, ctx: &egui::Context, model: &Model, conn: &mut Connection) {
		let folders = &model.old_data_folders;
		let (mut delete, mut later, mut open_folder) = (false, false, false);
		let close = modal(ctx, "Data saved by an older version", 760.0, |ui, part| {
			if part == Part::Footer {
				if ui.add(dialog_btn("Delete these folders").tone(Tone::Stop)).clicked() {
					delete = true;
				}
				if ui.add(dialog_btn("Open the data folder")).clicked() {
					open_folder = true;
				}
				if ui.add(dialog_btn("Not now")).clicked() {
					later = true;
				}
				return;
			}
			ui.label(
				"An older version of PingTracer (3.0.0-a5 or earlier) saved graph data in these folders after this version had moved each \
				 configuration's data into the by-guid folder.  This version does not read them: the same configurations have newer data in \
				 by-guid, and the two cannot be combined.  Delete them, or keep them to view with the older version.",
			);
			ui.add_space(6.0);
			egui::Grid::new("old-data-folders").num_columns(4).striped(true).spacing(vec2(14.0, 4.0)).show(ui, |ui| {
				for t in ["Configuration", "Last saved", "Files", "Size"] {
					ui.label(RichText::new(t).strong());
				}
				ui.end_row();
				for f in folders {
					let n = |k: &str| f.get(k).and_then(Value::as_f64).unwrap_or(0.0);
					let s = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
					let name = if s("name").is_empty() { format!("(deleted configuration {})", s("guid")) } else { s("name") };
					ui.label(name).on_hover_text(s("path"));
					ui.label(if n("lastWriteMs") > 0.0 { format::date_time(n("lastWriteMs")) } else { String::new() });
					ui.label(format!("{}", n("files")));
					ui.label(format::bytes(n("sizeBytes")));
					ui.end_row();
				}
			});
			if let Some(s) = &model.settings {
				ui.label(RichText::new(format!("Folder: {}", s.data_directory)).size(11.0).color(theme::HELP));
			}
		});
		if self.old_folders_confirm {
			let question = format!("Delete {} folder(s) of graph data saved by the older version?  This cannot be undone.", folders.len());
			match confirm(ctx, &question, "Delete") {
				Some(true) => {
					conn.send(json!({ "action": "deleteOldDataFolders" }));
					self.old_folders_confirm = false;
				}
				Some(false) => self.old_folders_confirm = false,
				None => {}
			}
		} else if delete {
			self.old_folders_confirm = true;
		} else if open_folder {
			if let Some(s) = &model.settings {
				if let Err(e) = crate::host::shell_open(&s.data_directory) {
					self.log_error = Some((e, Instant::now()));
				}
			}
		} else if later || close {
			self.old_folders_later = true;
		}
	}

	fn show_history(&mut self, ctx: &egui::Context, model: &Model) {
		let Some(h) = &self.history else { return };
		let pane = h.pane;
		let mut open_file = None;
		let mut close = modal(ctx, "Saved sessions", 720.0, |ui, part| {
			if part == Part::Footer {
				return;
			}
			let Some(history) = &model.history else {
				ui.label(RichText::new("Loading…").color(theme::DIM));
				return;
			};
			let files = history.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
			if files.is_empty() {
				let saving = model.settings.as_ref().is_some_and(|s| s.save_session_data);
				let why = if saving { "Sessions are saved automatically while monitoring." } else { "Saving session data to disk is off; it can be turned on in Settings." };
				ui.label(RichText::new(format!("No saved sessions yet. {why}")).color(theme::DIM));
			} else {
				egui::ScrollArea::vertical().max_height(f32::INFINITY).show(ui, |ui| {
					egui::Grid::new("history").num_columns(5).striped(true).spacing(vec2(14.0, 4.0)).show(ui, |ui| {
						for t in ["Started", "Duration", "Target", "Size", ""] {
							ui.label(RichText::new(t).strong());
						}
						ui.end_row();
						for f in &files {
							let n = |k: &str| f.get(k).and_then(Value::as_f64).unwrap_or(0.0);
							let s = |k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
							let start = n("startMs");
							let end = f.get("endMs").and_then(Value::as_f64).unwrap_or_else(|| n("lastWriteMs"));
							ui.label(format::date_time(start));
							ui.label(format::span((end - start).max(0.0)));
							ui.label(format!("{}  {}", s("displayName"), if s("mode") == "trace" { "route" } else { "direct" })).on_hover_text(s("fileName"));
							ui.label(format::bytes(n("sizeBytes")));
							if ui.add(dialog_btn("Open").height(22.0).pad(10.0)).clicked() {
								open_file = Some(s("fileName"));
							}
							ui.end_row();
						}
					});
				});
			}
			if let Some(d) = history.get("directory").and_then(Value::as_str) {
				ui.label(RichText::new(format!("Folder: {d}")).size(11.0).color(theme::HELP));
			}
		});
		if let Some(f) = open_file {
			self.opened_history = Some((pane, f));
			close = true;
		}
		if close {
			self.history = None;
		}
	}

	fn show_editor(&mut self, ctx: &egui::Context, model: &mut Model, conn: &Connection) {
		let Some(e) = &mut self.editor else { return };
		let is_new = e.form.guid.is_empty();
		let mut save = false;
		let mut cancel = false;
		let mut delete = false;
		let process_supported = model.process_monitoring || e.process_mode;
		if e.process_mode && e.last_list.is_none_or(|t| t.elapsed() > Duration::from_secs(2)) {
			e.last_list = Some(Instant::now());
			conn.send(json!({ "action": "listProcesses" }));
		}
		if e.process_mode {
			ctx.request_repaint_after(Duration::from_secs(2));
		}
		let global_retention = model.settings.as_ref().map(|s| s.data_retention_seconds).unwrap_or(0);
		let close_request = modal(ctx, if is_new { "New configuration" } else { "Edit configuration" }, 620.0, |ui, part| {
			if part == Part::Footer {
				if !is_new && ui.add(dialog_btn("Delete").tone(Tone::Stop)).clicked() {
					e.confirm_delete = true;
				}
				if !e.error.is_empty() {
					ui.add(egui::Label::new(RichText::new(&e.error).color(theme::ERROR)).wrap());
				}
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("Save").tone(Tone::Primary)).clicked() {
						save = true;
					}
					if ui.add(dialog_btn("Cancel")).clicked() {
						cancel = true;
					}
				});
				if ui.input(|i| i.key_pressed(egui::Key::Enter) && (i.modifiers.ctrl || i.modifiers.command)) {
					save = true;
				}
				return;
			}
			{
				theme::field(ui, "Display name", None, |ui| {
					ui.add(egui::TextEdit::singleline(&mut e.form.display_name).hint_text("e.g. Google DNS").desired_width(f32::INFINITY));
				});
				if process_supported {
					theme::field(ui, "Monitor", None, |ui| {
						let mut i = usize::from(e.process_mode);
						if theme::segmented(ui, &mut i, &["Hosts", "A program's connections"]) {
							e.process_mode = i == 1;
						}
					});
				}
				if e.process_mode {
					theme::field(ui, "Program", None, |ui| {
						theme::help(ui, "Its executable file name. While it runs, PingTracer finds the hosts it communicates with and monitors each of them, updating the list as connections come and go.");
						ui.add(egui::TextEdit::singleline(&mut e.form.process_name).hint_text("e.g. Game.exe").desired_width(f32::INFINITY));
						process_picker(ui, e, model);
					});
				} else {
					theme::field(ui, "Hosts", None, |ui| {
						theme::help(ui, "Separated by commas, spaces or new lines; one host traces the route, several hosts are pinged directly. Enter sim:demo for a simulated network.");
						let r = ui.add(egui::TextEdit::multiline(&mut e.hosts_text).hint_text("8.8.8.8, google.com").desired_rows(3).desired_width(f32::INFINITY));
						if e.initial == e.snapshot() && is_new {
							r.request_focus();
						}
					});
				}
				// The ping rate: a slider (or a number of milliseconds) and its description, then the choice between them.
				theme::field(ui, if e.form.ping_interval_custom { "Milliseconds between pings" } else { "Ping rate" }, None, |ui| {
					// Wraps in a narrow dialog (dragged towards the window's right edge).
					ui.horizontal_wrapped(|ui| {
						ui.spacing_mut().item_spacing.x = 8.0;
						if e.form.ping_interval_custom {
							ui.add(egui::TextEdit::singleline(&mut e.custom_ms).desired_width(114.0));
							let (text, color) = match e.custom_valid() {
								Some(ms) => {
									e.form.ping_interval_ms = ms;
									(format::describe_interval_ms(ms), theme::TEXT)
								}
								None => (format!("{MIN_INTERVAL_MS} to {MAX_INTERVAL_MS} (1 day)"), Color32::from_rgb(0xff, 0x9a, 0x9a)),
							};
							let (r, _) = ui.allocate_exact_size(vec2(140.0, 22.0), Sense::hover());
							ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, text, egui::FontId::proportional(13.0), color);
						} else {
							ui.spacing_mut().slider_width = 220.0;
							ui.add(egui::Slider::new(&mut e.slider, SLIDER_MIN..=SLIDER_MAX).show_value(false)).on_hover_text(
								"Right: pings per second.  Left: seconds per ping.\nA rate of 1 ping per second is recommended for long-term monitoring.",
							);
							let (r, _) = ui.allocate_exact_size(vec2(140.0, 22.0), Sense::hover());
							ui.painter().text(r.left_center(), egui::Align2::LEFT_CENTER, format::slider_label(e.slider), egui::FontId::proportional(13.0), theme::TEXT);
							e.form.ping_interval_ms = format::slider_to_interval_ms(e.slider);
						}
						if theme::check(ui, &mut e.form.ping_interval_custom, "Enter milliseconds").on_hover_text("Enter the time between pings in milliseconds instead of using the slider").changed() {
							if e.form.ping_interval_custom {
								e.custom_ms = e.form.ping_interval_ms.to_string();
							} else {
								e.slider = format::interval_ms_to_slider(e.form.ping_interval_ms);
							}
						}
					});
				});
				ui.horizontal_wrapped(|ui| {
					ui.spacing_mut().item_spacing.x = 14.0;
					theme::check(ui, &mut e.form.do_trace_route, if e.process_mode { "Trace the route to each host" } else { "Trace route" });
					theme::check(ui, &mut e.form.reverse_dns_lookup, "Reverse DNS");
					if !e.process_mode {
						theme::check(ui, &mut e.form.prefer_ipv4, "Prefer IPv4");
					}
					theme::check(ui, &mut e.form.monitor_unresponsive_hops, "Full-size rows for silent hops").on_hover_text("Hops that never answer are normally drawn as thin rows. Check this to draw them at full size.");
				});
				ui.add_space(8.0);
				theme::field(ui, "Keep full-resolution data for", Some("of monitoring. Time this configuration is not running does not count, so stopping it never loses data; older data is deleted while it runs. Summaries for the zoomed-out graphs are kept apart from this: by the minute for 31 days, by the quarter hour for a year, and by the hour for good."), |ui| {
					let label = |v: i64| if v == 0 { if global_retention > 0 { format!("Global setting ({})", format::retention(global_retention)) } else { "Global setting".into() } } else { format::retention(v) };
					theme::combo(ui, egui::ComboBox::from_id_salt("cfg-retention").selected_text(label(e.form.data_retention_override_seconds)), |ui| {
						ui.selectable_value(&mut e.form.data_retention_override_seconds, 0, label(0));
						for v in format::retention_choices(e.form.data_retention_override_seconds) {
							ui.selectable_value(&mut e.form.data_retention_override_seconds, v, format::retention(v));
						}
					});
					if let Some(s) = model.settings.as_ref().filter(|s| !s.save_session_data) {
						let note = format!("Session data is only kept in memory now, for {} (see Settings). This applies while it is saved to disk.", format::retention(s.memory_retention_seconds));
						ui.label(RichText::new(note).size(11.0).color(theme::WARN));
					}
				});
				theme::section(ui, "Graph display");
				ui.horizontal_wrapped(|ui| {
					ui.spacing_mut().item_spacing.x = 14.0;
					theme::check(ui, &mut e.form.draw_server_names, "Server names");
					theme::check(ui, &mut e.form.draw_last_ping, "Last ping");
					theme::check(ui, &mut e.form.draw_average, "Average");
					theme::check(ui, &mut e.form.draw_jitter, "Jitter");
					theme::check(ui, &mut e.form.draw_min_max, "Min/Max");
					theme::check(ui, &mut e.form.draw_packet_loss, "Packet loss");
					theme::check(ui, &mut e.form.draw_limit_text, "Limit text");
				});
				ui.add_space(8.0);
				ui.columns(4, |cols| {
					let f = &mut e.form;
					for (ui, (label, value)) in cols.iter_mut().zip([
						("Bad threshold (ms)", &mut f.bad_threshold),
						("Worse threshold (ms)", &mut f.worse_threshold),
						("Upper limit (ms)", &mut f.upper_limit),
						("Lower limit (ms)", &mut f.lower_limit),
					]) {
						theme::field(ui, label, None, |ui| {
							ui.add_sized(vec2(ui.available_width(), 26.0), egui::DragValue::new(value).range(0..=100000));
						});
					}
				});
				theme::field(ui, "Y-axis scaling", None, |ui| {
					let names = ["Classic (1px = 1ms, zoom out if needed)", "Zoom (fit data, respect limits)", "Zoom Unlimited (fit data freely)", "Fixed (exact range, no zoom)"];
					let cur = names.get(e.form.scaling_method_id as usize).copied().unwrap_or(names[0]);
					theme::combo(ui, egui::ComboBox::from_id_salt("scaling").selected_text(cur).width(300.0), |ui| {
						for (i, n) in names.iter().enumerate() {
							ui.selectable_value(&mut e.form.scaling_method_id, i as i64, *n);
						}
					});
				});
				theme::check(ui, &mut e.form.event_log_file, "Write an event log file");
				ui.add_space(-2.0);
				theme::help(ui, "Outages, packet loss, latency spikes, route changes and hourly statistics, in a text file named after this configuration in the Event Logs folder of the data folder. Its README.txt explains the format.");
				if model.settings.as_ref().is_some_and(|s| !s.event_logging) {
					ui.label(RichText::new("Event logging is off for all configurations now; it can be turned on in Settings.").size(11.0).color(theme::WARN));
				}
			}
		});
		// The running configuration previews a changed ping rate at once.
		if let Some(o) = &e.original {
			if model.status_of(&o.guid).is_running && e.form.ping_interval_ms != e.previewed_interval {
				e.previewed_interval = e.form.ping_interval_ms;
				model.set_ping_interval(conn, &o.guid, e.form.ping_interval_ms);
			}
		}
		let changed = e.snapshot() != e.initial;
		if close_request && !changed {
			cancel = true;
		}
		if ask_discard(ctx, close_request && changed, &mut e.confirm_discard, "Discard your changes to this configuration?") {
			cancel = true;
		}
		if e.confirm_delete {
			match confirm(ctx, &format!("Delete configuration \"{}\" and its saved graph data?", e.form.display_name), "Delete") {
				Some(true) => delete = true,
				Some(false) => e.confirm_delete = false,
				None => {}
			}
		}
		if save {
			if let Some(config) = validate(e) {
				let rid = model.save_config(conn, &config);
				if is_new {
					self.saving = rid.map(|r| (r, e.pane, e.monitor));
				}
				self.editor = None;
			}
			return;
		}
		if delete {
			model.delete_config(conn, &e.form.guid);
			self.editor = None;
			return;
		}
		if cancel {
			// Undo a previewed ping rate.
			if let Some(o) = &e.original {
				if model.status_of(&o.guid).is_running && e.previewed_interval != o.ping_interval_ms {
					model.set_ping_interval(conn, &o.guid, o.ping_interval_ms);
				}
			}
			self.editor = None;
		}
	}
}

/// Checks the editor's form; returns the configuration to save, or None with the editor's error set.
fn validate(e: &mut Editor) -> Option<Config> {
	let hosts: Vec<String> = e.hosts_text.split([',', ' ', '\t', '\n', '\r']).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
	let process = if e.process_mode { e.form.process_name.trim().to_string() } else { String::new() };
	let f = &e.form;
	let fail = |e: &mut Editor, m: &str| {
		e.error = m.to_string();
		None
	};
	if e.process_mode && process.is_empty() {
		return fail(e, "Enter or choose the program whose connections to monitor.");
	}
	if !e.process_mode && hosts.is_empty() {
		return fail(e, "Enter at least one host to ping.");
	}
	if f.ping_interval_custom && e.custom_valid().is_none() {
		return fail(e, &format!("The time between pings must be a whole number of milliseconds from {MIN_INTERVAL_MS} to {MAX_INTERVAL_MS} (1 day)."));
	}
	if f.upper_limit <= f.lower_limit {
		return fail(e, "The upper limit must be greater than the lower limit.");
	}
	let mut c = f.clone();
	c.process_name = process;
	c.hosts = if e.process_mode { Vec::new() } else { hosts };
	if c.display_name.trim().is_empty() {
		c.display_name = if e.process_mode { c.process_name.clone() } else { c.hosts.join(", ") };
	}
	Some(c)
}

fn process_picker(ui: &mut egui::Ui, e: &mut Editor, model: &Model) {
	let Some(procs) = &model.processes else {
		ui.label(RichText::new("Looking for programs…").color(theme::DIM));
		return;
	};
	let items = procs.get("items").and_then(Value::as_array).cloned().unwrap_or_default();
	let typed = e.form.process_name.trim().to_lowercase();
	let chosen = normalize_process_name(&e.form.process_name);
	let exact = items.iter().any(|i| i.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase() == chosen));
	let rows: Vec<&Value> = items.iter().filter(|i| typed.is_empty() || exact || i.get("name").and_then(Value::as_str).is_some_and(|n| n.to_lowercase().contains(&typed))).collect();
	// `.proc-picker`: a column of names, then the hosts and the traffic, right-aligned.
	let line = Color32::from_rgb(0x2c, 0x2c, 0x3c);
	let dim = Color32::from_rgb(0x8f, 0x93, 0xaa);
	let font = egui::FontId::proportional(12.5);
	egui::Frame::new().fill(Color32::from_rgb(0x18, 0x18, 0x26)).stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3a, 0x4c))).corner_radius(3.0).show(ui, |ui| {
		ui.spacing_mut().item_spacing.y = 0.0;
		let w = ui.available_width();
		let cols = |r: egui::Rect| (r.left() + 8.0, r.right() - 8.0 - 84.0 - 8.0, r.right() - 8.0);
		let (head, _) = ui.allocate_exact_size(vec2(w, 22.0), Sense::hover());
		let (x0, x1, x2) = cols(head);
		let small = egui::FontId::proportional(11.0);
		let p = ui.painter();
		p.text(egui::pos2(x0, head.center().y), egui::Align2::LEFT_CENTER, "Recent windows, then programs using the network", small.clone(), dim);
		p.text(egui::pos2(x1, head.center().y), egui::Align2::RIGHT_CENTER, "Hosts", small.clone(), dim);
		p.text(egui::pos2(x2, head.center().y), egui::Align2::RIGHT_CENTER, "Traffic", small, dim);
		p.hline(head.x_range(), head.bottom() - 0.5, egui::Stroke::new(1.0, line));
		egui::ScrollArea::vertical().max_height(168.0).id_salt("procs").auto_shrink([false, true]).show(ui, |ui| {
			if rows.is_empty() {
				egui::Frame::new().inner_margin(8.0).show(ui, |ui| {
					ui.add(egui::Label::new(RichText::new(if typed.is_empty() { "No programs are using the network." } else { "No program by that name is using the network now. It can still be monitored once it starts." }).color(dim)).wrap());
				});
			}
			for (i, r) in rows.iter().enumerate() {
				let name = r.get("name").and_then(Value::as_str).unwrap_or("").to_string();
				let n = |k: &str| r.get(k).and_then(Value::as_f64).unwrap_or(0.0);
				let recent = r.get("recent").and_then(Value::as_bool).unwrap_or(false);
				let rate = n("sentBps") + n("recvBps");
				let on = name.to_lowercase() == chosen;
				let (row, resp) = ui.allocate_exact_size(vec2(w, 22.0), Sense::click());
				let resp = theme::hand(resp);
				let (x0, x1, x2) = cols(row);
				let p = ui.painter();
				if on {
					p.rect_filled(row, 0.0, Color32::from_rgb(0x23, 0x40, 0x6a));
				} else if resp.hovered() {
					p.rect_filled(row, 0.0, Color32::from_rgb(0x26, 0x26, 0x3a));
				}
				let mut job = egui::text::LayoutJob::default();
				job.append(&name, 0.0, egui::TextFormat::simple(font.clone(), Color32::from_rgb(0xe0, 0xe0, 0xe0)));
				if n("instances") > 1.0 {
					job.append(&format!(" ×{}", n("instances")), 0.0, egui::TextFormat::simple(font.clone(), dim));
				}
				let galley = ui.fonts_mut(|f| f.layout_job(job));
				let name_clip = egui::Rect::from_min_max(egui::pos2(x0, row.top()), egui::pos2(x1 - 56.0, row.bottom()));
				p.with_clip_rect(name_clip).galley(egui::pos2(x0, row.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
				let hosts = if n("remotes") > 0.0 || !recent { format!("{}", n("remotes")) } else { String::new() };
				p.text(egui::pos2(x1, row.center().y), egui::Align2::RIGHT_CENTER, hosts, font.clone(), Color32::from_rgb(0xe0, 0xe0, 0xe0));
				if rate > 0.0 {
					p.text(egui::pos2(x2, row.center().y), egui::Align2::RIGHT_CENTER, format::rate(rate), font.clone(), Color32::from_rgb(0xe0, 0xe0, 0xe0));
				}
				let next_recent = rows.get(i + 1).and_then(|x| x.get("recent")).and_then(Value::as_bool).unwrap_or(false);
				if recent && !next_recent && i + 1 < rows.len() {
					p.hline(row.x_range(), row.bottom() - 0.5, egui::Stroke::new(1.0, line));
				}
				let title = if recent && n("remotes") == 0.0 {
					"A program you used recently. It is not using the network now; it can still be monitored once it does.".to_string()
				} else {
					let mut parts = vec![format!("{} remote host{}", n("remotes"), if n("remotes") == 1.0 { "" } else { "s" })];
					if recent {
						parts.insert(0, "A program you used recently".into());
					}
					if n("tcpConnections") > 0.0 {
						parts.push(format!("{} TCP connection{}", n("tcpConnections"), if n("tcpConnections") == 1.0 { "" } else { "s" }));
					}
					if rate > 0.0 {
						parts.push(format!("sending {}, receiving {}", format::rate(n("sentBps")), format::rate(n("recvBps"))));
					}
					parts.join(" · ")
				};
				if resp.on_hover_text(title).clicked() {
					let old = std::mem::replace(&mut e.form.process_name, name.clone());
					if e.form.display_name.is_empty() || e.form.display_name == old {
						e.form.display_name = name.clone();
					}
				}
			}
		});
		if let Some(note) = procs.get("note").and_then(Value::as_str) {
			let top = ui.cursor().top();
			ui.painter().hline(ui.max_rect().x_range(), top, egui::Stroke::new(1.0, line));
			egui::Frame::new().inner_margin(egui::Margin::symmetric(8, 6)).show(ui, |ui| {
				ui.add(egui::Label::new(RichText::new(note).size(11.5).color(Color32::from_rgb(0xe3, 0xc4, 0x6f))).wrap());
			});
		}
	});
}

fn normalize_process_name(name: &str) -> String {
	let n = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
	if !n.is_empty() && !n.contains('.') { format!("{n}.exe") } else { n }
}

/// A dialog's button (`.dlg .btn`): 13-pixel text, 5 by 14 pixels of padding.
pub(super) fn dialog_btn(text: &str) -> Btn {
	Btn::new(text).tone(Tone::Dialog).height(26.0).pad(14.0)
}

/// The parts of a dialog that `modal` asks its closure for, one after the other.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Part {
	/// What the dialog shows: it scrolls when the window is too short for it.
	Body,
	/// The buttons along the bottom (Save, Cancel…), always visible.  A dialog without any adds nothing.
	Footer,
}

/// The smallest a dialog shrinks to when dragged towards the window's right or bottom edge.
const MODAL_MIN: egui::Vec2 = vec2(260.0, 170.0);
/// How narrow a dialog's body lets its content become before scrolling sideways instead.
const MODAL_MIN_BODY_W: f32 = 440.0;

/// A dialog in the middle of the window, over a dimmed window, like the browser interface's (`.dlg`): a header with
/// the title and a close button, the body, sized to its content up to 88% of the window's height and scrolling
/// beyond that, and the footer.  Esc, the close button or a click outside asks to close it (the return value).
///
/// Its header drags it (to see the graph behind it, say), and a double-click there puts it back in the middle.  It
/// never goes past the window's edges: dragged towards the right or bottom, it shrinks instead, and its body scrolls.
/// Where it was put is kept for the next time it opens, while the window is open.
pub(super) fn modal(ctx: &egui::Context, title: &str, width: f32, mut add: impl FnMut(&mut egui::Ui, Part)) -> bool {
	let mut close = false;
	let screen = ctx.content_rect();
	let id = egui::Id::unique(("modal", title));
	// `.dlg-overlay`.
	egui::Area::new(id.with("bg")).order(egui::Order::Middle).fixed_pos(screen.min).show(ctx, |ui| {
		let (r, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
		ui.painter().rect_filled(r, 0.0, Color32::from_black_alpha(153));
		if resp.clicked() {
			close = true;
		}
	});
	let full_w = width.min(screen.width() * 0.95).floor();
	let full_h = (screen.height() * 0.88).floor();
	// Centered on the size the dialog had on the previous frame (the first frame guesses, and is redrawn at once),
	// unless it was dragged: then its top left corner is where it was put, kept inside the window.
	let last: Option<egui::Vec2> = ctx.data(|d| d.get_temp(id));
	let put: Option<egui::Pos2> = ctx.data(|d| d.get_temp(id.with("put")));
	let pos = match put {
		Some(p) => clamp_modal(p, screen, full_w),
		None => {
			let h = last.map_or(full_h.min(400.0), |s| s.y);
			pos2((screen.center().x - full_w / 2.0).max(screen.left()), (screen.center().y - h / 2.0).max(screen.top() + 4.0)).round()
		}
	};
	// Shrunk to stay inside the window's right and bottom edges (its border is outside its size).
	let w = full_w.min(screen.right() - pos.x - 2.0).floor();
	let max_h = full_h.min(screen.bottom() - pos.y - 2.0).floor();
	let out = egui::Area::new(id).order(egui::Order::Foreground).fixed_pos(pos).show(ctx, |ui| {
		// An Area's room is its size on the previous frame: let the dialog grow to its limit.
		ui.set_max_size(vec2(w + 2.0, max_h));
		egui::Frame::new()
			.fill(Color32::from_rgb(0x1b, 0x1b, 0x26))
			.stroke(egui::Stroke::new(1.0, Color32::from_rgb(0x3a, 0x3a, 0x4c)))
			.corner_radius(6.0)
			.shadow(egui::Shadow { offset: [0, 10], blur: 40, spread: 0, color: Color32::from_black_alpha(153) })
			.show(ui, |ui| {
				ui.set_width(w);
				ui.spacing_mut().item_spacing.y = 6.0;
				let line = Color32::from_rgb(0x2e, 0x2e, 0x3e);
				// Dragging the header moves the dialog.  Its area (as tall as the header was on the previous frame) is made
				// before the header's close button, which is then on top of it and takes its own clicks.
				let header_h: f32 = ctx.data(|d| d.get_temp(id.with("header"))).unwrap_or(40.0);
				let drag = ui.interact(egui::Rect::from_min_size(ui.cursor().min, vec2(w, header_h)), id.with("drag"), Sense::click_and_drag());
				if drag.dragged() {
					ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
				} else if drag.hovered() {
					ctx.set_cursor_icon(egui::CursorIcon::Grab);
				}
				let pointer = ctx.input(|i| i.pointer.interact_pos());
				if drag.drag_started() {
					if let Some(p) = pointer {
						// Where the header was grabbed, so that spot stays under the pointer.
						ctx.data_mut(|d| d.insert_temp(id.with("grab"), p - pos));
					}
				}
				if drag.dragged() {
					let grab: Option<egui::Vec2> = ctx.data(|d| d.get_temp(id.with("grab")));
					if let (Some(p), Some(g)) = (pointer, grab) {
						// Kept as the pointer puts it while dragging (shown inside the window), inside the window after.
						let at = if drag.drag_stopped() { clamp_modal(p - g, screen, full_w) } else { p - g };
						ctx.data_mut(|d| d.insert_temp(id.with("put"), at));
						ctx.request_repaint();
					}
				} else if drag.drag_stopped() {
					ctx.data_mut(|d| d.insert_temp(id.with("put"), pos));
				}
				if drag.double_clicked() {
					ctx.data_mut(|d| d.remove::<egui::Pos2>(id.with("put")));
					ctx.request_repaint();
				}
				// `.dlg-header`: the title, and the close button (always visible: `.dlg-close`).
				let header = egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 10, top: 8, bottom: 8 }).show(ui, |ui| {
					ui.horizontal(|ui| {
						// Not selectable, so that dragging it moves the dialog.
						ui.add(egui::Label::new(RichText::new(title).size(15.0).strong().color(Color32::from_rgb(0xe8, 0xe8, 0xf0))).selectable(false));
						ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
							if ui.add(theme::Btn::icon(theme::Icon::Cross).named("Close").tone(theme::Tone::Bare).size(18.0).min_width(28.0)).on_hover_text("Close (Esc)").clicked() {
								close = true;
							}
						});
					});
				});
				ui.painter().hline(header.response.rect.x_range(), header.response.rect.bottom(), egui::Stroke::new(1.0, line));
				ctx.data_mut(|d| d.insert_temp(id.with("header"), header.response.rect.height()));
				// The footer's height on the previous frame: the body takes the rest.
				let footer_h: f32 = ctx.data(|d| d.get_temp(id.with("footer"))).unwrap_or(0.0);
				let body_max = (max_h - header.response.rect.height() - footer_h).max(60.0);
				// Narrower than its content can go, the body scrolls sideways too.
				let body_w = (w - 32.0).max((full_w - 32.0).min(MODAL_MIN_BODY_W));
				egui::ScrollArea::new([body_w > w - 32.0, true]).id_salt(id.with("body")).max_height(body_max).auto_shrink([false, true]).show(ui, |ui| {
					egui::Frame::new().inner_margin(egui::Margin { left: 16, right: 16, top: 12, bottom: 12 }).show(ui, |ui| {
						ui.set_width(body_w);
						add(ui, Part::Body);
					});
				});
				// `.dlg-footer`, if the dialog has one.
				let top = ui.cursor().top();
				// One row of buttons (a long error message makes it taller).
				let area = egui::Rect::from_min_size(egui::pos2(ui.min_rect().left() + 16.0, top + 10.0), vec2(w - 32.0, 26.0));
				let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::left_to_right(egui::Align::Center)));
				add(&mut child, Part::Footer);
				let used = child.min_rect();
				let fh = if used.height() > 0.5 { used.height() + 20.0 } else { 0.0 };
				if fh > 0.0 {
					let r = egui::Rect::from_min_size(egui::pos2(ui.min_rect().left(), top), vec2(w, fh));
					ui.allocate_rect(r, Sense::hover());
					ui.painter().hline(r.x_range(), top, egui::Stroke::new(1.0, line));
				}
				ctx.data_mut(|d| d.insert_temp(id.with("footer"), fh));
			});
	});
	let size = out.response.rect.size();
	if last.is_none_or(|l| (l - size).length() > 0.5) {
		ctx.data_mut(|d| d.insert_temp(id, size));
		ctx.request_repaint();
	}
	close || ctx.input(|i| i.key_pressed(egui::Key::Escape))
}

/// A dialog's top left corner kept inside the window, with room for at least its smallest size ([`MODAL_MIN`]).
fn clamp_modal(p: egui::Pos2, screen: egui::Rect, full_w: f32) -> egui::Pos2 {
	let min = vec2(MODAL_MIN.x.min(full_w), MODAL_MIN.y.min(screen.height()));
	pos2(p.x.min(screen.right() - min.x).max(screen.left()), p.y.min(screen.bottom() - min.y).max(screen.top())).round()
}

/// Asks before a dialog with unsaved changes closes: `asked` (Esc, the close button or a click outside) starts the
/// question, which stays until answered.  True once the changes are to be discarded.
pub(super) fn ask_discard(ctx: &egui::Context, asked: bool, asking: &mut bool, question: &str) -> bool {
	if *asking {
		// Esc takes the question back.
		if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
			*asking = false;
			return false;
		}
	} else if asked {
		*asking = true;
	} else {
		return false;
	}
	match confirm(ctx, question, "Discard") {
		Some(true) => true,
		Some(false) => {
			*asking = false;
			false
		}
		None => false,
	}
}

/// A question over everything: Some(true) yes, Some(false) no, None not answered yet.
pub(super) fn confirm(ctx: &egui::Context, question: &str, yes: &str) -> Option<bool> {
	confirm_as(ctx, question, yes, Tone::Stop)
}

/// [`confirm`], with the tone of the button that says yes.
fn confirm_as(ctx: &egui::Context, question: &str, yes: &str, tone: Tone) -> Option<bool> {
	let mut answer = None;
	egui::Window::new("Confirm").id(egui::Id::unique("confirm")).order(egui::Order::Tooltip).collapsible(false).resizable(false).anchor(egui::Align2::CENTER_CENTER, vec2(0.0, 0.0)).show(ctx, |ui| {
		ui.set_max_width(420.0);
		ui.label(question);
		ui.add_space(8.0);
		ui.horizontal(|ui| {
			if ui.add(dialog_btn(yes).tone(tone)).clicked() {
				answer = Some(true);
			}
			if ui.add(dialog_btn("Cancel")).clicked() {
				answer = Some(false);
			}
		});
	});
	answer
}

/// Opens the newest log file (`PingTracer_yyyy_MM.txt`) in the folder with the program that opens text files.
fn open_newest_log(folder: &std::path::Path) -> Result<(), String> {
	let newest = std::fs::read_dir(folder)
		.map_err(|e| format!("Unable to read {}: {e}", folder.display()))?
		.flatten()
		.filter(|f| {
			let n = f.file_name().to_string_lossy().to_lowercase();
			n.starts_with("pingtracer_") && n.ends_with(".txt")
		})
		.filter_map(|f| Some((f.metadata().ok()?.modified().ok()?, f.path())))
		.max_by_key(|(t, _)| *t)
		.map(|(_, p)| p)
		.ok_or_else(|| format!("No log file in {}.", folder.display()))?;
	crate::host::shell_open(&newest.to_string_lossy())
}

/// Splits a log line into its timestamp ("2026-11-22 14:03:05" or a time alone) and text.
fn split_stamp(line: &str) -> (&str, &str) {
	let b = line.as_bytes();
	let time_at = |i: usize| b.len() >= i + 10 && b[i + 2] == b':' && b[i + 5] == b':' && &line[i + 8..i + 10] == "  ";
	if b.len() >= 21 && b[4] == b'-' && b[7] == b'-' && b[10] == b' ' && time_at(11) {
		return (&line[..19], &line[21..]);
	}
	if time_at(0) {
		return (&line[..8], &line[10..]);
	}
	("", line)
}

fn log_color(text: &str) -> Color32 {
	let lower = text.to_lowercase();
	let good = Color32::from_rgb(0x8c, 0xd8, 0x8c);
	let bad = Color32::from_rgb(0xff, 0x90, 0x90);
	let route = Color32::from_rgb(0x8f, 0xd8, 0xff);
	if [" OUTAGE_END ", " LOSS_END ", " LATENCY_END "].iter().any(|k| text.contains(k)) {
		return good;
	}
	if [" OUTAGE ", " LOSS ", " LATENCY "].iter().any(|k| text.contains(k)) {
		return bad;
	}
	if text.contains(" ROUTE ") {
		return route;
	}
	if ["lost", "failed", "unable", "error", "outage"].iter().any(|k| lower.contains(k)) {
		return bad;
	}
	if lower.contains("route") || lower.contains("shortened") || lower.contains("lengthened") || lower.contains("is now") {
		return route;
	}
	if lower.contains("resumed") || lower.contains("reached") {
		return good;
	}
	Color32::from_gray(200)
}

const HELP_KEYS: &[(&str, &str)] = &[
	("Mouse wheel, + −", "Zoom in / out in time. While live, the latest data stays in view."),
	("Click", "Pause and mark a spot; zooming keeps the marked spot in place. Click the marker or press Esc to remove it."),
	("Double-click", "Mark a spot and zoom in on it"),
	("Right-click", "Copy the address or host name there, or a summary of that spot as text; or monitor that host on its own in a new configuration"),
	("Drag, Shift+wheel, ← →", "Scroll through time (dragging back pauses)"),
	("PgUp PgDn", "Scroll one screen"),
	("End, the strip at the right edge", "Go live: follow the latest data. Or drag on past the latest data until the badge reads \"Release to go live\", and let go."),
	("Home", "Jump to the start"),
	("F", "Fit everything on screen"),
	("L", "Show / hide the event log"),
	("G, the button left of Log", "Graphs only: hide the title bar, menus and toolbars. Point at the top edge of the window to move it or bring them back, or press G or Esc."),
	("◫ ⊟ ✕ in a pane's toolbar", "Split the pane (a new pane to the right or below) or close it. Drag the borders between panes to resize them. Keys go to the pane last clicked."),
];

const HELP_LEGEND: &[(&[Color32], &str)] = &[
	(
		&[Color32::from_rgb(0x40, 0x96, 0x40), Color32::from_rgb(0x96, 0x96, 0x00), Color32::from_rgb(0xf0, 0xe6, 0x00)],
		"Latency below the \"bad\" threshold, above it, and above the \"worse\" threshold. When several pings share a pixel, the solid bar is the average and the dimmer extension reaches the maximum.",
	),
	(&[Color32::from_rgb(0xff, 0x00, 0x00)], "Lost pings. When several pings share a pixel, red hangs from the top of the row in proportion to the fraction lost."),
	(&[Color32::from_rgb(0x1a, 0x1a, 0x20)], "Pings still waiting for a reply."),
	(&[], "Each host has its own place in the graph. A host pinged directly is one row, named without a number; a traced route has a numbered row per hop, with a line between routes. When another host takes the place (a program's new connection, or an edit of the configuration), it continues in the same rows, and each row is named for the host whose data is in view. A thick pink line marks a host changed by editing the configuration."),
	(&[], "A colored strip at the top of a row appears when the row has answers from more than one address in view (load balancing, a changed route, or another host in its place); each address has its own color, and the square before the row's name has the color of the address named. Alternating colors mean load balancing."),
	(&[Color32::from_rgb(0x00, 0xc8, 0xff), Color32::from_rgb(0xe6, 0x00, 0xe6)], "Dashed lines mark a new address at a hop and a change in the number of hops to the destination."),
	(&[], "Thin gray rows are hops that do not answer pings; that is normal for many routers."),
	(&[], "Stars fill the time before the first and after the newest ping. While paused, a bright line marks the present."),
	(&[], "The strip at the right edge is blue while live and flashes orange while paused. Beside each row it shows recent health: loss in red from the top, over the color of the recent average; gray means replies are overdue."),
	(&[], "Click a spot to mark it: the marker's tooltip lists every row at that time, and zooming keeps the marker in place."),
];
