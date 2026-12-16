//! The overview (the homepage): every running configuration as a waterfall card, all on one time scale, and the
//! configurations that are not running below them.  Click a card to open its full graph; right-click a configuration
//! for its menu.  "Reorder" puts the configurations in order.  (A port of OverviewPage.vue and WaterfallCard.vue.)

use super::conn::Connection;
use super::data::DataStore;
use super::format;
use super::model::Model;
use super::prefs::Prefs;
use super::theme::{self, Btn, Icon, Tone};
use super::waterfall::{self, SCALES, Waterfall};
use eframe::egui::{self, Align, Color32, Layout, Rect, RichText, Sense, pos2, vec2};
use std::collections::HashMap;
use std::time::Duration;

pub enum Action {
	Open(String),
	Edit(String),
	New,
}

#[derive(Default)]
pub struct Overview {
	waterfalls: HashMap<String, Waterfall>,
	reordering: bool,
	/// The time scales are listed in the menu.
	scale_list: bool,
}

const CARD_MIN_W: f32 = 300.0;
const IDLE_MIN_W: f32 = 220.0;
const GAP: f32 = 8.0;

pub struct Ctx<'a> {
	pub model: &'a mut Model,
	pub data: &'a mut DataStore,
	pub conn: &'a mut Connection,
	pub prefs: &'a mut Prefs,
}

impl Overview {
	/// Forgets the waterfalls' data (when the overview is not shown).
	pub fn hide(&mut self, data: &mut DataStore) {
		for (_, mut w) in self.waterfalls.drain() {
			w.forget(data);
		}
	}

	pub fn show(&mut self, ui: &mut egui::Ui, cx: Ctx) -> Vec<Action> {
		let mut actions = Vec::new();
		let scale = waterfall::scale_by_id(cx.prefs.get("overviewScale").and_then(|v| v.as_str()).unwrap_or("5000"));
		let full = ui.max_rect();
		// The bar.
		let bar = Rect::from_min_size(full.min, vec2(full.width(), 34.0));
		let mut b = ui.new_child(egui::UiBuilder::new().max_rect(bar.shrink2(vec2(12.0, 4.0))).layout(Layout::left_to_right(Align::Center)));
		let inner_w = full.width() - 24.0;
		let card_cols = (((inner_w + GAP) / (CARD_MIN_W + GAP)).floor() as usize).max(1);
		let card_w = (inner_w - GAP * (card_cols - 1) as f32) / card_cols as f32;
		let ppp = ui.ctx().pixels_per_point();
		let columns = Waterfall::columns_for(((card_w - 2.0) * ppp).round() as usize, ppp);
		if self.reordering {
			b.label(RichText::new("Reorder configurations").strong());
			b.with_layout(Layout::right_to_left(Align::Center), |ui| {
				if ui.add(Btn::new("Done").tone(Tone::Accept).size(12.0).height(22.0).pad(16.0)).clicked() {
					self.reordering = false;
				}
			});
		} else {
			// The status, and the menu: the time scale, reordering and a new configuration (they are at the bottom of
			// the page too, where they are easier to find).
			let description = (columns > 0).then(|| scale_description(scale.levels, columns));
			let mut new = false;
			let mut reorder = false;
			b.with_layout(Layout::right_to_left(Align::Center), |ui| {
				let btn = Btn::icon(Icon::Menu).named("Overview menu").tone(Tone::Header).height(24.0).min_width(30.0);
				let menu = egui::Id::unique("overview-menu");
				if !egui::Popup::is_id_open(ui.ctx(), theme::menu_popup_id(menu)) {
					self.scale_list = false;
				}
				theme::menu_button(ui, menu, btn, "Time scale, reorder, new configuration", |ui| {
					use theme::{MenuIcon, menu_choice, menu_entry, menu_item, menu_separator};
					ui.add_space(4.0);
					// The time scales open below their item (a list box would close the menu: one popup at a time).
					let label = format!("Time scale: {}", scale_label(scale.levels));
					if menu_entry(ui, true, MenuIcon::Glyph("↔"), &label, None, Some(if self.scale_list { "▴" } else { "▾" })).clicked() {
						self.scale_list = !self.scale_list;
					}
					if self.scale_list {
						let mut chosen = None;
						for (title, stepped) in [("Each column", false), ("Stepped: older columns cover more time", true)] {
							ui.horizontal(|ui| {
								ui.add_space(38.0);
								ui.label(RichText::new(title).size(11.0).color(theme::HELP));
							});
							for s in SCALES.iter().filter(|s| (s.levels.len() > 1) == stepped) {
								if menu_choice(ui, s.id == scale.id, &scale_label(s.levels)).clicked() {
									chosen = Some(s.id);
								}
							}
						}
						if let Some(id) = chosen {
							cx.prefs.set("overviewScale", id.into());
							self.scale_list = false;
						}
					}
					menu_separator(ui);
					let icon = Color32::from_rgb(0xb8, 0xbc, 0xd8);
					if menu_item(ui, cx.model.configurations.len() >= 2, MenuIcon::Glyph("⇅"), "Reorder configurations…").clicked() {
						reorder = true;
						ui.close();
					}
					if menu_item(ui, true, MenuIcon::Shape(Icon::Plus, icon), "New configuration…").clicked() {
						new = true;
						ui.close();
					}
					ui.add_space(4.0);
				});
				ui.add_space(4.0);
				if let Some(d) = &description {
					ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
						ui.add(egui::Label::new(RichText::new(d).size(12.0).color(Color32::from_rgb(0x80, 0x84, 0x9a))).truncate());
					});
				}
			});
			if new {
				actions.push(Action::New);
			}
			if reorder {
				self.reordering = true;
			}
		}
		let body = Rect::from_min_max(pos2(full.left(), bar.bottom()), full.max);
		let mut c = ui.new_child(egui::UiBuilder::new().max_rect(body).layout(Layout::top_down(Align::Min)));
		egui::ScrollArea::vertical().auto_shrink([false, false]).show(&mut c, |ui| {
			egui::Frame::new().inner_margin(egui::Margin { left: 12, right: 12, top: 0, bottom: 12 }).show(ui, |ui| {
				ui.set_width(inner_w);
				if !cx.model.connected && cx.model.configurations.is_empty() {
					empty(ui, "Connecting to PingTracer…", "Trying again…", None);
					return;
				}
				if cx.model.configurations_loaded && cx.model.configurations.is_empty() {
					if empty(ui, "Welcome to PingTracer", "Create a configuration to choose which host to monitor.", Some("New configuration")) {
						actions.push(Action::New);
					}
					return;
				}
				if self.reordering {
					reorder(ui, cx.model, cx.conn);
					return;
				}
				self.cards(ui, cx.model, cx.data, cx.conn, scale.levels, card_cols, card_w, &mut actions);
				// The menu's controls again, where they are easier to find.
				ui.add_space(10.0);
				let y = ui.cursor().top();
				ui.painter().hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, Color32::from_rgb(0x26, 0x26, 0x34)));
				ui.add_space(12.0);
				let description = (columns > 0).then(|| scale_description(scale.levels, columns));
				theme::field(ui, "Time scale", description.as_deref(), |ui| {
					ui.spacing_mut().interact_size.y = 24.0;
					scale_combo(ui, "wf-scale", scale, cx.prefs);
				});
				ui.spacing_mut().item_spacing.y = 8.0;
				if ui.add(Btn::new("New configuration…").with_icon(Icon::Plus).tone(Tone::Header).size(12.0).height(26.0).pad(12.0)).on_hover_text("Create a configuration").clicked() {
					actions.push(Action::New);
				}
				if ui.add_enabled(cx.model.configurations.len() >= 2, Btn::new("⇅ Reorder configurations…").tone(Tone::Header).size(12.0).height(26.0).pad(12.0)).on_hover_text("Change the order of the configurations").clicked() {
					self.reordering = true;
				}
			});
		});
		actions
	}

	#[allow(clippy::too_many_arguments)]
	fn cards(&mut self, ui: &mut egui::Ui, m: &Model, data: &mut DataStore, conn: &mut Connection, levels: &'static [i64], card_cols: usize, card_w: f32, actions: &mut Vec<Action>) {
		let ctx = ui.ctx().clone();
		let running: Vec<_> = m.configurations.iter().filter(|c| m.status_of(&c.guid).is_running).cloned().collect();
		let stopped: Vec<_> = m.configurations.iter().filter(|c| !m.status_of(&c.guid).is_running).cloned().collect();
		// Waterfalls of configurations no longer running go.
		let keep: Vec<String> = running.iter().map(|c| c.guid.clone()).collect();
		let gone: Vec<String> = self.waterfalls.keys().filter(|g| !keep.contains(g)).cloned().collect();
		for g in gone {
			if let Some(mut w) = self.waterfalls.remove(&g) {
				w.forget(data);
			}
		}
		if running.is_empty() && m.configurations_loaded {
			ui.label(RichText::new("Nothing is running. Start a configuration below.").color(theme::DIM));
			ui.add_space(6.0);
		}
		let now = conn.server_now();
		let ppp = ctx.pixels_per_point();
		let mut i = 0;
		while i < running.len() {
			ui.horizontal_top(|ui| {
				ui.spacing_mut().item_spacing.x = GAP;
				for c in running.iter().skip(i).take(card_cols) {
					let st = m.status_of(&c.guid);
					let wf = self.waterfalls.entry(c.guid.clone()).or_insert_with(|| Waterfall::new(c.channel()));
					conn.want(&c.channel());
					let w_dev = ((card_w - 2.0) * ppp).round() as usize;
					wf.update(&ctx, data, conn, c, now, levels, w_dev);
					let wf_h = wf.height_pt();
					let (rect, resp) = ui.allocate_exact_size(vec2(card_w, 24.0 + wf_h + 2.0), Sense::click());
					let resp = theme::hand(resp);
					let p = ui.painter();
					// `.card`, `.card:hover`.
					let hot = resp.hovered();
					p.rect_filled(rect, 4.0, if hot { Color32::from_rgb(0x18, 0x18, 0x22) } else { Color32::from_rgb(0x15, 0x15, 0x1d) });
					p.rect_stroke(rect, 4.0, egui::Stroke::new(1.0, if hot { Color32::from_rgb(0x3d, 0x4a, 0x6a) } else { Color32::from_rgb(0x26, 0x26, 0x34) }), egui::StrokeKind::Inside);
					// The head: health dot, name, summary.
					let s = &wf.summary;
					let ramp = waterfall::Ramp::new(c);
					let (dot, dot_title) = if s.avg.is_none() && s.recent_n == 0 {
						(Color32::from_gray(0x55), "No recent results yet".to_string())
					} else if s.overdue || s.avg.is_none() {
						(ramp.color(None, 1.0), if s.overdue { "Replies are overdue".into() } else { "The destination is not answering".into() })
					} else {
						(ramp.color(s.avg, s.recent_loss), if s.recent_loss > 0.0 { format!("Recent loss: {}%", (s.recent_loss * 100.0).round()) } else { "Recent pings answered".into() })
					};
					let head = Rect::from_min_size(rect.min + vec2(8.0, 0.0), vec2(rect.width() - 16.0, 24.0));
					p.circle_filled(pos2(head.left() + 4.0, head.center().y), 4.0, dot);
					let mut summary_parts: Vec<(String, Color32)> = Vec::new();
					if s.dests > 0 {
						match s.avg {
							Some(a) => summary_parts.push((format!("{} ms", a.round()), Color32::from_rgb(0xa8, 0xac, 0xc0))),
							None if s.recent_n > 0 => summary_parts.push(("no reply".into(), Color32::from_rgb(0xa8, 0xac, 0xc0))),
							None => {}
						}
					}
					if s.n > 0 {
						let pct = s.lost as f64 / s.n as f64 * 100.0;
						let t = if pct == 0.0 {
							"0".into()
						} else if pct < 0.1 {
							"<0.1".into()
						} else if pct < 10.0 {
							format!("{pct:.1}")
						} else {
							format!("{}", pct.round())
						};
						summary_parts.push((format!("{t}% loss"), if s.lost > 0 { theme::ERROR } else { Color32::from_rgb(0xa8, 0xac, 0xc0) }));
					}
					if summary_parts.is_empty() {
						summary_parts.push((if st.starting { "Starting…".into() } else { st.status.clone() }, theme::DIM));
					}
					let font = egui::FontId::proportional(12.0);
					let mut x = head.right();
					for (t, col) in summary_parts.iter().rev() {
						let g = p.layout_no_wrap(t.clone(), font.clone(), *col);
						x -= g.size().x;
						p.galley(pos2(x, head.center().y - g.size().y / 2.0), g, *col);
						x -= 8.0;
					}
					let name_room = (x - head.left() - 16.0).max(20.0);
					let name = p.layout(c.name(), font.clone(), Color32::from_rgb(0xd4, 0xd6, 0xe4), f32::INFINITY);
					let name_rect = Rect::from_min_size(pos2(head.left() + 14.0, head.center().y - name.size().y / 2.0), vec2(name.size().x.min(name_room), name.size().y));
					p.with_clip_rect(name_rect).galley(name_rect.min, name, Color32::WHITE);
					// The waterfall.
					let wf_rect = Rect::from_min_size(pos2(rect.left() + 1.0, rect.top() + 24.0), vec2(card_w - 2.0, wf_h));
					if let Some(t) = wf.texture() {
						p.image(t.id(), wf_rect, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
					}
					let placeholder = if !m.connected {
						Some("Not connected")
					} else if !wf.has_sessions {
						Some(if st.loading { "Loading saved data…" } else { "Starting…" })
					} else {
						None
					};
					if let Some(t) = placeholder {
						p.text(wf_rect.center(), egui::Align2::CENTER_CENTER, t, egui::FontId::proportional(12.0), theme::DIM);
					}
					// Tooltips: the cell under the pointer, or the summary's meaning on the head.
					if let Some(pos) = resp.hover_pos() {
						if wf_rect.contains(pos) {
							if let Some(d) = wf.describe(data, (pos.x - wf_rect.left()) * ppp, (pos.y - wf_rect.top()) * ppp) {
								egui::Tooltip::always_open(ctx.clone(), ui.layer_id(), egui::Id::unique(("wf-tip", &c.guid)), egui::PopupAnchor::Pointer).show(|ui| {
									if let Some(g) = &d.group {
										ui.label(RichText::new(g).small().color(theme::DIM));
									}
									ui.label(RichText::new(&d.title).strong().color(Color32::WHITE));
									ui.label(RichText::new(&d.time).small().color(theme::DIM));
									ui.label(RichText::new(&d.value).color(if d.bad { theme::ERROR } else { theme::TEXT }));
								});
							}
						} else if pos.x < name_rect.right() + 4.0 {
							resp.clone().on_hover_text(format!("{}\n{}", c.name(), c.host_string()));
						} else if pos.x > x {
							resp.clone().on_hover_text(if s.dests > 0 { format!("Recent round trip time to the destination{}, and loss over the last {}: {} of {} pings", if s.dests > 1 { " (the slowest of them)" } else { "" }, format::span(s.span_ms), s.lost, s.n) } else { dot_title.clone() });
						} else if pos.x < head.left() + 10.0 {
							resp.clone().on_hover_text(dot_title.clone());
						}
					}
					if resp.clicked() {
						actions.push(Action::Open(c.guid.clone()));
					}
					resp.context_menu(|ui| config_menu(ui, c, m, conn, actions, &mut self.reordering));
				}
			});
			ui.add_space(GAP);
			i += card_cols;
		}
		// The next column of the newest level.
		let ms = levels[0] as f64;
		ctx.request_repaint_after(Duration::from_secs_f64((((now / ms).floor() + 1.0) * ms - now + 5.0) / 1000.0));
		if !stopped.is_empty() {
			ui.add_space(6.0);
			// `.section`.
			ui.label(RichText::new("NOT RUNNING").size(12.0).strong().extra_letter_spacing(0.5).color(Color32::from_rgb(0x8a, 0x8e, 0xa4)));
			ui.add_space(4.0);
			let avail = ui.available_width();
			let cols = (((avail + 6.0) / (IDLE_MIN_W + 6.0)).floor() as usize).max(1);
			let w = (avail - 6.0 * (cols - 1) as f32) / cols as f32;
			for chunk in stopped.chunks(cols) {
				ui.horizontal(|ui| {
					ui.spacing_mut().item_spacing.x = 6.0;
					for c in chunk {
						let st = m.status_of(&c.guid);
						let (rect, resp) = ui.allocate_exact_size(vec2(w, 32.0), Sense::click());
						let resp = theme::hand(resp);
						// `.idle`, `.idle:hover`.
						ui.painter().rect_filled(rect, 4.0, Color32::from_rgb(0x12, 0x12, 0x19));
						ui.painter().rect_stroke(rect, 4.0, egui::Stroke::new(1.0, if resp.hovered() { Color32::from_rgb(0x3d, 0x4a, 0x6a) } else { Color32::from_rgb(0x22, 0x22, 0x2e) }), egui::StrokeKind::Inside);
						let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect.shrink2(vec2(6.0, 4.0))).layout(Layout::right_to_left(Align::Center)));
						if st.starting {
							child.label(RichText::new("Starting…").size(12.0).color(Color32::from_rgb(0x7c, 0x7c, 0x8c)));
						} else if child.add_enabled(m.connected, Btn::new("Start").with_icon(Icon::Play).tone(Tone::StartText).size(12.0).height(22.0).pad(9.0)).on_hover_text("Start monitoring").clicked() {
							m.start(conn, &c.guid);
						}
						let name_r = Rect::from_min_max(rect.min + vec2(9.0, 0.0), pos2(child.min_rect().left() - 6.0, rect.bottom()));
						let g = ui.painter().layout_no_wrap(c.name(), egui::FontId::proportional(13.0), Color32::from_rgb(0xb4, 0xb6, 0xc6));
						ui.painter().with_clip_rect(name_r).galley(pos2(name_r.left(), name_r.center().y - g.size().y / 2.0), g, Color32::WHITE);
						let resp = resp.on_hover_text(format!("{}\n{}", c.name(), c.host_string()));
						if resp.clicked() {
							actions.push(Action::Open(c.guid.clone()));
						}
						resp.context_menu(|ui| config_menu(ui, c, m, conn, actions, &mut self.reordering));
					}
				});
				ui.add_space(6.0);
			}
		}
	}
}

fn config_menu(ui: &mut egui::Ui, c: &super::model::Config, m: &Model, conn: &Connection, actions: &mut Vec<Action>, reordering: &mut bool) {
	use theme::{MenuIcon, menu_item, menu_separator};
	theme::menu_width(ui);
	ui.spacing_mut().item_spacing.y = 0.0;
	// `.m-head`.
	ui.add_space(2.0);
	ui.horizontal(|ui| {
		ui.add_space(12.0);
		ui.vertical(|ui| {
			ui.label(RichText::new(c.name()).strong().color(Color32::from_rgb(0xf0, 0xf0, 0xf8)));
			ui.label(RichText::new(c.host_string()).size(12.0).color(Color32::from_rgb(0x8f, 0x93, 0xaa)));
		});
	});
	menu_separator(ui);
	if menu_item(ui, true, MenuIcon::Glyph("⤢"), "Open graph").clicked() {
		actions.push(Action::Open(c.guid.clone()));
		ui.close();
	}
	let st = m.status_of(&c.guid);
	if st.is_running {
		if menu_item(ui, m.connected, MenuIcon::Shape(Icon::Square, Color32::from_rgb(0xff, 0x90, 0x90)), "Stop").clicked() {
			conn.send(serde_json::json!({ "action": "stop", "guid": c.guid }));
			ui.close();
		}
	} else if menu_item(ui, m.connected && !st.starting, MenuIcon::Shape(Icon::Play, Color32::from_rgb(0x8f, 0xe0, 0x8f)), "Start").clicked() {
		m.start(conn, &c.guid);
		ui.close();
	}
	if menu_item(ui, m.connected, MenuIcon::Glyph("✎"), "Edit configuration…").clicked() {
		actions.push(Action::Edit(c.guid.clone()));
		ui.close();
	}
	menu_separator(ui);
	if menu_item(ui, true, MenuIcon::Glyph("⇅"), "Reorder configurations…").clicked() {
		*reordering = true;
		ui.close();
	}
}


/// The list of every configuration, to put in order: drag a row, or use its arrows.
fn reorder(ui: &mut egui::Ui, model: &mut Model, conn: &Connection) {
	let guids: Vec<String> = model.configurations.iter().map(|c| c.guid.clone()).collect();
	let mut moved: Option<(usize, usize)> = None;
	let n = guids.len();
	for (i, c) in model.configurations.iter().enumerate() {
		let running = model.status_of(&c.guid).is_running;
		ui.horizontal(|ui| {
			if ui.add_enabled(i > 0, Btn::new("▲").named("Move up").tone(Tone::Header).size(11.0).height(22.0).min_width(26.0).pad(6.0)).on_hover_text("Move up").clicked() {
				moved = Some((i, i - 1));
			}
			if ui.add_enabled(i + 1 < n, Btn::new("▼").named("Move down").tone(Tone::Header).size(11.0).height(22.0).min_width(26.0).pad(6.0)).on_hover_text("Move down").clicked() {
				moved = Some((i, i + 1));
			}
			if ui.add_enabled(i > 0, Btn::new("⤒").named("Move to the top").tone(Tone::Header).size(11.0).height(22.0).min_width(26.0).pad(6.0)).on_hover_text("Move to the top").clicked() {
				moved = Some((i, 0));
			}
			ui.label(RichText::new(if running { "●" } else { " " }).color(Color32::from_rgb(0x5c, 0xd0, 0x5c)));
			ui.label(RichText::new(c.name()).color(Color32::WHITE));
			ui.label(RichText::new(c.host_string()).small().color(theme::DIM));
		});
	}
	if let Some((from, to)) = moved {
		let mut order = guids;
		let g = order.remove(from);
		order.insert(to, g);
		model.set_configuration_order(conn, order);
	}
}

fn empty(ui: &mut egui::Ui, title: &str, text: &str, button: Option<&str>) -> bool {
	let mut clicked = false;
	ui.add_space(ui.ctx().content_rect().height() * 0.15);
	ui.vertical_centered(|ui| {
		ui.label(RichText::new(title).size(18.0).color(Color32::WHITE));
		ui.label(RichText::new(text).color(theme::DIM));
		if let Some(b) = button {
			ui.add_space(8.0);
			clicked = ui.add(Btn::new(b).tone(Tone::Accept).height(26.0).pad(16.0)).clicked();
		}
	});
	clicked
}

/// What the waterfalls show at a time scale, `columns` wide.
fn scale_description(lv: &[i64], columns: usize) -> String {
	let span = format::span(waterfall::scale_span_ms(lv, columns));
	if lv.len() == 1 {
		format!("Waterfalls show the last {span}; newest at the right")
	} else {
		format!("Waterfalls show about the last {span}: columns of {} at the right, up to {} at the left", format::span(lv[0] as f64), format::span(lv[lv.len() - 1] as f64))
	}
}

/// The list of time scales.
fn scale_combo(ui: &mut egui::Ui, id: &str, scale: &waterfall::Scale, prefs: &mut Prefs) {
	theme::combo(ui, egui::ComboBox::from_id_salt(id).selected_text(RichText::new(scale_label(scale.levels)).size(12.0)), |ui| {
		ui.label(RichText::new("Each column").small().color(theme::DIM));
		for s in SCALES.iter().filter(|s| s.levels.len() == 1) {
			if ui.selectable_label(s.id == scale.id, scale_label(s.levels)).clicked() {
				prefs.set("overviewScale", s.id.into());
			}
		}
		ui.label(RichText::new("Stepped: older columns cover more time").small().color(theme::DIM));
		for s in SCALES.iter().filter(|s| s.levels.len() > 1) {
			if ui.selectable_label(s.id == scale.id, scale_label(s.levels)).clicked() {
				prefs.set("overviewScale", s.id.into());
			}
		}
	});
}

fn scale_label(levels: &[i64]) -> String {
	if levels.len() == 1 { format::span(levels[0] as f64) } else { format!("{} → {}", format::span(levels[0] as f64), format::span(levels[levels.len() - 1] as f64)) }
}
