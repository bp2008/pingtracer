//! PingTracer: continuous traceroute monitoring, as a Tauri application.
//!
//! The user interface is a Vue application.  In PingTracer's window it talks to this process over Tauri's IPC (see the
//! `connect`, `send` and `disconnect` commands below); in a browser, over the embedded web server's WebSocket.  Both carry
//! the same messages, which the .NET build sends over its WebSocket.
//!
//! One executable, three ways to run:
//! - A window.  Any number of PingTracer processes, with or without windows, may use the same data folder.  The one that
//!   holds the data folder's lock (`PingTracer.lock`) monitors: it pings, saves the data and runs the web server.  The
//!   others are its clients, through the local link (see local_link.rs), and work the same.  When the one monitoring
//!   ends, another takes the lock within a moment and monitors in its place.
//! - `--service`: without a window, as the Windows service (see service.rs), or in a terminal until Ctrl+C.  Tauri and the
//!   webview are never started in this mode.  It waits for the lock, then monitors until it is stopped.
//! - One of [`service::COMMANDS`]: installs or controls the service, and exits.  The window runs these elevated.
//!
//! Other arguments: `--data "folder"` uses that data folder instead of the usual one; `--port N` makes the web interface
//! listen on that port without saving it (so does the environment variable PINGTRACER_WEB_PORT, so that a second copy
//! with its own data folder can run beside the usual one).  The window's own arguments (which configurations it shows,
//! where, and how) are in window_args.rs.

// In release builds, a Windows GUI program (no console window).  `cfg_attr` applies the attribute only when the condition
// holds; `debug_assertions` is on in debug builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod clock;
mod configs;
mod dns;
mod event_log;
mod frames;
mod hub;
mod legacy;
mod local_link;
mod logger;
mod net_interfaces;
mod ping;
mod ping_session;
mod process_net;
mod route_monitor;
mod service;
mod settings;
mod startup;
mod storage;
mod web_server;
mod window_args;
mod window_frame;
mod xml;

use client::ClientSink;
use hub::Hub;
use serde_json::json;
use settings::{Settings, WindowParams, WindowState};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use web_server::{WebFiles, WebServer};
use window_args::{WindowArgsParser, WindowOptions};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- Arguments -----

struct Args {
	data_folder: Option<String>,
	service: bool,
	command: Option<String>,
	port: Option<u16>,
	user_sid: Option<String>,
	/// What the window shows, where and how (see window_args.rs).
	window: WindowOptions,
	/// Window arguments that could not be read.
	window_errors: Vec<String>,
}

fn parse_args() -> Args {
	let mut args = Args { data_folder: None, service: false, command: None, port: None, user_sid: None, window: WindowOptions::default(), window_errors: Vec::new() };
	let mut window = WindowArgsParser::default();
	let mut it = std::env::args().skip(1);
	while let Some(a) = it.next() {
		let lower = a.to_ascii_lowercase();
		let name = lower.trim_start_matches(['-', '/']);
		if name == "data" {
			args.data_folder = it.next();
		} else if let Some(v) = name.strip_prefix("data=") {
			args.data_folder = Some(a[a.len() - v.len()..].to_string());
		} else if window.take(name, &mut it) {
		} else if name == "service" || lower == "svc" {
			args.service = true;
		} else if name == "port" {
			args.port = it.next().and_then(|p| p.trim().parse().ok());
		} else if name == "user-sid" {
			args.user_sid = it.next();
		} else if let Some(c) = service::COMMANDS.iter().find(|c| c.trim_start_matches('-') == name) {
			args.command = Some(c.to_string());
		}
	}
	(args.window, args.window_errors) = window.finish();
	if args.port.is_none() {
		args.port = std::env::var("PINGTRACER_WEB_PORT").ok().and_then(|p| p.trim().parse().ok()).filter(|p| *p > 0);
	}
	args
}

pub fn show_error(message: &str) {
	logger::info(message);
	#[cfg(windows)]
	{
		use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
		let text: Vec<u16> = message.encode_utf16().chain(std::iter::once(0)).collect();
		let title: Vec<u16> = "PingTracer".encode_utf16().chain(std::iter::once(0)).collect();
		// SAFETY: both strings end with a zero, as the function requires.
		unsafe {
			MessageBoxW(std::ptr::null_mut(), text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONWARNING);
		}
	}
	#[cfg(not(windows))]
	eprintln!("{message}");
}

/// How often a PingTracer that does not monitor checks whether it may (the one that monitored has ended).
const TAKEOVER_INTERVAL: Duration = Duration::from_millis(250);

/// Takes the data folder's instance lock (the same `PingTracer.lock` file the .NET build uses), if no other process holds
/// it.  The lock is held while the returned file is open.
fn try_instance_lock(folder: &Path) -> Option<std::fs::File> {
	match storage::config_data::open_exclusive(&folder.join("PingTracer.lock"), true) {
		Ok(f) => f,
		Err(e) => {
			logger::debug("Instance lock", e);
			None
		}
	}
}

// ----- Monitoring -----

/// Monitoring: the hub, the web server and the local link (for the other PingTracer windows), while this process holds the
/// data folder's instance lock.  Dropping it after [`Monitor::stop`] releases the lock.
struct Monitor {
	hub: Arc<Hub>,
	web: Arc<WebServer>,
	local: Option<local_link::LocalServer>,
	_lock: std::fs::File,
}

impl Monitor {
	fn start(lock: std::fs::File, files: Arc<WebFiles>, port: Option<u16>, headless: bool) -> Monitor {
		// The first run in PingTracer 3's own folder imports from PingTracer 1.x and 2.x's (under the lock, so only once).
		legacy::import(settings::data_folder());
		let mut loaded = Settings::load();
		// One-time migration from the legacy per-host settings to configurations.
		configs::migrate_from_settings(&mut loaded);
		logger::set_size_limit_mb(loaded.log_size_limit_mb);
		// Only the process holding the lock culls the logs: windows that are clients of the service log to the same folder.
		static CULLING: std::sync::Once = std::sync::Once::new();
		CULLING.call_once(logger::start_culling_thread);
		let hub = Hub::new(Arc::new(Mutex::new(loaded)), headless);
		hub.start();
		let web = WebServer::start(&hub, files, port);
		hub.set_web_server(Some(Arc::clone(&web)));
		let local = local_link::LocalServer::start(&hub, settings::data_folder()).map_err(|e| logger::debug("Unable to accept PingTracer windows", e)).ok();
		Monitor { hub, web, local, _lock: lock }
	}

	/// Stops every run and saves everything; then (when it is dropped) another PingTracer may monitor.
	fn stop(self) {
		let started = Instant::now();
		if let Some(l) = &self.local {
			l.stop();
		}
		self.web.stop();
		self.hub.set_web_server(None);
		self.hub.shutdown();
		self.hub.disconnect_all();
		// The trace session used to monitor processes outlives this process unless it is stopped.
		process_net::shutdown();
		logger::info(format!("Monitoring stopped and all data saved in {} ms.", started.elapsed().as_millis()));
	}
}

// ----- Without a window -----

/// Runs without a window: as the Windows service when the service manager started this process, otherwise until Ctrl+C (or
/// on Linux, SIGTERM).
fn run_headless(files: Arc<WebFiles>, port: Option<u16>) {
	let body: service::Body = Box::new(move |stop: std::sync::mpsc::Receiver<()>| {
		let folder = settings::data_folder();
		// Wait for the data folder: another PingTracer may be monitoring it (until it closes).
		let mut said = false;
		let lock = loop {
			if let Some(f) = try_instance_lock(folder) {
				break f;
			}
			if !said {
				logger::info("Another PingTracer monitors this data folder; waiting to take over when it closes.");
				said = true;
			}
			if !matches!(stop.recv_timeout(TAKEOVER_INTERVAL), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
				return;
			}
		};
		let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
		logger::info(format!("PingTracer {} starting without a window from {exe}, data folder {}", env!("CARGO_PKG_VERSION"), folder.display()));
		let monitor = Monitor::start(lock, files, port, true);
		// Until asked to stop (or the sender is gone).
		let _ = stop.recv();
		monitor.stop();
	});
	let Err(body) = service::run_dispatcher(body) else { return };
	// Not a service: stop on Ctrl+C or when the console closes (and on Linux on SIGTERM or SIGHUP).
	let (tx, rx) = std::sync::mpsc::channel();
	tauri::async_runtime::spawn(async move {
		wait_for_stop_signal().await;
		logger::info("Stopping.");
		let _ = tx.send(());
		// A second signal while saving ends the process at once.
		wait_for_stop_signal().await;
		std::process::exit(1);
	});
	body(rx);
}

async fn wait_for_stop_signal() {
	#[cfg(windows)]
	{
		use tokio::signal::windows::{ctrl_break, ctrl_c, ctrl_close};
		let (Ok(mut c), Ok(mut b), Ok(mut close)) = (ctrl_c(), ctrl_break(), ctrl_close()) else { return std::future::pending().await };
		tokio::select! {
			_ = c.recv() => {}
			_ = b.recv() => {}
			_ = close.recv() => {}
		}
	}
	#[cfg(unix)]
	{
		use tokio::signal::unix::{SignalKind, signal};
		let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup())) else {
			return std::future::pending().await;
		};
		tokio::select! {
			_ = term.recv() => {}
			_ = int.recv() => {}
			_ = hup.recv() => {}
		}
	}
}

// ----- The window -----

/// Sends a client's messages through a Tauri IPC channel: JSON arrives in JavaScript as an object, raw bytes as an
/// ArrayBuffer, in the order they were sent.
struct ChannelSink(Channel<InvokeResponseBody>);

impl ClientSink for ChannelSink {
	fn send_json(&self, json: String) -> bool {
		self.0.send(InvokeResponseBody::Json(json)).is_ok()
	}
	fn send_binary(&self, data: Vec<u8>) -> bool {
		self.0.send(InvokeResponseBody::Raw(data)).is_ok()
	}
}

/// Tells a page that its connection ended, so that it connects again (to whatever serves the data folder by then).
const CONNECTION_LOST: &str = r#"{"type":"connectionLost"}"#;

/// Where the window's pages get their data.
enum Backend {
	/// This process monitors.
	Local(Monitor),
	/// Another PingTracer (a window, or the background service) monitors; pages connect to it through the local link.
	Remote,
	/// Taking over from the PingTracer that monitored, or closing.
	Switching,
}

/// A page's connection.
struct Page {
	label: String,
	channel: Channel<InvokeResponseBody>,
	/// Through the local link: the page's messages go to this sender, and the task passes them on.
	remote: Option<(tokio::sync::mpsc::UnboundedSender<String>, Option<tokio::task::AbortHandle>)>,
}

struct Gui {
	files: Arc<WebFiles>,
	port: Option<u16>,
	backend: Mutex<Backend>,
	pages: Mutex<HashMap<String, Page>>,
	next_page: AtomicU64,
	/// Set while a service command runs, so that two do not overlap.
	busy: Mutex<()>,
	/// Held while taking over monitoring, and by the window closing (which then sets `exiting`), so that the two never
	/// overlap.
	takeover: Mutex<()>,
	exiting: AtomicBool,
	/// The window's arguments: what it shows, where and how.
	options: WindowOptions,
	/// `--data` with the data folder, for shortcuts that open windows like this one, if a window started from PingTracer's
	/// folder would not use it by itself.
	data_args: Vec<String>,
	/// What the window showed when the PingTracer that monitored last closed, for the page to show again (only in a
	/// window opened without arguments that say what to show).
	restore: Option<WindowState>,
	/// What the page shows now (see set_window_state), saved when the window closes.
	page_state: Mutex<Option<PageState>>,
}

/// What the page reports it shows.
struct PageState {
	state: WindowState,
	/// The PingTracer that monitors is the background service (so this window, its client, saves what it shows).
	host_is_service: bool,
}

impl Gui {
	fn folder(&self) -> &'static Path {
		settings::data_folder()
	}

	/// The hub, while this process monitors.
	fn local_hub(&self) -> Option<Arc<Hub>> {
		match &*lock(&self.backend) {
			Backend::Local(m) => Some(Arc::clone(&m.hub)),
			_ => None,
		}
	}

	fn is_client(&self) -> bool {
		!matches!(&*lock(&self.backend), Backend::Local(_))
	}

	fn drop_page(&self, id: &str) {
		let hub = self.local_hub();
		self.drop_page_with(id, hub.as_ref());
	}

	/// Ends a page's connection.  `hub`: this process's hub, which pages that are not remote are connected to.
	fn drop_page_with(&self, id: &str, hub: Option<&Arc<Hub>>) -> Option<Page> {
		let mut page = lock(&self.pages).remove(id)?;
		match &mut page.remote {
			Some((_, task)) => {
				if let Some(t) = task.take() {
					t.abort();
				}
			}
			None => {
				if let Some(hub) = hub {
					hub.disconnect(id);
				}
			}
		}
		Some(page)
	}

	/// Ends every page's connection; the pages connect again by themselves.
	fn close_all_pages(&self, hub: Option<&Arc<Hub>>) {
		let ids: Vec<String> = lock(&self.pages).keys().cloned().collect();
		for id in ids {
			if let Some(p) = self.drop_page_with(&id, hub) {
				let _ = p.channel.send(InvokeResponseBody::Json(CONNECTION_LOST.into()));
			}
		}
	}

	async fn connect_remote(self: &Arc<Self>, label: String, channel: Channel<InvokeResponseBody>) -> Result<String, String> {
		let stream = local_link::connect(self.folder()).await.map_err(|e| format!("The PingTracer that monitors this data folder is not reachable: {e}"))?;
		let (mut r, mut w) = tokio::io::split(stream);
		let id = format!("r{}", self.next_page.fetch_add(1, Ordering::Relaxed));
		let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
		lock(&self.pages).insert(id.clone(), Page { label, channel: channel.clone(), remote: Some((tx, None)) });
		let gui = Arc::clone(self);
		let page_id = id.clone();
		let task = tauri::async_runtime::spawn(async move {
			let writer = async {
				while let Some(m) = rx.recv().await {
					if local_link::write_frame(&mut w, local_link::KIND_JSON, m.as_bytes()).await.is_err() {
						break;
					}
				}
			};
			let reader = async {
				loop {
					let sent = match local_link::read_frame(&mut r).await {
						Ok((local_link::KIND_JSON, p)) => channel.send(InvokeResponseBody::Json(String::from_utf8_lossy(&p).into_owned())),
						Ok((local_link::KIND_BINARY, p)) => channel.send(InvokeResponseBody::Raw(p)),
						Ok(_) => Ok(()),
						Err(_) => break,
					};
					if sent.is_err() {
						break;
					}
				}
			};
			tokio::select! {
				_ = writer => {}
				_ = reader => {}
			}
			// The PingTracer that monitored stopped: the page connects again, to whichever monitors next (perhaps this one).
			if lock(&gui.pages).remove(&page_id).is_some() {
				let _ = channel.send(InvokeResponseBody::Json(CONNECTION_LOST.into()));
			}
		});
		if let Some(p) = lock(&self.pages).get_mut(&id) {
			if let Some(remote) = &mut p.remote {
				remote.1 = Some(task.inner().abort_handle());
			}
		}
		Ok(id)
	}

	/// While another PingTracer monitors, checks every moment whether it has ended (released the data folder's lock), and
	/// if so, monitors here: the pages connect again, to this process.
	fn supervise(self: &Arc<Self>) {
		let gui = Arc::clone(self);
		std::thread::spawn(move || {
			loop {
				std::thread::sleep(TAKEOVER_INTERVAL);
				let _t = lock(&gui.takeover);
				if gui.exiting.load(Ordering::SeqCst) {
					return;
				}
				match &*lock(&gui.backend) {
					Backend::Remote => {}
					// Monitoring here until the window closes.
					Backend::Local(_) => return,
					Backend::Switching => continue,
				}
				let Some(lock_file) = try_instance_lock(gui.folder()) else { continue };
				*lock(&gui.backend) = Backend::Switching;
				gui.close_all_pages(None);
				logger::info("The PingTracer that was monitoring this data folder has stopped; this window monitors now.");
				let m = Monitor::start(lock_file, Arc::clone(&gui.files), gui.port, false);
				*lock(&gui.backend) = Backend::Local(m);
				return;
			}
		});
	}
}

// Commands the user interface calls with `invoke`.  `State` is a value registered with `manage` below.  Commands that are
// not `async` run on the main thread, in the order they were called, which keeps a client's messages in order.

/// Connects the page and returns its client id.  A page that reloads connects again and replaces its previous connection.
/// While monitoring passes from one PingTracer to another, waits (up to 15 seconds) for the next one.
#[tauri::command]
async fn connect(webview: tauri::Webview, gui: tauri::State<'_, Arc<Gui>>, on_message: Channel<InvokeResponseBody>) -> Result<String, String> {
	let label = webview.label().to_string();
	let previous: Vec<String> = lock(&gui.pages).iter().filter(|(_, p)| p.label == label).map(|(id, _)| id.clone()).collect();
	for id in previous {
		gui.drop_page(&id);
	}
	let deadline = Instant::now() + Duration::from_secs(15);
	loop {
		let backend = match &*lock(&gui.backend) {
			Backend::Local(m) => Some(Some(Arc::clone(&m.hub))),
			Backend::Remote => Some(None),
			Backend::Switching => None,
		};
		let error = match backend {
			Some(Some(hub)) => {
				let id = hub.connect(&label, Box::new(ChannelSink(on_message.clone())), true);
				lock(&gui.pages).insert(id.clone(), Page { label, channel: on_message, remote: None });
				return Ok(id);
			}
			Some(None) => match gui.inner().connect_remote(label.clone(), on_message.clone()).await {
				Ok(id) => return Ok(id),
				Err(e) => e,
			},
			None => "PingTracer is taking over monitoring.".to_string(),
		};
		if Instant::now() >= deadline || gui.exiting.load(Ordering::SeqCst) {
			return Err(error);
		}
		tokio::time::sleep(Duration::from_millis(100)).await;
	}
}

/// Messages from the page, in the order it sent them (each a JSON action, as the .NET build receives over its WebSocket).
/// False if the connection is gone (the page then connects again).
#[tauri::command]
fn send(gui: tauri::State<'_, Arc<Gui>>, client: String, messages: Vec<String>) -> bool {
	let remote = {
		let pages = lock(&gui.pages);
		let Some(p) = pages.get(&client) else { return false };
		p.remote.as_ref().map(|r| r.0.clone())
	};
	match remote {
		Some(tx) => messages.into_iter().all(|m| tx.send(m).is_ok()),
		None => match gui.local_hub() {
			Some(hub) => messages.into_iter().all(|m| hub.receive(&client, m)),
			None => false,
		},
	}
}

#[tauri::command]
fn disconnect(gui: tauri::State<'_, Arc<Gui>>, client: String) {
	gui.drop_page(&client);
}

/// The window's situation and the background service's, for the Web interface and service dialog.
#[tauri::command]
fn desktop_status(gui: tauri::State<'_, Arc<Gui>>) -> serde_json::Value {
	let info = service::query();
	let folder = gui.folder();
	let this_exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
	let ours = info.is_for(folder);
	json!({
		// "standalone": this window monitors.  "client": another PingTracer (a window, or the service) does.
		"mode": if gui.is_client() { "client" } else { "standalone" },
		"dataFolder": service::native_folder_path(folder),
		"exe": this_exe,
		"startupSupported": cfg!(any(windows, target_os = "linux")),
		"service": {
			"supported": service::is_supported(),
			"state": info.state.json_name(),
			// Installed for this window's data folder.
			"ours": ours,
			"dataFolder": info.data_folder,
			"exe": info.exe,
			"exeMatches": info.exe.as_deref().is_some_and(|e| service::same_path(e, &this_exe)),
			"canControl": info.can_control,
		},
	})
}

/// Installs, uninstalls, starts, stops or migrates the background service.  Resolves with "done", "cancelled" (the UAC
/// prompt was declined) or "failed" (the elevated process showed why).
#[tauri::command]
async fn service_command(window: tauri::WebviewWindow, gui: tauri::State<'_, Arc<Gui>>, command: String) -> Result<String, String> {
	#[cfg(windows)]
	let parent = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
	#[cfg(not(windows))]
	let parent = {
		let _ = window;
		0isize
	};
	let gui = Arc::clone(gui.inner());
	tauri::async_runtime::spawn_blocking(move || run_service_command(&gui, &command, parent)).await.map_err(|e| e.to_string())?
}

/// The service monitors only while it holds the data folder's lock, like any PingTracer: one that is installed while a
/// window monitors waits for that window to close, and one that is stopped or uninstalled hands over to an open window.
#[cfg(windows)]
fn run_service_command(gui: &Arc<Gui>, command: &str, parent: isize) -> Result<String, String> {
	let _busy = gui.busy.try_lock().map_err(|_| "Another service operation is under way.".to_string())?;
	let folder = gui.folder();
	let elevated = |cmd: &str| -> Result<&'static str, String> {
		match service::run_elevated(cmd, folder, parent).map_err(|e| e.to_string())? {
			service::Elevated::Succeeded => Ok("done"),
			service::Elevated::Failed => Ok("failed"),
			service::Elevated::Cancelled => Ok("cancelled"),
		}
	};
	match command {
		"install" => elevated(service::INSTALL).map(String::from),
		"uninstall" => elevated(service::UNINSTALL).map(String::from),
		"start" | "stop" => match service::control_directly(command == "start") {
			Ok(true) => Ok("done".into()),
			Ok(false) => elevated(if command == "start" { service::START } else { service::STOP }).map(String::from),
			Err(e) => Err(e.to_string()),
		},
		"migrate" => elevated(service::MIGRATE).map(String::from),
		_ => Err(format!("Unknown command {command}")),
	}
}

#[cfg(not(windows))]
fn run_service_command(_gui: &Arc<Gui>, _command: &str, _parent: isize) -> Result<String, String> {
	Err("Installing the background service is not supported on this platform yet.".into())
}

// ----- The window's arguments and startup shortcuts -----

/// What the window was asked to show, and how, by its command line (see window_args.rs), or null.  `errors`: arguments
/// that could not be read.
#[tauri::command]
fn window_options(window: tauri::WebviewWindow, gui: tauri::State<'_, Arc<Gui>>) -> serde_json::Value {
	let o = &gui.options;
	let mut v = if o.hosts.is_empty() { json!({ "hosts": [], "layout": null, "start": false }) } else { o.to_json() };
	// The window's current state (graphs only may have been switched since).
	v["graphsOnly"] = json!(!window.is_decorated().unwrap_or(true));
	v["restore"] = gui.restore.as_ref().map(WindowState::to_json).unwrap_or(serde_json::Value::Null);
	v
}

/// The page reports what it shows: { view, guid, layout, graphsOnly, hostIsService }.  The PingTracer that monitors saves
/// it (and the window's position) when its window closes, for the next window opened without arguments.
#[tauri::command]
fn set_window_state(gui: tauri::State<'_, Arc<Gui>>, state: serde_json::Value) {
	let host_is_service = state.get("hostIsService").and_then(serde_json::Value::as_bool).unwrap_or(false);
	*lock(&gui.page_state) = Some(PageState { state: WindowState::from_json(&state), host_is_service });
}

/// Shows only the graphs (no title bar; the page hides its own controls), or the whole window again.
#[tauri::command]
fn set_graphs_only(window: tauri::WebviewWindow, on: bool) {
	if window.is_decorated().unwrap_or(true) == on {
		window_frame::set_graphs_only(&window, on);
	}
}

fn this_exe() -> String {
	std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The folder of this executable: the working folder of the shortcuts it makes.
fn exe_folder() -> String {
	std::env::current_exe().ok().and_then(|p| p.parent().map(|f| f.to_string_lossy().into_owned())).unwrap_or_default()
}

/// The command line that opens a window like this one.  `spec`: { hosts: [{ name, preferIPv4, doTraceRoute }], layout
/// (see window_args::layout_from_json), start, graphsOnly, location: whether to include the window's position }.
/// Returns { args, exe, workingDir }.
#[tauri::command]
fn window_command_line(window: tauri::WebviewWindow, gui: tauri::State<'_, Arc<Gui>>, spec: serde_json::Value) -> serde_json::Value {
	let opt_bool = |v: &serde_json::Value, k: &str| v.get(k).and_then(serde_json::Value::as_bool);
	let hosts: Vec<window_args::HostArg> = spec
		.get("hosts")
		.and_then(serde_json::Value::as_array)
		.map(|a| {
			a.iter()
				.map(|h| window_args::HostArg {
					name: h.get("name").and_then(serde_json::Value::as_str).unwrap_or("").to_string(),
					prefer_ipv4: opt_bool(h, "preferIPv4"),
					trace_route: opt_bool(h, "doTraceRoute"),
				})
				.collect()
		})
		.unwrap_or_default();
	let layout = spec.get("layout").and_then(|l| window_args::layout_from_json(l, hosts.len(), 0));
	let options = WindowOptions {
		layout,
		location: if opt_bool(&spec, "location").unwrap_or(false) { window_frame::visible_rect(&window) } else { None },
		start: opt_bool(&spec, "start").unwrap_or(false),
		graphs_only: opt_bool(&spec, "graphsOnly").unwrap_or(false),
		hosts,
	};
	let mut args = gui.data_args.clone();
	args.extend(options.to_args());
	json!({ "args": window_args::join(&args), "exe": this_exe(), "workingDir": exe_folder() })
}

/// The startup shortcuts that open PingTracer: { folder, entries: [{ file, name, exe, args, workingDir, thisExe }] }.
#[tauri::command]
async fn startup_list() -> Result<serde_json::Value, String> {
	tauri::async_runtime::spawn_blocking(|| {
		let folder = startup::folder()?;
		let exe = this_exe();
		let entries: Vec<serde_json::Value> = startup::list()?.iter().map(|e| e.to_json(&exe)).collect();
		Ok(json!({ "folder": folder.to_string_lossy(), "entries": entries }))
	})
	.await
	.map_err(|e| e.to_string())?
}

/// Adds a startup shortcut that runs this PingTracer with `args`; returns its file name.
#[tauri::command]
async fn startup_add(name: String, args: String) -> Result<String, String> {
	tauri::async_runtime::spawn_blocking(move || startup::add(&name, &this_exe(), &args, &exe_folder())).await.map_err(|e| e.to_string())?
}

/// Points a startup shortcut at this PingTracer, with new arguments if given.
#[tauri::command]
async fn startup_update(file: String, args: Option<String>) -> Result<(), String> {
	tauri::async_runtime::spawn_blocking(move || startup::update(&file, &this_exe(), args.as_deref(), &exe_folder())).await.map_err(|e| e.to_string())?
}

/// Removes a startup shortcut (to the Recycle Bin on Windows).
#[tauri::command]
async fn startup_remove(file: String) -> Result<(), String> {
	tauri::async_runtime::spawn_blocking(move || startup::remove(&file)).await.map_err(|e| e.to_string())?
}

/// Opens a startup shortcut now, to try it.
#[tauri::command]
async fn startup_launch(file: String) -> Result<(), String> {
	tauri::async_runtime::spawn_blocking(move || startup::launch(&file)).await.map_err(|e| e.to_string())?
}

#[tauri::command]
fn open_startup_folder() -> Result<(), String> {
	let folder = startup::folder()?;
	let _ = std::fs::create_dir_all(&folder);
	shell_open(&folder.to_string_lossy())
}

/// Opens the data folder in the file manager.
#[tauri::command]
fn open_data_folder(gui: tauri::State<'_, Arc<Gui>>) -> Result<(), String> {
	let folder = gui.folder();
	let _ = std::fs::create_dir_all(folder);
	shell_open(&folder.to_string_lossy())
}

/// Opens a web address (the web interface's) in the default browser.
#[tauri::command]
fn open_url(url: String) -> Result<(), String> {
	if !(url.starts_with("http://") || url.starts_with("https://")) {
		return Err("Not a web address.".into());
	}
	shell_open(&url)
}

fn shell_open(target: &str) -> Result<(), String> {
	#[cfg(windows)]
	{
		use windows_sys::Win32::UI::Shell::ShellExecuteW;
		let t: Vec<u16> = target.encode_utf16().chain(std::iter::once(0)).collect();
		let verb: Vec<u16> = "open".encode_utf16().chain(std::iter::once(0)).collect();
		// SAFETY: zero-terminated strings.  SW_SHOWNORMAL = 1.
		let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), t.as_ptr(), std::ptr::null(), std::ptr::null(), 1) };
		// Values above 32 mean success.
		if r as isize > 32 { Ok(()) } else { Err(format!("Unable to open {target} (error {}).", r as isize)) }
	}
	#[cfg(not(windows))]
	{
		let opener = if cfg!(target_os = "macos") { "open" } else { "xdg-open" };
		std::process::Command::new(opener).arg(target).spawn().map(|_| ()).map_err(|e| format!("Unable to open {target}: {e}"))
	}
}

/// The embedded user interface, shared by the window and the web server (it is in the executable once).
struct SharedAssets(Arc<Box<dyn tauri::Assets<tauri::Wry>>>);

impl tauri::Assets<tauri::Wry> for SharedAssets {
	fn get(&self, key: &tauri::utils::assets::AssetKey) -> Option<std::borrow::Cow<'_, [u8]>> {
		self.0.get(key)
	}
	fn iter(&self) -> Box<tauri::utils::assets::AssetsIter<'_>> {
		self.0.iter()
	}
	fn csp_hashes(&self, html_path: &tauri::utils::assets::AssetKey) -> Box<dyn Iterator<Item = tauri::utils::assets::CspHash<'_>> + '_> {
		self.0.csp_hashes(html_path)
	}
}

/// A placeholder while the real assets are taken out of the context.
struct NoAssets;

impl tauri::Assets<tauri::Wry> for NoAssets {
	fn get(&self, _key: &tauri::utils::assets::AssetKey) -> Option<std::borrow::Cow<'_, [u8]>> {
		None
	}
	fn iter(&self) -> Box<tauri::utils::assets::AssetsIter<'_>> {
		Box::new(std::iter::empty())
	}
	fn csp_hashes(&self, _html_path: &tauri::utils::assets::AssetKey) -> Box<dyn Iterator<Item = tauri::utils::assets::CspHash<'_>> + '_> {
		Box::new(std::iter::empty())
	}
}

fn main() {
	let args = parse_args();
	let folder = settings::init_data_folder(args.data_folder.as_deref());
	let _ = std::fs::create_dir_all(folder);
	logger::init(&folder.join("Logs"));

	if let Some(command) = &args.command {
		std::process::exit(service::run_command(command, folder, args.user_sid.as_deref()));
	}

	// The user interface's files, embedded by Tauri.  Taken out of the context so that the web server can serve them too.
	let mut context = tauri::generate_context!();
	let embedded: Arc<Box<dyn tauri::Assets<tauri::Wry>>> = Arc::new(context.set_assets(Box::new(NoAssets)));
	context.set_assets(Box::new(SharedAssets(Arc::clone(&embedded))));
	let files = Arc::new(WebFiles::new(move |path| embedded.get(&path.into()).map(|c| c.into_owned())));

	if args.service {
		run_headless(files, args.port);
		return;
	}

	let exe = this_exe();
	if !args.window_errors.is_empty() {
		show_error(&format!("Some of PingTracer's arguments could not be used:\n\n{}", args.window_errors.join("\n")));
	}
	// Monitor here if no other PingTracer does; otherwise be the client of the one that does.  Between two PingTracers
	// (one releasing the data folder, the next not yet answering), wait a moment.
	let deadline = Instant::now() + Duration::from_secs(5);
	let backend = loop {
		if let Some(instance_lock) = try_instance_lock(folder) {
			logger::info(format!("PingTracer {} (Tauri) starting from {exe}", env!("CARGO_PKG_VERSION")));
			break Backend::Local(Monitor::start(instance_lock, Arc::clone(&files), args.port, false));
		}
		if local_link::is_served(folder) {
			logger::info(format!("PingTracer {} (Tauri) starting from {exe}; another PingTracer monitors this data folder", env!("CARGO_PKG_VERSION")));
			break Backend::Remote;
		}
		if Instant::now() >= deadline {
			show_error(&format!(
				"Another program is using PingTracer's data folder and does not answer (it may be an older version of PingTracer):\n\n{}",
				folder.display()
			));
			std::process::exit(1);
		}
		std::thread::sleep(Duration::from_millis(200));
	};

	// A window started from this executable's folder without --data would use this data folder only if it is the default
	// there; otherwise shortcuts must say which.
	let data_args = match std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) {
		Some(dir) if service::same_path(&settings::default_data_folder(&dir).to_string_lossy(), &folder.to_string_lossy()) => Vec::new(),
		_ => vec!["--data".to_string(), service::native_folder_path(folder)],
	};
	// Read only: a client does not write the settings file (the PingTracer that monitors does).
	let saved = Settings::load();
	let saved_window = saved.app_window;
	let options = args.window.clone();
	// A client placed by its arguments does not save its position (that is for the window opened without them).  The
	// PingTracer that monitors always does.
	let save_position = options.location.is_none();
	// A window whose arguments say what to show, or how, shows that instead of what the last one showed.
	let restore = if options.hosts.is_empty() && options.location.is_none() && !options.graphs_only { saved.app_window_state } else { None };
	let gui = Arc::new(Gui {
		files,
		port: args.port,
		backend: Mutex::new(backend),
		pages: Mutex::new(HashMap::new()),
		next_page: AtomicU64::new(1),
		busy: Mutex::new(()),
		takeover: Mutex::new(()),
		exiting: AtomicBool::new(false),
		options,
		data_args,
		restore: restore.clone(),
		page_state: Mutex::new(None),
	});
	gui.supervise();

	// The main window's position and size, kept up to date while it is in its normal state (not minimized or maximized).
	let window_params: Arc<Mutex<Option<WindowParams>>> = Arc::new(Mutex::new(saved_window));
	// Whether it is maximized (as it was when last not minimized).
	let window_maximized = Arc::new(AtomicBool::new(false));
	let startup_options = args.window;

	let app = tauri::Builder::default()
		.manage(Arc::clone(&gui))
		.invoke_handler(tauri::generate_handler![
			connect,
			send,
			disconnect,
			desktop_status,
			service_command,
			open_data_folder,
			open_url,
			window_options,
			set_window_state,
			set_graphs_only,
			window_command_line,
			startup_list,
			startup_add,
			startup_update,
			startup_remove,
			startup_launch,
			open_startup_folder
		])
		.setup(move |app| {
			let app_name = format!("PingTracer {}", app.package_info().version);
			let title = match startup_options.hosts.len() {
				0 => app_name,
				_ => format!("{app_name} - {}", startup_options.hosts.iter().map(|h| h.name.as_str()).collect::<Vec<_>>().join(", ")),
			};
			let monitors = app.available_monitors().unwrap_or_default();
			let place = startup_options.location.filter(|r| monitors.is_empty() || window_frame::is_on_a_monitor(&monitors, *r));
			let mut b = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
				.title(title)
				// The user interface is dark only (for now), so the title bar is too, whatever the system's theme.
				.theme(Some(tauri::Theme::Dark))
				.min_inner_size(160.0, 60.0)
				.inner_size(1280.0, 800.0)
				.decorations(!(startup_options.graphs_only || restore.as_ref().is_some_and(|r| r.graphs_only)));
			if let Some(r) = place {
				// Placed (in physical pixels) before it is shown.
				let w = b.visible(false).build()?;
				window_frame::set_visible_rect(&w, r);
				w.show()?;
				// Again once visible, when Windows knows the size of its invisible borders.
				window_frame::set_visible_rect(&w, r);
			} else {
				match saved_window.filter(|p| is_on_a_monitor(app.handle(), p)) {
					Some(p) => b = b.position(p.x as f64, p.y as f64).inner_size(p.w.max(480) as f64, p.h.max(320) as f64),
					None => b = b.center(),
				}
				if restore.as_ref().is_some_and(|r| r.maximized) {
					b = b.maximized(true);
				}
				b.build()?;
			}
			#[cfg(unix)]
			exit_on_signals(app.handle().clone());
			Ok(())
		})
		.build(context)
		.expect("error while starting the user interface");

	app.run(move |app, event| match event {
		RunEvent::WindowEvent { label, event: WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::CloseRequested { .. }, .. } => {
			if let Some(w) = app.get_webview_window(&label) {
				if let Some(p) = window_geometry(&w) {
					*lock(&window_params) = Some(p);
				}
				if !w.is_minimized().unwrap_or(false) {
					window_maximized.store(w.is_maximized().unwrap_or(false), Ordering::SeqCst);
				}
			}
		}
		RunEvent::Exit => {
			// Not while this window takes over monitoring (it finishes first), and never again after.
			let _t = lock(&gui.takeover);
			gui.exiting.store(true, Ordering::SeqCst);
			let params = *lock(&window_params);
			let page = lock(&gui.page_state).take().map(|mut p| {
				p.state.maximized = window_maximized.load(Ordering::SeqCst);
				p
			});
			let backend = std::mem::replace(&mut *lock(&gui.backend), Backend::Switching);
			match backend {
				// The window of the PingTracer that monitors saves where it was and what it showed, for the next one.
				Backend::Local(m) => {
					if params.is_some() || page.is_some() {
						m.hub.update_settings(|s| {
							if params.is_some() {
								s.app_window = params;
							}
							if let Some(p) = &page {
								s.app_window_state = Some(p.state.clone());
							}
							true
						});
					}
					// Another PingTracer takes over once this one has saved everything and released the data folder.
					m.stop();
				}
				// A client saves them only when the background service monitors (and owns the settings): when another window
				// monitors, that window's are kept.
				_ => {
					if let Some(p) = page.filter(|p| p.host_is_service) {
						let mut msg = json!({ "action": "setAppWindow", "state": p.state.to_json() });
						if let Some(w) = params.filter(|_| save_position) {
							msg["x"] = json!(w.x);
							msg["y"] = json!(w.y);
							msg["w"] = json!(w.w);
							msg["h"] = json!(w.h);
						}
						local_link::send_once(gui.folder(), msg.to_string());
					}
				}
			}
		}
		_ => {}
	});
}

/// Exits gracefully, saving all data as when the window is closed, when the process is asked to stop: SIGTERM (`kill`,
/// systemd stopping a service, a shutdown), SIGINT (Ctrl+C in a terminal) or SIGHUP (its terminal closed).  A second
/// signal while that is under way ends the process at once.
#[cfg(unix)]
fn exit_on_signals(app: tauri::AppHandle) {
	tauri::async_runtime::spawn(async move {
		wait_for_stop_signal().await;
		logger::info("Received a stop signal: stopping.");
		app.exit(0);
		wait_for_stop_signal().await;
		logger::info("Received a stop signal again: exiting without waiting.");
		std::process::exit(1);
	});
}

/// The window's position and inner size in logical pixels (which do not depend on the display's scaling), or None while
/// it is minimized or maximized.
fn window_geometry(w: &tauri::WebviewWindow) -> Option<WindowParams> {
	if w.is_minimized().unwrap_or(false) || w.is_maximized().unwrap_or(false) {
		return None;
	}
	let scale = w.scale_factor().ok()?;
	let pos = w.outer_position().ok()?.to_logical::<f64>(scale);
	let size = w.inner_size().ok()?.to_logical::<f64>(scale);
	Some(WindowParams { x: pos.x.round() as i32, y: pos.y.round() as i32, w: size.width.round() as i32, h: size.height.round() as i32 })
}

/// Whether the top of a saved window would be on one of the connected monitors (it may have been on one that is gone).
fn is_on_a_monitor(app: &tauri::AppHandle, p: &WindowParams) -> bool {
	let Ok(monitors) = app.available_monitors() else { return true };
	monitors.iter().any(|m| {
		let scale = m.scale_factor();
		let (mx, my) = (m.position().x as f64 / scale, m.position().y as f64 / scale);
		let (mw, mh) = (m.size().width as f64 / scale, m.size().height as f64 / scale);
		let (x, y) = (p.x as f64 + 100.0, p.y as f64 + 10.0);
		x >= mx && x < mx + mw && y >= my && y < my + mh
	})
}
