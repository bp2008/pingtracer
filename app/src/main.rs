//! PingTracer: continuous traceroute monitoring.
//!
//! The window is drawn with egui (see gui/).  It talks to the hub with the same messages a browser sends over the embedded
//! web server's WebSocket (see host.rs).  Browsers get the same window, compiled to WebAssembly (see web/main.rs) and
//! embedded in the executable.
//!
//! One executable, three ways to run:
//! - A window.  Any number of PingTracer processes, with or without windows, may use the same data folder.  The one that
//!   holds the data folder's lock (`PingTracer.lock`) monitors: it pings, saves the data and runs the web server.  The
//!   others are its clients, through the local link (see local_link.rs), and work the same.  When the one monitoring
//!   ends, another takes the lock within a moment and monitors in its place.
//! - `--service`: without a window, as the Windows service (see service.rs), or in a terminal until Ctrl+C.  No window
//!   is ever created in this mode.  It waits for the lock, then monitors until it is stopped.
//! - One of [`service::COMMANDS`]: installs or controls the service, and exits.  The window runs these elevated.
//!   Or one of [`update::COMMANDS`], for the installer.
//!
//! An executable with "portable" in its name keeps its data in a folder beside itself (see settings::is_portable).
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
mod data_move;
mod dns;
mod event_log;
mod frames;
mod gui;
mod host;
mod hub;
#[cfg(windows)]
mod known_folder;
mod legacy;
mod local_link;
mod log_budget;
mod logger;
mod net_interfaces;
mod ping;
mod ping_session;
mod process_net;
mod rt;
mod route_monitor;
mod send_phase;
mod service;
mod settings;
mod shared;
mod startup;
mod storage;
mod update;
mod web_server;
mod window_args;
mod window_frame;
mod xml;

use host::{Backend, Host, Monitor, TAKEOVER_INTERVAL, try_instance_lock};
use settings::Settings;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};
use web_server::WebFiles;
use window_args::{WindowArgsParser, WindowOptions};

// ----- Arguments -----

struct Args {
	data_folder: Option<String>,
	service: bool,
	command: Option<String>,
	/// One of [`update::COMMANDS`], and the arguments after it.
	update: Option<(String, Vec<String>)>,
	/// The file that describes the window this one replaces after an update (see update.rs).
	reopened: Option<String>,
	port: Option<u16>,
	user_sid: Option<String>,
	/// What the window shows, where and how (see window_args.rs).
	window: WindowOptions,
	/// Window arguments that could not be read.
	window_errors: Vec<String>,
}

fn parse_args() -> Args {
	let mut args = Args { data_folder: None, service: false, command: None, update: None, reopened: None, port: None, user_sid: None, window: WindowOptions::default(), window_errors: Vec::new() };
	let mut window = WindowArgsParser::default();
	let mut it = std::env::args().skip(1);
	while let Some(a) = it.next() {
		let lower = a.to_ascii_lowercase();
		let name = lower.trim_start_matches(['-', '/']);
		if name == "data" {
			args.data_folder = it.next();
		} else if let Some(v) = name.strip_prefix("data=") {
			args.data_folder = Some(a[a.len() - v.len()..].to_string());
		} else if update::COMMANDS.contains(&lower.as_str()) {
			args.update = Some((lower, it.by_ref().collect()));
		} else if name == update::REOPENED {
			args.reopened = it.next();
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

/// Whether files can be created in `folder`.
fn can_write(folder: &Path) -> std::io::Result<()> {
	let probe = folder.join(format!("write-test-{}.tmp", std::process::id()));
	std::fs::File::create(&probe)?;
	std::fs::remove_file(&probe)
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
	crate::rt::spawn(async move {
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

fn main() {
	let args = parse_args();
	// Before the data folder is chosen, which may move it.
	if let Some((command, rest)) = &args.update {
		std::process::exit(update::run_command(command, rest));
	}
	let exe = host::this_exe();
	let portable = settings::is_portable(Path::new(&exe));
	let mut messages = Vec::new();
	let folder = if cfg!(windows) && args.data_folder.is_none() && !portable {
		// The shared folder, moving the data there from where earlier versions kept it.
		let old = settings::per_user_folder();
		let (folder, m) = data_move::choose(&old, &settings::shared_folder(), || service::query().is_for(&old));
		messages = m;
		settings::init_data_folder(Some(&folder.to_string_lossy()))
	} else {
		settings::init_data_folder(args.data_folder.as_deref())
	};
	let created = if settings::is_shared_folder(folder) { data_move::create_shared(folder) } else { std::fs::create_dir_all(folder) };
	logger::init(&folder.join("Logs"));
	logger::log_panics();
	for m in messages {
		logger::info(m);
	}

	if let Some(command) = &args.command {
		std::process::exit(service::run_command(command, folder, args.user_sid.as_deref()));
	}

	// The browser interface's files, embedded in the executable by build.rs.
	let files = Arc::new(WebFiles::new());

	if args.service {
		run_headless(files, args.port);
		return;
	}

	// The portable version may have been put where only administrators can write, such as Program Files.
	if args.data_folder.is_none() && portable {
		if let Err(e) = created.and_then(|_| can_write(folder)) {
			show_error(&format!(
				"This portable version of PingTracer keeps its data beside the program, but cannot write there.  Move the program to a \
				 folder where you can save files.\n\n{}\n{e}",
				folder.display()
			));
			std::process::exit(1);
		}
	}
	if !args.window_errors.is_empty() {
		show_error(&format!("Some of PingTracer's arguments could not be used:\n\n{}", args.window_errors.join("\n")));
	}
	// Monitor here if no other PingTracer does; otherwise be the client of the one that does.  Between two PingTracers
	// (one releasing the data folder, the next not yet answering), wait a moment.
	let deadline = Instant::now() + Duration::from_secs(5);
	let backend = loop {
		if let Some(instance_lock) = try_instance_lock(folder) {
			logger::info(format!("PingTracer {} starting from {exe}", env!("CARGO_PKG_VERSION")));
			break Backend::Local(Monitor::start(instance_lock, Arc::clone(&files), args.port, false));
		}
		if local_link::is_served(folder) {
			logger::info(format!("PingTracer {} starting from {exe}; another PingTracer monitors this data folder", env!("CARGO_PKG_VERSION")));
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

	// Shortcuts must say which data folder to use, unless it is the one this executable uses by default.
	// (The per-user folder only stays in use until it can be moved.)
	let is_folder = |f: &Path| service::same_path(&f.to_string_lossy(), &folder.to_string_lossy());
	let data_args = if is_folder(&settings::default_data_folder(Path::new(&exe))) || (!portable && is_folder(&settings::per_user_folder())) {
		Vec::new()
	} else {
		vec!["--data".to_string(), service::native_folder_path(folder)]
	};
	// Read only: a client does not write the settings file (the PingTracer that monitors does).
	let saved = Settings::load();
	let options: WindowOptions = args.window.clone();
	// A window whose arguments say what to show, or how, shows that instead of what the last one showed.
	let reopened = args.reopened.as_deref().and_then(update::reopened);
	let is_reopened = reopened.as_ref().is_some_and(|r| r.state.is_some());
	let restore = if options.hosts.is_empty() && options.location.is_none() && !options.graphs_only { saved.app_window_state.clone() } else { None };
	let (restore, position) = match reopened {
		Some(r) if is_reopened => (r.state, r.params.or(saved.app_window)),
		_ => (restore, saved.app_window),
	};
	let host = Host::new(files, args.port, backend, options, data_args, restore, is_reopened);
	host.supervise();

	let outcome = gui::window::run(Arc::clone(&host), position);
	update::window_closed(host.shown_state(), outcome.params, outcome.maximized);
	// A client placed by its arguments does not save its position (that is for the window opened without them).  The
	// PingTracer that monitors always does.
	let save_position = host.options.location.is_none();
	host.exit(outcome.params, outcome.maximized, save_position);
}
