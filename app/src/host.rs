//! What the window needs from this process: monitoring (or a connection to the PingTracer that monitors), the background
//! service, startup shortcuts and opening things in other programs.  The window's own code is in gui/; it reaches the
//! hub only through the messages a [`crate::gui::conn::Transport`] carries, exactly as a browser does over the WebSocket.
//! In a browser, where the same window runs, web/host.rs takes the place of this file.
//!
//! Any number of PingTracer processes may use the same data folder.  The one that holds the data folder's lock
//! (`PingTracer.lock`) monitors: it pings, saves the data and runs the web server.  The others are its clients, through the
//! local link (see local_link.rs).  When the one monitoring ends, another takes the lock within a moment and monitors in its
//! place; its window's connection is lost and made again, to itself.

use crate::client::ClientSink;
use crate::gui::conn::{Inbound, Inbox, Transport};
use crate::hub::Hub;
use crate::settings::{self, Settings, WindowState};
use crate::web_server::{WebFiles, WebServer};
use crate::window_args::{self, WindowOptions};
use crate::{legacy, local_link, log_budget, logger, process_net, service, startup, storage};
use serde_json::json;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often a PingTracer that does not monitor checks whether it may (the one that monitored has ended).
pub const TAKEOVER_INTERVAL: Duration = Duration::from_millis(250);

/// Takes the data folder's instance lock (the same `PingTracer.lock` file the .NET build uses), if no other process holds
/// it.  The lock is held while the returned file is open.
pub fn try_instance_lock(folder: &Path) -> Option<std::fs::File> {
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
pub struct Monitor {
	pub hub: Arc<Hub>,
	web: Arc<WebServer>,
	local: Option<local_link::LocalServer>,
	_lock: std::fs::File,
}

impl Monitor {
	pub fn start(lock: std::fs::File, files: Arc<WebFiles>, port: Option<u16>, headless: bool) -> Monitor {
		// The first run in PingTracer 3's own folder imports from PingTracer 1.x and 2.x's (under the lock, so only once).
		legacy::import(settings::data_folder());
		let mut loaded = Settings::load();
		// One-time migration from the legacy per-host settings to configurations.
		crate::configs::migrate_from_settings(&mut loaded);
		log_budget::set_limit_mb(loaded.log_size_limit_mb);
		// Only the process holding the lock culls the logs: windows that are clients of the service log to the same folder.
		log_budget::start();
		// Configurations' data directories move into data/by-guid (3.0.0-a5 kept them in data itself).
		let known: Vec<String> = crate::configs::load_all().into_iter().map(|c| c.guid).collect();
		let old_data_folders = storage::config_data::move_into_by_guid(&loaded.data_root(), &known, &|m| logger::info(m));
		let hub = Hub::new(Arc::new(Mutex::new(loaded)), headless);
		hub.set_old_data_folders(old_data_folders);
		hub.start();
		let web = WebServer::start(&hub, files, port);
		hub.set_web_server(Some(Arc::clone(&web)));
		let local = local_link::LocalServer::start(&hub, settings::data_folder()).map_err(|e| logger::debug("Unable to accept PingTracer windows", e)).ok();
		Monitor { hub, web, local, _lock: lock }
	}

	/// Stops every run and saves everything; then (when it is dropped) another PingTracer may monitor.
	pub fn stop(self) {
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
		log_budget::stop();
		logger::info(format!("Monitoring stopped in {} ms.", started.elapsed().as_millis()));
	}
}

// ----- The window's connection -----

/// Where the window gets its data.
pub enum Backend {
	/// This process monitors.
	Local(Monitor),
	/// Another PingTracer (a window, or the background service) monitors; the window connects to it through the local link.
	Remote,
	/// Taking over from the PingTracer that monitored, or closing.
	Switching,
}

/// Passes the hub's messages for the window to its inbox, marked with the connection they belong to.
struct InboxSink {
	inbox: Arc<Inbox>,
	epoch: u64,
}

impl ClientSink for InboxSink {
	fn send_json(&self, json: String) -> bool {
		self.inbox.push(Inbound::Json(self.epoch, json))
	}
	fn send_binary(&self, data: Vec<u8>) -> bool {
		self.inbox.push(Inbound::Binary(self.epoch, data))
	}
}

/// The window's connection to this process's hub.
struct LocalTransport {
	hub: Arc<Hub>,
	id: String,
}

impl Transport for LocalTransport {
	fn send(&self, message: String) -> bool {
		self.hub.receive(&self.id, message)
	}
	fn close(&self) {
		self.hub.disconnect(&self.id);
	}
}

/// The window's connection to another PingTracer, through the local link: messages go to a task that writes them.
struct RemoteTransport {
	tx: tokio::sync::mpsc::UnboundedSender<String>,
	task: tokio::task::AbortHandle,
}

impl Transport for RemoteTransport {
	fn send(&self, message: String) -> bool {
		self.tx.send(message).is_ok()
	}
	fn close(&self) {
		self.task.abort();
	}
}

/// What the window reports it shows.
pub struct PageState {
	pub state: WindowState,
	/// The PingTracer that monitors is the background service (so this window, its client, saves what it shows).
	pub host_is_service: bool,
}

pub struct Host {
	files: Arc<WebFiles>,
	port: Option<u16>,
	backend: Mutex<Backend>,
	/// The window's current connection: its number (messages of earlier ones are ignored) and how to close it.
	current: Mutex<Option<(u64, Arc<dyn Transport>)>>,
	next_epoch: AtomicU64,
	/// Where the window's messages go (set when the window opens).
	inbox: Mutex<Option<Arc<Inbox>>>,
	/// Set while a service command runs, so that two do not overlap.
	busy: Mutex<()>,
	/// Held while taking over monitoring, and by the window closing (which then sets `exiting`), so that the two never
	/// overlap.
	takeover: Mutex<()>,
	exiting: AtomicBool,
	/// The window's arguments: what it shows, where and how.
	pub options: WindowOptions,
	/// `--data` with the data folder, for shortcuts that open windows like this one, if a window started from PingTracer's
	/// folder would not use it by itself.
	data_args: Vec<String>,
	/// What the window showed when the PingTracer that monitored last closed, for the window to show again (only in a
	/// window opened without arguments that say what to show).
	pub restore: Option<WindowState>,
	/// This window replaces one that was closed for an update: `restore`, and the position it was given, count for more than
	/// the arguments that window was once opened with.
	pub is_reopened: bool,
	/// What the window shows now, saved when it closes.
	pub page_state: Mutex<Option<PageState>>,
	/// The window's visible bounds right now (physical pixels), for shortcuts that open a window in the same place.
	pub visible_rect: Mutex<Option<window_args::Rect>>,
}

impl Host {
	pub fn new(files: Arc<WebFiles>, port: Option<u16>, backend: Backend, options: WindowOptions, data_args: Vec<String>, restore: Option<WindowState>, is_reopened: bool) -> Arc<Host> {
		Arc::new(Host {
			files,
			port,
			backend: Mutex::new(backend),
			current: Mutex::new(None),
			next_epoch: AtomicU64::new(1),
			inbox: Mutex::new(None),
			busy: Mutex::new(()),
			takeover: Mutex::new(()),
			exiting: AtomicBool::new(false),
			options,
			data_args,
			restore,
			is_reopened,
			page_state: Mutex::new(None),
			visible_rect: Mutex::new(None),
		})
	}

	pub fn folder(&self) -> &'static Path {
		settings::data_folder()
	}

	pub fn is_client(&self) -> bool {
		!matches!(&*lock(&self.backend), Backend::Local(_))
	}

	/// Connects the window (again): the result arrives in its inbox as [`Inbound::Connected`] or
	/// [`Inbound::ConnectFailed`], then its messages.  Ends the previous connection.  While monitoring passes from one
	/// PingTracer to another, waits (up to 15 seconds) for the next one.
	pub fn connect(self: &Arc<Self>, inbox: Arc<Inbox>) -> u64 {
		self.disconnect();
		*lock(&self.inbox) = Some(Arc::clone(&inbox));
		let epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
		let host = Arc::clone(self);
		crate::rt::spawn(async move {
			let deadline = Instant::now() + Duration::from_secs(15);
			loop {
				let backend = match &*lock(&host.backend) {
					Backend::Local(m) => Some(Some(Arc::clone(&m.hub))),
					Backend::Remote => Some(None),
					Backend::Switching => None,
				};
				let error = match backend {
					Some(Some(hub)) => {
						let id = hub.connect("window", Box::new(InboxSink { inbox: Arc::clone(&inbox), epoch }), true);
						let t: Arc<dyn Transport> = Arc::new(LocalTransport { hub, id });
						host.connected(&inbox, epoch, t);
						return;
					}
					Some(None) => match host.connect_remote(&inbox, epoch).await {
						Ok(t) => {
							host.connected(&inbox, epoch, t);
							return;
						}
						Err(e) => e,
					},
					None => "PingTracer is taking over monitoring.".to_string(),
				};
				if Instant::now() >= deadline || host.exiting.load(Ordering::SeqCst) {
					inbox.push(Inbound::ConnectFailed(epoch, error));
					return;
				}
				tokio::time::sleep(Duration::from_millis(100)).await;
			}
		});
		epoch
	}

	fn connected(&self, inbox: &Arc<Inbox>, epoch: u64, t: Arc<dyn Transport>) {
		*lock(&self.current) = Some((epoch, Arc::clone(&t)));
		inbox.push(Inbound::Connected(epoch, t));
	}

	/// Ends the window's connection (it is told so only by its own call).
	pub fn disconnect(&self) {
		if let Some((_, t)) = lock(&self.current).take() {
			t.close();
		}
	}

	async fn connect_remote(self: &Arc<Self>, inbox: &Arc<Inbox>, epoch: u64) -> Result<Arc<dyn Transport>, String> {
		let stream = local_link::connect(self.folder()).await.map_err(|e| format!("The PingTracer that monitors this data folder is not reachable: {e}"))?;
		let (mut r, mut w) = tokio::io::split(stream);
		let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
		let inbox2 = Arc::clone(inbox);
		let host = Arc::clone(self);
		let task = crate::rt::spawn(async move {
			let writer = async {
				while let Some(m) = rx.recv().await {
					if local_link::write_frame(&mut w, local_link::KIND_JSON, m.as_bytes()).await.is_err() {
						break;
					}
				}
			};
			let reader = async {
				loop {
					let ok = match local_link::read_frame(&mut r).await {
						Ok((local_link::KIND_JSON, p)) => inbox2.push(Inbound::Json(epoch, String::from_utf8_lossy(&p).into_owned())),
						Ok((local_link::KIND_BINARY, p)) => inbox2.push(Inbound::Binary(epoch, p)),
						Ok(_) => true,
						Err(_) => false,
					};
					if !ok {
						break;
					}
				}
			};
			tokio::select! {
				_ = writer => {}
				_ = reader => {}
			}
			// The PingTracer that monitored stopped: the window connects again, to whichever monitors next (perhaps this one).
			host.lost(epoch);
		});
		Ok(Arc::new(RemoteTransport { tx, task: task.abort_handle() }))
	}

	/// Tells the window that its connection `epoch` ended, unless it has already moved on.
	fn lost(&self, epoch: u64) {
		let mut cur = lock(&self.current);
		if cur.as_ref().is_some_and(|(e, _)| *e == epoch) {
			*cur = None;
			drop(cur);
			if let Some(inbox) = lock(&self.inbox).clone() {
				inbox.push(Inbound::Lost(epoch));
			}
		}
	}

	/// While another PingTracer monitors, checks every moment whether it has ended (released the data folder's lock), and
	/// if so, monitors here: the window connects again, to this process.
	pub fn supervise(self: &Arc<Self>) {
		let host = Arc::clone(self);
		std::thread::spawn(move || {
			loop {
				std::thread::sleep(TAKEOVER_INTERVAL);
				let _t = lock(&host.takeover);
				if host.exiting.load(Ordering::SeqCst) {
					return;
				}
				match &*lock(&host.backend) {
					Backend::Remote => {}
					// Monitoring here until the window closes.
					Backend::Local(_) => return,
					Backend::Switching => continue,
				}
				let Some(lock_file) = try_instance_lock(host.folder()) else { continue };
				*lock(&host.backend) = Backend::Switching;
				let epoch = lock(&host.current).as_ref().map(|c| c.0);
				if let Some(e) = epoch {
					host.disconnect();
					if let Some(inbox) = lock(&host.inbox).clone() {
						inbox.push(Inbound::Lost(e));
					}
				}
				logger::info("The PingTracer that was monitoring this data folder has stopped; this window monitors now.");
				let m = Monitor::start(lock_file, Arc::clone(&host.files), host.port, false);
				*lock(&host.backend) = Backend::Local(m);
				return;
			}
		});
	}

	/// The window's situation and the background service's, for the web interface and service dialog.  Blocks for a moment
	/// (it asks the service manager).
	pub fn desktop_status(&self) -> serde_json::Value {
		let info = service::query();
		let folder = self.folder();
		let this_exe = this_exe();
		let ours = info.is_for(folder);
		json!({
			// "standalone": this window monitors.  "client": another PingTracer (a window, or the service) does.
			"mode": if self.is_client() { "client" } else { "standalone" },
			"exe": this_exe,
			"startupSupported": cfg!(any(windows, target_os = "linux")),
			"service": {
				"supported": service::is_supported(),
				"portable": settings::is_portable(Path::new(&this_exe)),
				"oldAccount": info.old_account,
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

	/// Installs, uninstalls, starts, stops or migrates the background service.  Returns "done", "cancelled" (the UAC
	/// prompt was declined) or "failed" (the elevated process showed why).  Blocks until it is over.
	///
	/// The service monitors only while it holds the data folder's lock, like any PingTracer: one that is installed while a
	/// window monitors waits for that window to close, and one that is stopped or uninstalled hands over to an open window.
	#[cfg(windows)]
	pub fn service_command(&self, command: &str, parent: isize) -> Result<String, String> {
		let _busy = self.busy.try_lock().map_err(|_| "Another service operation is under way.".to_string())?;
		let folder = self.folder();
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
	pub fn service_command(&self, _command: &str, _parent: isize) -> Result<String, String> {
		let _ = &self.busy;
		Err("Installing the background service is not supported on this platform yet.".into())
	}

	/// The command line that opens a window like this one: `(args, exe, working folder)`.
	pub fn window_command_line(&self, hosts: Vec<window_args::HostArg>, layout: Option<window_args::Layout>, start: bool, graphs_only: bool, location: bool) -> (String, String, String) {
		let options = WindowOptions { layout, location: if location { *lock(&self.visible_rect) } else { None }, start, graphs_only, hosts };
		let mut args = self.data_args.clone();
		args.extend(options.to_args());
		(window_args::join(&args), this_exe(), exe_folder())
	}

	/// What the window shows now, if it has said so yet.
	pub fn shown_state(&self) -> Option<WindowState> {
		lock(&self.page_state).as_ref().map(|p| p.state.clone())
	}

	/// Called when the window has closed: saves where it was and what it showed (for the next window opened without
	/// arguments), and stops monitoring, so that another PingTracer may take over.
	pub fn exit(&self, params: Option<settings::WindowParams>, maximized: bool, save_position: bool) {
		// Not while this window takes over monitoring (it finishes first), and never again after.
		let _t = lock(&self.takeover);
		self.exiting.store(true, Ordering::SeqCst);
		self.disconnect();
		let page = lock(&self.page_state).take().map(|mut p| {
			p.state.maximized = maximized;
			p
		});
		let backend = std::mem::replace(&mut *lock(&self.backend), Backend::Switching);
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
					local_link::send_once(self.folder(), msg.to_string());
				}
			}
		}
	}

}

pub fn this_exe() -> String {
	std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The folder of this executable: the working folder of the shortcuts it makes.
pub fn exe_folder() -> String {
	std::env::current_exe().ok().and_then(|p| p.parent().map(|f| f.to_string_lossy().into_owned())).unwrap_or_default()
}

// ----- Startup shortcuts (each blocks; call from a background thread) -----

/// The startup shortcuts that open PingTracer: { folder, entries: [{ file, name, exe, args, workingDir, thisExe }] }.
pub fn startup_list() -> Result<serde_json::Value, String> {
	let folder = startup::folder()?;
	let exe = this_exe();
	let entries: Vec<serde_json::Value> = startup::list()?.iter().map(|e| e.to_json(&exe)).collect();
	Ok(json!({ "folder": folder.to_string_lossy(), "entries": entries }))
}

/// Adds a startup shortcut that runs this PingTracer with `args`; returns its file name.
pub fn startup_add(name: &str, args: &str) -> Result<String, String> {
	startup::add(name, &this_exe(), args, &exe_folder())
}

/// Points a startup shortcut at this PingTracer, with new arguments if given.
pub fn startup_update(file: &str, args: Option<&str>) -> Result<(), String> {
	startup::update(file, &this_exe(), args, &exe_folder())
}

pub fn startup_remove(file: &str) -> Result<(), String> {
	startup::remove(file)
}

pub fn startup_launch(file: &str) -> Result<(), String> {
	startup::launch(file)
}

pub fn open_startup_folder() -> Result<(), String> {
	let folder = startup::folder()?;
	let _ = std::fs::create_dir_all(&folder);
	shell_open(&folder.to_string_lossy())
}

/// Opens a web address (the web interface's) in the default browser.
pub fn open_url(url: &str) -> Result<(), String> {
	if !(url.starts_with("http://") || url.starts_with("https://")) {
		return Err("Not a web address.".into());
	}
	shell_open(url)
}

/// Opens the newest log file (`PingTracer_yyyy_MM.txt`) in the folder (empty: this process's own) with the program that opens text files.
pub fn open_log_file(folder: &str) -> Result<(), String> {
	let folder = if folder.is_empty() { crate::logger::directory().ok_or("No log folder.")? } else { Path::new(folder) };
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
	shell_open(&newest.to_string_lossy())
}

pub fn shell_open(target: &str) -> Result<(), String> {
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

