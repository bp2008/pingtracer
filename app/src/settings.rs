//! Application settings, saved in settings.cfg in the data folder (the same file and format as the .NET build).

use crate::configs::HostSettings;
use crate::xml::{self, Element};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

pub const MIN_RETENTION_SECONDS: i64 = 600;
pub const MAX_RETENTION_SECONDS: i64 = 400 * 86400;
/// Largest log size limit (1 TB), in megabytes.
pub const MAX_LOG_SIZE_LIMIT_MB: i32 = 1_000_000;

/// A window's position and size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowParams {
	pub x: i32,
	pub y: i32,
	pub w: i32,
	pub h: i32,
}

/// What the window showed when the PingTracer that monitored closed, for the next window opened without arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowState {
	/// The page: `overview`, `panes` or `config` (one configuration's graph, opened from the overview).
	pub view: String,
	/// The configuration of the `config` page.
	pub guid: Option<String>,
	/// The layout of panes (the page's own JSON; see ui/src/stores/layout.js).
	pub layout: Option<String>,
	/// Only the graphs, without the title bar, menus and toolbars.
	pub graphs_only: bool,
	pub maximized: bool,
}

impl WindowState {
	/// From the page's JSON: { view, guid, layout, graphsOnly, maximized }.
	pub fn from_json(v: &serde_json::Value) -> WindowState {
		let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
		let b = |k: &str| v.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
		WindowState { view: s("view").unwrap_or_default(), guid: s("guid"), layout: s("layout"), graphs_only: b("graphsOnly"), maximized: b("maximized") }
	}

	pub fn to_json(&self) -> serde_json::Value {
		serde_json::json!({
			"view": self.view,
			"guid": self.guid,
			"layout": self.layout,
			"graphsOnly": self.graphs_only,
			"maximized": self.maximized,
		})
	}
}

/// The settings.  Fields keep the .NET names (in comments) where they differ, because those are the names in the file.
#[derive(Clone, Debug)]
pub struct Settings {
	/// `pingPayloadSizeBytes`
	pub ping_payload_size_bytes: i32,
	/// `lastLoadedConfigurationGuid`: the most recently started configuration, shown first by a new window.
	pub last_loaded_configuration_guid: Option<String>,
	/// `runningConfigurations`: guids of the configurations that are running.  When PingTracer starts, it starts them again.
	/// A configuration is removed when the user stops it, but not when PingTracer closes.
	pub running_configurations: Vec<String>,
	/// `configurationOrder`: guids in the order the user arranged them.  Configurations not listed follow, alphabetically.
	pub configuration_order: Vec<String>,
	/// `globalDataRetentionSeconds`: graph data to keep, in monitoring time, for configurations without their own setting.
	pub global_data_retention_seconds: i64,
	/// `logSizeLimitMB`: size limit of all the log files together, in megabytes of 1,000,000 bytes.
	pub log_size_limit_mb: i32,
	/// `maxHopsDefault`: largest TTL the route monitor will ever probe.
	pub max_hops_default: i32,
	/// `pingTimeoutMs`
	pub ping_timeout_ms: i32,
	/// `saveSessionData`: whether graph data is saved to disk.  If not, it is kept in memory only.
	pub save_session_data: bool,
	/// `memoryRetentionSeconds`: full-resolution graph data to keep, in monitoring time, while it is not saved to disk.
	/// Applies to every configuration.
	pub memory_retention_seconds: i64,
	/// `eventLogging`: whether event logs are written, for the configurations whose own option (`eventLogFile`) allows it.
	pub event_logging: bool,
	/// `dataFlushIntervalSeconds`: how often graph data is written to disk.
	pub data_flush_interval_seconds: i32,
	/// `dataDirectory`: where data files are written; None means `data` in the data folder.
	pub data_directory: Option<String>,
	/// `hostHistory`: PingTracer 1.x and 2.x host settings, migrated to hosts.cfg once.
	pub host_history: Vec<HostSettings>,
	/// `webPort`: TCP port of the web interface.  Never 0: when the user asks for port 0, the port that the operating system
	/// assigns is saved here instead (see web_server.rs).
	pub web_port: i32,
	/// `webListenInterfaces`: where the web interface listens.  Empty means `loopback`, so that by default only this
	/// computer can reach it.  Each entry is `loopback`, `any` (all network interfaces), `nic:{network adapter id}`
	/// (whatever addresses that adapter has at the time), or an IP address.
	pub web_listen_interfaces: Vec<String>,
	/// `appWindowParams`: the position and size of this build's window: on Windows its visible bounds in physical pixels,
	/// elsewhere its outer position and inner size in logical pixels (see gui::PLACED_IN_PHYSICAL_PIXELS).  (The .NET
	/// build's `lastWindowParams` is its small control window.)
	pub app_window: Option<WindowParams>,
	/// `appWindowState`: what that window showed (see [`WindowState`]).
	pub app_window_state: Option<WindowState>,

	/// The file as it was loaded, so that elements this build does not use (such as the .NET build's web server settings)
	/// are saved unchanged.
	document: Element,
}

impl Default for Settings {
	fn default() -> Self {
		Settings {
			ping_payload_size_bytes: 32,
			last_loaded_configuration_guid: None,
			running_configurations: Vec::new(),
			configuration_order: Vec::new(),
			global_data_retention_seconds: 7 * 86400,
			log_size_limit_mb: 25,
			max_hops_default: 30,
			ping_timeout_ms: 4000,
			save_session_data: false,
			memory_retention_seconds: 86400,
			event_logging: false,
			data_flush_interval_seconds: 60,
			data_directory: None,
			host_history: Vec::new(),
			web_port: 8010,
			web_listen_interfaces: Vec::new(),
			app_window: None,
			app_window_state: None,
			document: Element::new("Settings"),
		}
	}
}

impl Settings {
	/// Loads settings.cfg, or returns the defaults if it does not exist or cannot be read.
	pub fn load() -> Settings {
		match xml::load_file(&settings_file_path()) {
			Ok(Some(doc)) => Settings::from_element(doc),
			Ok(None) => Settings::default(),
			Err(e) => {
				crate::logger::info(format!("Unable to read settings.cfg ({e}); using the default settings."));
				Settings::default()
			}
		}
	}

	fn from_element(doc: Element) -> Settings {
		let d = Settings::default();
		let window = doc.child("appWindowParams").map(|w| WindowParams {
			x: w.get_i32("X", 0),
			y: w.get_i32("Y", 0),
			w: w.get_i32("W", 0),
			h: w.get_i32("H", 0),
		});
		Settings {
			ping_payload_size_bytes: doc.get_i32("pingPayloadSizeBytes", d.ping_payload_size_bytes),
			last_loaded_configuration_guid: doc.get_string("lastLoadedConfigurationGuid").filter(|s| !s.is_empty()),
			running_configurations: doc.get_string_list("runningConfigurations"),
			configuration_order: doc.get_string_list("configurationOrder"),
			global_data_retention_seconds: doc.get_i64("globalDataRetentionSeconds", d.global_data_retention_seconds),
			log_size_limit_mb: doc.get_i32("logSizeLimitMB", d.log_size_limit_mb),
			max_hops_default: doc.get_i32("maxHopsDefault", d.max_hops_default),
			ping_timeout_ms: doc.get_i32("pingTimeoutMs", d.ping_timeout_ms),
			save_session_data: doc.get_bool("saveSessionData", d.save_session_data),
			memory_retention_seconds: doc.get_i64("memoryRetentionSeconds", d.memory_retention_seconds),
			// Up to 3.0.0-dev6 there was no such setting, and event logs were always on.  Those versions always wrote
			// `saveSessionData`, which 2.x did not have.
			event_logging: doc.get_bool("eventLogging", doc.child("saveSessionData").is_some()),
			data_flush_interval_seconds: doc.get_i32("dataFlushIntervalSeconds", d.data_flush_interval_seconds),
			data_directory: doc.get_string("dataDirectory").filter(|s| !s.trim().is_empty()),
			host_history: doc.child("hostHistory").map(|h| h.children_named("HostSettings").map(HostSettings::from_element).collect()).unwrap_or_default(),
			web_port: Some(doc.get_i32("webPort", d.web_port)).filter(|p| (1..=65535).contains(p)).unwrap_or(d.web_port),
			web_listen_interfaces: doc.get_string_list("webListenInterfaces"),
			app_window: window.filter(|w| w.w > 0 && w.h > 0),
			app_window_state: doc.child("appWindowState").map(|e| WindowState {
				view: e.get_string("View").unwrap_or_default(),
				guid: e.get_string("Guid").filter(|s| !s.is_empty()),
				layout: e.get_string("Layout").filter(|s| !s.is_empty()),
				graphs_only: e.get_bool("GraphsOnly", false),
				maximized: e.get_bool("Maximized", false),
			}),
			document: doc,
		}
	}

	/// Saves settings.cfg.  Logs a failure (as the .NET build, which ignores it).
	pub fn save(&mut self) -> bool {
		let mut doc = std::mem::take(&mut self.document);
		if doc.name.is_empty() {
			doc = Element::new("Settings");
		}
		doc.set("pingPayloadSizeBytes", self.ping_payload_size_bytes);
		doc.set_opt_string("lastLoadedConfigurationGuid", &self.last_loaded_configuration_guid);
		doc.set_string_list("runningConfigurations", &self.running_configurations);
		doc.set_string_list("configurationOrder", &self.configuration_order);
		doc.set("globalDataRetentionSeconds", self.global_data_retention_seconds);
		doc.set("logSizeLimitMB", self.log_size_limit_mb);
		doc.set("maxHopsDefault", self.max_hops_default);
		doc.set("pingTimeoutMs", self.ping_timeout_ms);
		doc.set("saveSessionData", self.save_session_data);
		doc.set("memoryRetentionSeconds", self.memory_retention_seconds);
		doc.set("eventLogging", self.event_logging);
		doc.set("dataFlushIntervalSeconds", self.data_flush_interval_seconds);
		doc.set_opt_string("dataDirectory", &self.data_directory);
		let mut history = Element::new("hostHistory");
		history.children = self.host_history.iter().map(HostSettings::to_element).collect();
		doc.set_child(history);
		doc.set("webPort", self.web_port);
		doc.set_string_list("webListenInterfaces", &self.web_listen_interfaces);
		match self.app_window {
			Some(w) => {
				let mut e = Element::new("appWindowParams");
				e.children = vec![
					Element::with_text("X", w.x.to_string()),
					Element::with_text("Y", w.y.to_string()),
					Element::with_text("W", w.w.to_string()),
					Element::with_text("H", w.h.to_string()),
				];
				doc.set_child(e);
			}
			None => doc.children.retain(|c| c.name != "appWindowParams"),
		}
		match &self.app_window_state {
			Some(st) => {
				let mut e = Element::new("appWindowState");
				e.children = vec![Element::with_text("View", st.view.clone())];
				if let Some(g) = &st.guid {
					e.children.push(Element::with_text("Guid", g.clone()));
				}
				if let Some(l) = &st.layout {
					e.children.push(Element::with_text("Layout", l.clone()));
				}
				e.children.push(Element::with_text("GraphsOnly", st.graphs_only.to_string()));
				e.children.push(Element::with_text("Maximized", st.maximized.to_string()));
				doc.set_child(e);
			}
			None => doc.children.retain(|c| c.name != "appWindowState"),
		}
		let result = xml::save_file(&settings_file_path(), &doc);
		self.document = doc;
		match result {
			Ok(()) => true,
			Err(e) => {
				crate::logger::debug("Unable to save settings.cfg", e);
				false
			}
		}
	}

	/// The directory holding every configuration's data directory.
	pub fn data_root(&self) -> PathBuf {
		match &self.data_directory {
			Some(d) => PathBuf::from(d),
			None => data_folder().join("data"),
		}
	}

	/// The graph data retention that applies to a configuration, in seconds of monitoring time: its own, or the global one;
	/// or the one for data in memory, while saving is off.
	pub fn retention_seconds_for(&self, override_seconds: i64) -> i64 {
		if !self.save_session_data {
			return self.memory_retention_seconds;
		}
		if override_seconds > 0 { override_seconds } else { self.global_data_retention_seconds }
	}
}

/// The settings, shared by everything that reads or changes them.  `Arc<Mutex<..>>`: a reference-counted pointer to data
/// that one thread at a time may use.
pub type SharedSettings = std::sync::Arc<std::sync::Mutex<Settings>>;

static DATA_FOLDER: OnceLock<PathBuf> = OnceLock::new();

/// Sets the data folder.  Call once, at startup.  `override_folder` comes from the `--data` command line argument.
///
/// The data folder holds settings, configurations, logs and graph data: the override if given, else the one
/// [`default_data_folder`] picks for this executable.
pub fn init_data_folder(override_folder: Option<&str>) -> &'static Path {
	DATA_FOLDER.get_or_init(|| {
		if let Some(f) = override_folder.filter(|f| !f.trim().is_empty()) {
			return std::path::absolute(f).unwrap_or_else(|_| PathBuf::from(f));
		}
		default_data_folder(&std::env::current_exe().unwrap_or_default())
	})
}

/// The folder, inside PingTracer 1.x and 2.x's data folder, that PingTracer 3 uses as its own.  The two must not share
/// files: 2.x saves settings.cfg and hosts.cfg in its own format, dropping what it does not know, and takes no lock.  The
/// first run imports from the older versions' folder (see legacy.rs).
pub const PT3_FOLDER: &str = "pt3";

/// The data folder the executable `exe` uses without `--data`.  Portable mode (see [`is_portable`]): the `pt3` folder beside
/// the executable, however it is started.  Otherwise on Windows the one the whole computer shares, and elsewhere the
/// person's own.
pub fn default_data_folder(exe: &Path) -> PathBuf {
	match exe.parent() {
		Some(dir) if is_portable(exe) => dir.join(PT3_FOLDER),
		_ if cfg!(windows) => shared_folder(),
		_ => per_user_folder(),
	}
}

/// The data folder everyone on the computer shares, with the service: `%ProgramData%\PingTracer` (Windows only).  Windows is
/// asked for it, as the installer does, so that the windows, the service and the installer agree whatever their environment
/// variables say.
pub fn shared_folder() -> PathBuf {
	#[cfg(windows)]
	if let Ok(root) = crate::known_folder::program_data() {
		return root.join("PingTracer");
	}
	let root = std::env::var_os("ProgramData").filter(|p| !p.is_empty()).map_or_else(|| PathBuf::from(r"C:\ProgramData"), PathBuf::from);
	root.join("PingTracer")
}

/// The data folder in the person's own application data: `%APPDATA%\PingTracer\pt3` on Windows, where it was up to
/// 3.0.0-dev6 (see data_move.rs), and in the platform's configuration directory elsewhere.
pub fn per_user_folder() -> PathBuf {
	app_data_dir().join("PingTracer").join(PT3_FOLDER)
}

/// An executable with "portable" in its file name, such as `PingTracer-Portable.exe`, is a portable one: it keeps its data
/// beside itself.  The name is all that differs, so renaming the executable changes the mode.
pub fn is_portable(exe: &Path) -> bool {
	exe.file_stem().is_some_and(|n| n.to_string_lossy().to_lowercase().contains("portable"))
}

fn is_pt3_folder(folder: &Path) -> bool {
	folder.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(PT3_FOLDER))
}

/// The folder of PingTracer 1.x and 2.x to import from: the one that `data_folder` is PingTracer 3's folder in, if it is one
/// (named `pt3`), and for the shared folder, the person's own.
pub fn legacy_folder(data_folder: &Path) -> Option<PathBuf> {
	if is_pt3_folder(data_folder) {
		data_folder.parent().map(Path::to_path_buf)
	} else if is_shared_folder(data_folder) {
		per_user_folder().parent().map(Path::to_path_buf)
	} else {
		None
	}
}

pub fn is_shared_folder(data_folder: &Path) -> bool {
	cfg!(windows) && crate::service::same_path(&data_folder.to_string_lossy(), &shared_folder().to_string_lossy())
}

/// The data folder (see [`init_data_folder`]).
pub fn data_folder() -> &'static Path {
	init_data_folder(None)
}

pub fn settings_file_path() -> PathBuf {
	data_folder().join("settings.cfg")
}

fn app_data_dir() -> PathBuf {
	#[cfg(windows)]
	{
		if let Some(p) = std::env::var_os("APPDATA") {
			return PathBuf::from(p);
		}
	}
	#[cfg(target_os = "macos")]
	{
		if let Some(h) = std::env::var_os("HOME") {
			return PathBuf::from(h).join("Library/Application Support");
		}
	}
	#[cfg(all(unix, not(target_os = "macos")))]
	{
		if let Some(x) = std::env::var_os("XDG_CONFIG_HOME") {
			return PathBuf::from(x);
		}
		if let Some(h) = std::env::var_os("HOME") {
			return PathBuf::from(h).join(".config");
		}
	}
	std::env::current_dir().unwrap_or_default()
}

#[cfg(test)]
mod tests {
	use super::*;

	fn from_xml(children: &[(&str, &str)]) -> Settings {
		let mut e = Element::new("Settings");
		e.children = children.iter().map(|(n, t)| Element::with_text(*n, t.to_string())).collect();
		Settings::from_element(e)
	}

	/// New installations write neither session data nor event logs.
	#[test]
	fn nothing_is_logged_by_default() {
		for s in [Settings::default(), from_xml(&[])] {
			assert!(!s.save_session_data);
			assert!(!s.event_logging);
			assert_eq!(s.memory_retention_seconds, 86400);
		}
		// Settings of 2.x, which had neither.
		let s = from_xml(&[("pingPayloadSizeBytes", "32"), ("logTextOutputToFile", "true")]);
		assert!(!s.save_session_data && !s.event_logging);
	}

	/// Settings saved by an earlier 3.0.0 go on as they were: event logs were always on then.
	#[test]
	fn earlier_installations_keep_logging() {
		let s = from_xml(&[("saveSessionData", "true")]);
		assert!(s.save_session_data && s.event_logging);
		let s = from_xml(&[("saveSessionData", "false")]);
		assert!(!s.save_session_data && s.event_logging);
		// Once there is a setting, it counts.
		let s = from_xml(&[("saveSessionData", "true"), ("eventLogging", "false")]);
		assert!(s.save_session_data && !s.event_logging);
	}

	/// While saving is off, the memory setting applies to every configuration.
	#[test]
	fn retention_depends_on_saving() {
		let mut s = Settings { save_session_data: true, ..Default::default() };
		assert_eq!((s.retention_seconds_for(0), s.retention_seconds_for(3600)), (7 * 86400, 3600));
		s.save_session_data = false;
		assert_eq!((s.retention_seconds_for(0), s.retention_seconds_for(30 * 86400)), (86400, 86400));
	}
}
