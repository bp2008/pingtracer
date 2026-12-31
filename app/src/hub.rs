//! Runs any number of configurations at once and serves the user interface, with the same protocol the .NET build speaks
//! over its WebSocket (so the web server can come back later with no protocol change).
//!
//! - Control plane (JSON): configurations, run control, status, logs, session metadata, addresses and route events.
//! - Data plane (binary, see [`crate::frames`]): live ping results and responses to column queries.
//! - Channels: a page may show several configurations (and saved sessions) at once.  It subscribes to a channel for each:
//!   `cfg:{guid}` is a configuration's live and saved data, `file:{path}` a saved session file.  Session ids are unique in the
//!   process, so queries and live batches need no channel.
//!
//! Consistency: live results and query responses for a session are both queued while holding that session's lock, and each
//! client's queue is delivered in order, so a query response contains exactly the samples completed before every live item
//! that follows it.
//!
//! Running configurations are recorded in the settings and started again when PingTracer starts.  Only a stop requested
//! from the user interface removes one; [`Hub::shutdown`] leaves the list alone.
//!
//! Lock order (a thread holding one of these may only take those after it): runtimes map, runtime, hub, session, feed
//! subscribers, client queue.  Settings are taken alone.

use crate::client::{ClientConnection, ClientSink};
use crate::clock;
use crate::configs::{self, PingConfiguration};
use crate::frames::{self, LiveItem};
use crate::logger;
use crate::ping_session::{PingSession, PingSessionEvents, session_keys};
use crate::process_net;
use crate::settings::{MAX_LOG_SIZE_LIMIT_MB, MAX_RETENTION_SECONDS, MIN_RETENTION_SECONDS, Settings, SharedSettings};
use crate::storage::config_data::{self, ConfigDataSet};
use crate::storage::data_file::{self, FILE_EXTENSION};
use crate::storage::store::RAW_EXTENSION;
use crate::storage::{convert, day_file, name_links, reader};
use crate::storage::records::RouteEvent;
use crate::storage::session::{MonitoringSession, SessionEvent, SessionListener, SessionState};
use crate::web_server::WebServer;
use serde_json::{Value, json};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::time::Duration;
use crate::rt::JoinHandle;
use tokio::sync::watch;

const MAX_LOG_LINES: usize = 1000;
const MAX_QUERY_COLUMNS: i64 = 4096;
/// Column queries answered at once, of all clients together.
const QUERY_THREADS: usize = 8;
static QUERY_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(QUERY_THREADS);

/// True for a column query, which may run beside the client's other messages.
fn is_query(message: &str) -> bool {
	// Cheap first: only messages that mention it are parsed (again; a query's JSON is short).
	message.contains("query") && serde_json::from_str::<Value>(message).is_ok_and(|v| v.get("action").and_then(Value::as_str) == Some("query"))
}

/// A configuration's saved data stays in memory this long after nothing uses it (no run, no subscriber).
const UNLOAD_DELAY: Duration = Duration::from_secs(120);
pub const CONFIG_CHANNEL_PREFIX: &str = "cfg:";
pub const FILE_CHANNEL_PREFIX: &str = "file:";

/// A configuration's data, once loaded.  A `watch` channel holds a value that tasks can wait for, so several waiters can
/// share one load (like a .NET `Task<ConfigDataSet>`).
type DataLoad = watch::Receiver<Option<Arc<ConfigDataSet>>>;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	// A mutex is "poisoned" if a thread panicked while holding it; the data is still usable.
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- Configuration runtimes -----

/// The state of one configuration: its saved data, its run (if any) and its channel.
struct ConfigRuntime {
	guid: String,
	channel_key: String,
	inner: Mutex<RtState>,
}

#[derive(Default)]
struct RtState {
	/// The configuration's graph data (kept across runs), or None while it loads or when unloaded.
	data: Option<Arc<ConfigDataSet>>,
	data_load: Option<DataLoad>,
	load_generation: u64,
	loading: bool,
	/// True from a start request until the run has been created.
	starting: bool,
	run: Option<Arc<PingSession>>,
	status: String,
	unload_timer: Option<JoinHandle<()>>,
}

impl RtState {
	fn is_busy(&self) -> bool {
		self.starting || self.run.as_ref().is_some_and(|r| r.is_running())
	}

	fn cancel_unload(&mut self) {
		if let Some(t) = self.unload_timer.take() {
			t.abort();
		}
	}
}

// ----- Channels and session feeds -----

/// A set of sessions shown together (a configuration's, or a saved file's) and the clients subscribed to it.
struct Channel {
	feeds: Vec<Arc<SessionFeed>>,
	subscribers: Vec<Arc<ClientConnection>>,
	/// Distinguishes a file channel from an earlier one with the same key.
	generation: u64,
}

#[derive(Default)]
struct HubState {
	channels: HashMap<String, Channel>,
	feeds_by_id: HashMap<u32, Arc<SessionFeed>>,
	next_generation: u64,
}

/// Connects a session to the clients.  Session events are forwarded to subscribed clients from within the session's lock,
/// preserving order.
struct SessionFeed {
	session: Arc<MonitoringSession>,
	channel_key: String,
	subscribers: Mutex<Vec<Arc<ClientConnection>>>,
	listener_id: OnceLock<u64>,
}

impl SessionFeed {
	fn attach(session: &Arc<MonitoringSession>, channel_key: &str) -> Arc<SessionFeed> {
		let feed = Arc::new(SessionFeed {
			session: Arc::clone(session),
			channel_key: channel_key.to_string(),
			subscribers: Mutex::new(Vec::new()),
			listener_id: OnceLock::new(),
		});
		let id = session.add_listener(Arc::clone(&feed) as Arc<dyn SessionListener>);
		let _ = feed.listener_id.set(id);
		feed
	}

	fn detach(&self) {
		if let Some(&id) = self.listener_id.get() {
			self.session.remove_listener(id);
		}
		lock(&self.subscribers).clear();
	}

	/// Sends the session's full metadata to the client, then streams changes.
	fn subscribe(&self, client: &Arc<ClientConnection>) {
		let s = &self.session;
		let st = s.lock();
		let mut subs = lock(&self.subscribers);
		if subs.iter().any(|c| Arc::ptr_eq(c, client)) {
			return;
		}
		subs.push(Arc::clone(client));
		client.enqueue_json(session_json(s, &st, &self.channel_key));
		let items: Vec<Value> = st.addresses.all().map(|(id, ip, host)| json!({ "id": id, "ip": ip.to_string(), "host": host.unwrap_or("") })).collect();
		client.enqueue_json(json!({ "type": "addresses", "sessionId": s.id, "items": items }).to_string());
		client.enqueue_json(route_events_json(s, st.route_events()));
	}

	fn unsubscribe(&self, client: &Arc<ClientConnection>) {
		lock(&self.subscribers).retain(|c| !Arc::ptr_eq(c, client));
	}

	fn send_all(&self, json: String) {
		for c in lock(&self.subscribers).iter() {
			c.enqueue_json(json.clone());
		}
	}

	fn send_live(&self, item: LiveItem) {
		let sent = item.kind >= 2;
		for c in lock(&self.subscribers).iter() {
			if !sent || c.wants_sent.load(Ordering::Relaxed) {
				c.enqueue_live(item);
			}
		}
	}
}

impl SessionListener for SessionFeed {
	fn on_event(&self, s: &MonitoringSession, st: &SessionState, event: &SessionEvent) {
		match event {
			SessionEvent::SampleCompleted { ttl, sample } => self.send_live(LiveItem {
				session_id: s.id as u16,
				ttl: *ttl,
				kind: 0,
				time_unix_ms: s.to_unix_ms(sample.time_ms) as f64,
				rtt: sample.rtt,
				addr: sample.addr,
			}),
			SessionEvent::SampleVoided { ttl, previous } => self.send_live(LiveItem {
				session_id: s.id as u16,
				ttl: *ttl,
				kind: 1,
				time_unix_ms: s.to_unix_ms(previous.time_ms) as f64,
				rtt: previous.rtt,
				addr: previous.addr,
			}),
			SessionEvent::PingSent { ttl, time_ms } | SessionEvent::PendingVoided { ttl, time_ms } => self.send_live(LiveItem {
				session_id: s.id as u16,
				ttl: *ttl,
				kind: if matches!(event, SessionEvent::PingSent { .. }) { 2 } else { 3 },
				time_unix_ms: s.to_unix_ms(*time_ms) as f64,
				rtt: 0,
				addr: 0,
			}),
			SessionEvent::AddressAdded { id, ip } => {
				let host = st.addresses.hostname(*id).unwrap_or("");
				self.send_all(json!({ "type": "addresses", "sessionId": s.id, "items": [{ "id": id, "ip": ip.to_string(), "host": host }] }).to_string());
			}
			SessionEvent::HostnameResolved { id, host } => {
				let ip = st.addresses.address(*id).map(|a| a.to_string()).unwrap_or_default();
				self.send_all(json!({ "type": "addresses", "sessionId": s.id, "items": [{ "id": id, "ip": ip, "host": host }] }).to_string());
			}
			SessionEvent::RouteEvent(e) => self.send_all(route_events_json(s, std::slice::from_ref(e))),
			SessionEvent::StateChanged => self.send_all(session_json(s, st, &self.channel_key)),
		}
	}
}

fn session_json(s: &MonitoringSession, st: &SessionState, channel_key: &str) -> String {
	let end = if st.is_running { None } else { Some(st.data_start_unix_ms.max(s.to_unix_ms(st.last_record_time_ms))) };
	json!({
		"type": "session",
		"channel": channel_key,
		"id": s.id,
		"target": st.target.to_string(),
		// Every address the session has pinged as its destination (its host name may have resolved differently over time).
		"targets": st.targets.iter().map(|ip| ip.to_string()).collect::<Vec<_>>(),
		"displayName": st.display_name,
		"startMs": st.data_start_unix_ms,
		"endMs": end,
		// Times between runs when nothing was monitored: [[start, end], ...]
		"gaps": st.gaps.iter().map(|g| [g.0, g.1]).collect::<Vec<_>>(),
		"mode": st.mode.json_name(),
		// The configuration's graph slot, and the host in it now (its host entry, trimmed and lower-cased).
		"slot": s.slot,
		"hostKey": st.host_key,
		// The hosts the slot had: [{sinceMs, key, mode, displayName, configured}], oldest first.
		"occupants": st.occupants.iter().map(|o| json!({
			"sinceMs": o.since_unix_ms,
			"key": o.key,
			"mode": o.mode.json_name(),
			"displayName": o.display_name,
			"configured": o.configured,
		})).collect::<Vec<_>>(),
		"intervalMs": st.interval_ms,
		"timeoutMs": st.timeout_ms,
		"destTtl": st.destination_ttl,
		"repliedTtls": st.replied_ttls(),
		"running": st.is_running,
		"readOnly": s.read_only,
	})
	.to_string()
}

fn route_events_json(s: &MonitoringSession, events: &[RouteEvent]) -> String {
	let items: Vec<Value> = events
		.iter()
		.map(|e| json!({ "t": s.to_unix_ms(e.time_ms), "kind": e.kind.json_name(), "ttl": e.ttl, "value": e.value, "initial": e.initial }))
		.collect();
	json!({ "type": "routeEvents", "sessionId": s.id, "items": items }).to_string()
}

// ----- The hub -----

pub struct Hub {
	settings: SharedSettings,
	/// Held while changing and saving the settings, so saves happen in the order of the changes.
	settings_save: Mutex<()>,
	clients: Mutex<Vec<Arc<ClientConnection>>>,
	runtimes: Mutex<HashMap<String, Arc<ConfigRuntime>>>,
	hub: Mutex<HubState>,
	log: Mutex<VecDeque<String>>,
	status_timer: Mutex<Option<JoinHandle<()>>>,
	/// The web server, while it runs.
	web: Mutex<Option<Arc<WebServer>>>,
	/// True when PingTracer runs without a window (the background service): the application's windows are clients.
	headless: bool,
	/// GUIDs of the data directories an older version left at the old place, beside `by-guid` folders of the same name
	/// (see [`config_data::move_into_by_guid`]).  The windows offer to delete them.
	old_data_folders: Mutex<Vec<String>>,
}

impl Hub {
	pub fn new(settings: SharedSettings, headless: bool) -> Arc<Hub> {
		Arc::new(Hub {
			web: Mutex::new(None),
			headless,
			settings,
			settings_save: Mutex::new(()),
			clients: Mutex::new(Vec::new()),
			runtimes: Mutex::new(HashMap::new()),
			hub: Mutex::new(HubState::default()),
			log: Mutex::new(VecDeque::new()),
			status_timer: Mutex::new(None),
			old_data_folders: Mutex::new(Vec::new()),
		})
	}

	/// Sets the data directories an older version left at the old place (see `old_data_folders`), and warns of them.
	pub fn set_old_data_folders(&self, guids: Vec<String>) {
		if !guids.is_empty() {
			let message = format!(
				"Warning: an older version of PingTracer saved data for {} configuration(s) in {}, where this version no longer looks (it keeps \
				 each configuration's data in {}).  It was not moved there, because data for the same configurations is there already.",
				guids.len(),
				full_path(&self.data_root()),
				config_data::BY_GUID_FOLDER,
			);
			logger::info(&message);
			self.on_log(message);
		}
		*lock(&self.old_data_folders) = guids;
	}

	/// The data directories an older version left at the old place, for the windows: { folders: [{ guid, name, path,
	/// sizeBytes, files, lastWriteMs }] }.
	fn old_data_folders_json(&self) -> String {
		let root = self.data_root();
		let names: HashMap<String, String> = configs::load_all().into_iter().map(|c| (c.guid.clone(), c.shown_name())).collect();
		let folders: Vec<Value> = lock(&self.old_data_folders)
			.iter()
			.map(|guid| {
				let dir = config_data::old_config_dir(&root, guid);
				let (mut size, mut files, mut last) = (0u64, 0u64, 0i64);
				for m in std::fs::read_dir(&dir).into_iter().flatten().flatten().filter_map(|e| e.metadata().ok()).filter(|m| m.is_file()) {
					size += m.len();
					files += 1;
					let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
					last = last.max(t);
				}
				json!({
					"guid": guid,
					"name": names.get(guid).cloned().unwrap_or_default(),
					"path": full_path(&dir),
					"sizeBytes": size,
					"files": files,
					"lastWriteMs": last,
				})
			})
			.collect();
		json!({ "type": "oldDataFolders", "folders": folders }).to_string()
	}

	/// Deletes the data directories an older version left at the old place, except any a PingTracer runs from.
	fn handle_delete_old_data_folders(self: &Arc<Self>) {
		let hub = Arc::clone(self);
		crate::rt::spawn_blocking(move || {
			let root = hub.data_root();
			let guids = lock(&hub.old_data_folders).clone();
			let mut left = Vec::new();
			for guid in guids {
				let dir = full_path(&config_data::old_config_dir(&root, &guid));
				match config_data::delete_old_dir(&root, &guid) {
					Ok(true) => hub.on_log(format!("Deleted {dir}, which an older version of PingTracer made.")),
					Ok(false) => {
						hub.on_log(format!("Unable to delete {dir}: an older version of PingTracer is running with it."));
						left.push(guid);
					}
					Err(e) => {
						hub.on_log(format!("Unable to delete {dir}: {e}"));
						left.push(guid);
					}
				}
			}
			*lock(&hub.old_data_folders) = left;
			hub.broadcast_local(hub.old_data_folders_json());
		});
	}

	/// Starts the status timer and the configurations that were running when PingTracer last closed.
	pub fn start(self: &Arc<Self>) {
		let weak: Weak<Hub> = Arc::downgrade(self);
		*lock(&self.status_timer) = Some(crate::rt::spawn(async move {
			let mut iv = tokio::time::interval(Duration::from_secs(1));
			loop {
				iv.tick().await;
				let Some(hub) = weak.upgrade() else { return };
				hub.on_status_timer();
			}
		}));
		self.resume_running_configurations();
		self.update_name_links();
	}

	fn on_status_timer(self: &Arc<Self>) {
		let runtimes: Vec<_> = lock(&self.runtimes).values().cloned().collect();
		for rt in runtimes {
			let running = lock(&rt.inner).run.as_ref().is_some_and(|r| r.is_running());
			if running {
				self.broadcast_status(&rt);
			}
		}
		// Clients whose transport failed.
		let closed: Vec<_> = {
			let mut clients = lock(&self.clients);
			let closed = clients.iter().filter(|c| c.is_closed()).cloned().collect();
			clients.retain(|c| !c.is_closed());
			closed
		};
		for c in closed {
			self.drop_client(&c);
		}
	}

	/// Changes the settings with `change`, and saves them if it returns true.
	pub fn update_settings(&self, change: impl FnOnce(&mut Settings) -> bool) {
		let _save = lock(&self.settings_save);
		let copy = {
			let mut s = lock(&self.settings);
			if !change(&mut s) {
				return;
			}
			s.clone()
		};
		// Saved from a copy, so that readers of the settings (every ping reads the payload size) never wait for the disk.
		let mut copy = copy;
		copy.save();
	}

	/// Reads the settings.
	pub fn with_settings<T>(&self, f: impl FnOnce(&Settings) -> T) -> T {
		f(&lock(&self.settings))
	}

	/// Sets the web server (or None once it has stopped), whose status the local clients are sent.
	pub fn set_web_server(&self, web: Option<Arc<WebServer>>) {
		let status = web.as_ref().map(|w| w.status_json());
		*lock(&self.web) = web;
		if let Some(s) = status {
			self.broadcast_local(s);
		}
	}

	fn data_root(&self) -> PathBuf {
		lock(&self.settings).data_root()
	}

	/// Brings the data directory's `by-name` folder (links named for the configurations to their data directories, see
	/// storage/name_links.rs) up to date, in the background.  Called whenever a configuration is added, renamed or
	/// deleted, or a data directory may have been made.
	fn update_name_links(&self) {
		let root = self.data_root();
		crate::rt::spawn_blocking(move || {
			let out = name_links::sync(&root, || configs::load_all().iter().map(|c| (c.guid.clone(), c.shown_name())).collect());
			for e in out.errors {
				logger::info(format!("{}: {e}", name_links::FOLDER_NAME));
			}
		});
	}

	fn get_runtime(&self, guid: &str) -> Arc<ConfigRuntime> {
		let mut map = lock(&self.runtimes);
		if let Some(rt) = map.get(guid) {
			return Arc::clone(rt);
		}
		let key = format!("{CONFIG_CHANNEL_PREFIX}{guid}");
		{
			let mut h = lock(&self.hub);
			if !h.channels.contains_key(&key) {
				h.channels.insert(key.clone(), Channel { feeds: Vec::new(), subscribers: Vec::new(), generation: 0 });
			}
		}
		let rt = Arc::new(ConfigRuntime {
			guid: guid.to_string(),
			channel_key: key,
			inner: Mutex::new(RtState { status: "Idle".into(), ..Default::default() }),
		});
		map.insert(guid.to_string(), Arc::clone(&rt));
		rt
	}

	fn find_runtime(&self, guid: &str) -> Option<Arc<ConfigRuntime>> {
		lock(&self.runtimes).get(guid).cloned()
	}

	/// Starts loading a configuration's saved graph data in the background, replacing the data shown.  The returned
	/// receiver gets the loaded data (or an empty set if saving is disabled or loading failed).
	fn begin_load(self: &Arc<Self>, rt: &Arc<ConfigRuntime>, cfg: &PingConfiguration) -> DataLoad {
		let guid = cfg.guid.clone();
		// For assigning graph slots to data saved by older versions (which kept it by host).
		let hints = convert::Hints { process: cfg.is_process(), hosts: session_keys(cfg) };
		let (save, root) = {
			let s = lock(&self.settings);
			(s.save_session_data, s.data_root())
		};
		let display_name = cfg.display_name.clone();
		let (tx, rx) = watch::channel(None);
		let generation = {
			let mut r = lock(&rt.inner);
			r.load_generation += 1;
			r.data = None;
			r.loading = true;
			self.reset_channel(&rt.channel_key);
			r.data_load = Some(rx.clone());
			r.load_generation
		};
		let hub = Arc::clone(self);
		let rt2 = Arc::clone(rt);
		// Loading reads files, so it runs on a thread meant for blocking work.
		crate::rt::spawn_blocking(move || {
			let rt = rt2;
			let started = std::time::Instant::now();
			let empty = || ConfigDataSet::new(&root, &guid, &display_name, save).expect("configuration ids are validated");
			let d = if save {
				match ConfigDataSet::load(&root, &guid, &display_name, &hints, &|m| hub.on_log(m)) {
					Ok(d) => d,
					Err(e) => {
						hub.on_log(format!("Unable to load the saved data for {display_name}: {e}"));
						empty()
					}
				}
			} else {
				empty()
			};
			let d = Arc::new(d);
			let current = {
				let mut r = lock(&rt.inner);
				let current = generation == r.load_generation;
				if current {
					r.data = Some(Arc::clone(&d));
					r.loading = false;
					for s in d.sessions() {
						hub.add_to_channel(&rt.channel_key, &s);
					}
				}
				current
			};
			if current {
				if !d.sessions().is_empty() {
					let (bytes, files) = d.store().disk_usage();
					hub.on_log(format!(
						"Opened the saved data for {display_name} ({} files, {} KB) in {} ms.",
						files,
						thousands(bytes / 1024),
						started.elapsed().as_millis()
					));
				}
				hub.broadcast_status(&rt);
				hub.maybe_schedule_unload(&rt);
			}
			tx.send_replace(Some(d));
		});
		self.broadcast_status(rt);
		rx
	}

	/// The data of a configuration: the data being loaded or already loaded for it, or a new load.
	fn get_data(self: &Arc<Self>, rt: &Arc<ConfigRuntime>, cfg: &PingConfiguration) -> DataLoad {
		{
			let mut r = lock(&rt.inner);
			r.cancel_unload();
			if let Some(load) = &r.data_load {
				return load.clone();
			}
		}
		self.begin_load(rt, cfg)
	}

	/// Frees a configuration's saved data some time after nothing uses it any more.  Data that is only in memory (while saving
	/// is off) is kept: there would be no loading it again.
	fn maybe_schedule_unload(self: &Arc<Self>, rt: &Arc<ConfigRuntime>) {
		let mut r = lock(&rt.inner);
		if !self.is_unused(&r, rt) || r.unload_timer.is_some() {
			return;
		}
		let hub = Arc::downgrade(self);
		let rtw = Arc::downgrade(rt);
		r.unload_timer = Some(crate::rt::spawn(async move {
			tokio::time::sleep(UNLOAD_DELAY).await;
			let (Some(hub), Some(rt)) = (hub.upgrade(), rtw.upgrade()) else { return };
			let mut r = lock(&rt.inner);
			r.unload_timer = None;
			if !hub.is_unused(&r, &rt) {
				return;
			}
			r.load_generation += 1;
			r.data = None;
			r.data_load = None;
			r.loading = false;
			hub.reset_channel(&rt.channel_key);
		}));
	}

	/// Whether a configuration's data is loaded but not needed.  Call with the runtime locked.
	fn is_unused(&self, r: &RtState, rt: &ConfigRuntime) -> bool {
		if r.is_busy() || r.data_load.is_none() || r.loading || r.data.as_ref().is_some_and(|d| d.has_memory()) {
			return false;
		}
		lock(&self.hub).channels.get(&rt.channel_key).is_none_or(|c| c.subscribers.is_empty())
	}

	/// Starts the configurations that were running when PingTracer last closed.
	fn resume_running_configurations(self: &Arc<Self>) {
		let mut guids = lock(&self.settings).running_configurations.clone();
		let mut seen = Vec::new();
		guids.retain(|g| if seen.contains(g) { false } else { seen.push(g.clone()); true });
		for guid in guids {
			let Some(cfg) = load_config(&guid) else {
				self.set_remembered(&guid, false);
				continue;
			};
			self.on_log(format!("Resuming {}, which was running when PingTracer closed.", cfg.display_name));
			self.handle_start(&guid);
		}
	}

	/// Adds or removes a configuration from the list of those started again when PingTracer starts.
	fn set_remembered(&self, guid: &str, running: bool) {
		self.update_settings(|s| {
			let list = &mut s.running_configurations;
			let changed = if running {
				!list.iter().any(|g| g == guid)
			} else {
				let before = list.len();
				list.retain(|g| g != guid);
				list.len() != before
			};
			if running && changed {
				list.push(guid.to_string());
			}
			if running {
				s.last_loaded_configuration_guid = Some(guid.to_string());
			}
			changed || running
		});
	}

	// ----- Connection lifecycle -----

	/// Connects a client.  `owner` identifies what it runs in (a window or a page): a new connection from the same owner (the page
	/// was reloaded) replaces the previous one.  Returns the client's id.
	pub fn connect(self: &Arc<Self>, owner: &str, sink: Box<dyn ClientSink>, local: bool) -> String {
		let previous: Vec<_> = {
			let mut clients = lock(&self.clients);
			let previous = clients.iter().filter(|c| c.owner == owner).cloned().collect();
			clients.retain(|c| c.owner != owner);
			previous
		};
		for c in previous {
			self.drop_client(&c);
		}
		let id = configs::new_guid().replace('-', "")[..8].to_string();
		// Messages from the client are handled one at a time, in order, on a blocking thread (they may read files).  But
		// column queries run side by side (up to QUERY_THREADS of all clients' at once): each stands alone, its answer
		// names it, and a graph of many hosts asks for many at once.
		let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
		let client = ClientConnection::new(id.clone(), owner.to_string(), local, sink, tx);
		lock(&self.clients).push(Arc::clone(&client));
		self.send_initial_state(&client);
		let hub = Arc::clone(self);
		let c = Arc::clone(&client);
		crate::rt::spawn(async move {
			while let Some(message) = rx.recv().await {
				let hub = Arc::clone(&hub);
				let c = Arc::clone(&c);
				if is_query(&message) {
					let Ok(permit) = QUERY_SLOTS.acquire().await else { continue };
					tokio::task::spawn_blocking(move || {
						hub.handle_client_message(&c, &message);
						drop(permit);
					});
					continue;
				}
				let _ = tokio::task::spawn_blocking(move || hub.handle_client_message(&c, &message)).await;
			}
		});
		id
	}

	/// Queues a message from a client.  False if there is no such client.
	pub fn receive(&self, client_id: &str, message: String) -> bool {
		let client = lock(&self.clients).iter().find(|c| c.id == client_id).cloned();
		match client {
			Some(c) => lock(&c.inbound).as_ref().is_some_and(|tx| tx.send(message).is_ok()),
			None => false,
		}
	}

	pub fn disconnect(self: &Arc<Self>, client_id: &str) {
		let client = {
			let mut clients = lock(&self.clients);
			let pos = clients.iter().position(|c| c.id == client_id);
			pos.map(|i| clients.remove(i))
		};
		if let Some(c) = client {
			self.drop_client(&c);
		}
	}

	/// Disconnects every client (when monitoring stops), which also ends their message tasks, so the hub can be freed.
	pub fn disconnect_all(self: &Arc<Self>) {
		let clients: Vec<_> = std::mem::take(&mut *lock(&self.clients));
		for c in clients {
			self.drop_client(&c);
		}
	}

	fn drop_client(self: &Arc<Self>, client: &Arc<ClientConnection>) {
		client.close();
		let subscribed: Vec<String> = lock(&self.hub)
			.channels
			.iter()
			.filter(|(_, ch)| ch.subscribers.iter().any(|c| Arc::ptr_eq(c, client)))
			.map(|(k, _)| k.clone())
			.collect();
		for key in subscribed {
			self.unsubscribe(client, &key);
		}
	}

	fn send_initial_state(&self, client: &Arc<ClientConnection>) {
		client.enqueue_json(
			json!({
				"type": "hello",
				"serverTime": clock::now_unix_ms(),
				"version": 4,
				"features": { "processMonitoring": process_net::supported() },
				// The application's own window, which may change the web interface's settings.
				"local": client.local,
				// PingTracer runs without a window, as the background service.
				"headless": self.headless,
				// The browser interface this PingTracer serves: a page of another build (left open over an update) reloads.
				"webBuild": lock(&self.web).as_ref().and_then(|w| w.files_build()),
			})
			.to_string(),
		);
		if client.local {
			let web = lock(&self.web).clone();
			if let Some(w) = web {
				client.enqueue_json(w.status_json());
			}
		}
		client.enqueue_json(self.configurations_json());
		if client.local && !lock(&self.old_data_folders).is_empty() {
			client.enqueue_json(self.old_data_folders_json());
		}
		let runtimes: Vec<_> = lock(&self.runtimes).values().cloned().collect();
		for rt in runtimes {
			client.enqueue_json(status_json(&rt));
		}
		client.enqueue_json(self.settings_json());
		let history: Vec<String> = lock(&self.log).iter().cloned().collect();
		client.enqueue_json(json!({ "type": "logHistory", "messages": history }).to_string());
	}

	// ----- Channels -----

	/// Removes all sessions from a channel (its subscribers are told to drop them).
	fn reset_channel(&self, key: &str) {
		let mut h = lock(&self.hub);
		let h = &mut *h;
		let Some(ch) = h.channels.get_mut(key) else { return };
		let had_feeds = !ch.feeds.is_empty();
		for f in ch.feeds.drain(..) {
			f.detach();
			h.feeds_by_id.remove(&f.session.id);
		}
		if had_feeds {
			let json = json!({ "type": "channelReset", "channel": key }).to_string();
			for c in &ch.subscribers {
				c.enqueue_json(json.clone());
			}
		}
	}

	/// Adds a session to a channel (unless it is there already) and sends it to the channel's subscribers.
	fn add_to_channel(&self, key: &str, session: &Arc<MonitoringSession>) {
		let mut h = lock(&self.hub);
		add_to_channel_locked(&mut h, key, session);
	}

	/// The sessions currently in a configuration's channel.
	fn channel_sessions(&self, key: &str) -> Vec<Arc<MonitoringSession>> {
		lock(&self.hub).channels.get(key).map(|c| c.feeds.iter().map(|f| Arc::clone(&f.session)).collect()).unwrap_or_default()
	}

	fn subscribe(self: &Arc<Self>, client: &Arc<ClientConnection>, key: &str) {
		if let Some(guid) = key.strip_prefix(CONFIG_CHANNEL_PREFIX) {
			let Some(cfg) = load_config(guid) else {
				client.enqueue_json(json!({ "type": "channelError", "channel": key, "message": "Configuration not found." }).to_string());
				return;
			};
			let rt = self.get_runtime(guid);
			{
				let mut h = lock(&self.hub);
				if let Some(ch) = h.channels.get_mut(&rt.channel_key) {
					if !ch.subscribers.iter().any(|c| Arc::ptr_eq(c, client)) {
						ch.subscribers.push(Arc::clone(client));
						for f in &ch.feeds {
							f.subscribe(client);
						}
					}
				}
			}
			client.enqueue_json(status_json(&rt));
			self.get_data(&rt, &cfg);
		} else if let Some(file_name) = key.strip_prefix(FILE_CHANNEL_PREFIX) {
			let Some(path) = self.resolve_history_path(file_name) else {
				client.enqueue_json(json!({ "type": "channelError", "channel": key, "message": "Invalid file name." }).to_string());
				return;
			};
			let created = {
				let mut h = lock(&self.hub);
				let h = &mut *h;
				let mut created = None;
				let ch = h.channels.entry(key.to_string()).or_insert_with(|| {
					h.next_generation += 1;
					created = Some(h.next_generation);
					Channel { feeds: Vec::new(), subscribers: Vec::new(), generation: h.next_generation }
				});
				if !ch.subscribers.iter().any(|c| Arc::ptr_eq(c, client)) {
					ch.subscribers.push(Arc::clone(client));
					for f in &ch.feeds {
						f.subscribe(client);
					}
				}
				created
			};
			if let Some(generation) = created {
				let hub = Arc::clone(self);
				let key = key.to_string();
				let file_name = file_name.to_string();
				crate::rt::spawn_blocking(move || hub.load_file_channel(&key, generation, &path, &file_name));
			}
		}
	}

	fn load_file_channel(&self, key: &str, generation: u64, path: &Path, file_name: &str) {
		// A day file of the current format (all hosts of a configuration), or an older format's file (one host).
		let loaded = match day_file::open(path) {
			Ok(o) => Ok((o.sessions, if o.damaged { " (damaged parts of the file were skipped)" } else { "" })),
			Err(e) if e.kind() == std::io::ErrorKind::InvalidData && day_file::describe(path).is_none() => reader::load(path)
				.map(|r| (vec![r.session], if r.truncated { " (the file ends with an incomplete block, which was ignored)" } else { "" })),
			Err(e) => Err(e),
		};
		match loaded {
			Ok((sessions, note)) => {
				{
					let mut h = lock(&self.hub);
					// Everyone may have left while it loaded.
					if h.channels.get(key).is_none_or(|c| c.generation != generation) {
						return;
					}
					for s in &sessions {
						add_to_channel_locked(&mut h, key, s);
					}
				}
				self.on_log(format!("Opened saved data {file_name}{note}"));
			}
			Err(e) => {
				let json = json!({ "type": "channelError", "channel": key, "message": format!("Unable to open {file_name}: {e}") }).to_string();
				let mut h = lock(&self.hub);
				if let Some(ch) = h.channels.get(key).filter(|c| c.generation == generation) {
					for c in &ch.subscribers {
						c.enqueue_json(json.clone());
					}
					h.channels.remove(key);
				}
			}
		}
	}

	fn unsubscribe(self: &Arc<Self>, client: &Arc<ClientConnection>, key: &str) {
		{
			let mut h = lock(&self.hub);
			let h = &mut *h;
			let Some(ch) = h.channels.get_mut(key) else { return };
			let before = ch.subscribers.len();
			ch.subscribers.retain(|c| !Arc::ptr_eq(c, client));
			if ch.subscribers.len() == before {
				return;
			}
			for f in &ch.feeds {
				f.unsubscribe(client);
			}
			if key.starts_with(FILE_CHANNEL_PREFIX) && ch.subscribers.is_empty() {
				for f in ch.feeds.drain(..) {
					f.detach();
					h.feeds_by_id.remove(&f.session.id);
				}
				h.channels.remove(key);
			}
		}
		if let Some(rt) = key.strip_prefix(CONFIG_CHANNEL_PREFIX).and_then(|g| self.find_runtime(g)) {
			self.maybe_schedule_unload(&rt);
		}
	}

	// ----- Client messages -----

	fn handle_client_message(self: &Arc<Self>, client: &Arc<ClientConnection>, message: &str) {
		if let Err(e) = self.dispatch(client, message) {
			client.enqueue_json(json!({ "type": "error", "message": e }).to_string());
		}
	}

	fn dispatch(self: &Arc<Self>, client: &Arc<ClientConnection>, message: &str) -> Result<(), String> {
		let msg: Value = serde_json::from_str(message).map_err(|e| e.to_string())?;
		let str_field = |name: &str| msg.get(name).and_then(Value::as_str).unwrap_or("").to_string();
		match msg.get("action").and_then(Value::as_str).unwrap_or("") {
			"time" => {
				let c = msg.get("c").and_then(Value::as_f64).unwrap_or(0.0);
				client.enqueue_json(json!({ "type": "time", "c": c, "s": clock::now_unix_ms() }).to_string());
			}
			"query" => self.handle_query(client, &msg),
			"subscribe" => {
				if msg.get("sent").and_then(Value::as_bool) == Some(true) {
					client.wants_sent.store(true, Ordering::Relaxed);
				}
				self.subscribe(client, &str_field("channel"))
			}
			"unsubscribe" => self.unsubscribe(client, &str_field("channel")),
			"start" => self.handle_start(&str_field("guid")),
			"stop" => self.handle_stop(&str_field("guid")),
			"getConfigurations" => client.enqueue_json(self.configurations_json()),
			"saveConfig" => {
				let rid = msg.get("rid").cloned().unwrap_or(Value::Null);
				self.handle_save_config(client, msg.get("config"), rid);
			}
			"deleteConfig" => self.handle_delete_config(&str_field("guid")),
			"setConfigurationOrder" => self.handle_set_configuration_order(msg.get("guids")),
			"setPingInterval" => {
				// Previews an edited interval on the running configuration (and reverts it when the edit is cancelled).
				let interval = try_read_ping_interval_ms(&msg, "intervalMs")?.ok_or_else(|| PING_INTERVAL_ERROR.to_string())?;
				if let Some(rt) = self.find_runtime(&str_field("guid")) {
					let run = lock(&rt.inner).run.clone();
					if let Some(run) = run {
						run.set_ping_interval(interval)?;
					}
				}
			}
			"saveSettings" => {
				if let Some(t) = msg.get("settings") {
					self.handle_save_settings(t);
				}
			}
			"listHistory" => client.enqueue_json(self.history_json()),
			"getStorageUsage" => {
				let (hub, client) = (Arc::clone(self), Arc::clone(client));
				crate::rt::spawn_blocking(move || client.enqueue_json(hub.storage_usage_json()));
			}
			// Only the application's own windows offer it.
			"deleteOldDataFolders" if client.local => self.handle_delete_old_data_folders(),
			// The processes that use the network, for the configuration editor's process picker.
			"listProcesses" => client.enqueue_json(process_net::processes_json()),
			// Only the application's own windows may change where the web interface listens: a browser could otherwise lock
			// itself out, or open PingTracer to the network.
			"setWebServer" | "listNetInterfaces" | "setAppWindow" if !client.local => {
				return Err("Only the PingTracer application can change this.".into());
			}
			"setWebServer" => {
				let web = lock(&self.web).clone().ok_or("The web interface is not running.")?;
				let port = match msg.get("port") {
					None | Some(Value::Null) => None,
					Some(v) => Some(v.as_u64().filter(|p| *p <= 65535).ok_or("The port must be a number from 0 to 65535.")? as u16),
				};
				let interfaces = match msg.get("interfaces") {
					None | Some(Value::Null) => None,
					Some(v) => {
						let list: Vec<String> =
							v.as_array().ok_or("Bad interfaces")?.iter().filter_map(Value::as_str).map(str::to_string).collect();
						if list.is_empty() {
							return Err("Choose at least one network interface.".into());
						}
						Some(list)
					}
				};
				web.apply(port, interfaces);
			}
			"listNetInterfaces" => {
				let current = lock(&self.web).as_ref().map(|w| w.interfaces()).unwrap_or_default();
				client.enqueue_json(crate::web_server::interface_choices_json(&current));
			}
			// The window of the application closing (when it is a client of the background service, which owns the settings):
			// its position, if it was not placed by its arguments, and what it showed.
			"setAppWindow" => {
				let p = |n: &str| msg.get(n).and_then(Value::as_i64).map(|v| v as i32);
				let params = match (p("x"), p("y"), p("w"), p("h")) {
					(Some(x), Some(y), Some(w), Some(h)) => Some(crate::settings::WindowParams { x, y, w, h }),
					_ => None,
				};
				let state = msg.get("state").filter(|s| s.is_object()).map(crate::settings::WindowState::from_json);
				if params.is_some() || state.is_some() {
					self.update_settings(|s| {
						if params.is_some() {
							s.app_window = params;
						}
						if state.is_some() {
							s.app_window_state = state;
						}
						true
					});
				}
			}
			_ => {}
		}
		Ok(())
	}

	fn handle_query(&self, client: &Arc<ClientConnection>, msg: &Value) {
		// (Run side by side with other queries and with the client's other messages; see `is_query`.)
		let query_id = msg.get("qid").and_then(Value::as_f64).unwrap_or(0.0) as i64 as u32;
		let session_id = msg.get("sessionId").and_then(Value::as_f64).unwrap_or(0.0) as u32;
		let ms_per_col = (msg.get("msPerCol").and_then(Value::as_f64).unwrap_or(1000.0) as i64).max(1);
		let start_col = msg.get("startCol").and_then(Value::as_f64).unwrap_or(0.0) as i64;
		let col_count = (msg.get("colCount").and_then(Value::as_f64).unwrap_or(0.0) as i64).clamp(0, MAX_QUERY_COLUMNS) as usize;
		let feed = lock(&self.hub).feeds_by_id.get(&session_id).cloned();
		let Some(feed) = feed else {
			client.enqueue_binary(frames::build_query_frame(query_id, session_id, ms_per_col, start_col, col_count, &[]));
			return;
		};
		// Saved data is read from disk without the session locked; the results are queued with it locked: see
		// "Consistency" at the top.
		feed.session.query_all(start_col, ms_per_col, col_count, |_, results| {
			client.enqueue_binary(frames::build_query_frame(query_id, session_id, ms_per_col, start_col, col_count, results));
		});
	}

	fn handle_start(self: &Arc<Self>, guid: &str) {
		let Some(cfg) = load_config(guid) else {
			self.broadcast_error(if guid.is_empty() { "No configuration selected." } else { "Configuration not found." });
			return;
		};
		let rt = self.get_runtime(guid);
		{
			let mut r = lock(&rt.inner);
			if r.is_busy() {
				return;
			}
			r.starting = true;
			r.cancel_unload();
		}
		self.broadcast_status(&rt);
		let hub = Arc::clone(self);
		crate::rt::spawn(async move {
			hub.start_async(&rt, cfg).await;
			lock(&rt.inner).starting = false;
			hub.broadcast_status(&rt);
			hub.maybe_schedule_unload(&rt);
		});
	}

	async fn start_async(self: &Arc<Self>, rt: &Arc<ConfigRuntime>, cfg: PingConfiguration) {
		let Some(mut d) = await_data(self.get_data(rt, &cfg)).await else { return };
		let run_lock = match d.try_acquire_run_lock() {
			Ok(Some(l)) => l,
			Ok(None) => {
				self.broadcast_error(&format!("\"{}\" is already running in another PingTracer instance.", cfg.display_name));
				return;
			}
			Err(e) => {
				self.broadcast_error(&format!("Unable to start {}: {e}", cfg.display_name));
				return;
			}
		};
		// Taking the lock makes the data directory, if this is the first run.
		self.update_name_links();
		if lock(&self.settings).save_session_data && !d.has_memory() && d.is_stale() {
			self.on_log(format!("Reloading the saved data for {}: another PingTracer instance has run it since it was loaded.", cfg.display_name));
			let Some(reloaded) = await_data(self.begin_load(rt, &cfg)).await else { return };
			d = reloaded;
		}
		let name = cfg.display_name.clone();
		let hub = Arc::downgrade(self);
		let (h1, h2, h3, h4, h5) = (hub.clone(), hub.clone(), hub.clone(), hub.clone(), hub);
		let flows_guid = cfg.guid.clone();
		let rtw = Arc::downgrade(rt);
		let (r2, r3) = (rtw.clone(), rtw.clone());
		let key = rt.channel_key.clone();
		let events = PingSessionEvents {
			session_created: Box::new(move |s| {
				if let Some(hub) = h1.upgrade() {
					hub.add_to_channel(&key, s);
				}
			}),
			log: Arc::new(move |m| {
				if let Some(hub) = h2.upgrade() {
					hub.on_log(format!("{name}: {m}"));
				}
			}),
			status_changed: Box::new(move |s| {
				if let (Some(hub), Some(rt)) = (h3.upgrade(), r2.upgrade()) {
					lock(&rt.inner).status = s.to_string();
					hub.broadcast_status(&rt);
				}
			}),
			stopped: Box::new(move || {
				if let (Some(hub), Some(rt)) = (h4.upgrade(), r3.upgrade()) {
					hub.broadcast_status(&rt);
					// Clients learn each session's end time from its metadata.
					for s in hub.channel_sessions(&rt.channel_key) {
						s.set_running(false);
					}
					hub.maybe_schedule_unload(&rt);
				}
			}),
			process_flows: Box::new(move |mut v| {
				if let Some(hub) = h5.upgrade() {
					v["type"] = json!("processFlows");
					v["guid"] = json!(flows_guid);
					hub.broadcast(v.to_string());
				}
			}),
		};
		let run = PingSession::new(cfg.clone(), Arc::clone(&self.settings), Arc::clone(&d), run_lock, events);
		{
			let mut r = lock(&rt.inner);
			r.run = Some(Arc::clone(&run));
			// The sessions being continued must be on the channel (they are, unless the data was replaced meanwhile).
			for s in d.sessions() {
				self.add_to_channel(&rt.channel_key, &s);
			}
		}
		self.set_remembered(&cfg.guid, true);
		// Resolving host names blocks.
		let _ = tokio::task::spawn_blocking(move || run.start()).await;
	}

	fn handle_stop(self: &Arc<Self>, guid: &str) {
		if guid.is_empty() {
			return;
		}
		// Asked for by the user: do not start it again when PingTracer next starts.
		self.set_remembered(guid, false);
		let Some(rt) = self.find_runtime(guid) else { return };
		let run = lock(&rt.inner).run.clone();
		if let Some(run) = run.filter(|r| r.is_running()) {
			crate::rt::spawn(async move { run.stop().await });
		}
	}

	/// Stops every run (at exit), waiting up to 10 seconds.  The list of running configurations is left as it is, so they
	/// start again next time.
	pub fn shutdown(&self) {
		if let Some(t) = lock(&self.status_timer).take() {
			t.abort();
		}
		let runs: Vec<Arc<PingSession>> =
			lock(&self.runtimes).values().filter_map(|rt| lock(&rt.inner).run.clone()).filter(|r| r.is_running()).collect();
		if runs.is_empty() {
			return;
		}
		let tasks: Vec<_> = runs.into_iter().map(|r| crate::rt::spawn(async move { r.stop().await })).collect();
		crate::rt::block_on(async move {
			let _ = tokio::time::timeout(Duration::from_secs(10), async move {
				for t in tasks {
					let _ = t.await;
				}
			})
			.await;
		});
	}

	fn handle_save_config(self: &Arc<Self>, client: &Arc<ClientConnection>, t: Option<&Value>, rid: Value) {
		let Some(t) = t.filter(|t| t.is_object()) else {
			self.broadcast_error("Invalid configuration data.");
			return;
		};
		let guid = t.get("guid").and_then(Value::as_str).unwrap_or("").to_string();
		let existing = if guid.is_empty() { None } else { load_config(&guid) };
		// What decides which saved data is shown; when it changes, the configuration's data is reloaded.
		let data_identity = existing.as_ref().map(|c| self.data_identity(c));
		let run_before = existing.as_ref().map(run_identity);
		let mut cfg = existing.unwrap_or_else(|| {
			let mut c = PingConfiguration::default();
			if config_data::is_valid_guid(&guid) {
				c.guid = guid.clone();
			}
			c
		});
		cfg.display_name = t.get("displayName").and_then(Value::as_str).unwrap_or("").trim().to_string();
		if let Some(name) = t.get("processName").and_then(Value::as_str) {
			cfg.process_name = name.trim().to_string();
		}
		if cfg.is_process() && !process_net::supported() {
			self.broadcast_error("Monitoring a process is only available on Windows.");
			return;
		}
		if let Some(hosts) = t.get("hosts").and_then(Value::as_array) {
			cfg.hosts = hosts
				.iter()
				.filter_map(|h| h.as_str().or_else(|| h.get("hostname").and_then(Value::as_str)))
				.map(str::trim)
				.filter(|h| !h.is_empty())
				.map(str::to_string)
				.collect();
		}
		if cfg.hosts.is_empty() && !cfg.is_process() {
			self.broadcast_error("A configuration needs at least one host.");
			return;
		}
		if cfg.display_name.is_empty() {
			cfg.display_name = if cfg.is_process() { cfg.process_name.clone() } else { cfg.host_string() };
		}
		match try_read_ping_interval_ms(t, "pingIntervalMs") {
			Ok(Some(ms)) => cfg.ping_interval_ms = ms,
			Ok(None) => {}
			Err(e) => {
				self.broadcast_error(&e);
				return;
			}
		}
		let b = |name: &str, current: bool| t.get(name).and_then(Value::as_bool).unwrap_or(current);
		cfg.ping_interval_custom = b("pingIntervalCustom", cfg.ping_interval_custom);
		cfg.do_trace_route = b("doTraceRoute", cfg.do_trace_route);
		cfg.reverse_dns_lookup = b("reverseDnsLookup", cfg.reverse_dns_lookup);
		cfg.prefer_ipv4 = b("preferIPv4", cfg.prefer_ipv4);
		cfg.monitor_unresponsive_hops = b("monitorUnresponsiveHops", cfg.monitor_unresponsive_hops);
		cfg.draw_server_names = b("drawServerNames", cfg.draw_server_names);
		cfg.draw_last_ping = b("drawLastPing", cfg.draw_last_ping);
		cfg.draw_average = b("drawAverage", cfg.draw_average);
		cfg.draw_jitter = b("drawJitter", cfg.draw_jitter);
		cfg.draw_min_max = b("drawMinMax", cfg.draw_min_max);
		cfg.draw_packet_loss = b("drawPacketLoss", cfg.draw_packet_loss);
		cfg.draw_limit_text = b("drawLimitText", cfg.draw_limit_text);
		cfg.bad_threshold = int_or_none(t, "badThreshold").unwrap_or(cfg.bad_threshold);
		cfg.worse_threshold = int_or_none(t, "worseThreshold").unwrap_or(cfg.worse_threshold);
		cfg.upper_limit = int_or_none(t, "upperLimit").unwrap_or(cfg.upper_limit);
		cfg.lower_limit = int_or_none(t, "lowerLimit").unwrap_or(cfg.lower_limit);
		cfg.scaling_method_id = int_or_none(t, "scalingMethodID").unwrap_or(cfg.scaling_method_id);
		cfg.event_log_file = b("eventLogFile", cfg.event_log_file);
		// 0 (or less) means the global setting.
		if let Some(r) = long_or_none(t, "dataRetentionOverrideSeconds") {
			cfg.data_retention_override_seconds = if r <= 0 { 0 } else { r.clamp(MIN_RETENTION_SECONDS, MAX_RETENTION_SECONDS) };
		}
		cfg.bad_threshold = cfg.bad_threshold.max(0);
		cfg.worse_threshold = cfg.worse_threshold.max(0);
		cfg.lower_limit = cfg.lower_limit.max(0);
		if cfg.upper_limit <= cfg.lower_limit {
			cfg.upper_limit = cfg.lower_limit + 1;
		}

		configs::save_one(&cfg);
		self.update_name_links();
		let rt = self.find_runtime(&cfg.guid);
		// New data files name the configuration as it is called now.
		if let Some(d) = rt.as_ref().and_then(|rt| lock(&rt.inner).data.clone()) {
			d.store().set_config_name(&cfg.display_name);
		}
		// A running configuration pings at the saved rate from now on (the editor's preview has usually set it already).  If
		// what it pings changed, it is restarted: its graphs continue, each slot with its new host (see `docs/storage.md`).
		let mut restart = None;
		if let Some(run) = rt.as_ref().and_then(|rt| lock(&rt.inner).run.clone()).filter(|r| r.is_running()) {
			if run_before.as_ref().is_some_and(|before| *before != run_identity(&cfg)) {
				restart = Some(run);
			} else {
				let _ = run.set_ping_interval(cfg.ping_interval_ms);
			}
		}
		if let Some(run) = restart {
			let hub = Arc::clone(self);
			let guid = cfg.guid.clone();
			self.on_log(format!("{}: restarting with the changed settings.", cfg.display_name));
			crate::rt::spawn(async move {
				run.stop().await;
				hub.handle_start(&guid);
			});
		}
		self.broadcast(self.configurations_json());
		// Only the client that saved it: a pane there may be waiting to show a new configuration.
		client.enqueue_json(json!({ "type": "configSaved", "guid": cfg.guid, "rid": rid }).to_string());
		// The saved data shown depends on the retention; reload it if it changed (and it is loaded, and not running).
		if let (Some(before), Some(rt)) = (data_identity, rt) {
			if before != self.data_identity(&cfg) {
				let reload = {
					let r = lock(&rt.inner);
					!r.is_busy() && r.data_load.is_some() && self.can_reload(&r)
				};
				if reload {
					self.begin_load(&rt, &cfg);
				}
			}
		}
	}

	/// Whether loading a configuration's data again would bring back all of it.  Not if some of it is only in memory.
	fn can_reload(&self, r: &RtState) -> bool {
		lock(&self.settings).save_session_data && r.data.as_ref().is_none_or(|d| !d.has_memory())
	}

	fn data_identity(&self, cfg: &PingConfiguration) -> String {
		lock(&self.settings).retention_seconds_for(cfg.data_retention_override_seconds).to_string()
	}

	fn handle_delete_config(self: &Arc<Self>, guid: &str) {
		if !config_data::is_valid_guid(guid) {
			self.broadcast_error("Invalid configuration id.");
			return;
		}
		let rt = self.find_runtime(guid);
		if rt.as_ref().is_some_and(|rt| lock(&rt.inner).is_busy()) {
			self.broadcast_error("Stop the configuration before deleting it.");
			return;
		}
		match config_data::delete_data(&self.data_root(), guid) {
			Ok(true) => {}
			Ok(false) => {
				self.broadcast_error("This configuration is running in another PingTracer instance, so it cannot be deleted now.");
				return;
			}
			Err(e) => {
				self.broadcast_error(&format!("Unable to delete the configuration's saved data: {e}"));
				return;
			}
		}
		if let Some(rt) = rt {
			{
				let mut r = lock(&rt.inner);
				r.load_generation += 1;
				r.data = None;
				r.data_load = None;
				r.loading = false;
				r.cancel_unload();
				self.reset_channel(&rt.channel_key);
			}
			lock(&self.runtimes).remove(guid);
			lock(&self.hub).channels.remove(&rt.channel_key);
		}
		self.set_remembered(guid, false);
		configs::delete_one(guid);
		self.update_name_links();
		self.broadcast(self.configurations_json());
		self.broadcast(json!({ "type": "configDeleted", "guid": guid }).to_string());
	}

	/// Saves the order the user arranged the configurations in.
	fn handle_set_configuration_order(&self, guids: Option<&Value>) {
		let Some(guids) = guids.and_then(Value::as_array) else { return };
		let known: Vec<String> = configs::load_all().into_iter().map(|c| c.guid).collect();
		let mut order: Vec<String> = Vec::new();
		for g in guids.iter().filter_map(Value::as_str) {
			if known.iter().any(|k| k == g) && !order.iter().any(|o| o == g) {
				order.push(g.to_string());
			}
		}
		self.update_settings(|s| {
			s.configuration_order = order;
			true
		});
		self.broadcast(self.configurations_json());
	}

	fn handle_save_settings(self: &Arc<Self>, t: &Value) {
		let (mut old_retention, mut new_retention, mut old_log_limit, mut new_log_limit, mut was_saving, mut saving) = (0, 0, 0, 0, false, false);
		self.update_settings(|s| {
			was_saving = s.save_session_data;
			old_log_limit = s.log_size_limit_mb;
			s.log_size_limit_mb = int_or_none(t, "logSizeLimitMB").unwrap_or(s.log_size_limit_mb).clamp(1, MAX_LOG_SIZE_LIMIT_MB);
			new_log_limit = s.log_size_limit_mb;
			s.ping_timeout_ms = int_or_none(t, "pingTimeoutMs").unwrap_or(s.ping_timeout_ms).clamp(200, 30000);
			s.max_hops_default = int_or_none(t, "maxHops").unwrap_or(s.max_hops_default).clamp(1, 255);
			s.ping_payload_size_bytes = int_or_none(t, "payloadBytes").unwrap_or(s.ping_payload_size_bytes).clamp(0, 65500);
			s.save_session_data = t.get("saveSessionData").and_then(Value::as_bool).unwrap_or(s.save_session_data);
			saving = s.save_session_data;
			s.memory_retention_seconds =
				long_or_none(t, "memoryRetentionSeconds").unwrap_or(s.memory_retention_seconds).clamp(MIN_RETENTION_SECONDS, MAX_RETENTION_SECONDS);
			s.event_logging = t.get("eventLogging").and_then(Value::as_bool).unwrap_or(s.event_logging);
			old_retention = s.global_data_retention_seconds;
			s.global_data_retention_seconds =
				long_or_none(t, "dataRetentionSeconds").unwrap_or(s.global_data_retention_seconds).clamp(MIN_RETENTION_SECONDS, MAX_RETENTION_SECONDS);
			new_retention = s.global_data_retention_seconds;
			true
		});
		self.broadcast(self.settings_json());
		if new_log_limit != old_log_limit {
			// Culls now if the limit is exceeded.
			crate::log_budget::set_limit_mb(new_log_limit);
		}
		// Runs in progress take the new ping timeout, maximum hops, saving and event logging settings now.  In the background:
		// starting or stopping saving writes files.
		let runtimes: Vec<_> = lock(&self.runtimes).values().cloned().collect();
		for rt in &runtimes {
			let run = lock(&rt.inner).run.clone();
			if let Some(run) = run.filter(|r| r.is_running()) {
				crate::rt::spawn_blocking(move || run.apply_settings());
			} else if saving != was_saving {
				self.apply_saving(rt);
			}
		}
		// Saved data that is loaded but not running was loaded with the old retention: reload it for the configurations that
		// use the global one.
		if new_retention != old_retention && saving && was_saving && !runtimes.is_empty() {
			for cfg in configs::load_all() {
				let Some(rt) = self.find_runtime(&cfg.guid) else { continue };
				if cfg.data_retention_override_seconds > 0 {
					continue;
				}
				let reload = {
					let r = lock(&rt.inner);
					!r.is_busy() && r.data_load.is_some() && self.can_reload(&r)
				};
				if reload {
					self.begin_load(&rt, &cfg);
				}
			}
		}
	}

	/// Applies the saving setting, just changed, to the loaded data of a configuration that is not running.  When saving was
	/// turned on, what was in memory is saved, and then everything saved is loaded.  (A run that starts meanwhile applies the
	/// setting itself.)
	fn apply_saving(self: &Arc<Self>, rt: &Arc<ConfigRuntime>) {
		let (hub, rt) = (Arc::clone(self), Arc::clone(rt));
		crate::rt::spawn_blocking(move || {
			let data = lock(&rt.inner).data.clone();
			let on = lock(&hub.settings).save_session_data;
			if let Some(d) = &data {
				if let Err(e) = d.set_saving(on, false) {
					let name = load_config(&rt.guid).map(|c| c.display_name).unwrap_or_default();
					hub.on_log(format!("{name}: Unable to save the graph data that was kept in memory (it stays in memory until PingTracer closes, and saving it is tried again when the configuration starts): {e}"));
				}
			}
			let reload = on && {
				let r = lock(&rt.inner);
				!r.is_busy() && r.data_load.is_some() && hub.can_reload(&r)
			};
			if let Some(cfg) = load_config(&rt.guid).filter(|_| reload) {
				hub.begin_load(&rt, &cfg);
			} else {
				hub.maybe_schedule_unload(&rt);
			}
		});
	}

	/// How much storage and memory the session data takes.  Reads the data directories, so call it on a blocking thread.
	fn storage_usage_json(&self) -> String {
		let (bytes, files) = config_data::storage_usage(&self.data_root());
		let data: Vec<_> = lock(&self.runtimes).values().cloned().filter_map(|rt| lock(&rt.inner).data.clone()).collect();
		let memory: u64 = data.iter().map(|d| d.memory_usage()).sum();
		json!({ "type": "storageUsage", "sessionBytes": bytes, "sessionFiles": files, "memoryBytes": memory }).to_string()
	}

	fn history_json(&self) -> String {
		let root = self.data_root();
		let mut files: Vec<(i64, Value)> = data_file::list_session_files(&root, true)
			.iter()
			.map(|f| {
				(f.start_unix_ms, json!({
					"fileName": f.file_name,
					"sizeBytes": f.size_bytes,
					"startMs": f.start_unix_ms,
					"lastWriteMs": f.last_write_unix_ms,
					"endMs": f.end_unix_ms,
					"displayName": f.display_name,
					"target": f.target,
					"mode": f.mode.json_name(),
				}))
			})
			.collect();
		// Day files: one per configuration and day, holding all of its hosts.
		let configs: HashMap<String, PingConfiguration> = configs::load_all().into_iter().map(|c| (c.guid.to_ascii_lowercase(), c)).collect();
		if let Ok(dirs) = std::fs::read_dir(root.join(config_data::BY_GUID_FOLDER)) {
			for dir in dirs.flatten().filter(|d| d.file_type().is_ok_and(|t| t.is_dir())) {
				let Ok(list) = std::fs::read_dir(dir.path()) else { continue };
				for e in list.flatten() {
					let name = e.file_name().to_string_lossy().into_owned();
					if !(name.starts_with("raw-") && name.ends_with(&format!(".{RAW_EXTENSION}"))) {
						continue;
					}
					let Some(info) = day_file::describe(&e.path()) else { continue };
					let meta = e.metadata().ok();
					let modified = meta.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64);
					let cfg = configs.get(&info.config_guid.to_ascii_lowercase());
					let display = cfg.map_or(info.config_name.clone(), |c| c.display_name.clone());
					let trace = cfg.is_some_and(|c| c.do_trace_route);
					files.push((info.start_unix_ms, json!({
						"fileName": format!("{}/{}/{}", config_data::BY_GUID_FOLDER, dir.file_name().to_string_lossy(), name),
						"sizeBytes": meta.map_or(0, |m| m.len()),
						"startMs": info.start_unix_ms,
						"lastWriteMs": modified,
						"endMs": modified.clamp(info.start_unix_ms, info.end_unix_ms),
						"displayName": display,
						"target": "",
						"mode": if trace { "trace" } else { "direct" },
					})));
				}
			}
		}
		files.sort_by(|a, b| b.0.cmp(&a.0));
		let files: Vec<Value> = files.into_iter().map(|f| f.1).collect();
		json!({ "type": "history", "directory": full_path(&root), "files": files }).to_string()
	}

	/// Resolves a history file name (a path relative to the data directory) to a full path inside it, or None.
	fn resolve_history_path(&self, file_name: &str) -> Option<PathBuf> {
		// Version 4 session files and day files.
		let lower = file_name.to_ascii_lowercase();
		if file_name.trim().is_empty() || !(lower.ends_with(FILE_EXTENSION) || lower.ends_with(&format!(".{RAW_EXTENSION}"))) {
			return None;
		}
		let mut path = std::path::absolute(self.data_root()).ok()?;
		for part in file_name.split(['/', '\\']) {
			let invalid = part.is_empty()
				|| part == "."
				|| part == ".."
				|| part.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control());
			if invalid {
				return None;
			}
			path.push(part);
		}
		Some(path)
	}

	// ----- JSON builders -----

	/// Every configuration, with all of its settings, in the user's order; those not in it (new ones) after, alphabetically.
	fn configurations_json(&self) -> String {
		let all = configs::load_all();
		let (order, default_guid) = {
			let s = lock(&self.settings);
			(s.configuration_order.clone(), s.last_loaded_configuration_guid.clone())
		};
		let rank = |guid: &str| order.iter().position(|g| g == guid).unwrap_or(usize::MAX);
		let mut indexed: Vec<(usize, &PingConfiguration)> = all.iter().enumerate().collect();
		// A stable sort keeps the alphabetical order among configurations of equal rank.
		indexed.sort_by_key(|(i, c)| (rank(&c.guid), *i));
		let list: Vec<Value> = indexed.iter().map(|(_, c)| c.to_json()).collect();
		json!({
			"type": "configurations",
			"configurations": list,
			// The configuration a page with no saved layout shows first.
			"defaultGuid": default_guid,
		})
		.to_string()
	}

	fn settings_json(&self) -> String {
		let s = lock(&self.settings);
		json!({
			"type": "settings",
			"pingTimeoutMs": s.ping_timeout_ms,
			"maxHops": s.max_hops_default,
			"payloadBytes": s.ping_payload_size_bytes,
			"saveSessionData": s.save_session_data,
			"dataRetentionSeconds": s.global_data_retention_seconds,
			"memoryRetentionSeconds": s.memory_retention_seconds,
			"eventLogging": s.event_logging,
			"dataFolder": crate::service::native_folder_path(crate::settings::data_folder()),
			"dataDirectory": full_path(&s.data_root()),
			"logSizeLimitMB": s.log_size_limit_mb,
			"logDirectory": logger::directory().map(full_path),
		})
		.to_string()
	}

	// ----- Broadcasting -----

	fn broadcast_status(&self, rt: &ConfigRuntime) {
		self.broadcast(status_json(rt));
	}

	pub fn on_log(&self, message: impl Into<String>) {
		// The date too: the log keeps lines from runs that last for days.
		let t = clock::local::from_unix_ms(clock::wall_clock_unix_ms());
		let line = format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}  {}", t.year, t.month, t.day, t.hour, t.minute, t.second, message.into());
		{
			let mut log = lock(&self.log);
			log.push_back(line.clone());
			while log.len() > MAX_LOG_LINES {
				log.pop_front();
			}
		}
		self.broadcast(json!({ "type": "log", "message": line }).to_string());
	}

	fn broadcast(&self, json: String) {
		let clients = lock(&self.clients).clone();
		for c in clients {
			c.enqueue_json(json.clone());
		}
	}

	/// Sends a message to the application's own windows only (see [`ClientConnection::local`]).
	pub fn broadcast_local(&self, json: String) {
		let clients = lock(&self.clients).clone();
		for c in clients.iter().filter(|c| c.local) {
			c.enqueue_json(json.clone());
		}
	}

	fn broadcast_error(&self, message: &str) {
		self.broadcast(json!({ "type": "error", "message": message }).to_string());
	}
}

fn add_to_channel_locked(h: &mut HubState, key: &str, session: &Arc<MonitoringSession>) {
	if h.feeds_by_id.contains_key(&session.id) {
		return;
	}
	let Some(ch) = h.channels.get_mut(key) else { return };
	let feed = SessionFeed::attach(session, key);
	for c in &ch.subscribers {
		feed.subscribe(c);
	}
	ch.feeds.push(Arc::clone(&feed));
	h.feeds_by_id.insert(session.id, feed);
}

fn status_json(rt: &ConfigRuntime) -> String {
	let r = lock(&rt.inner);
	let running = r.run.as_ref().is_some_and(|run| run.is_running());
	let status = if r.starting && !running {
		"Starting…"
	} else if r.loading && !running {
		"Loading saved data…"
	} else {
		&r.status
	};
	json!({
		"type": "status",
		"guid": rt.guid,
		"status": status,
		"isRunning": running,
		"starting": r.starting,
		"loading": r.loading,
		"sent": r.run.as_ref().map_or(0, |run| run.sent_count()),
		"lost": r.run.as_ref().map_or(0, |run| run.lost_count()),
		"serverTime": clock::now_unix_ms(),
	})
	.to_string()
}

async fn await_data(mut load: DataLoad) -> Option<Arc<ConfigDataSet>> {
	load.wait_for(|d| d.is_some()).await.ok().and_then(|d| d.clone())
}

fn load_config(guid: &str) -> Option<PingConfiguration> {
	if !config_data::is_valid_guid(guid) {
		return None;
	}
	configs::load(guid)
}

fn full_path(p: &Path) -> String {
	std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().into_owned()
}

/// 1234567 → "1,234,567".
fn thousands(n: u64) -> String {
	let digits = n.to_string();
	let mut out = String::new();
	for (i, ch) in digits.chars().enumerate() {
		if i > 0 && (digits.len() - i) % 3 == 0 {
			out.push(',');
		}
		out.push(ch);
	}
	out
}

const PING_INTERVAL_ERROR: &str = "The ping interval must be a whole number of milliseconds from 100 to 86400000 (one day).";

/// Reads a ping interval field.  Err if the field is present but is not a whole number of milliseconds that is a valid
/// interval; Ok(None) if it is missing or null.  0, which paused a configuration in earlier versions (the browser
/// interface still offers it), is read as [`configs::PAUSED_REPLACEMENT_MS`].
fn try_read_ping_interval_ms(t: &Value, name: &str) -> Result<Option<i32>, String> {
	let ms = match t.get(name) {
		None | Some(Value::Null) => return Ok(None),
		Some(v) => {
			if let Some(i) = v.as_i64() {
				Some(i)
			} else if let Some(f) = v.as_f64().filter(|f| f.is_finite() && f.floor() == *f && f.abs() < 1e15) {
				Some(f as i64)
			} else {
				v.as_str().and_then(|s| s.trim().parse::<i64>().ok())
			}
		}
	};
	match ms {
		Some(0) => Ok(Some(configs::PAUSED_REPLACEMENT_MS)),
		Some(ms) if configs::is_valid_ping_interval_ms(ms) => Ok(Some(ms as i32)),
		_ => Err(PING_INTERVAL_ERROR.to_string()),
	}
}

/// Reads an integer field, accepting numbers or numeric strings; anything else is None.
fn int_or_none(t: &Value, name: &str) -> Option<i32> {
	let v = t.get(name)?;
	if let Some(i) = v.as_i64() {
		return Some(i.clamp(i32::MIN as i64, i32::MAX as i64) as i32);
	}
	if let Some(f) = v.as_f64() {
		return f.is_finite().then(|| f.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32);
	}
	v.as_str().and_then(|s| s.trim().parse::<i32>().ok())
}

/// Reads a numeric field as a whole number; anything else is None.
fn long_or_none(t: &Value, name: &str) -> Option<i64> {
	let f = t.get(name)?.as_f64()?;
	f.is_finite().then(|| f.round().clamp(-1e15, 1e15) as i64)
}

/// What a run of the configuration does that only a new run changes: a running configuration is restarted when it changes.
fn run_identity(cfg: &PingConfiguration) -> String {
	let keys: Vec<String> = session_keys(cfg).iter().map(|(k, m)| format!("{k}/{}", m.json_name())).collect();
	format!(
		"{}|process={}|trace={}|ipv4={}|rdns={}|log={}",
		keys.join(","),
		cfg.process_name.trim(),
		cfg.do_trace_route,
		cfg.prefer_ipv4,
		cfg.reverse_dns_lookup,
		cfg.event_log_file
	)
}
