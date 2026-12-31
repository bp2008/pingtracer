//! The control plane: configurations, their run status, settings, the event log and the rest of what the server tells
//! every view (a port of the Vue interface's stores/ping.js).  Ping data itself is in data.rs.

use super::conn::Connection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::time::Duration;
use web_time::Instant;

/// A configuration as the server sends it (see configs.rs `to_json`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Config {
	pub guid: String,
	pub display_name: String,
	pub hosts: Vec<String>,
	pub process_name: String,
	pub ping_interval_ms: i64,
	pub ping_interval_custom: bool,
	pub do_trace_route: bool,
	pub reverse_dns_lookup: bool,
	#[serde(rename = "preferIPv4")]
	pub prefer_ipv4: bool,
	pub monitor_unresponsive_hops: bool,
	pub draw_server_names: bool,
	pub draw_last_ping: bool,
	pub draw_average: bool,
	pub draw_jitter: bool,
	pub draw_min_max: bool,
	pub draw_packet_loss: bool,
	pub draw_limit_text: bool,
	pub bad_threshold: i64,
	pub worse_threshold: i64,
	pub upper_limit: i64,
	pub lower_limit: i64,
	#[serde(rename = "scalingMethodID")]
	pub scaling_method_id: i64,
	pub event_log_file: bool,
	pub data_retention_override_seconds: i64,
}

impl Default for Config {
	fn default() -> Self {
		Config {
			guid: String::new(),
			display_name: String::new(),
			hosts: Vec::new(),
			process_name: String::new(),
			ping_interval_ms: 1000,
			ping_interval_custom: false,
			do_trace_route: true,
			reverse_dns_lookup: true,
			prefer_ipv4: true,
			monitor_unresponsive_hops: false,
			draw_server_names: true,
			draw_last_ping: true,
			draw_average: true,
			draw_jitter: false,
			draw_min_max: false,
			draw_packet_loss: true,
			draw_limit_text: false,
			bad_threshold: 100,
			worse_threshold: 200,
			upper_limit: 300,
			lower_limit: 0,
			scaling_method_id: 0,
			event_log_file: true,
			data_retention_override_seconds: 0,
		}
	}
}

impl Config {
	pub fn is_process(&self) -> bool {
		!self.process_name.trim().is_empty()
	}

	/// How many graph slots a run gives hosts: one per host listed (once each), none for a program (whose hosts take
	/// slots as they come).
	pub fn slot_count(&self) -> usize {
		if self.is_process() {
			return 0;
		}
		let mut seen: Vec<String> = Vec::new();
		for h in self.hosts.iter().flat_map(|h| h.split([',', ' ', '\r', '\n', '\t'])).map(str::trim).filter(|h| !h.is_empty()) {
			let k = h.to_lowercase();
			if !seen.contains(&k) {
				seen.push(k);
			}
		}
		seen.len()
	}

	/// The host entries joined with commas.
	pub fn host_string(&self) -> String {
		self.hosts.iter().map(|h| h.trim()).filter(|h| !h.is_empty()).collect::<Vec<_>>().join(", ")
	}

	/// The name shown for it: its display name, else its hosts or program.
	pub fn name(&self) -> String {
		if !self.display_name.trim().is_empty() {
			self.display_name.trim().to_string()
		} else if self.is_process() {
			self.process_name.trim().to_string()
		} else {
			let h = self.host_string();
			if h.is_empty() { "(no hosts)".into() } else { h }
		}
	}

	/// The channel of its sessions.
	pub fn channel(&self) -> String {
		format!("cfg:{}", self.guid)
	}
}

#[derive(Clone, Debug, Default)]
pub struct Status {
	pub status: String,
	pub is_running: bool,
	pub starting: bool,
	pub loading: bool,
	pub sent: u64,
	pub lost: u64,
}

/// The server's global settings (`settings` messages), editable in the settings dialog.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ServerSettings {
	pub ping_timeout_ms: i64,
	pub max_hops: i64,
	pub payload_bytes: i64,
	/// Graph data is saved to disk (otherwise it is only kept in memory).  Changed at once: see [`Model::set_setting`].
	pub save_session_data: bool,
	pub data_retention_seconds: i64,
	/// The same, while saving is off.
	pub memory_retention_seconds: i64,
	/// Event logs are written, for the configurations that do not turn it off.  Changed at once, too.
	pub event_logging: bool,
	/// Everything PingTracer keeps is in here (graph data too, unless `data_directory` is elsewhere).
	pub data_folder: String,
	pub data_directory: String,
	pub log_size_limit_mb: i64,
	pub log_directory: String,
}

impl ServerSettings {
	fn from_json(v: &Value) -> ServerSettings {
		let i = |k: &str| v.get(k).and_then(Value::as_i64).unwrap_or(0);
		let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
		let b = |k: &str| v.get(k).and_then(Value::as_bool).unwrap_or(false);
		ServerSettings {
			ping_timeout_ms: i("pingTimeoutMs"),
			max_hops: i("maxHops"),
			payload_bytes: i("payloadBytes"),
			save_session_data: b("saveSessionData"),
			data_retention_seconds: i("dataRetentionSeconds"),
			memory_retention_seconds: i("memoryRetentionSeconds"),
			event_logging: b("eventLogging"),
			data_folder: s("dataFolder"),
			data_directory: s("dataDirectory"),
			log_size_limit_mb: i("logSizeLimitMB"),
			log_directory: s("logDirectory"),
		}
	}
}

/// What the session data takes (`storageUsage` messages), in bytes.
#[derive(Clone, Copy, Debug)]
pub struct StorageUsage {
	pub session_bytes: f64,
	pub session_files: u64,
	/// The data in memory.
	pub memory_bytes: f64,
}

/// An error notice, shown for a few seconds.
pub struct Toast {
	pub id: u64,
	pub message: String,
	pub until: Instant,
}

const ERROR_TOAST: Duration = Duration::from_secs(8);
/// How long the traffic of each host of a monitored program is remembered, for its chart.
const FLOW_HISTORY: Duration = Duration::from_secs(60);
const LOG_KEEP: usize = 1000;

#[derive(Default)]
pub struct Model {
	pub connected: bool,
	pub configurations: Vec<Config>,
	pub configurations_loaded: bool,
	/// The configuration the server suggests showing first (the last one started).
	pub default_guid: Option<String>,
	pub statuses: HashMap<String, Status>,
	pub log: VecDeque<String>,
	/// Log lines that arrived since the log was last shown.
	pub log_unread: usize,
	pub log_has_problem: bool,
	pub toasts: Vec<Toast>,
	next_toast: u64,
	pub settings: Option<ServerSettings>,
	/// `history`: { directory, files: [{ name, path, size, modified, ... }] }
	pub history: Option<Value>,
	pub storage_usage: Option<StorageUsage>,
	/// channel -> why it could not be opened.
	pub channel_errors: HashMap<String, String>,
	pub process_monitoring: bool,
	/// This window may change the web interface's settings.
	pub local: bool,
	/// PingTracer runs as the background service (this window is its client).
	pub headless: bool,
	/// guid -> the remote hosts of the program a running configuration monitors.
	pub process_flows: HashMap<String, Value>,
	/// guid -> ip -> (when, sent, received bytes per second), oldest first.
	pub flow_history: HashMap<String, HashMap<String, VecDeque<(Instant, f64, f64)>>>,
	/// The programs that use the network, for the configuration editor.
	pub processes: Option<Value>,
	/// Where the web interface listens: { port, interfaces, access, url, listeners }.
	pub web_server: Option<Value>,
	/// The choices for where the web interface listens: [{ entry, text, chosen }].
	pub net_interfaces: Option<Value>,
	/// rid -> the guid the server saved a configuration as (see save_config).
	pub saved: HashMap<String, String>,
	/// Data directories an older version left at the old place, beside newer ones (see config_data::move_into_by_guid):
	/// [{ guid, name, path, sizeBytes, files, lastWriteMs }].
	pub old_data_folders: Vec<Value>,
	next_rid: u64,
}

impl Model {
	pub fn on_connected(&mut self) {
		self.connected = true;
	}

	pub fn on_disconnected(&mut self) {
		self.connected = false;
		// The server sends every status again; one that restarted knows nothing of runs it has not resumed.
		self.statuses.clear();
		self.process_flows.clear();
		self.flow_history.clear();
		self.web_server = None;
	}

	pub fn on_json(&mut self, v: &Value) {
		let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
		match v.get("type").and_then(Value::as_str).unwrap_or("") {
			"hello" => {
				self.process_monitoring = v.pointer("/features/processMonitoring").and_then(Value::as_bool).unwrap_or(false);
				self.local = v.get("local").and_then(Value::as_bool).unwrap_or(false);
				self.headless = v.get("headless").and_then(Value::as_bool).unwrap_or(false);
			}
			"webServer" => self.web_server = Some(v.clone()),
			"netInterfaces" => self.net_interfaces = v.get("items").cloned(),
			"processFlows" => {
				let guid = s("guid");
				self.record_flow_history(&guid, v);
				if v.get("active").and_then(Value::as_bool).unwrap_or(false) {
					self.process_flows.insert(guid, v.clone());
				} else {
					self.process_flows.remove(&guid);
				}
			}
			"processes" => self.processes = Some(v.clone()),
			"configurations" => {
				self.configurations = v
					.get("configurations")
					.and_then(Value::as_array)
					.map(|a| a.iter().filter_map(|c| serde_json::from_value(c.clone()).ok()).collect())
					.unwrap_or_default();
				self.default_guid = v.get("defaultGuid").and_then(Value::as_str).map(str::to_string);
				self.configurations_loaded = true;
			}
			"configSaved" => {
				if let Some(rid) = v.get("rid").and_then(Value::as_str) {
					self.saved.insert(rid.to_string(), s("guid"));
				}
			}
			"configDeleted" => {
				self.statuses.remove(&s("guid"));
			}
			"status" => {
				let st = Status {
					status: s("status"),
					is_running: v.get("isRunning").and_then(Value::as_bool).unwrap_or(false),
					starting: v.get("starting").and_then(Value::as_bool).unwrap_or(false),
					loading: v.get("loading").and_then(Value::as_bool).unwrap_or(false),
					sent: v.get("sent").and_then(Value::as_u64).unwrap_or(0),
					lost: v.get("lost").and_then(Value::as_u64).unwrap_or(0),
				};
				self.statuses.insert(s("guid"), st);
			}
			"settings" => self.settings = Some(ServerSettings::from_json(v)),
			"storageUsage" => {
				let n = |k: &str| v.get(k).and_then(Value::as_f64).unwrap_or(0.0);
				self.storage_usage = Some(StorageUsage { session_bytes: n("sessionBytes"), session_files: n("sessionFiles") as u64, memory_bytes: n("memoryBytes") });
			}
			"history" => self.history = Some(v.clone()),
			"oldDataFolders" => self.old_data_folders = v.get("folders").and_then(Value::as_array).cloned().unwrap_or_default(),
			"channelError" => {
				self.channel_errors.insert(s("channel"), s("message"));
			}
			"logHistory" => {
				self.log = v.get("messages").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default();
			}
			"log" => {
				let line = s("message");
				if line.contains("rror") || line.contains("arning") || line.contains("nable to") {
					self.log_has_problem = true;
				}
				self.log.push_back(line);
				self.log_unread += 1;
				while self.log.len() > LOG_KEEP {
					self.log.pop_front();
				}
			}
			"error" => self.show_error(s("message")),
			_ => {}
		}
	}

	fn record_flow_history(&mut self, guid: &str, m: &Value) {
		let active = m.get("active").and_then(Value::as_bool).unwrap_or(false);
		let tracing = m.get("tracing").and_then(Value::as_bool).unwrap_or(false);
		if !active || !tracing {
			self.flow_history.remove(guid);
			return;
		}
		let now = Instant::now();
		let by_ip = self.flow_history.entry(guid.to_string()).or_default();
		for f in m.get("flows").and_then(Value::as_array).into_iter().flatten() {
			let ip = f.get("ip").and_then(Value::as_str).unwrap_or("").to_string();
			let sent = f.get("sentBps").and_then(Value::as_f64).unwrap_or(0.0);
			let recv = f.get("recvBps").and_then(Value::as_f64).unwrap_or(0.0);
			by_ip.entry(ip).or_default().push_back((now, sent, recv));
		}
		by_ip.retain(|_, list| {
			while list.front().is_some_and(|x| now - x.0 > FLOW_HISTORY) {
				list.pop_front();
			}
			!list.is_empty()
		});
	}

	pub fn show_error(&mut self, message: impl Into<String>) {
		self.next_toast += 1;
		self.toasts.push(Toast { id: self.next_toast, message: message.into(), until: Instant::now() + ERROR_TOAST });
		if self.toasts.len() > 20 {
			self.toasts.remove(0);
		}
	}

	pub fn status_of(&self, guid: &str) -> Status {
		self.statuses.get(guid).cloned().unwrap_or_else(|| Status { status: "Idle".into(), ..Default::default() })
	}

	pub fn config(&self, guid: &str) -> Option<&Config> {
		self.configurations.iter().find(|c| c.guid == guid)
	}

	pub fn running_count(&self) -> usize {
		self.statuses.values().filter(|s| s.is_running).count()
	}

	pub fn start(&self, conn: &Connection, guid: &str) {
		conn.send(json!({ "action": "start", "guid": guid }));
	}

	pub fn stop(&mut self, conn: &Connection, guid: &str) {
		if let Some(s) = self.statuses.get_mut(guid) {
			s.status = "Stopping...".into();
		}
		conn.send(json!({ "action": "stop", "guid": guid }));
	}

	/// Saves a configuration; returns the request id whose guid appears in `saved` once the server has saved it (a new one
	/// gets its guid then), or None if not connected.
	pub fn save_config(&mut self, conn: &Connection, config: &Config) -> Option<String> {
		self.next_rid += 1;
		let rid = format!("r{}", self.next_rid);
		let mut v = serde_json::to_value(config).unwrap_or(Value::Null);
		if config.guid.is_empty() {
			v["guid"] = Value::Null;
		}
		if conn.send(json!({ "action": "saveConfig", "config": v, "rid": rid })) {
			Some(rid)
		} else {
			self.show_error("Not connected to PingTracer; the configuration was not saved.");
			None
		}
	}

	pub fn delete_config(&self, conn: &Connection, guid: &str) {
		conn.send(json!({ "action": "deleteConfig", "guid": guid }));
	}

	/// Saves the order of the configurations (every guid); shown at once, confirmed by the server's new list.
	pub fn set_configuration_order(&mut self, conn: &Connection, guids: Vec<String>) {
		if !conn.send(json!({ "action": "setConfigurationOrder", "guids": guids })) {
			self.show_error("Not connected to PingTracer; the order was not saved.");
			return;
		}
		let rank: HashMap<&String, usize> = guids.iter().enumerate().map(|(i, g)| (g, i)).collect();
		self.configurations.sort_by_key(|c| rank.get(&c.guid).copied().unwrap_or(usize::MAX));
	}

	/// Changes the interval of a running configuration without saving it, to preview an edit.
	pub fn set_ping_interval(&self, conn: &Connection, guid: &str, interval_ms: i64) {
		conn.send(json!({ "action": "setPingInterval", "guid": guid, "intervalMs": interval_ms }));
	}

	/// Changes one setting now (one of the names in [`Model::save_settings`], `saveSessionData` or `eventLogging`).
	pub fn set_setting(&self, conn: &Connection, name: &str, value: Value) -> bool {
		conn.send(json!({ "action": "saveSettings", "settings": { name: value } }))
	}

	/// Saves the settings of the settings dialog's form: not those that have a button of their own.
	pub fn save_settings(&self, conn: &Connection, s: &ServerSettings) {
		conn.send(json!({ "action": "saveSettings", "settings": {
			"pingTimeoutMs": s.ping_timeout_ms,
			"maxHops": s.max_hops,
			"payloadBytes": s.payload_bytes,
			"dataRetentionSeconds": s.data_retention_seconds,
			"memoryRetentionSeconds": s.memory_retention_seconds,
			"logSizeLimitMB": s.log_size_limit_mb,
		} }));
	}

	#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
	pub fn set_web_server(&mut self, conn: &Connection, change: Value) {
		let mut msg = change;
		msg["action"] = json!("setWebServer");
		if !conn.send(msg) {
			self.show_error("Not connected to PingTracer; the change was not made.");
		}
	}
}
