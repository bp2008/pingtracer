//! PingTracer: continuous traceroute monitoring, as a Tauri application.
//!
//! The user interface is the same Vue application the .NET build serves over HTTP; here it runs in the operating system's
//! webview and talks to this process over Tauri's IPC (see the `connect`, `send` and `disconnect` commands below) with the
//! same messages the .NET build sends over its WebSocket.
//!
//! Arguments: `--data "folder"` uses that data folder instead of the usual one; `--wait-for-lock` waits up to 30 seconds
//! (instead of 1) for another PingTracer using the same data folder to exit.

// In release builds, a Windows GUI program (no console window).  `cfg_attr` applies the attribute only when the condition
// holds; `debug_assertions` is on in debug builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod client;
mod clock;
mod configs;
mod dns;
mod frames;
mod hub;
mod logger;
mod ping;
mod ping_session;
mod process_net;
mod route_monitor;
mod settings;
mod storage;
mod xml;

use client::ClientSink;
use hub::Hub;
use settings::{Settings, WindowParams};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::ipc::{Channel, InvokeResponseBody};
use tauri::{Manager, RunEvent, WebviewUrl, WebviewWindowBuilder, WindowEvent};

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

// Commands the user interface calls with `invoke`.  `State` is a value registered with `manage` below.  Commands that are
// not `async` run on the main thread, in the order they were called, which keeps a client's messages in order.

/// Connects the page and returns its client id.  A page that reloads connects again and replaces its previous connection.
#[tauri::command]
fn connect(webview: tauri::Webview, hub: tauri::State<'_, Arc<Hub>>, on_message: Channel<InvokeResponseBody>) -> String {
	hub.connect(webview.label(), Box::new(ChannelSink(on_message)))
}

/// Messages from the page, in the order it sent them (each a JSON action, as the .NET build receives over its WebSocket).
#[tauri::command]
fn send(hub: tauri::State<'_, Arc<Hub>>, client: String, messages: Vec<String>) -> bool {
	messages.into_iter().all(|m| hub.receive(&client, m))
}

#[tauri::command]
fn disconnect(hub: tauri::State<'_, Arc<Hub>>, client: String) {
	hub.disconnect(&client);
}

struct Args {
	data_folder: Option<String>,
	wait_for_lock: bool,
}

fn parse_args() -> Args {
	let mut args = Args { data_folder: None, wait_for_lock: false };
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
		}
	}
	args
}

fn show_error(message: &str) {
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
fn acquire_instance_lock(folder: &std::path::Path, wait: Duration) -> Option<std::fs::File> {
	let path = folder.join("PingTracer.lock");
	let deadline = Instant::now() + wait;
	loop {
		match storage::config_data::open_exclusive(&path, true) {
			Ok(Some(f)) => return Some(f),
			Ok(None) => {}
			Err(e) => logger::debug("Instance lock", e),
		}
		if Instant::now() >= deadline {
			return None;
		}
		std::thread::sleep(Duration::from_millis(250));
	}
}

fn main() {
	let args = parse_args();
	let folder = settings::init_data_folder(args.data_folder.as_deref());
	let _ = std::fs::create_dir_all(folder);
	logger::init(&folder.join("Logs"));

	let wait = Duration::from_secs(if args.wait_for_lock { 30 } else { 1 });
	let Some(instance_lock) = acquire_instance_lock(folder, wait) else {
		show_error(&format!("PingTracer is already running with the data folder {}.", folder.display()));
		std::process::exit(1);
	};
	// Kept open until the process ends (the operating system then releases and deletes it).  `forget` means "never run this
	// value's cleanup", which is what we want here.
	std::mem::forget(instance_lock);

	let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default();
	logger::info(format!("PingTracer {} (Tauri) starting from {exe}", env!("CARGO_PKG_VERSION")));

	let mut loaded = Settings::load();
	// One-time migration from the legacy per-host settings to configurations.
	configs::migrate_from_settings(&mut loaded);
	logger::set_size_limit_mb(loaded.log_size_limit_mb);
	logger::start_culling_thread();
	let saved_window = loaded.app_window;
	let settings: settings::SharedSettings = Arc::new(Mutex::new(loaded));
	let hub = Hub::new(Arc::clone(&settings));

	// The main window's position and size, kept up to date while it is in its normal state (not minimized or maximized).
	let window_params: Arc<Mutex<Option<WindowParams>>> = Arc::new(Mutex::new(saved_window));

	let setup_hub = Arc::clone(&hub);
	let app = tauri::Builder::default()
		.manage(Arc::clone(&hub))
		.invoke_handler(tauri::generate_handler![connect, send, disconnect])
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
			setup_hub.start();
			#[cfg(unix)]
			exit_on_signals(app.handle().clone());
			Ok(())
		})
		.build(tauri::generate_context!())
		.expect("error while starting the user interface");

	app.run(move |app, event| match event {
		RunEvent::WindowEvent { label, event: WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::CloseRequested { .. }, .. } => {
			if let Some(w) = app.get_webview_window(&label) {
				if let Some(p) = window_geometry(&w) {
					*window_params.lock().unwrap() = Some(p);
				}
			}
		}
		RunEvent::Exit => {
			let started = Instant::now();
			hub.shutdown();
			// The trace session used to monitor processes outlives this process unless it is stopped.
			process_net::shutdown();
			let params = *window_params.lock().unwrap();
			hub.update_settings(|s| {
				s.app_window = params;
				true
			});
			logger::info(format!("Monitoring stopped and all data saved in {} ms.", started.elapsed().as_millis()));
		}
		_ => {}
	});
}

/// Exits gracefully, saving all data as when the window is closed, when the process is asked to stop: SIGTERM (`kill`,
/// systemd stopping a service, a shutdown), SIGINT (Ctrl+C in a terminal) or SIGHUP (its terminal closed).  A second
/// signal while that is under way ends the process at once.
#[cfg(unix)]
fn exit_on_signals(app: tauri::AppHandle) {
	use tokio::signal::unix::{SignalKind, signal};
	tauri::async_runtime::spawn(async move {
		let (Ok(mut term), Ok(mut int), Ok(mut hup)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt()), signal(SignalKind::hangup())) else {
			logger::info("Could not listen for stop signals; SIGTERM will end PingTracer without saving.");
			return;
		};
		let mut stopping = false;
		loop {
			// Whichever signal comes first.
			let name = tokio::select! {
				_ = term.recv() => "SIGTERM",
				_ = int.recv() => "SIGINT",
				_ = hup.recv() => "SIGHUP",
			};
			if stopping {
				logger::info(format!("Received {name} again: exiting without waiting."));
				std::process::exit(1);
			}
			stopping = true;
			logger::info(format!("Received {name}: stopping."));
			app.exit(0);
		}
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
