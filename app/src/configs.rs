//! Ping configurations (sets of hosts and monitoring options), saved in hosts.cfg in the data folder (the same file and
//! format as the .NET build).

use crate::settings::{self, Settings};
use crate::xml::{self, Element};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Mutex;

/// The shortest interval between pings, in milliseconds.
pub const MIN_PING_INTERVAL_MS: i64 = 100;
/// The longest interval between pings, in milliseconds (one day).
pub const MAX_PING_INTERVAL_MS: i64 = 86_400_000;

/// True if `ms` is a valid ping interval: from [`MIN_PING_INTERVAL_MS`] to [`MAX_PING_INTERVAL_MS`].
pub fn is_valid_ping_interval_ms(ms: i64) -> bool {
	(MIN_PING_INTERVAL_MS..=MAX_PING_INTERVAL_MS).contains(&ms)
}

/// The interval that replaces 0, which paused a configuration in version 3.0.0-a4 and earlier (and in PingTracer 2.x):
/// one ping per second.  A configuration is stopped instead now.
pub const PAUSED_REPLACEMENT_MS: i32 = 1000;

/// A distinct set of hosts and monitoring options.
#[derive(Clone, Debug)]
pub struct PingConfiguration {
	pub guid: String,
	pub display_name: String,
	/// Host entries, each a host name or address (an entry may hold several, separated by commas or spaces).
	pub hosts: Vec<String>,
	/// If not empty, the executable name of a program (e.g. "Game.exe") whose remote hosts are found and monitored while it
	/// runs, instead of `hosts`.  Windows only.
	pub process_name: String,
	/// Milliseconds between pings.
	pub ping_interval_ms: i32,
	/// True if the editor shows the interval as milliseconds instead of the ping rate slider (only the editor uses this).
	pub ping_interval_custom: bool,
	pub do_trace_route: bool,
	pub reverse_dns_lookup: bool,
	/// Prefer IPv4 addresses when DNS returns both.
	pub prefer_ipv4: bool,
	pub monitor_unresponsive_hops: bool,
	/// Graph data to keep, in monitoring time, or 0 for the global setting.
	pub data_retention_override_seconds: i64,
	pub draw_server_names: bool,
	pub draw_last_ping: bool,
	pub draw_average: bool,
	pub draw_jitter: bool,
	pub draw_min_max: bool,
	pub draw_packet_loss: bool,
	pub draw_limit_text: bool,
	pub bad_threshold: i32,
	pub worse_threshold: i32,
	pub upper_limit: i32,
	pub lower_limit: i32,
	pub scaling_method_id: i32,
	/// Write the configuration's significant network events to a file in the event log folder (see event_log/mod.rs).
	pub event_log_file: bool,
}

impl Default for PingConfiguration {
	fn default() -> Self {
		PingConfiguration {
			guid: new_guid(),
			display_name: String::new(),
			hosts: Vec::new(),
			process_name: String::new(),
			ping_interval_ms: 1000,
			ping_interval_custom: false,
			do_trace_route: true,
			reverse_dns_lookup: true,
			prefer_ipv4: true,
			monitor_unresponsive_hops: false,
			data_retention_override_seconds: 0,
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
		}
	}
}

/// Converts a PingTracer 2.x ping rate to an interval, as PingTracer 2.x did: `rate` pings per second or one ping every
/// `rate` seconds, never faster than [`MIN_PING_INTERVAL_MS`].  0 (paused) becomes [`PAUSED_REPLACEMENT_MS`].
pub fn legacy_rate_to_interval_ms(rate: i32, pings_per_second: bool) -> i32 {
	if rate <= 0 {
		PAUSED_REPLACEMENT_MS
	} else if pings_per_second {
		(MIN_PING_INTERVAL_MS as i32).max(1000 / rate)
	} else {
		(1000 * rate as i64).clamp(MIN_PING_INTERVAL_MS, MAX_PING_INTERVAL_MS) as i32
	}
}

impl PingConfiguration {
	pub fn from_element(e: &Element) -> PingConfiguration {
		let d = PingConfiguration::default();
		let mut cfg = PingConfiguration {
			guid: e.get_string("guid").filter(|g| !g.is_empty()).unwrap_or(d.guid),
			display_name: e.get_string("displayName").unwrap_or_default(),
			hosts: e
				.child("hosts")
				.map(|h| h.children_named("Host").map(|h| h.get_string("hostname").unwrap_or_default()).collect())
				.unwrap_or_default(),
			process_name: e.get_string("processName").unwrap_or_default().trim().to_string(),
			ping_interval_ms: e.get_i32("pingIntervalMs", d.ping_interval_ms),
			ping_interval_custom: e.get_bool("pingIntervalCustom", d.ping_interval_custom),
			do_trace_route: e.get_bool("doTraceRoute", d.do_trace_route),
			reverse_dns_lookup: e.get_bool("reverseDnsLookup", d.reverse_dns_lookup),
			prefer_ipv4: e.get_bool("preferIPv4", d.prefer_ipv4),
			monitor_unresponsive_hops: e.get_bool("monitorUnresponsiveHops", d.monitor_unresponsive_hops),
			data_retention_override_seconds: e.get_i64("dataRetentionOverrideSeconds", 0),
			draw_server_names: e.get_bool("drawServerNames", d.draw_server_names),
			draw_last_ping: e.get_bool("drawLastPing", d.draw_last_ping),
			draw_average: e.get_bool("drawAverage", d.draw_average),
			draw_jitter: e.get_bool("drawJitter", d.draw_jitter),
			draw_min_max: e.get_bool("drawMinMax", d.draw_min_max),
			draw_packet_loss: e.get_bool("drawPacketLoss", d.draw_packet_loss),
			draw_limit_text: e.get_bool("drawLimitText", d.draw_limit_text),
			bad_threshold: e.get_i32("badThreshold", d.bad_threshold),
			worse_threshold: e.get_i32("worseThreshold", d.worse_threshold),
			upper_limit: e.get_i32("upperLimit", d.upper_limit),
			lower_limit: e.get_i32("lowerLimit", d.lower_limit),
			scaling_method_id: e.get_i32("ScalingMethodID", d.scaling_method_id),
			event_log_file: e.get_bool("eventLogFile", d.event_log_file),
		};
		// A PingTracer 2.x hosts.cfg has a ping rate instead of an interval.
		if let Some(rate) = e.get_opt_i32("rate") {
			cfg.ping_interval_ms = legacy_rate_to_interval_ms(rate, e.get_bool("pingsPerSecond", true));
		}
		if cfg.ping_interval_ms == 0 {
			cfg.ping_interval_ms = PAUSED_REPLACEMENT_MS;
		}
		cfg
	}

	fn to_element(&self) -> Element {
		let mut e = Element::new("PingConfiguration");
		e.set("guid", &self.guid);
		e.set("displayName", &self.display_name);
		let mut hosts = Element::new("hosts");
		for h in &self.hosts {
			let mut host = Element::new("Host");
			host.set("hostname", h);
			hosts.children.push(host);
		}
		e.set_child(hosts);
		if self.is_process() {
			e.set("processName", &self.process_name);
		}
		e.set("pingIntervalMs", self.ping_interval_ms);
		e.set("pingIntervalCustom", self.ping_interval_custom);
		e.set("doTraceRoute", self.do_trace_route);
		e.set("reverseDnsLookup", self.reverse_dns_lookup);
		e.set("preferIPv4", self.prefer_ipv4);
		e.set("monitorUnresponsiveHops", self.monitor_unresponsive_hops);
		e.set("dataRetentionOverrideSeconds", self.data_retention_override_seconds);
		e.set("drawServerNames", self.draw_server_names);
		e.set("drawLastPing", self.draw_last_ping);
		e.set("drawAverage", self.draw_average);
		e.set("drawJitter", self.draw_jitter);
		e.set("drawMinMax", self.draw_min_max);
		e.set("drawPacketLoss", self.draw_packet_loss);
		e.set("drawLimitText", self.draw_limit_text);
		e.set("badThreshold", self.bad_threshold);
		e.set("worseThreshold", self.worse_threshold);
		e.set("upperLimit", self.upper_limit);
		e.set("lowerLimit", self.lower_limit);
		e.set("ScalingMethodID", self.scaling_method_id);
		e.set("eventLogFile", self.event_log_file);
		e
	}

	/// True if the configuration monitors the remote hosts of a process instead of a list of hosts.
	pub fn is_process(&self) -> bool {
		!self.process_name.trim().is_empty()
	}

	/// The host entries joined with commas (the default display name).
	pub fn host_string(&self) -> String {
		self.hosts.iter().filter(|h| !h.trim().is_empty()).cloned().collect::<Vec<_>>().join(",")
	}

	/// The name the configuration is shown with: its display name, else its program or hosts.
	pub fn shown_name(&self) -> String {
		let name = self.display_name.trim();
		if !name.is_empty() {
			name.to_string()
		} else if self.is_process() {
			self.process_name.trim().to_string()
		} else {
			self.host_string()
		}
	}

	/// The configuration as the user interface sees it.
	pub fn to_json(&self) -> Value {
		json!({
			"guid": self.guid,
			"displayName": self.display_name,
			"hosts": self.hosts,
			"processName": self.process_name,
			"pingIntervalMs": self.ping_interval_ms,
			"pingIntervalCustom": self.ping_interval_custom,
			"doTraceRoute": self.do_trace_route,
			"reverseDnsLookup": self.reverse_dns_lookup,
			"preferIPv4": self.prefer_ipv4,
			"monitorUnresponsiveHops": self.monitor_unresponsive_hops,
			"drawServerNames": self.draw_server_names,
			"drawLastPing": self.draw_last_ping,
			"drawAverage": self.draw_average,
			"drawJitter": self.draw_jitter,
			"drawMinMax": self.draw_min_max,
			"drawPacketLoss": self.draw_packet_loss,
			"drawLimitText": self.draw_limit_text,
			"badThreshold": self.bad_threshold,
			"worseThreshold": self.worse_threshold,
			"upperLimit": self.upper_limit,
			"lowerLimit": self.lower_limit,
			"scalingMethodID": self.scaling_method_id,
			"eventLogFile": self.event_log_file,
			"dataRetentionOverrideSeconds": self.data_retention_override_seconds,
		})
	}
}

/// A version 4 random GUID in the usual text form.  Uses the operating system's random number generator through the
/// standard library's hash seed, which is plenty for an identifier that only needs to be unique.
pub fn new_guid() -> String {
	use std::hash::{BuildHasher, Hasher};
	let mut bytes = [0u8; 16];
	for (i, chunk) in bytes.chunks_mut(8).enumerate() {
		// Each RandomState has fresh random keys.
		let mut h = std::collections::hash_map::RandomState::new().build_hasher();
		h.write_u64(crate::clock::now_unix_ms() as u64 ^ i as u64);
		chunk.copy_from_slice(&h.finish().to_le_bytes());
	}
	bytes[6] = (bytes[6] & 0x0F) | 0x40;
	bytes[8] = (bytes[8] & 0x3F) | 0x80;
	let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
	format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// Guards reading and writing hosts.cfg within this process.
static FILE_LOCK: Mutex<()> = Mutex::new(());

pub fn hosts_file_path() -> PathBuf {
	settings::data_folder().join("hosts.cfg")
}

fn sort(list: &mut [PingConfiguration]) {
	list.sort_by_key(|c| c.display_name.to_lowercase());
}

/// Loads every configuration from hosts.cfg, sorted by name.  Returns an empty list if the file does not exist or cannot
/// be read.
pub fn load_all() -> Vec<PingConfiguration> {
	let _guard = FILE_LOCK.lock().unwrap();
	load_all_locked()
}

fn load_all_locked() -> Vec<PingConfiguration> {
	match xml::load_file(&hosts_file_path()) {
		Ok(Some(doc)) => {
			let mut list: Vec<PingConfiguration> = doc
				.child("configurations")
				.map(|c| c.children_named("PingConfiguration").map(PingConfiguration::from_element).collect())
				.unwrap_or_default();
			sort(&mut list);
			list
		}
		Ok(None) => Vec::new(),
		Err(e) => {
			crate::logger::info(format!("Unable to read hosts.cfg: {e}"));
			Vec::new()
		}
	}
}

fn save_all_locked(list: &mut Vec<PingConfiguration>) {
	sort(list);
	let mut doc = Element::new("PingConfigurations");
	let mut configs = Element::new("configurations");
	configs.children = list.iter().map(PingConfiguration::to_element).collect();
	doc.children.push(configs);
	if let Err(e) = xml::save_file(&hosts_file_path(), &doc) {
		crate::logger::debug("Unable to save hosts.cfg", e);
	}
}

/// Finds a configuration by guid.
pub fn load(guid: &str) -> Option<PingConfiguration> {
	if guid.is_empty() {
		return None;
	}
	load_all().into_iter().find(|c| c.guid == guid)
}

/// Saves one configuration: reads hosts.cfg, replaces or adds it, and writes the file.
pub fn save_one(cfg: &PingConfiguration) {
	let _guard = FILE_LOCK.lock().unwrap();
	let mut list = load_all_locked();
	match list.iter_mut().find(|c| c.guid == cfg.guid) {
		Some(existing) => *existing = cfg.clone(),
		None => list.push(cfg.clone()),
	}
	save_all_locked(&mut list);
}

/// Deletes one configuration from hosts.cfg.
pub fn delete_one(guid: &str) {
	let _guard = FILE_LOCK.lock().unwrap();
	let mut list = load_all_locked();
	list.retain(|c| c.guid != guid);
	save_all_locked(&mut list);
}

/// A host entry of PingTracer 1.x and 2.x, which kept them in settings.cfg.
#[derive(Clone, Debug)]
pub struct HostSettings {
	element: Element,
}

impl HostSettings {
	pub fn from_element(e: &Element) -> HostSettings {
		HostSettings { element: e.clone() }
	}

	pub fn to_element(&self) -> Element {
		self.element.clone()
	}

	fn to_configuration(&self) -> PingConfiguration {
		let e = &self.element;
		let d = PingConfiguration::default();
		let host = e.get_string("host").unwrap_or_default();
		let display_name = e.get_string("displayName").filter(|n| !n.trim().is_empty()).unwrap_or_else(|| host.clone());
		PingConfiguration {
			display_name,
			hosts: host.split([',', ' ']).map(str::trim).filter(|h| !h.is_empty()).map(str::to_string).collect(),
			prefer_ipv4: e.get_bool("preferIpv4", true),
			ping_interval_ms: legacy_rate_to_interval_ms(e.get_i32("rate", 1), e.get_bool("pingsPerSecond", true)),
			do_trace_route: e.get_bool("doTraceRoute", d.do_trace_route),
			reverse_dns_lookup: e.get_bool("reverseDnsLookup", d.reverse_dns_lookup),
			draw_server_names: e.get_bool("drawServerNames", d.draw_server_names),
			draw_last_ping: e.get_bool("drawLastPing", d.draw_last_ping),
			draw_average: e.get_bool("drawAverage", d.draw_average),
			draw_jitter: e.get_bool("drawJitter", d.draw_jitter),
			draw_min_max: e.get_bool("drawMinMax", d.draw_min_max),
			draw_packet_loss: e.get_bool("drawPacketLoss", d.draw_packet_loss),
			draw_limit_text: e.get_bool("drawLimitText", d.draw_limit_text),
			bad_threshold: e.get_i32("badThreshold", d.bad_threshold),
			worse_threshold: e.get_i32("worseThreshold", d.worse_threshold),
			upper_limit: e.get_i32("upperLimit", d.upper_limit),
			lower_limit: e.get_i32("lowerLimit", d.lower_limit),
			scaling_method_id: e.get_i32("ScalingMethodID", d.scaling_method_id),
			..d
		}
	}
}

/// One-time migration of PingTracer 1.x and 2.x host settings (in settings.cfg) to configurations in hosts.cfg.
pub fn migrate_from_settings(settings: &mut Settings) {
	if settings.host_history.is_empty() {
		return;
	}
	let settings_file = settings::settings_file_path();
	if settings_file.is_file() {
		let mut backup = settings_file.clone().into_os_string();
		backup.push(".pre-migration.bak");
		let _ = std::fs::copy(&settings_file, backup);
	}
	{
		let _guard = FILE_LOCK.lock().unwrap();
		let mut list = load_all_locked();
		let mut names: std::collections::HashSet<String> = list.iter().map(|c| c.display_name.to_lowercase()).collect();
		for hs in &settings.host_history {
			let mut cfg = hs.to_configuration();
			let base = if cfg.display_name.trim().is_empty() { "Untitled".to_string() } else { cfg.display_name.clone() };
			let mut name = base.clone();
			let mut n = 2;
			while names.contains(&name.to_lowercase()) {
				name = format!("{base} ({n})");
				n += 1;
			}
			names.insert(name.to_lowercase());
			cfg.display_name = name;
			list.push(cfg);
		}
		save_all_locked(&mut list);
	}
	settings.host_history.clear();
	settings.save();
}
