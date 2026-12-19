//! The graph's context menu (right-click on a row): copy the address or host name of what is there, or a summary of the
//! column clicked as plain text, or open a new configuration that monitors that host on its own (issue 88).

use super::render::{CellInfo, Renderer, Row};
use crate::gui::data::{ADDR_NONE, DataStore, Session};
use crate::gui::format;
use crate::gui::model::Config;
use crate::gui::theme::{self, Icon, MenuIcon};
use eframe::egui::{self, Color32, RichText};

/// What the menu acts on: the row and column right-clicked, as they were then (the menu keeps them while the data
/// beneath changes).
pub struct MenuTarget {
	/// The menu's heading: the host, or the hop.
	pub title: String,
	/// Below the heading: the address and name answering there.
	pub subtitle: String,
	/// What can be copied: (what it is, the text).
	pub copies: Vec<(&'static str, String)>,
	/// Everything the tooltip says, and where the row belongs, as lines of plain text.
	pub summary: String,
	/// A new configuration that monitors this host, for the editor (None where nothing answers to monitor).
	pub monitor: Option<Config>,
}

/// The host in a session's slot at a time, as the configuration names it (a host name or address; a program's host's
/// address).
fn host_entry(s: &Session, t: f64) -> String {
	match s.meta.occupant_at(t) {
		Some(o) if !o.display_name.is_empty() => o.display_name.clone(),
		Some(o) if !o.key.is_empty() => o.key.clone(),
		_ if !s.meta.display_name.is_empty() => s.meta.display_name.clone(),
		_ => s.meta.target.clone(),
	}
}

/// Describes the cell at column `col` of `row` for the menu.  `cfg` is the configuration the graph shows (a default one
/// for a saved session whose configuration is gone).
pub fn target(r: &Renderer, row: &Row, col: i64, data: &DataStore, cfg: &Config, now: f64) -> Option<MenuTarget> {
	let info = r.cell_info(row, col, data)?;
	let s = data.sessions.get(&row.sid)?;
	let t = info.start_ms;
	// The address that answered in the column, else the one the row's label names.
	let addr_id = if info.addr_id != ADDR_NONE { info.addr_id } else { row.label_addr };
	let a = if info.unreached || info.collapsed { None } else { s.addresses.get(&addr_id) };
	let mut ip = a.map(|a| a.ip.clone()).filter(|ip| !ip.is_empty() && ip != "?");
	let entry = host_entry(s, t);
	if ip.is_none() && info.direct && !s.meta.target.is_empty() {
		ip = Some(s.meta.target.clone());
	}
	let same = |x: &str, y: &Option<String>| y.as_deref().is_some_and(|y| x.eq_ignore_ascii_case(y));
	// The host's name as configured: a host pinged directly, or the destination of a traced route.  A hop is known by
	// its address, and by its reverse DNS name.
	let named = Some(entry.clone()).filter(|e| (info.direct || info.is_destination) && !e.is_empty() && !same(e, &ip));
	let rdns = a.map(|a| a.host.clone()).filter(|h| !h.is_empty() && !same(h, &ip) && !named.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(h)));

	let mut copies = Vec::new();
	if let Some(ip) = &ip {
		copies.push(("address", ip.clone()));
	}
	if let Some(n) = &named {
		copies.push(("host name", n.clone()));
	}
	if let Some(h) = &rdns {
		copies.push((if named.is_some() { "reverse DNS name" } else { "host name" }, h.clone()));
	}

	let title = if info.direct {
		s.meta.name_at(t).to_string()
	} else if info.unreached {
		format!("Hop {} and beyond", info.ttl)
	} else {
		format!("Hop {}", info.ttl)
	};
	let subtitle = match (&ip, rdns.as_ref().or(named.as_ref())) {
		(Some(ip), Some(n)) => format!("{n} [{ip}]"),
		(Some(ip), None) => ip.clone(),
		_ if info.collapsed => "Does not answer pings".into(),
		_ => "No reply".into(),
	};

	MenuTarget {
		title,
		subtitle,
		summary: summary(r, row, &info, s, cfg, &entry, &ip, &named, &rdns, now),
		monitor: monitor(cfg, &info, s.meta.name_at(t), &entry, &ip, &named, &rdns),
		copies,
	}
	.into()
}

/// The summary copied: one "What: value" line each, in plain text that pastes cleanly anywhere.
#[allow(clippy::too_many_arguments)]
fn summary(r: &Renderer, row: &Row, info: &CellInfo, s: &Session, cfg: &Config, entry: &str, ip: &Option<String>, named: &Option<String>, rdns: &Option<String>, now: f64) -> String {
	let mut lines: Vec<String> = Vec::new();
	let mut line = |what: &str, value: String| lines.push(format!("{what}: {value}"));
	if !cfg.guid.is_empty() {
		line("Configuration", cfg.name());
	} else if !s.meta.display_name.is_empty() {
		line("Session", s.meta.display_name.clone());
	}
	if cfg.is_process() {
		line("Program", cfg.process_name.trim().to_string());
	}
	if info.direct {
		line("Host", entry.to_string());
		if let Some(ip) = ip.as_ref().filter(|ip| !ip.eq_ignore_ascii_case(entry)) {
			line("Address", ip.clone());
		}
		if let Some(h) = rdns {
			line("Reverse DNS", h.clone());
		}
	} else {
		// The traced route's destination, with the address it resolved to.
		let target_ip = s.meta.target.as_str();
		let dest = if !target_ip.is_empty() && !target_ip.eq_ignore_ascii_case(entry) { format!("{entry} ({target_ip})") } else { entry.to_string() };
		line("Route to", dest);
		let hop = if info.unreached {
			format!("{} and beyond (no reply: {} has not answered)", info.ttl, info.target)
		} else if info.is_destination {
			format!("{} (the destination)", info.ttl)
		} else if info.collapsed {
			format!("{} (does not answer pings)", info.ttl)
		} else {
			info.ttl.to_string()
		};
		line("Hop", hop);
		if let Some(ip) = ip {
			line("Address", ip.clone());
		}
		if let Some(n) = named.as_ref().filter(|_| info.is_destination) {
			line("Host name", n.clone());
		}
		if let Some(h) = rdns {
			line(if info.is_destination { "Reverse DNS" } else { "Host name" }, h.clone());
		}
	}
	// Dated in full (as if seen from 1970), since the text may be read on another day.
	line("Time", format::column_range(info.start_ms, info.end_ms, info.ms_per_col as f64, 0.0).replace("  (", " ("));
	line("Result", super::cell_result(info, ", ", " ms").0);
	if info.multi {
		line("Note", "Several addresses answered in this interval (load balancing)".into());
	}
	for e in &info.events {
		line("Event", e.clone());
	}
	if let Some(st) = stats_text(row) {
		let (start, end) = r.visible_range(now);
		let range = format::column_range(start, end, end - start, 0.0).replace("  (", ", ");
		line("In view", format!("{st} ({range}"));
	}
	lines.join("\n") + "\n"
}

/// The row's statistics over the time in view, every figure (whatever the graph's display options show).
fn stats_text(row: &Row) -> Option<String> {
	let st = &row.stats;
	if st.n == 0 {
		return None;
	}
	let mut parts = vec![format!("{} pings, {} loss", st.n, format::pct(st.lost as f64 / st.n as f64 * 100.0))];
	if let Some(l) = st.last {
		parts.push(format!("last {} ms", l.round()));
	}
	if st.succ > 0 {
		parts.push(format!("avg {} ms", (st.sum / st.succ as f64).round()));
		parts.push(format!("min {} ms", st.min));
		parts.push(format!("max {} ms", st.max));
	}
	if st.jitter_n > 0 {
		parts.push(format!("jitter {} ms", (st.jitter_sum / st.jitter_n as f64).round()));
	}
	Some(parts.join(", "))
}

/// A new configuration for the host in the cell, with the graph's configuration's other settings.  A hop of a traced
/// route is pinged directly (the route to it is already traced), by its address; a host of a program, or of a list, is
/// monitored as it was; the destination of a traced route by its configured name.  `slot_name`: the name the graph
/// gives the host in the cell's slot.
fn monitor(cfg: &Config, info: &CellInfo, slot_name: &str, entry: &str, ip: &Option<String>, named: &Option<String>, rdns: &Option<String>) -> Option<Config> {
	let program_host = cfg.is_process() && (info.direct || info.is_destination);
	let (host, name, trace) = if info.direct || program_host {
		let host = if entry.is_empty() { ip.clone()? } else { entry.to_string() };
		let name = if info.direct && !cfg.is_process() { slot_name.to_string() } else { rdns.clone().or(named.clone()).unwrap_or_else(|| host.clone()) };
		// A program's host keeps the program's traceroute setting; a host of a list was pinged directly.
		(host, name, program_host && cfg.do_trace_route)
	} else if info.is_destination && named.is_some() {
		(entry.to_string(), entry.to_string(), false)
	} else {
		let ip = ip.clone()?;
		(ip.clone(), rdns.clone().unwrap_or(ip), false)
	};
	let mut c = cfg.clone();
	c.guid.clear();
	c.display_name = name;
	c.hosts = vec![host];
	c.process_name.clear();
	c.do_trace_route = trace;
	Some(c)
}

/// The menu.  Returns a configuration to open in the editor, if that was chosen.
pub fn show(ui: &mut egui::Ui, m: &MenuTarget) -> Option<Config> {
	use theme::{menu_entry, menu_item, menu_separator};
	let mut out = None;
	theme::menu_width(ui);
	ui.spacing_mut().item_spacing.y = 0.0;
	ui.add_space(2.0);
	ui.horizontal(|ui| {
		ui.add_space(12.0);
		ui.vertical(|ui| {
			ui.label(RichText::new(&m.title).strong().color(Color32::from_rgb(0xf0, 0xf0, 0xf8)));
			ui.label(RichText::new(&m.subtitle).size(12.0).color(Color32::from_rgb(0x8f, 0x93, 0xaa)));
		});
	});
	menu_separator(ui);
	let copy = || MenuIcon::Shape(Icon::Copy, Color32::from_rgb(0xb8, 0xbc, 0xd8));
	for (what, text) in &m.copies {
		if menu_entry(ui, true, copy(), &format!("Copy {what}"), None, Some(text)).clicked() {
			ui.ctx().copy_text(text.clone());
			ui.close();
		}
	}
	if menu_item(ui, true, copy(), "Copy summary").on_hover_text(&m.summary).clicked() {
		ui.ctx().copy_text(m.summary.clone());
		ui.close();
	}
	if let Some(c) = &m.monitor {
		menu_separator(ui);
		let host = c.hosts.first().map_or("", String::as_str);
		let what = if c.do_trace_route { "Trace the route to" } else { "Monitor" };
		if menu_item(ui, true, MenuIcon::Shape(Icon::Plus, Color32::from_rgb(0x8f, 0xe0, 0x8f)), &format!("{what} {host} on its own…"))
			.on_hover_text("Opens a new configuration for this host, with this one's settings, ready to save")
			.clicked()
		{
			out = Some(c.clone());
			ui.close();
		}
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn cell(ttl: u8, direct: bool, is_destination: bool) -> CellInfo {
		CellInfo {
			ttl,
			direct,
			unreached: false,
			collapsed: false,
			session_name: String::new(),
			target: String::new(),
			start_ms: 0.0,
			end_ms: 1000.0,
			ms_per_col: 1000,
			n: 1,
			lost: 0,
			min: Some(10.0),
			max: Some(10.0),
			avg: Some(10.0),
			address: None,
			host: String::new(),
			addr_id: ADDR_NONE,
			multi: false,
			is_destination,
			pending: false,
			outside: false,
			events: Vec::new(),
		}
	}

	fn some(s: &str) -> Option<String> {
		Some(s.to_string())
	}

	fn traced(host: &str) -> Config {
		Config { guid: "g".into(), display_name: "Route".into(), hosts: vec![host.into()], ping_interval_ms: 500, worse_threshold: 321, ..Config::default() }
	}

	#[test]
	fn a_hop_is_pinged_directly_by_its_address() {
		let cfg = traced("google.com");
		let c = monitor(&cfg, &cell(5, false, false), "google.com", "google.com", &some("72.14.233.105"), &None, &some("abc.1e100.net")).unwrap();
		assert_eq!(c.hosts, vec!["72.14.233.105"]);
		assert_eq!(c.display_name, "abc.1e100.net");
		assert!(!c.do_trace_route);
		assert!(c.guid.is_empty());
		// The other settings are the graph's configuration's.
		assert_eq!((c.ping_interval_ms, c.worse_threshold), (500, 321));
		// Without a reverse DNS name, it is named by its address.
		let c = monitor(&cfg, &cell(5, false, false), "google.com", "google.com", &some("10.0.0.1"), &None, &None).unwrap();
		assert_eq!(c.display_name, "10.0.0.1");
		// Nothing answered there: nothing to monitor.
		assert!(monitor(&cfg, &cell(5, false, false), "google.com", "google.com", &None, &None, &None).is_none());
	}

	#[test]
	fn the_destination_of_a_route_is_monitored_by_its_name() {
		let cfg = traced("google.com");
		let c = monitor(&cfg, &cell(11, false, true), "google.com", "google.com", &some("142.250.72.14"), &some("google.com"), &None).unwrap();
		assert_eq!(c.hosts, vec!["google.com"]);
		assert!(!c.do_trace_route);
	}

	#[test]
	fn a_host_of_a_list_is_monitored_as_it_was() {
		let mut cfg = traced("a");
		cfg.hosts = vec!["8.8.8.8".into(), "dns.example".into()];
		let c = monitor(&cfg, &cell(1, true, true), "Example DNS", "dns.example", &some("192.0.2.1"), &some("dns.example"), &None).unwrap();
		assert_eq!(c.hosts, vec!["dns.example"]);
		assert_eq!(c.display_name, "Example DNS");
		// Several hosts are pinged directly, whatever the traceroute box says.
		assert!(!c.do_trace_route);
	}

	#[test]
	fn a_host_of_a_program_keeps_the_traceroute_setting() {
		let mut cfg = traced("");
		cfg.hosts.clear();
		cfg.process_name = "Game.exe".into();
		cfg.do_trace_route = true;
		// The program's host is the destination of its traced route.
		let c = monitor(&cfg, &cell(9, false, true), "203.0.113.7", "203.0.113.7", &some("203.0.113.7"), &None, &some("game.example")).unwrap();
		assert_eq!(c.hosts, vec!["203.0.113.7"]);
		assert_eq!(c.display_name, "game.example");
		assert!(c.do_trace_route);
		assert!(c.process_name.is_empty());
		// A hop on the way to it is pinged directly.
		let c = monitor(&cfg, &cell(3, false, false), "203.0.113.7", "203.0.113.7", &some("10.1.1.1"), &None, &None).unwrap();
		assert_eq!(c.hosts, vec!["10.1.1.1"]);
		assert!(!c.do_trace_route);
		// Pinged directly (the program's traceroute setting off).
		cfg.do_trace_route = false;
		let c = monitor(&cfg, &cell(1, true, false), "203.0.113.7", "203.0.113.7", &some("203.0.113.7"), &None, &None).unwrap();
		assert_eq!(c.hosts, vec!["203.0.113.7"]);
		assert!(!c.do_trace_route);
	}
}
