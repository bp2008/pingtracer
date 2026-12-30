//! The dialogs only PingTracer's own window has: the web interface and background service (ServerDialog.vue) and the
//! startup shortcuts (StartupDialog.vue).
//!
//! Installing the service or changing a shortcut can take a while (a UAC prompt waits for the user), so those run on a
//! thread of their own ([`Job`]) and the dialog shows "Working…" until the answer comes; the window never freezes.

use super::conn::Connection;
use super::model::Model;
use super::dialogs::{Part, dialog_btn};
use super::theme::{self, Tone};
use crate::host::{self, Host};
use crate::window_args::{self, HostArg};
use eframe::egui::{self, Color32, RichText, vec2};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Work on another thread; `result()` gives its answer once.
struct Job<T> {
	slot: Arc<Mutex<Option<T>>>,
}

impl<T: Send + 'static> Job<T> {
	fn spawn(ctx: &egui::Context, work: impl FnOnce() -> T + Send + 'static) -> Job<T> {
		let slot = Arc::new(Mutex::new(None));
		let (s, ctx) = (Arc::clone(&slot), ctx.clone());
		std::thread::spawn(move || {
			let r = work();
			*host::lock(&s) = Some(r);
			ctx.request_repaint();
		});
		Job { slot }
	}

	fn result(&self) -> Option<T> {
		host::lock(&self.slot).take()
	}
}

// ----- The web interface and the background service -----

pub struct ServerDialog {
	port_input: String,
	shown_port: u64,
	choosing_access: Option<Vec<String>>,
	access_error: String,
	/// Asking whether to close with a port typed but not applied, or network access chosen but not saved.
	confirm_discard: bool,
	busy: Option<(String, Job<Result<String, String>>)>,
	error: String,
	copied: Option<Instant>,
	status: Value,
	status_at: Instant,
}

impl ServerDialog {
	pub fn new(host: &Host) -> ServerDialog {
		ServerDialog {
			port_input: String::new(),
			shown_port: 0,
			choosing_access: None,
			access_error: String::new(),
			confirm_discard: false,
			busy: None,
			error: String::new(),
			copied: None,
			status: host.desktop_status(),
			status_at: Instant::now(),
		}
	}

	/// Shows the dialog; false once it is closed.  `parent`: the window's handle, for the UAC prompt.
	pub fn show(&mut self, ctx: &egui::Context, model: &mut Model, conn: &Connection, host: &Arc<Host>, parent: isize) -> bool {
		if self.status_at.elapsed() > Duration::from_secs(2) && self.busy.is_none() {
			self.status = host.desktop_status();
			self.status_at = Instant::now();
		}
		if let Some((_, job)) = &self.busy {
			if let Some(r) = job.result() {
				self.busy = None;
				match r.as_deref() {
					Ok("cancelled") => self.error = "Administrator rights were not granted, so nothing was changed.".into(),
					Ok("failed") => self.error = "The change failed; see the message that was shown.".into(),
					Ok(_) => {}
					Err(e) => self.error = e.to_string(),
				}
				self.status = host.desktop_status();
			}
			ctx.request_repaint_after(Duration::from_millis(250));
		}
		let web = model.web_server.clone();
		if let Some(p) = web.as_ref().and_then(|w| w["port"].as_u64()).filter(|p| *p != 0) {
			let typed = self.port_input.trim().parse::<u64>().ok();
			if self.port_input.is_empty() || typed == Some(self.shown_port) || typed == Some(0) {
				self.port_input = p.to_string();
			}
			self.shown_port = p;
		}
		if self.choosing_access.is_some() {
			return self.show_access(ctx, model, conn);
		}
		let mut keep = true;
		let close = super::dialogs::modal(ctx, "Web interface and background service", 600.0, |ui, part| {
			if part == Part::Footer {
				if !self.error.is_empty() {
					ui.add(egui::Label::new(RichText::new(&self.error).color(theme::ERROR)).wrap());
				}
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("Close")).clicked() {
						keep = false;
					}
				});
				return;
			}
			let st = &self.status;
			let client = st["mode"] == "client";
			let browser = "Any browser on this computer can also show it at this address:";
			let intro = if client {
				if model.headless {
					format!("The PingTracer background service monitors; this window shows its graphs. {browser}")
				} else {
					format!("Another PingTracer window monitors; this window shows its graphs, and takes over if that window closes. {browser}")
				}
			} else {
				format!("This window monitors while it is open; other PingTracer windows show its graphs, and one of them takes over if it closes. {browser}")
			};
			ui.add(egui::Label::new(intro).wrap());
			let url = web.as_ref().and_then(|w| w["url"].as_str()).unwrap_or("").to_string();
			ui.horizontal(|ui| {
				let mut u = url.clone();
				ui.add_sized(vec2(ui.available_width() - 190.0, 22.0), egui::TextEdit::singleline(&mut u).hint_text("Not listening on an address this computer can open"));
				let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
				if ui.add_enabled(!url.is_empty(), dialog_btn(if copied { "Copied!" } else { "Copy" })).clicked() {
					ui.ctx().copy_text(url.clone());
					self.copied = Some(Instant::now());
					ui.ctx().request_repaint_after(Duration::from_millis(1600));
				}
				if ui.add_enabled(!url.is_empty(), dialog_btn("Open in browser").tone(Tone::Primary)).clicked() {
					if let Err(e) = host::open_url(&url) {
						self.error = e;
					}
				}
			});
			let (color, text) = web_status(web.as_ref());
			ui.label(RichText::new(format!("● {text}")).color(color));
			ui.add_space(6.0);
			egui::Grid::new("server-grid").num_columns(2).spacing(vec2(12.0, 8.0)).show(ui, |ui| {
				ui.label(RichText::new("Port").color(theme::LABEL));
				ui.horizontal(|ui| {
					let r = ui.add_enabled(web.is_some(), egui::TextEdit::singleline(&mut self.port_input).desired_width(70.0));
					let p = self.port_input.trim().parse::<u64>().ok().filter(|p| *p <= 65535);
					let current = web.as_ref().and_then(|w| w["port"].as_u64());
					let can = web.is_some() && p.is_some_and(|p| Some(p) != current || p == 0);
					if (ui.add_enabled(can, dialog_btn("Apply")).clicked() || (can && r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)))) && let Some(p) = p {
						model.set_web_server(conn, json!({ "port": p }));
						if p == 0 {
							self.shown_port = 0;
						}
					}
					ui.label(RichText::new("0 picks a free port.").size(11.0).color(theme::HELP));
				});
				ui.end_row();
				ui.label(RichText::new("Network access").color(theme::LABEL));
				ui.horizontal(|ui| {
					ui.label(web.as_ref().and_then(|w| w["access"].as_str()).unwrap_or("—"));
					if ui.add_enabled(web.is_some(), dialog_btn("Change…")).clicked() {
						model.net_interfaces = None;
						conn.send(json!({ "action": "listNetInterfaces" }));
						self.choosing_access = Some(Vec::new());
						self.access_error.clear();
					}
				});
				ui.end_row();
			});
			ui.add_space(8.0);
			ui.label(RichText::new("Background service").strong().size(14.0).color(Color32::WHITE));
			let svc = &st["service"];
			let state = svc["state"].as_str().unwrap_or("");
			let (supported, ours) = (svc["supported"] == true, svc["ours"] == true);
			let running = matches!(state, "running" | "starting");
			let mut command: Option<(&str, &str)> = None;
			ui.horizontal(|ui| {
				ui.label(RichText::new("State").color(theme::LABEL));
				let text = if let Some((t, _)) = &self.busy {
					t.clone()
				} else if !supported {
					"Not supported on this platform yet".into()
				} else if state != "notInstalled" && !ours {
					format!("Installed for another data folder: {}", svc["dataFolder"].as_str().unwrap_or("unknown"))
				} else {
					match state {
						"running" => "Running",
						"starting" => "Starting…",
						"stopping" => "Stopping…",
						"stopped" => "Stopped",
						"notInstalled" => "Not installed",
						s => s,
					}
					.to_string()
				};
				let color = if ours && state == "running" { theme::OK } else if ours && state == "stopped" { theme::ERROR } else { theme::TEXT };
				ui.label(RichText::new(text).color(color));
				let idle = self.busy.is_none();
				if supported && ours {
					if running {
						if ui.add_enabled(idle, dialog_btn("Stop")).on_hover_text("Stop the service, for example to replace PingTracer.exe with a new version. Graphs are not recorded while it is stopped.").clicked() {
							command = Some(("stop", "Stopping…"));
						}
					} else if ui.add_enabled(idle && state != "stopping", dialog_btn("Start")).clicked() {
						command = Some(("start", "Starting…"));
					}
					if ui.add_enabled(idle, dialog_btn("Uninstall…")).clicked() {
						command = Some(("uninstall", "Uninstalling…"));
					}
				} else if supported && state == "notInstalled" && svc["portable"] != true && ui.add_enabled(idle, dialog_btn("Install…")).on_hover_text("Run PingTracer as a Windows service, so it keeps monitoring when nobody is signed in and starts with the computer.").clicked() {
					command = Some(("install", "Installing…"));
				}
			});
			let help = if supported && state == "notInstalled" && svc["portable"] == true {
				Some("The portable version cannot be a Windows service. To monitor when nobody is signed in, install PingTracer with its installer.".to_string())
			} else if supported && state == "notInstalled" {
				Some("Install PingTracer as a Windows service to keep monitoring when no PingTracer window is open and when nobody is signed in, from the moment the computer starts. PingTracer windows then show the service's graphs, just as now.".to_string())
			} else if ours {
				let now = if client && model.headless {
					"The service monitors now."
				} else if running {
					"The service takes over monitoring when the PingTracer windows are closed."
				} else {
					"While the service is stopped, PingTracer monitors only while a window is open."
				};
				Some(format!("{now} The service starts with the computer and restarts by itself if it fails. Stop it to replace PingTracer.exe with a new version, then start it again."))
			} else {
				None
			};
			if let Some(h) = help {
				ui.add(egui::Label::new(RichText::new(h).size(11.0).color(theme::HELP)).wrap());
			}
			if ours && svc["exeMatches"] == true && svc["oldAccount"] == true {
				egui::Frame::new().fill(Color32::from_rgb(0x2a, 0x24, 0x10)).inner_margin(8).corner_radius(4).show(ui, |ui| {
					ui.add(egui::Label::new("An earlier version installed the service with full rights to this computer, which it does not need. Updating it gives it an account of its own, with few rights.").wrap());
					if ui.add_enabled(self.busy.is_none(), dialog_btn("Update the service…")).clicked() {
						command = Some(("migrate", "Updating…"));
					}
				});
			}
			if ours && svc["exeMatches"] == false && svc["exe"].is_string() && svc["portable"] != true {
				egui::Frame::new().fill(Color32::from_rgb(0x2a, 0x24, 0x10)).inner_margin(8).corner_radius(4).show(ui, |ui| {
					ui.label("The service runs a different copy of PingTracer:");
					ui.monospace(svc["exe"].as_str().unwrap_or(""));
					ui.label("This window is:");
					ui.monospace(st["exe"].as_str().unwrap_or(""));
					if ui.add_enabled(self.busy.is_none(), dialog_btn("Use this copy for the service…")).clicked() {
						command = Some(("migrate", "Switching…"));
					}
				});
			}
			if let Some((c, text)) = command {
				self.error.clear();
				let (h, c2) = (Arc::clone(host), c.to_string());
				self.busy = Some((text.to_string(), Job::spawn(ui.ctx(), move || h.service_command(&c2, parent))));
			}
			ui.add_space(8.0);
			ui.label(RichText::new("Data folder").strong().size(14.0).color(Color32::WHITE));
			ui.horizontal(|ui| {
				ui.label(RichText::new(st["dataFolder"].as_str().unwrap_or("")).monospace()).on_hover_text("Settings, configurations, graph data and logs");
				if ui.add(dialog_btn("Open data folder")).clicked() {
					if let Err(e) = host.open_data_folder() {
						self.error = e;
					}
				}
			});
		});
		// A port typed but not applied.
		let typed = self.port_input.trim().parse::<u64>().ok();
		let unsaved = web.is_some() && !self.port_input.trim().is_empty() && typed != web.as_ref().and_then(|w| w["port"].as_u64());
		if close && !unsaved {
			return false;
		}
		if super::dialogs::ask_discard(ctx, close, &mut self.confirm_discard, "Close without applying the port you typed?") {
			return false;
		}
		keep
	}

	fn show_access(&mut self, ctx: &egui::Context, model: &mut Model, conn: &Connection) -> bool {
		let items: Vec<Value> = model.net_interfaces.as_ref().and_then(|v| v.as_array()).cloned().unwrap_or_default();
		let choice = self.choosing_access.as_mut().unwrap();
		if choice.is_empty() && !items.is_empty() {
			choice.extend(items.iter().filter(|i| i["chosen"] == true).filter_map(|i| i["entry"].as_str().map(String::from)));
		}
		let mut done: Option<bool> = None;
		let close = super::dialogs::modal(ctx, "Web interface network access", 560.0, |ui, part| {
			if part == Part::Footer {
				if !self.access_error.is_empty() {
					ui.add(egui::Label::new(RichText::new(&self.access_error).color(theme::ERROR)).wrap());
				}
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("OK").tone(Tone::Primary)).clicked() {
						done = Some(true);
					}
					if ui.add(dialog_btn("Cancel")).clicked() {
						done = Some(false);
					}
				});
				return;
			}
			ui.label("Choose where the web interface accepts connections:");
			if model.net_interfaces.is_none() {
				ui.label(RichText::new("Listing the network interfaces…").color(theme::DIM));
			}
			for i in &items {
				let entry = i["entry"].as_str().unwrap_or("").to_string();
				let mut on = choice.contains(&entry);
				if theme::check(ui, &mut on, i["text"].as_str().unwrap_or(&entry)).changed() {
					if on {
						choice.push(entry);
					} else {
						choice.retain(|e| *e != entry);
					}
				}
			}
			ui.add_space(6.0);
			ui.add(egui::Label::new(RichText::new("The web interface has no password. Anyone who can connect to it can view your graphs and change or delete PingTracer's configurations, so only allow access from networks you trust. Windows Firewall may ask, or may need to be configured, before other computers can connect.").color(theme::WARN)).wrap());
		});
		match done {
			Some(true) if choice.is_empty() => self.access_error = "Choose at least one. \"This computer\" is the safest choice.".into(),
			Some(true) => {
				model.set_web_server(conn, json!({ "interfaces": choice.clone() }));
				self.choosing_access = None;
			}
			Some(false) => self.choosing_access = None,
			None => {
				let mut saved: Vec<String> = items.iter().filter(|i| i["chosen"] == true).filter_map(|i| i["entry"].as_str().map(String::from)).collect();
				let mut now = choice.clone();
				saved.sort();
				now.sort();
				let unsaved = !items.is_empty() && now != saved;
				if (close && !unsaved) || super::dialogs::ask_discard(ctx, close, &mut self.confirm_discard, "Discard your changes to the network access?") {
					self.choosing_access = None;
				}
			}
		}
		true
	}
}

/// The web server's state in words, and its color.
fn web_status(w: Option<&Value>) -> (Color32, String) {
	let Some(w) = w else { return (theme::DIM, "Not connected to PingTracer.".into()) };
	let ls = w["listeners"].as_array().cloned().unwrap_or_default();
	if ls.is_empty() {
		return (theme::ERROR, "Not listening: none of the chosen network interfaces has an address. Change the network access.".into());
	}
	if w["port"] == 0 {
		return (theme::DIM, "Choosing a port…".into());
	}
	let join = |a: &[String]| match a.len() {
		0 | 1 => a.join(""),
		n => format!("{} and {}", a[..n - 1].join(", "), a[n - 1]),
	};
	let ep = |l: &Value| l["endpoint"].as_str().unwrap_or("").to_string();
	let listening: Vec<String> = ls.iter().filter(|l| l["listening"] == true).map(ep).collect();
	let mut by_reason: Vec<(String, Vec<String>)> = Vec::new();
	for f in ls.iter().filter(|l| l["listening"] != true && l["error"].is_string()) {
		let reason = f["error"].as_str().unwrap_or("").to_string();
		match by_reason.iter_mut().find(|(r, _)| *r == reason) {
			Some((_, eps)) => eps.push(ep(f)),
			None => by_reason.push((reason, vec![ep(f)])),
		}
	}
	let failures = by_reason.iter().map(|(r, eps)| format!("{}: {r}", join(eps))).collect::<Vec<_>>().join("; ");
	if listening.len() == ls.len() {
		(theme::OK, format!("Listening on {}", join(&listening)))
	} else if !listening.is_empty() {
		(theme::WARN, format!("Listening on {}{}", join(&listening), if failures.is_empty() { String::new() } else { format!(", but not on {failures}") }))
	} else if !by_reason.is_empty() {
		(theme::ERROR, format!("Not listening on {failures}. Retrying; choose another port if this continues."))
	} else {
		(theme::DIM, "Starting…".into())
	}
}

// ----- Startup shortcuts -----

/// What the window shows, for its command line: (layout as layout.js describes it, the configurations in pane order).
pub struct Shown {
	pub layout: Option<Value>,
	pub guids: Vec<String>,
	pub overview: bool,
	pub graphs_only: bool,
}

pub struct StartupDialog {
	with_location: bool,
	graphs_only: bool,
	start: bool,
	name: String,
	list: Option<Value>,
	listing: Option<Job<Result<Value, String>>>,
	busy: Option<Job<Result<Option<String>, String>>>,
	fresh: String,
	error: String,
	copied: Option<Instant>,
	confirm_replace: Option<(String, String, String)>,
	/// The shortcut name last added, and whether closing with a different one typed is being asked about.
	added_name: String,
	confirm_discard: bool,
}

impl StartupDialog {
	pub fn new(ctx: &egui::Context, shown: &Shown, model: &Model) -> StartupDialog {
		let start = !shown.guids.is_empty() && shown.guids.iter().all(|g| model.status_of(g).is_running);
		let mut d = StartupDialog {
			with_location: true,
			graphs_only: shown.graphs_only,
			start,
			name: String::new(),
			list: None,
			listing: None,
			busy: None,
			fresh: String::new(),
			error: String::new(),
			copied: None,
			confirm_replace: None,
			added_name: String::new(),
			confirm_discard: false,
		};
		d.refresh(ctx);
		d
	}

	fn refresh(&mut self, ctx: &egui::Context) {
		self.listing = Some(Job::spawn(ctx, host::startup_list));
	}

	/// Shows the dialog; false once it is closed.
	pub fn show(&mut self, ctx: &egui::Context, model: &Model, host: &Arc<Host>, shown: &Shown) -> bool {
		if let Some(j) = &self.listing {
			if let Some(r) = j.result() {
				self.listing = None;
				match r {
					Ok(v) => self.list = Some(v),
					Err(e) => {
						self.list = Some(json!({ "entries": [] }));
						self.error = e;
					}
				}
			}
		}
		if let Some(j) = &self.busy {
			if let Some(r) = j.result() {
				self.busy = None;
				match r {
					Ok(Some(f)) => self.fresh = f,
					Ok(None) => {}
					Err(e) => self.error = e,
				}
				self.refresh(ctx);
			}
		}
		// The window may move while this is open: the command line follows (once a second is enough).
		ctx.request_repaint_after(Duration::from_secs(1));
		let configs: Vec<_> = shown.guids.iter().filter_map(|g| model.config(g)).collect();
		let hosts: Vec<HostArg> = configs.iter().map(|c| HostArg { name: c.name(), prefer_ipv4: Some(c.prefer_ipv4), trace_route: Some(c.do_trace_route) }).collect();
		let layout = shown.layout.as_ref().and_then(|l| window_args::layout_from_json(l, hosts.len(), 0));
		let n = hosts.len();
		let (args, _, _) = host.window_command_line(hosts, layout, self.start && n > 0, self.graphs_only, self.with_location);
		let default_name = if configs.is_empty() { "PingTracer".to_string() } else { format!("PingTracer - {}", configs.iter().map(|c| c.name()).collect::<Vec<_>>().join(", ")) };
		let mut keep = true;
		let mut act: Option<Box<dyn FnOnce() -> Result<Option<String>, String> + Send>> = None;
		let close = super::dialogs::modal(ctx, "Open PingTracer when you sign in", 680.0, |ui, part| {
			if part == Part::Footer {
				ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
					if ui.add(dialog_btn("Close")).clicked() {
						keep = false;
					}
				});
				return;
			}
			ui.add(egui::Label::new("A startup shortcut opens a PingTracer window like this one each time you sign in: the same configurations, panes, position and size. For several windows, add a shortcut from each.").wrap());
			ui.add_space(4.0);
			ui.label(RichText::new("This window").strong().size(14.0).color(Color32::WHITE));
			ui.horizontal(|ui| {
				theme::check(ui, &mut self.with_location, "Position and size");
				theme::check(ui, &mut self.graphs_only, "Graphs only");
				if n > 0 {
					theme::check(ui, &mut self.start, if n == 1 { "Start monitoring its configuration" } else { "Start monitoring its configurations" }).on_hover_text("Adds -s: when the window opens, it starts monitoring what it shows, if that is not running already.\nWithout it, configurations that were running when PingTracer closed start again anyway; this also starts ones you had stopped.");
				}
			});
			ui.horizontal(|ui| {
				let mut a = args.clone();
				ui.add_sized(vec2(ui.available_width() - 80.0, 50.0), egui::TextEdit::multiline(&mut a).font(egui::TextStyle::Monospace));
				let copied = self.copied.is_some_and(|t| t.elapsed() < Duration::from_millis(1500));
				if ui.add(dialog_btn(if copied { "Copied!" } else { "Copy" })).clicked() {
					ui.ctx().copy_text(args.clone());
					self.copied = Some(Instant::now());
				}
			});
			let shown_text = if shown.overview {
				"This window shows the overview. To open configurations, open them in panes (Panes) or one graph, then come back here.".to_string()
			} else {
				match n {
					0 => "This window shows no configuration.".into(),
					1 => "This window shows 1 configuration.".into(),
					n => format!("This window shows {n} configurations in panes."),
				}
			};
			ui.label(RichText::new(shown_text).size(11.0).color(theme::HELP));
			ui.horizontal(|ui| {
				ui.label(RichText::new("Shortcut name").color(theme::LABEL));
				ui.add(egui::TextEdit::singleline(&mut self.name).hint_text(&default_name).desired_width(300.0));
				if ui.add_enabled(self.busy.is_none(), dialog_btn("Add to startup").tone(Tone::Primary)).clicked() {
					let name = if self.name.trim().is_empty() { default_name.clone() } else { self.name.trim().to_string() };
					self.added_name = self.name.clone();
					let a = args.clone();
					act = Some(Box::new(move || host::startup_add(&name, &a).map(Some)));
				}
			});
			ui.add_space(8.0);
			ui.label(RichText::new("Windows that open when you sign in").strong().size(14.0).color(Color32::WHITE));
			match &self.list {
				None => {
					ui.label(RichText::new("Reading the startup folder…").color(theme::DIM));
				}
				Some(l) => {
					let entries = l["entries"].as_array().cloned().unwrap_or_default();
					if entries.is_empty() {
						ui.label(RichText::new("None yet.").color(theme::DIM));
					}
					egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
						for e in &entries {
							let file = e["file"].as_str().unwrap_or("").to_string();
							let fill = if file == self.fresh { Color32::from_rgb(0x1d, 0x2a, 0x1d) } else { Color32::from_rgb(0x1a, 0x1a, 0x24) };
							egui::Frame::new().fill(fill).inner_margin(6).corner_radius(4).show(ui, |ui| {
								ui.set_width(ui.available_width());
								ui.horizontal(|ui| {
									ui.label(RichText::new(e["name"].as_str().unwrap_or("")).color(Color32::WHITE));
									ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
										let idle = self.busy.is_none();
										if ui.add_enabled(idle, dialog_btn("Remove")).on_hover_text("Move this shortcut to the Recycle Bin").clicked() {
											let f = file.clone();
											act = Some(Box::new(move || host::startup_remove(&f).map(|_| None)));
										}
										if ui.add_enabled(idle, dialog_btn("Use this window")).on_hover_text("Make this shortcut open a window like this one").clicked() {
											self.confirm_replace = Some((file.clone(), e["name"].as_str().unwrap_or("").to_string(), e["args"].as_str().unwrap_or("").to_string()));
										}
										if ui.add_enabled(idle, dialog_btn("Open now")).on_hover_text("Open this window now, as signing in will").clicked() {
											let f = file.clone();
											act = Some(Box::new(move || host::startup_launch(&f).map(|_| None)));
										}
									});
								});
								let a = e["args"].as_str().unwrap_or("");
								ui.label(RichText::new(if a.is_empty() { "(no arguments)" } else { a }).monospace().size(11.0).color(theme::HELP));
								if e["thisExe"] == false {
									ui.horizontal_wrapped(|ui| {
										ui.label(RichText::new("Opens another copy of PingTracer:").color(theme::WARN));
										ui.monospace(e["exe"].as_str().unwrap_or(""));
										if ui.add_enabled(self.busy.is_none(), dialog_btn("Use this copy")).on_hover_text("Open this copy of PingTracer instead, with the same arguments").clicked() {
											let f = file.clone();
											act = Some(Box::new(move || host::startup_update(&f, None).map(|_| Some(f))));
										}
									});
								}
							});
							ui.add_space(4.0);
						}
					});
				}
			}
			ui.horizontal_wrapped(|ui| {
				if ui.add(dialog_btn("Open the startup folder")).clicked() {
					if let Err(e) = host::open_startup_folder() {
						self.error = e;
					}
				}
				ui.label(RichText::new("To monitor from the moment the computer starts, even before anyone signs in, install the background service (Main Menu, Web interface & service).").size(11.0).color(theme::HELP));
			});
			if !self.error.is_empty() {
				ui.colored_label(theme::ERROR, &self.error);
			}
			ui.collapsing("Command line arguments", |ui| {
				egui::Grid::new("args-doc").num_columns(2).spacing(vec2(12.0, 6.0)).show(ui, |ui| {
					for (a, d) in ARGS_DOC {
						ui.monospace(*a);
						ui.add(egui::Label::new(RichText::new(*d).small()).wrap());
						ui.end_row();
					}
				});
				ui.add(egui::Label::new(RichText::new("Shortcuts made for PingTracer 2 work too. Every PingTracer window uses the same configurations and data: the first one open monitors, and the others show its graphs. When it closes, another takes over.").size(11.0).color(theme::HELP)).wrap());
			});
		});
		if let Some((file, name, old)) = self.confirm_replace.clone() {
			let q = format!("Make \"{name}\" open a window like this one?\n\nIt opens now:\n{}\n\nIt will open:\n{args}", if old.is_empty() { "(no arguments)" } else { &old });
			match super::dialogs::confirm(ctx, &q, "Change it") {
				Some(true) => {
					self.confirm_replace = None;
					let a = args.clone();
					act = Some(Box::new(move || host::startup_update(&file, Some(&a)).map(|_| Some(file))));
				}
				Some(false) => self.confirm_replace = None,
				None => {}
			}
		}
		if let Some(work) = act {
			self.error.clear();
			self.busy = Some(Job::spawn(ctx, work));
		}
		// A shortcut name typed, but not added.
		let unsaved = !self.name.trim().is_empty() && self.name != self.added_name;
		let close = close && self.confirm_replace.is_none();
		if close && !unsaved {
			return false;
		}
		if super::dialogs::ask_discard(ctx, close, &mut self.confirm_discard, "Close without adding the shortcut you named?") {
			return false;
		}
		keep
	}
}

const ARGS_DOC: &[(&str, &str)] = &[
	("-h \"name\"", "Show a configuration, found by display name or host. Each -h is a pane. A configuration that does not exist is created with that name as its host."),
	("-4, -6", "After -h: prefer a configuration that uses IPv4 / IPv6 (and create it so)."),
	("-t1, -t0", "After -h: prefer a configuration that traces the route / does not."),
	("--panes col(1,2,3)", "Arrange the panes: col(…) one above the other, row(…) side by side, nested as needed. Numbers are the -h panes in order (0: an empty pane), optionally with a share of the space: row(1:70,col(2,3):30). Without it, panes are one above the other."),
	("-l x,y,w,h", "The window's position and size on the screen, in pixels (width and height are optional)."),
	("-s", "Start monitoring the configurations shown."),
	("-m", "Graphs only: no title bar, menus or toolbars."),
	("--data \"folder\"", "Use this data folder instead of the usual one."),
];
