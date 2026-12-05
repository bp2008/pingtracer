//! PingTracer: continuous traceroute monitoring, as a Tauri application.
//!
//! The user interface is a Vue application.  In PingTracer's window it talks to this process over Tauri's IPC (see the
//! `connect`, `send` and `disconnect` commands below); in a browser, over the embedded web server's WebSocket.  Both carry
//! the same messages, which the .NET build sends over its WebSocket.
//!
//! One executable, three ways to run:
//! - The window (no arguments).  Normally it monitors by itself, and closing it stops monitoring.  When the background
//!   service is installed for its data folder (or another PingTracer without a window serves that folder), the window
//!   is a client of that one instead, through the local link (see local_link.rs), and works the same.
//! - `--service`: without a window, as the Windows service (see service.rs), or in a terminal until Ctrl+C.  Tauri and the
//!   webview are never started in this mode.
//! - One of [`service::COMMANDS`]: installs or controls the service, and exits.  The window runs these elevated.
//!
//! Other arguments: `--data "folder"` uses that data folder instead of the usual one; `--port N` makes the web interface
//! listen on that port without saving it (so does the environment variable PINGTRACER_WEB_PORT, so that a second copy
//! with its own data folder can run beside the usual one); `--wait-for-lock` waits up to 30 seconds (instead of 1) for
//! another PingTracer using the same data folder to exit.

// In release builds, a Windows GUI program (no console window).  `cfg_attr` applies the attribute only when the condition
// holds; `debug_assertions` is on in debug builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod clock;
mod configs;
mod dns;
mod frames;
mod hub;
mod local_link;
mod logger;
mod net_interfaces;
mod ping;
mod ping_session;
mod process_net;
mod route_monitor;
mod service;
mod settings;
mod storage;
mod web_server;
mod xml;

use client::ClientSink;
use hub::Hub;
use serde_json::json;
use settings::{Settings, WindowParams};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use web_server::{WebFiles, WebServer};

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- Arguments -----

struct Args {
	data_folder: Option<String>,
	wait_for_lock: bool,
	service: bool,
	command: Option<String>,
	port: Option<u16>,
	user_sid: Option<String>,
}

fn parse_args() -> Args {
	let mut args = Args { data_folder: None, wait_for_lock: false, service: false, command: None, port: None, user_sid: None };
	let mut it = std::env::args().skip(1);
	while let Some(a) = it.next() {
		let lower = a.to_ascii_lowercase();
		let name = lower.trim_start_matches(['-', '/']);
		if name == "data" {
			args.data_folder = it.next();
		} else if let Some(v) = name.strip_prefix("data=") {
			args.data_folder = Some(a[a.len() - v.len()..].to_string());
		} else if name == "wait-for-lock" {
			args.wait_for_lock = true;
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

/// Takes the data folder's instance lock (the same `PingTracer.lock` file the .NET build uses), waiting up to `wait` for
/// another process to release it.  The lock is held while the returned file is open.
fn acquire_instance_lock(folder: &Path, wait: Duration) -> Option<std::fs::File> {
	let deadline = Instant::now() + wait;
	loop {
		if let Some(f) = try_instance_lock(folder) {
			return Some(f);
		}
		if Instant::now() >= deadline {
			return None;
		}
		std::thread::sleep(Duration::from_millis(250));
	}
}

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

/// Monitoring: the hub, the web server and (without a window) the local link, while this process holds the data folder's
/// instance lock.  Dropping it after [`Monitor::stop`] releases the lock.
struct Monitor {
	hub: Arc<Hub>,
	web: Arc<WebServer>,
	local: Option<local_link::LocalServer>,
	_lock: std::fs::File,
}

impl Monitor {
	fn start(lock: std::fs::File, files: Arc<WebFiles>, port: Option<u16>, headless: bool) -> Monitor {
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
		let local = if headless {
			local_link::LocalServer::start(&hub, settings::data_folder()).map_err(|e| logger::debug("Unable to accept PingTracer windows", e)).ok()
		} else {
			None
		};
		Monitor { hub, web, local, _lock: lock }
	}

	/// Stops every run and saves everything.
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
		// Wait for the data folder: the window that installed the service may still be saving and handing it over.
		let mut said = false;
		let lock = loop {
			if let Some(f) = try_instance_lock(folder) {
				break f;
			}
			if !said {
				logger::info("Waiting for another PingTracer to stop using this data folder.");
				said = true;
			}
			if !matches!(stop.recv_timeout(Duration::from_millis(250)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)) {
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
	/// The service (or another PingTracer without a window) monitors; pages connect to it through the local link.
	Remote,
	/// Between the two (installing or uninstalling the service).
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
		let stream = local_link::connect(self.folder()).await.map_err(|e| format!("The PingTracer service is not reachable: {e}"))?;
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
			// The service stopped (or restarts): the page connects again.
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

	/// The service now owns the data folder: stop monitoring here (saving everything and releasing the folder), and let the
	/// pages connect to the service.
	fn switch_to_service(&self) {
		let old = std::mem::replace(&mut *lock(&self.backend), Backend::Switching);
		let hub = match &old {
			Backend::Local(m) => Some(Arc::clone(&m.hub)),
			_ => None,
		};
		// Pages connected to this process's hub are told to connect again.
		self.close_all_pages(hub.as_ref());
		if let Backend::Local(m) = old {
			m.stop();
		}
		*lock(&self.backend) = Backend::Remote;
		logger::info("The background service monitors now; this window is its client.");
	}

	/// The service is gone: monitor here again.
	fn switch_to_local(&self) -> Result<(), String> {
		*lock(&self.backend) = Backend::Switching;
		self.close_all_pages(None);
		let Some(lock_file) = acquire_instance_lock(self.folder(), Duration::from_secs(30)) else {
			*lock(&self.backend) = Backend::Remote;
			return Err("Another PingTracer still uses the data folder.  Close it, then open PingTracer again.".into());
		};
		let m = Monitor::start(lock_file, Arc::clone(&self.files), self.port, false);
		*lock(&self.backend) = Backend::Local(m);
		logger::info("The background service is gone; this window monitors again.");
		Ok(())
	}
}

// Commands the user interface calls with `invoke`.  `State` is a value registered with `manage` below.  Commands that are
// not `async` run on the main thread, in the order they were called, which keeps a client's messages in order.

/// Connects the page and returns its client id.  A page that reloads connects again and replaces its previous connection.
#[tauri::command]
async fn connect(webview: tauri::Webview, gui: tauri::State<'_, Arc<Gui>>, on_message: Channel<InvokeResponseBody>) -> Result<String, String> {
	let label = webview.label().to_string();
	let previous: Vec<String> = lock(&gui.pages).iter().filter(|(_, p)| p.label == label).map(|(id, _)| id.clone()).collect();
	for id in previous {
		gui.drop_page(&id);
	}
	let backend = match &*lock(&gui.backend) {
		Backend::Local(m) => Some(Some(Arc::clone(&m.hub))),
		Backend::Remote => Some(None),
		Backend::Switching => None,
	};
	match backend {
		Some(Some(hub)) => {
			let id = hub.connect(&label, Box::new(ChannelSink(on_message.clone())), true);
			lock(&gui.pages).insert(id.clone(), Page { label, channel: on_message, remote: None });
			Ok(id)
		}
		Some(None) => gui.inner().connect_remote(label, on_message).await,
		None => Err("PingTracer is switching to or from the background service.".into()),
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
		// "standalone": this window monitors.  "client": the service (or another PingTracer without a window) does.
		"mode": if gui.is_client() { "client" } else { "standalone" },
		"dataFolder": service::native_folder_path(folder),
		"exe": this_exe,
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
		"install" => {
			let mut r = elevated(service::INSTALL)?;
			// If installing failed after the service was created (it would not start, say), the service still owns the data
			// folder, so hand over to it anyway.
			if r == "failed" && service::query().is_for(folder) {
				r = "done";
			}
			if r == "done" {
				gui.switch_to_service();
			}
			Ok(r.into())
		}
		"uninstall" => {
			let r = elevated(service::UNINSTALL)?;
			if r == "done" && !service::query().is_for(folder) {
				gui.switch_to_local()?;
			}
			Ok(r.into())
		}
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

	let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
	// The service owns the data folder if it is installed for it (even while stopped: the window then offers to start it),
	// or another PingTracer without a window may serve it.
	let backend = if service::query().is_for(folder) || local_link::is_served(folder) {
		logger::info(format!("PingTracer {} (Tauri) starting from {exe} as a client of the background service", env!("CARGO_PKG_VERSION")));
		Backend::Remote
	} else {
		let wait = Duration::from_secs(if args.wait_for_lock { 30 } else { 1 });
		let Some(instance_lock) = acquire_instance_lock(folder, wait) else {
			show_error(&format!("PingTracer is already running with the data folder {}.", folder.display()));
			std::process::exit(1);
		};
		logger::info(format!("PingTracer {} (Tauri) starting from {exe}", env!("CARGO_PKG_VERSION")));
		Backend::Local(Monitor::start(instance_lock, Arc::clone(&files), args.port, false))
	};

	// Read only: a client of the service does not write the settings file (the service does).
	let saved_window = Settings::load().app_window;
	let gui = Arc::new(Gui {
		files,
		port: args.port,
		backend: Mutex::new(backend),
		pages: Mutex::new(HashMap::new()),
		next_page: AtomicU64::new(1),
		busy: Mutex::new(()),
	});

	// The main window's position and size, kept up to date while it is in its normal state (not minimized or maximized).
	let window_params: Arc<Mutex<Option<WindowParams>>> = Arc::new(Mutex::new(saved_window));

	let app = tauri::Builder::default()
		.manage(Arc::clone(&gui))
		.invoke_handler(tauri::generate_handler![connect, send, disconnect, desktop_status, service_command, open_data_folder, open_url])
		.setup(move |app| {
			let mut b = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
				.title("PingTracer")
				.min_inner_size(480.0, 320.0)
				.inner_size(1280.0, 800.0);
			match saved_window.filter(|p| is_on_a_monitor(app.handle(), p)) {
				Some(p) => b = b.position(p.x as f64, p.y as f64).inner_size(p.w.max(480) as f64, p.h.max(320) as f64),
				None => b = b.center(),
			}
			b.build()?;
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
			}
		}
		RunEvent::Exit => {
			let params = *lock(&window_params);
			let backend = std::mem::replace(&mut *lock(&gui.backend), Backend::Switching);
			match backend {
				Backend::Local(m) => {
					m.hub.update_settings(|s| {
						s.app_window = params;
						true
					});
					m.stop();
				}
				_ => {
					// The service owns the settings; it saves the window's position.
					if let Some(p) = params {
						local_link::send_once(gui.folder(), json!({ "action": "setAppWindow", "x": p.x, "y": p.y, "w": p.w, "h": p.h }).to_string());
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
