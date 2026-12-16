//! The remote hosts of the program a configuration monitors (a port of ProcessFlows.vue): which of them PingTracer
//! pings, and how much the program sends to and receives from each.  Shown below the graph of such a configuration.
//!
//! The list is in the order the server gives (busiest first), except that the host whose graph the pointer is over
//! comes first, and that while the pointer is over the list its order stays as it was (hosts that go stay, dimmed, and
//! new ones are added at the bottom), so that what is under the pointer does not move.

use super::data::DataStore;
use super::format;
use super::model::{Config, Model};
use super::theme;
use eframe::egui::{self, Align2, Color32, FontId, Rect, Sense, Stroke, pos2, vec2};
use serde_json::Value;
use std::time::{Duration, Instant};

const HEAD_H: f32 = 24.0;
const ROW_H: f32 = 20.0;
const CHART_W: f32 = 240.0;
const CHART_H: f32 = 64.0;
const CHART_SPAN: Duration = Duration::from_secs(60);

#[derive(Default)]
pub struct FlowsState {
	/// While the pointer is over the list: the order of the hosts when it came, and their last details.
	frozen: Option<(Vec<String>, Vec<Value>)>,
}

/// What the panel reports: the session of the host under the pointer (its graph rows are highlighted).
pub struct Outcome {
	pub hovered_session: Option<u32>,
}

/// The height the panel needs in a pane `pane_h` high: its head, or up to a third of the pane.
pub fn height(model: &Model, cfg: &Config, collapsed: bool, pane_h: f32) -> f32 {
	if collapsed {
		return HEAD_H;
	}
	let info = model.process_flows.get(&cfg.guid);
	let mut rows = info.and_then(|i| i["flows"].as_array()).map_or(0, |f| f.len());
	if rows > 0 {
		rows += 1;
	}
	let note = info.is_some_and(|i| i["note"].is_string());
	(HEAD_H + rows as f32 * ROW_H + if note { 20.0 } else { 0.0 } + 4.0).min((pane_h * 0.34).max(HEAD_H))
}

#[allow(clippy::too_many_arguments)]
pub fn show(ui: &mut egui::Ui, rect: Rect, model: &Model, data: &DataStore, cfg: &Config, running: bool, collapsed: &mut bool, st: &mut FlowsState, graph_hover: Option<u32>, now: f64) -> Outcome {
	let mut out = Outcome { hovered_session: None };
	let p = ui.painter_at(rect);
	p.rect_filled(rect, 0.0, Color32::from_rgb(0x12, 0x12, 0x1c));
	p.hline(rect.x_range(), rect.top() + 0.5, Stroke::new(1.0, theme::BORDER));
	let info = model.process_flows.get(&cfg.guid);
	let name = cfg.process_name.as_str();
	let live: Vec<Value> = info.and_then(|i| i["flows"].as_array()).cloned().unwrap_or_default();
	let tracing = info.is_some_and(|i| i["tracing"] == true);
	// The head: a summary and the totals; a click folds the list.
	let head = Rect::from_min_size(rect.min, vec2(rect.width(), HEAD_H));
	let head_resp = ui.interact(head, ui.scope_id().with(("flows-head", &cfg.guid)), Sense::click());
	if head_resp.clicked() {
		*collapsed = !*collapsed;
	}
	let summary = match info {
		_ if !running => format!("{name}: press Start to find the hosts it communicates with"),
		None => format!("{name}: press Start to find the hosts it communicates with"),
		Some(i) if i["running"] != true => format!("Waiting for {name} to start"),
		Some(i) => {
			let n = i["instances"].as_u64().unwrap_or(1);
			let inst = if n > 1 { format!(" ({n} instances)") } else { String::new() };
			let total = i["total"].as_u64().unwrap_or(0);
			if total == 0 {
				format!("{name}{inst} is running and has no connections to other computers")
			} else {
				format!("{name}{inst}: {total} remote host{}, {} monitored", if total == 1 { "" } else { "s" }, i["monitoredCount"].as_u64().unwrap_or(0))
			}
		}
	};
	let font = FontId::proportional(12.5);
	let text = if head_resp.hovered() { Color32::WHITE } else { theme::TEXT };
	p.text(pos2(head.left() + 8.0, head.center().y), Align2::LEFT_CENTER, format!("{}  {summary}", if *collapsed { "▸" } else { "▾" }), font.clone(), text);
	if running && tracing && info.is_some_and(|i| i["running"] == true) {
		let (sent, recv) = live.iter().fold((0.0, 0.0), |(s, r), f| (s + f["sentBps"].as_f64().unwrap_or(0.0), r + f["recvBps"].as_f64().unwrap_or(0.0)));
		p.text(pos2(head.right() - 8.0, head.center().y), Align2::RIGHT_CENTER, format!("↑ {}   ↓ {}", format::rate(sent), format::rate(recv)), font.clone(), theme::DIM);
	}
	if *collapsed {
		st.frozen = None;
		return out;
	}
	let mut y = head.bottom();
	if let Some(note) = info.and_then(|i| i["note"].as_str()) {
		p.text(pos2(rect.left() + 10.0, y + 9.0), Align2::LEFT_CENTER, note, FontId::proportional(11.5), theme::WARN);
		y += 20.0;
	}
	if live.is_empty() {
		return out;
	}
	// The rows, in a steady order while the pointer is over the list.
	let list = Rect::from_min_max(pos2(rect.left(), y), rect.max);
	let pointer_in = ui.rect_contains_pointer(list);
	let hot_ip = graph_hover.and_then(|sid| live.iter().find(|f| f["monitored"] == true && f["sessionId"].as_u64() == Some(sid as u64))).and_then(|f| f["ip"].as_str()).map(String::from);
	let rows: Vec<(Value, bool)> = if pointer_in {
		let (order, last) = st.frozen.get_or_insert_with(|| (live.iter().map(|f| f["ip"].as_str().unwrap_or("").to_string()).collect(), live.clone()));
		let mut rows: Vec<(Value, bool)> = order
			.iter()
			.map(|ip| match live.iter().find(|f| f["ip"] == ip.as_str()) {
				Some(f) => (f.clone(), false),
				None => (last.iter().find(|f| f["ip"] == ip.as_str()).cloned().unwrap_or_default(), true),
			})
			.collect();
		for f in &live {
			if !order.iter().any(|ip| f["ip"] == ip.as_str()) {
				rows.push((f.clone(), false));
			}
		}
		rows
	} else {
		st.frozen = None;
		let mut rows: Vec<(Value, bool)> = live.iter().map(|f| (f.clone(), false)).collect();
		if let Some(hot) = &hot_ip {
			if let Some(i) = rows.iter().position(|(f, _)| f["ip"] == hot.as_str()) {
				let r = rows.remove(i);
				rows.insert(0, r);
			}
		}
		rows
	};
	// Columns: host, protocol, sent, received, monitoring, live.
	let w = rect.width();
	let cols = [rect.left() + 10.0, rect.left() + w * 0.38, rect.left() + w * 0.58, rect.left() + w * 0.68, rect.left() + w * 0.72, rect.right() - 26.0];
	let small = FontId::proportional(11.5);
	let head_y = y + ROW_H / 2.0;
	for (x, t, right) in [(cols[0], "Remote host", false), (cols[1], "Protocol", false), (cols[3] - 6.0, "Sent", true), (cols[4] + 40.0, "Received", true), (cols[4] + 52.0, "Monitoring", false)] {
		p.text(pos2(x, head_y), if right { Align2::RIGHT_CENTER } else { Align2::LEFT_CENTER }, t, small.clone(), theme::DIM);
	}
	p.text(pos2(cols[5] + 6.0, head_y), Align2::CENTER_CENTER, "Live", small.clone(), theme::DIM);
	y += ROW_H;
	let clip = p.with_clip_rect(Rect::from_min_max(pos2(rect.left(), y), rect.max));
	let mut tip: Option<(Value, bool, Rect)> = None;
	let shown = rows.len();
	for (f, gone) in &rows {
		if y > rect.bottom() {
			break;
		}
		let r = Rect::from_min_size(pos2(rect.left(), y), vec2(w, ROW_H));
		let ip = f["ip"].as_str().unwrap_or("");
		let monitored = f["monitored"] == true && !gone;
		let hovered = ui.rect_contains_pointer(r) && r.bottom() <= rect.bottom() + ROW_H;
		if hovered || hot_ip.as_deref() == Some(ip) {
			clip.rect_filled(r, 0.0, Color32::from_rgb(0x22, 0x22, 0x34));
		}
		let color = if monitored { theme::TEXT } else { Color32::from_gray(120) };
		let cy = r.center().y;
		let host = f["host"].as_str().unwrap_or("");
		let label = if host.is_empty() { ip.to_string() } else { format!("{host}  {ip}") };
		clip.with_clip_rect(Rect::from_min_max(pos2(cols[0], r.top()), pos2(cols[1] - 8.0, r.bottom()))).text(pos2(cols[0], cy), Align2::LEFT_CENTER, label, small.clone(), color);
		clip.text(pos2(cols[1], cy), Align2::LEFT_CENTER, protocol(f), small.clone(), color);
		if tracing && !gone {
			clip.text(pos2(cols[3] - 6.0, cy), Align2::RIGHT_CENTER, format::rate(f["sentBps"].as_f64().unwrap_or(0.0)), small.clone(), color);
			clip.text(pos2(cols[4] + 40.0, cy), Align2::RIGHT_CENTER, format::rate(f["recvBps"].as_f64().unwrap_or(0.0)), small.clone(), color);
		}
		clip.with_clip_rect(Rect::from_min_max(pos2(cols[4] + 52.0, r.top()), pos2(cols[5] - 8.0, r.bottom()))).text(pos2(cols[4] + 52.0, cy), Align2::LEFT_CENTER, state(f, *gone, cfg), small.clone(), if monitored { theme::OK } else { color });
		// The lamp: the recent health of the pings to the host, as in the live strip.
		let lamp = Rect::from_center_size(pos2(cols[5] + 6.0, cy), vec2(12.0, 12.0));
		let sid = f["sessionId"].as_u64().map(|s| s as u32).filter(|_| monitored);
		match sid.and_then(|sid| data.sessions.get(&sid)) {
			None => {
				clip.rect_stroke(lamp, 2.0, Stroke::new(1.0, Color32::from_gray(80)), egui::StrokeKind::Inside);
			}
			Some(s) => {
				let ttl = if s.meta.mode == "trace" { if s.meta.dest_ttl > 0 { s.meta.dest_ttl } else { s.replied_ttls.iter().copied().max().unwrap_or(0) } } else { 0 };
				let (c, lost) = super::graph::lamp(s.recent_health(ttl, now), cfg);
				let red = if lost > 0.0 { (lost * 12.0).max(2.4).min(12.0) } else { 0.0 };
				clip.rect_filled(lamp, 2.0, c);
				if red > 0.0 {
					clip.rect_filled(Rect::from_min_size(lamp.min, vec2(12.0, red)), 2.0, super::graph::bars::c::LOST);
				}
			}
		}
		if hovered {
			out.hovered_session = sid;
			tip = Some((f.clone(), *gone, r));
		}
		y += ROW_H;
	}
	let total = info.and_then(|i| i["total"].as_u64()).unwrap_or(0) as usize;
	if total > live.len() && y < rect.bottom() {
		clip.text(pos2(cols[0], y + ROW_H / 2.0), Align2::LEFT_CENTER, format!("and {} more", total - live.len()), small.clone(), theme::DIM);
	}
	let _ = shown;
	// The lamps follow the pings.
	ui.ctx().request_repaint_after(Duration::from_millis(500));
	if let Some((f, gone, r)) = tip {
		let ip = f["ip"].as_str().unwrap_or("").to_string();
		let history = model.flow_history.get(&cfg.guid).and_then(|m| m.get(&ip));
		egui::Tooltip::always_open(ui.ctx().clone(), ui.layer_id(), ui.scope_id().with(("flow-tip", &ip)), egui::PopupAnchor::Position(pos2(r.left() + 30.0, r.top() - 6.0))).show(|ui| {
			let host = f["host"].as_str().unwrap_or("");
			ui.label(egui::RichText::new(if host.is_empty() { ip.clone() } else { format!("{host} ({ip})") }).strong());
			ui.label(egui::RichText::new(if gone { "No longer among the program's hosts".to_string() } else { state(&f, false, cfg) }).small().color(theme::DIM));
			if !tracing {
				ui.label(egui::RichText::new("Traffic is not measured (see the note above).").small().color(theme::DIM));
				return;
			}
			let Some(h) = history.filter(|h| h.len() >= 2) else {
				ui.label(egui::RichText::new("Collecting traffic figures…").small().color(theme::DIM));
				return;
			};
			let (rect, _) = ui.allocate_exact_size(vec2(CHART_W, CHART_H), Sense::hover());
			let p = ui.painter();
			let newest = h.back().unwrap().0;
			let max = h.iter().fold(1.0f64, |m, x| m.max(x.1).max(x.2));
			p.hline(rect.x_range(), rect.top() + 4.0, Stroke::new(1.0, Color32::from_gray(50)));
			p.hline(rect.x_range(), rect.bottom() - 0.5, Stroke::new(1.0, Color32::from_gray(50)));
			let pt = |t: Instant, v: f64| {
				let age = newest.duration_since(t).as_secs_f32() / CHART_SPAN.as_secs_f32();
				pos2(rect.left() + CHART_W * (1.0 - age), rect.bottom() - 1.0 - (CHART_H - 5.0) * (v / max) as f32)
			};
			let recv: Vec<_> = h.iter().map(|x| pt(x.0, x.2)).collect();
			let sent: Vec<_> = h.iter().map(|x| pt(x.0, x.1)).collect();
			p.add(egui::Shape::line(recv, Stroke::new(1.5, Color32::from_rgb(0x5a, 0x9c, 0xff))));
			p.add(egui::Shape::line(sent, Stroke::new(1.5, Color32::from_rgb(0xff, 0xa0, 0x40))));
			ui.horizontal(|ui| {
				ui.label(egui::RichText::new("60 s ago").small().color(theme::DIM));
				ui.label(egui::RichText::new(format!("peak {}", format::rate(max))).small().color(theme::DIM));
				ui.label(egui::RichText::new("now").small().color(theme::DIM));
			});
			ui.horizontal(|ui| {
				ui.label(egui::RichText::new(format!("↑ Sent {}", format::rate(f["sentBps"].as_f64().unwrap_or(0.0)))).color(Color32::from_rgb(0xff, 0xa0, 0x40)));
				ui.label(egui::RichText::new(format!("↓ Received {}", format::rate(f["recvBps"].as_f64().unwrap_or(0.0)))).color(Color32::from_rgb(0x5a, 0x9c, 0xff)));
			});
		});
	}
	out
}

fn protocol(f: &Value) -> String {
	let kinds = [if f["tcp"] == true { "TCP" } else { "" }, if f["udp"] == true { "UDP" } else { "" }].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join("+");
	let ports: Vec<String> = f["ports"].as_array().map(|a| a.iter().map(|p| p.to_string()).collect()).unwrap_or_default();
	if ports.is_empty() {
		kinds
	} else {
		format!("{kinds} {}{}", ports.iter().take(3).cloned().collect::<Vec<_>>().join(", "), if ports.len() > 3 { ", …" } else { "" })
	}
}

fn state(f: &Value, gone: bool, cfg: &Config) -> String {
	if gone {
		return "No longer listed".into();
	}
	let idle_ms = f["idleMs"].as_f64();
	let tcp = f["tcpConnections"].as_u64().unwrap_or(0);
	let idle = match idle_ms {
		Some(ms) if ms >= 5000.0 && tcp == 0 => format!(", idle {}", format::span(ms)),
		_ => String::new(),
	};
	if f["monitored"] == true {
		return format!("{}{idle}", if cfg.do_trace_route { "Tracing route" } else { "Pinging" });
	}
	if tcp > 0 || idle_ms.is_some_and(|ms| ms < 20000.0) {
		return "Not monitored (limit reached)".into();
	}
	format!("Not in use{idle}")
}
