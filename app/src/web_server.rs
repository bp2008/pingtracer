//! The embedded web server: the user interface's files and its WebSocket (`/ws`), so that any browser can use PingTracer,
//! like the .NET build's web interface.
//!
//! Where it listens comes from the settings `webPort` and `webListenInterfaces` (see [`crate::settings::Settings`]).  Port
//! 0 asks the operating system for a free port: only one socket is bound to port 0, and once it has its port, that port
//! is saved and the other addresses are bound to it too.  Sockets that cannot be bound (the port is in use, an adapter has
//! no address yet) are retried every few seconds, and `nic:` entries follow their adapter's addresses as they change.
//!
//! HTTP is a few lines of our own: browsers only GET the files and open the WebSocket.  Connections stay open for more
//! requests (keep-alive), and there are no request bodies.
//!
//! Security: the web interface has no password, so by default it only listens on this computer's loopback addresses.  A
//! WebSocket from a page of another site (cross-site WebSocket hijacking) is refused by comparing its Origin with its Host,
//! and on the loopback addresses the Host must be a loopback name, which defeats DNS rebinding.  Changing where the web
//! server listens is only possible from the PingTracer application itself (a local client of the hub), never from a
//! browser.

use crate::client::ClientSink;
use crate::hub::Hub;
use crate::logger;
use crate::net_interfaces::{self, NetInterface};
use crate::rt::JoinHandle;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::borrow::Cow;
use std::collections::HashMap;
use std::io::{self, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};

/// Interface entry meaning 127.0.0.1 and ::1: only this computer can connect.
pub const LOOPBACK: &str = "loopback";
/// Interface entry meaning every address of every network interface.
pub const ANY: &str = "any";
/// Prefix of an interface entry naming a network adapter by its id.
pub const NIC_PREFIX: &str = "nic:";

/// How often the sockets are checked: retrying those that failed, and following adapters' addresses.
const MAINTAIN_INTERVAL: Duration = Duration::from_secs(3);
/// A socket that could not be bound is tried again after this long.
const RETRY_BIND_AFTER: Duration = Duration::from_secs(5);
const MAX_REQUEST_HEAD: usize = 16 * 1024;
/// How long a connection may wait for its first request, and then between requests.
const FIRST_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(120);
/// The server pings each WebSocket this often, and drops one that has sent nothing (not even a pong) for 3 times as long.
const WS_PING_INTERVAL: Duration = Duration::from_secs(30);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

// ----- Interface entries -----

/// Trims and de-duplicates interface entries, and returns `[loopback]` if there are none.
pub fn normalize(entries: &[String]) -> Vec<String> {
	let mut result: Vec<String> = Vec::new();
	for raw in entries {
		let mut e = raw.trim().to_string();
		if e.is_empty() {
			continue;
		}
		if e.eq_ignore_ascii_case(LOOPBACK) {
			e = LOOPBACK.into();
		} else if e.eq_ignore_ascii_case(ANY) {
			e = ANY.into();
		}
		if !result.iter().any(|r| r.eq_ignore_ascii_case(&e)) {
			result.push(e);
		}
	}
	if result.is_empty() {
		result.push(LOOPBACK.into());
	}
	result
}

fn has_nic_entry(entries: &[String]) -> bool {
	entries.iter().any(|e| e.len() > NIC_PREFIX.len() && e[..NIC_PREFIX.len()].eq_ignore_ascii_case(NIC_PREFIX))
}

/// The IP addresses to listen on for the given entries, IPv4 first.  With `any`, only the wildcard addresses (they include
/// every other address).  Entries that do not resolve (an adapter that is absent or has no address, text that is not an
/// address) are skipped.
fn resolve_addresses(entries: &[String], nics: &[NetInterface]) -> Vec<IpAddr> {
	let list = normalize(entries);
	let mut result: Vec<IpAddr> = Vec::new();
	let mut add = |a: IpAddr| {
		if !result.contains(&a) {
			result.push(a);
		}
	};
	if list.iter().any(|e| e == ANY) {
		add(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
		add(IpAddr::V6(Ipv6Addr::UNSPECIFIED));
	} else {
		for e in &list {
			if e == LOOPBACK {
				add(IpAddr::V4(Ipv4Addr::LOCALHOST));
				add(IpAddr::V6(Ipv6Addr::LOCALHOST));
			} else if has_nic_entry(std::slice::from_ref(e)) {
				let id = &e[NIC_PREFIX.len()..];
				if let Some(nic) = nics.iter().find(|n| n.id.eq_ignore_ascii_case(id)) {
					nic.listenable_addresses().for_each(&mut add);
				}
			} else if let Ok(ip) = e.trim_matches(['[', ']']).parse::<IpAddr>() {
				add(ip);
			}
		}
	}
	result.sort_by_key(|a| a.is_ipv6());
	result
}

/// Describes interface entries in a few words.
fn describe(entries: &[String]) -> String {
	let e = normalize(entries);
	if e.iter().any(|x| x == ANY) {
		return "All network interfaces".into();
	}
	if e.len() == 1 && e[0] == LOOPBACK {
		return "This computer only".into();
	}
	let has_loopback = e.iter().any(|x| x == LOOPBACK);
	let others = e.len() - has_loopback as usize;
	format!("{}{others} network {}", if has_loopback { "This computer and " } else { "" }, if others == 1 { "interface" } else { "interfaces" })
}

/// The choices for where the web interface listens, for the Network access dialog: `loopback`, `any`, each adapter that is
/// up and has an address, and any chosen entry not among those (an IP address, or an adapter that is not present).
pub fn interface_choices_json(current: &[String]) -> String {
	let current = normalize(current);
	let chosen = |entry: &str| current.iter().any(|c| c.eq_ignore_ascii_case(entry));
	let mut items: Vec<Value> = Vec::new();
	let add = |entry: String, text: String, items: &mut Vec<Value>| {
		items.push(json!({ "entry": entry, "text": text, "chosen": chosen(&entry) }));
	};
	add(LOOPBACK.into(), "This computer (127.0.0.1 and ::1)".into(), &mut items);
	add(ANY.into(), "All network interfaces (every address of this computer, now and later)".into(), &mut items);
	let mut nics = net_interfaces::list();
	nics.retain(|n| !n.is_loopback);
	nics.sort_by_key(|n| n.name.to_lowercase());
	for nic in &nics {
		let entry = format!("{NIC_PREFIX}{}", nic.id);
		let mut addresses: Vec<IpAddr> = nic.listenable_addresses().collect();
		addresses.sort_by_key(|a| a.is_ipv6());
		let addresses: Vec<String> = addresses.iter().map(|a| a.to_string()).collect();
		if !chosen(&entry) && (!nic.is_up || addresses.is_empty()) {
			continue;
		}
		let mut text = nic.name.clone();
		if !nic.description.is_empty() && nic.description != nic.name {
			text += &format!(" ({})", nic.description);
		}
		if !addresses.is_empty() {
			text += &format!(": {}", addresses.join(", "));
		}
		if !nic.is_up {
			text += " [down]";
		}
		add(entry, text, &mut items);
	}
	for c in &current {
		if !items.iter().any(|i| i["entry"].as_str().is_some_and(|e| e.eq_ignore_ascii_case(c))) {
			let text = if has_nic_entry(std::slice::from_ref(c)) { format!("Network adapter that is not present ({c})") } else { format!("Address {c}") };
			add(c.clone(), text, &mut items);
		}
	}
	json!({ "type": "netInterfaces", "items": items }).to_string()
}

fn endpoint_text(a: &SocketAddr) -> String {
	match a {
		SocketAddr::V4(v) => v.to_string(),
		SocketAddr::V6(v) => format!("[{}]:{}", v.ip(), v.port()),
	}
}

fn describe_bind_error(e: &io::Error, addr: &SocketAddr) -> String {
	match e.kind() {
		io::ErrorKind::AddrInUse => format!("port {} is in use by another program", addr.port()),
		io::ErrorKind::PermissionDenied => format!("port {} is in use by another program or reserved by Windows; try another port", addr.port()),
		io::ErrorKind::AddrNotAvailable => format!("the address {} is not assigned to this computer", addr.ip()),
		_ => e.to_string(),
	}
}

// ----- The embedded files -----

/// A file of the browser interface, embedded in the executable.
struct EmbeddedFile {
	path: &'static str,
	/// Its contents, compressed with Brotli.
	brotli: &'static [u8],
	/// Weak: the same for every Content-Encoding.
	etag: &'static str,
}

mod embedded {
	use super::EmbeddedFile;
	// Generated by build.rs: WEB_FILES, each file web-build made, and WEB_BUILD, the id of that build.
	include!(concat!(env!("OUT_DIR"), "/web_files.rs"));
}

/// The browser interface's files: those embedded in the executable, or, for development, those in the folder named by the
/// environment variable PINGTRACER_WWW (app/web-dist/www), so that a rebuilt interface can be tried without rebuilding
/// PingTracer.
pub struct WebFiles {
	disk: Option<PathBuf>,
}

/// A file to send: its contents, encoded as `encoding` says.
struct WebFile {
	data: Cow<'static, [u8]>,
	encoding: Option<&'static str>,
	etag: Cow<'static, str>,
}

impl WebFiles {
	pub fn new() -> WebFiles {
		let disk = std::env::var_os("PINGTRACER_WWW").map(PathBuf::from).filter(|p| p.is_dir());
		if let Some(d) = &disk {
			logger::info(format!("Serving the web interface's files from {} (PINGTRACER_WWW).", d.display()));
		}
		WebFiles { disk }
	}

	/// The id of the browser interface these files are, which a page compares with its own to see that it is out of date;
	/// None while they can change.
	pub fn build(&self) -> Option<&'static str> {
		(self.disk.is_none() && !embedded::WEB_BUILD.is_empty()).then_some(embedded::WEB_BUILD)
	}

	/// The file at a path like `index.html` or `assets/pingtracer-1234.js`, in an encoding the browser takes.  Paths are
	/// checked before they get here.
	fn get(&self, path: &str, accepts: impl Fn(&str) -> bool) -> Option<WebFile> {
		if let Some(dir) = &self.disk {
			let data = std::fs::read(dir.join(path)).ok()?;
			// Always sent: the files change.
			return Some(WebFile { data: data.into(), encoding: None, etag: "".into() });
		}
		let f = embedded::WEB_FILES.iter().find(|f| f.path == path)?;
		let etag = f.etag.into();
		if accepts("br") {
			return Some(WebFile { data: f.brotli.into(), encoding: Some("br"), etag });
		}
		// Browsers take Brotli only over HTTPS and from this computer; over the network they take gzip.  Made again for each
		// request, since a browser asks once and keeps the file.
		let mut plain = Vec::with_capacity(f.brotli.len() * 4);
		brotli::BrotliDecompress(&mut io::Cursor::new(f.brotli), &mut plain).ok()?;
		if !accepts("gzip") {
			return Some(WebFile { data: plain.into(), encoding: None, etag });
		}
		let mut gz = flate2::write::GzEncoder::new(Vec::with_capacity(plain.len() / 2), flate2::Compression::default());
		gz.write_all(&plain).ok()?;
		Some(WebFile { data: gz.finish().ok()?.into(), encoding: Some("gzip"), etag })
	}
}

fn content_type(path: &str) -> &'static str {
	match path.rsplit('.').next().unwrap_or("") {
		"html" => "text/html; charset=utf-8",
		"js" => "text/javascript; charset=utf-8",
		"wasm" => "application/wasm",
		"ico" => "image/x-icon",
		_ => "application/octet-stream",
	}
}

const NOT_BUILT: &str = "This PingTracer was built without its browser interface.";

// ----- The server -----

struct Listener {
	/// The address and port to bind (port 0 while the operating system is to choose one).
	addr: SocketAddr,
	/// The address it is bound to, while listening.
	bound: Option<SocketAddr>,
	error: Option<String>,
	retry_at: Instant,
	task: Option<JoinHandle<()>>,
}

struct ServerState {
	/// The port in use, or 0 until the operating system assigns one.
	port: u16,
	interfaces: Vec<String>,
	listeners: Vec<Listener>,
	stopped: bool,
	/// The status last sent to the application's windows, to send it again only when it changes.
	last_status: String,
}

pub struct WebServer {
	hub: Weak<Hub>,
	files: Arc<WebFiles>,
	state: Mutex<ServerState>,
	connections: Mutex<HashMap<u64, tokio::task::AbortHandle>>,
	next_connection: AtomicU64,
	maintain_task: Mutex<Option<JoinHandle<()>>>,
}

impl WebServer {
	/// Starts listening on the saved port and interfaces, or on `port_override` (not saved, except that port 0 is replaced
	/// by the port the operating system assigns, which is saved).
	pub fn start(hub: &Arc<Hub>, files: Arc<WebFiles>, port_override: Option<u16>) -> Arc<WebServer> {
		let (port, interfaces) = hub.with_settings(|s| (port_override.unwrap_or(s.web_port.clamp(1, 65535) as u16), normalize(&s.web_listen_interfaces)));
		let server = Arc::new(WebServer {
			hub: Arc::downgrade(hub),
			files,
			state: Mutex::new(ServerState { port, interfaces, listeners: Vec::new(), stopped: false, last_status: String::new() }),
			connections: Mutex::new(HashMap::new()),
			next_connection: AtomicU64::new(1),
			maintain_task: Mutex::new(None),
		});
		let weak = Arc::downgrade(&server);
		*lock(&server.maintain_task) = Some(crate::rt::spawn(async move {
			loop {
				let Some(s) = weak.upgrade() else { return };
				s.maintain();
				drop(s);
				tokio::time::sleep(MAINTAIN_INTERVAL).await;
			}
		}));
		server
	}

	/// Stops listening and closes every connection.
	pub fn stop(&self) {
		if let Some(t) = lock(&self.maintain_task).take() {
			t.abort();
		}
		{
			let mut st = lock(&self.state);
			st.stopped = true;
			for l in st.listeners.drain(..) {
				if let Some(t) = l.task {
					t.abort();
				}
			}
		}
		for (_, c) in lock(&self.connections).drain() {
			c.abort();
		}
	}

	/// Changes the port and/or the interfaces, saves them (except port 0, which is saved once a port is assigned), and
	/// rebinds.
	pub fn apply(self: &Arc<Self>, port: Option<u16>, interfaces: Option<Vec<String>>) {
		{
			let mut st = lock(&self.state);
			if let Some(p) = port {
				st.port = p;
			}
			if let Some(i) = interfaces {
				st.interfaces = normalize(&i);
			}
			// Every socket is bound again, so a port the user chose again is retried at once.
			for l in st.listeners.drain(..) {
				if let Some(t) = l.task {
					t.abort();
				}
			}
		}
		self.save();
		self.maintain();
	}

	fn save(&self) {
		let (port, interfaces) = {
			let st = lock(&self.state);
			(st.port, st.interfaces.clone())
		};
		let Some(hub) = self.hub.upgrade() else { return };
		hub.update_settings(|s| {
			if port != 0 {
				s.web_port = port as i32;
			}
			// The default (loopback only) is saved as an empty list.
			s.web_listen_interfaces = if interfaces == [LOOPBACK] { Vec::new() } else { interfaces };
			true
		});
	}

	/// See [`WebFiles::build`].
	pub fn files_build(&self) -> Option<&'static str> {
		self.files.build()
	}

	/// The interface entries in use.
	pub fn interfaces(&self) -> Vec<String> {
		lock(&self.state).interfaces.clone()
	}

	/// Binds what should be bound and unbinds the rest, then tells the application's windows if the status changed.
	fn maintain(self: &Arc<Self>) {
		let mut assigned: Option<u16> = None;
		{
			let mut st = lock(&self.state);
			if st.stopped {
				return;
			}
			loop {
				let nics = if has_nic_entry(&st.interfaces) { net_interfaces::list() } else { Vec::new() };
				let addresses = resolve_addresses(&st.interfaces, &nics);
				let port = st.port;
				// With port 0, one socket finds a free port; the others follow once it has one.
				let wanted: Vec<SocketAddr> =
					if port == 0 { addresses.first().map(|a| SocketAddr::new(*a, 0)).into_iter().collect() } else { addresses.iter().map(|a| SocketAddr::new(*a, port)).collect() };
				st.listeners.retain_mut(|l| {
					let keep = wanted.contains(&l.addr);
					if !keep {
						if let Some(t) = l.task.take() {
							t.abort();
						}
					}
					keep
				});
				for w in &wanted {
					if !st.listeners.iter().any(|l| l.addr == *w) {
						st.listeners.push(Listener { addr: *w, bound: None, error: None, retry_at: Instant::now(), task: None });
					}
				}
				let now = Instant::now();
				let mut new_port = None;
				for l in st.listeners.iter_mut().filter(|l| l.bound.is_none() && l.retry_at <= now) {
					match bind(l.addr) {
						Ok(listener) => {
							let bound = listener.local_addr().unwrap_or(l.addr);
							l.bound = Some(bound);
							l.error = None;
							l.task = Some(self.spawn_accept_loop(listener, bound));
							if port == 0 {
								// This socket keeps its port; the other addresses are bound to it next.
								l.addr = bound;
								new_port = Some(bound.port());
							}
						}
						Err(e) => {
							let text = describe_bind_error(&e, &l.addr);
							if l.error.as_deref() != Some(text.as_str()) {
								logger::info(format!("The web interface could not listen on {}: {text}.", endpoint_text(&l.addr)));
							}
							l.error = Some(text);
							l.retry_at = now + RETRY_BIND_AFTER;
						}
					}
				}
				match new_port {
					Some(p) => {
						// Bind the other addresses to the assigned port.
						st.port = p;
						assigned = Some(p);
					}
					None => break,
				}
			}
		}
		if let Some(p) = assigned {
			logger::info(format!("The web interface was assigned port {p}."));
			self.save();
		}
		let status = self.status_json();
		let changed = {
			let mut st = lock(&self.state);
			let changed = st.last_status != status;
			st.last_status = status.clone();
			changed
		};
		if changed && let Some(hub) = self.hub.upgrade() {
			hub.broadcast_local(status);
		}
	}

	/// The status, for the application's windows: `{ type: "webServer", port, interfaces, access, url, listeners }`.
	pub fn status_json(&self) -> String {
		let st = lock(&self.state);
		let listeners: Vec<Value> = st
			.listeners
			.iter()
			.map(|l| json!({ "endpoint": endpoint_text(&l.bound.unwrap_or(l.addr)), "listening": l.bound.is_some(), "error": l.error }))
			.collect();
		let bound: Vec<SocketAddr> = st.listeners.iter().filter_map(|l| l.bound).collect();
		json!({
			"type": "webServer",
			"port": st.port,
			"interfaces": st.interfaces,
			"access": describe(&st.interfaces),
			"url": local_url(&bound),
			"listeners": listeners,
		})
		.to_string()
	}

	fn spawn_accept_loop(self: &Arc<Self>, listener: std::net::TcpListener, bound: SocketAddr) -> JoinHandle<()> {
		let weak = Arc::downgrade(self);
		crate::rt::spawn(async move {
			let listener = match tokio::net::TcpListener::from_std(listener) {
				Ok(l) => l,
				Err(e) => {
					logger::debug("Web interface listener", e);
					return;
				}
			};
			logger::info(format!("The web interface is listening on http://{}/", endpoint_text(&bound)));
			loop {
				let (stream, peer) = match listener.accept().await {
					Ok(c) => c,
					Err(e) => {
						// Such as running out of sockets: wait a moment rather than spin.
						logger::debug("Web interface accept", e);
						tokio::time::sleep(Duration::from_millis(500)).await;
						continue;
					}
				};
				let Some(server) = weak.upgrade() else { return };
				let _ = stream.set_nodelay(true);
				let id = server.next_connection.fetch_add(1, Ordering::Relaxed);
				let s = Arc::clone(&server);
				let task = crate::rt::spawn(async move {
					let local = stream.local_addr().unwrap_or(bound);
					handle_connection(&s, stream, local, peer).await;
					lock(&s.connections).remove(&id);
				});
				lock(&server.connections).insert(id, task.abort_handle());
			}
		})
	}
}

/// The address a browser on this computer should use to open the web interface, or None if it does not listen on one that
/// this computer can use.
fn local_url(bound: &[SocketAddr]) -> Option<String> {
	if bound.is_empty() {
		return None;
	}
	if let Some(a) = bound.iter().find(|a| a.ip().is_loopback() || a.ip().is_unspecified()) {
		return Some(format!("http://localhost:{}/", a.port()));
	}
	bound.iter().min_by_key(|a| a.is_ipv6()).map(|a| format!("http://{}/", endpoint_text(a)))
}

/// A listening socket, with the options the standard library does not set.
fn bind(addr: SocketAddr) -> io::Result<std::net::TcpListener> {
	use socket2::{Domain, Protocol, Socket, Type};
	let s = Socket::new(Domain::for_address(addr), Type::STREAM, Some(Protocol::TCP))?;
	if addr.is_ipv6() {
		// So that [::] and 0.0.0.0 can both be bound (Linux would otherwise take both families on [::]).
		s.set_only_v6(true)?;
	}
	// On Linux, without this a restarted server could not bind its port for a minute.  On Windows it would let another
	// program bind the same port, so it stays off there.
	#[cfg(unix)]
	s.set_reuse_address(true)?;
	s.bind(&addr.into())?;
	s.listen(128)?;
	s.set_nonblocking(true)?;
	Ok(s.into())
}

// ----- HTTP -----

struct Request {
	method: String,
	path: String,
	http10: bool,
	headers: Vec<(String, String)>,
}

impl Request {
	fn header(&self, name: &str) -> Option<&str> {
		self.headers.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
	}
	fn header_has_token(&self, name: &str, token: &str) -> bool {
		self.header(name).is_some_and(|v| v.split(',').any(|t| t.trim().eq_ignore_ascii_case(token)))
	}
	fn keep_alive(&self) -> bool {
		if self.http10 { self.header_has_token("Connection", "keep-alive") } else { !self.header_has_token("Connection", "close") }
	}
}

/// Parses a request head (through the blank line).
fn parse_head(head: &[u8]) -> Option<Request> {
	let mut headers = [httparse::EMPTY_HEADER; 64];
	let mut req = httparse::Request::new(&mut headers);
	match req.parse(head) {
		Ok(httparse::Status::Complete(_)) => {}
		_ => return None,
	}
	Some(Request {
		method: req.method?.to_string(),
		path: req.path?.to_string(),
		http10: req.version == Some(0),
		headers: req.headers.iter().map(|h| (h.name.to_string(), String::from_utf8_lossy(h.value).into_owned())).collect(),
	})
}

async fn handle_connection(server: &Arc<WebServer>, mut stream: TcpStream, local: SocketAddr, peer: SocketAddr) {
	let mut buf: Vec<u8> = Vec::with_capacity(4096);
	let mut first = true;
	loop {
		// Read a request head.
		let head_len = loop {
			if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
				break i + 4;
			}
			if buf.len() > MAX_REQUEST_HEAD {
				let _ = respond_simple(&mut stream, "431 Request Header Fields Too Large", false).await;
				return;
			}
			let mut chunk = [0u8; 4096];
			let timeout = if first { FIRST_REQUEST_TIMEOUT } else { KEEP_ALIVE_TIMEOUT };
			match tokio::time::timeout(timeout, stream.read(&mut chunk)).await {
				Ok(Ok(n)) if n > 0 => buf.extend_from_slice(&chunk[..n]),
				_ => return,
			}
		};
		first = false;
		let Some(req) = parse_head(&buf[..head_len]) else {
			let _ = respond_simple(&mut stream, "400 Bad Request", false).await;
			return;
		};
		buf.drain(..head_len);
		// Browsers send no body with GET; anything else is refused rather than read.
		if req.header("Content-Length").is_some_and(|v| v.trim() != "0") || req.header("Transfer-Encoding").is_some() {
			let _ = respond_simple(&mut stream, "413 Content Too Large", false).await;
			return;
		}
		let path = req.path.split(['?', '#']).next().unwrap_or("/").to_string();
		if path == "/ws" && req.header_has_token("Upgrade", "websocket") {
			match check_websocket(&req, &local) {
				Ok(key) => {
					let accept = tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes());
					let response = format!("HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n");
					if stream.write_all(response.as_bytes()).await.is_ok() {
						serve_websocket(server, stream, peer).await;
					}
				}
				Err(status) => {
					let _ = respond_simple(&mut stream, status, false).await;
				}
			}
			return;
		}
		let keep_alive = req.keep_alive();
		let ok = match req.method.as_str() {
			"GET" | "HEAD" => serve_file(server, &mut stream, &req, &path, keep_alive).await,
			_ => respond_simple(&mut stream, "405 Method Not Allowed", keep_alive).await,
		};
		if !ok || !keep_alive {
			let _ = stream.shutdown().await;
			return;
		}
	}
}

async fn respond_simple(stream: &mut TcpStream, status: &str, keep_alive: bool) -> bool {
	respond_text(stream, status, status, keep_alive).await
}

async fn respond_text(stream: &mut TcpStream, status: &str, body: &str, keep_alive: bool) -> bool {
	let body = body.as_bytes();
	let head = format!(
		"HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: {}\r\n\r\n",
		body.len(),
		if keep_alive { "keep-alive" } else { "close" }
	);
	stream.write_all(head.as_bytes()).await.is_ok() && stream.write_all(body).await.is_ok()
}

async fn serve_file(server: &WebServer, stream: &mut TcpStream, req: &Request, path: &str, keep_alive: bool) -> bool {
	let rel = path.trim_start_matches('/');
	let rel = if rel.is_empty() { "index.html" } else { rel };
	let valid = rel.split('/').all(|p| !p.is_empty() && p != "." && p != ".." && !p.contains(['\\', ':', '%']));
	let accepts: Vec<String> = req.header("Accept-Encoding").map(accepted_encodings).unwrap_or_default();
	let file = if valid {
		let (files, rel) = (Arc::clone(&server.files), rel.to_string());
		// Compressing takes a while: not on the threads that ping.
		crate::rt::spawn_blocking(move || files.get(&rel, |e| accepts.iter().any(|a| a == e))).await.ok().flatten()
	} else {
		None
	};
	let Some(file) = file else {
		let status = if rel == "index.html" { "503 Service Unavailable" } else { "404 Not Found" };
		return respond_text(stream, status, if rel == "index.html" { NOT_BUILT } else { status }, keep_alive).await;
	};
	// web-build puts a hash of the content in the names of the files in `assets`, so they never change.
	let cache = if rel.starts_with("assets/") && !file.etag.is_empty() { "max-age=31536000, public, immutable" } else { "no-cache" };
	let not_modified = !file.etag.is_empty() && req.header("If-None-Match").is_some_and(|v| v.split(',').any(|t| t.trim() == file.etag));
	let status = if not_modified { "304 Not Modified" } else { "200 OK" };
	let send_body = !not_modified && req.method != "HEAD";
	let mut head = format!(
		"HTTP/1.1 {status}\r\nContent-Type: {}\r\nContent-Length: {}\r\nCache-Control: {cache}\r\nVary: Accept-Encoding\r\nX-Content-Type-Options: nosniff\r\nConnection: {}\r\n",
		content_type(rel),
		if not_modified { 0 } else { file.data.len() },
		if keep_alive { "keep-alive" } else { "close" }
	);
	if !file.etag.is_empty() {
		head += &format!("ETag: {}\r\n", file.etag);
	}
	if let Some(e) = file.encoding.filter(|_| !not_modified) {
		head += &format!("Content-Encoding: {e}\r\n");
	}
	head += "\r\n";
	stream.write_all(head.as_bytes()).await.is_ok() && (!send_body || stream.write_all(&file.data).await.is_ok())
}

/// The encodings an Accept-Encoding header names, without those it refuses (`q=0`).
fn accepted_encodings(header: &str) -> Vec<String> {
	header
		.split(',')
		.filter_map(|e| {
			let mut parts = e.split(';');
			let name = parts.next()?.trim().to_ascii_lowercase();
			let refused = parts.any(|p| p.trim().strip_prefix("q=").and_then(|q| q.trim().parse::<f32>().ok()) == Some(0.0));
			(!name.is_empty() && !refused).then_some(name)
		})
		.collect()
}

/// Checks a WebSocket upgrade request; returns its key, or the status to refuse it with.
fn check_websocket(req: &Request, local: &SocketAddr) -> Result<String, &'static str> {
	if req.method != "GET" || !req.header_has_token("Connection", "upgrade") || req.header("Sec-WebSocket-Version").map(str::trim) != Some("13") {
		return Err("400 Bad Request");
	}
	let key = req.header("Sec-WebSocket-Key").map(str::trim).filter(|k| !k.is_empty()).ok_or("400 Bad Request")?;
	let host = req.header("Host").map(str::trim).unwrap_or("").to_ascii_lowercase();
	// A page of another site may not use the WebSocket.  (Programs other than browsers send no Origin.)
	if let Some(origin) = req.header("Origin") {
		let origin_host = origin.trim().split_once("://").map(|(_, h)| h).unwrap_or("").trim_end_matches('/').to_ascii_lowercase();
		if origin_host != host {
			return Err("403 Forbidden");
		}
	}
	// On the loopback addresses, the page must have been loaded from a loopback name: a site whose name was made to point
	// at 127.0.0.1 (DNS rebinding) must not reach PingTracer.
	if local.ip().is_loopback() && !is_loopback_host(&host) {
		return Err("403 Forbidden");
	}
	Ok(key.to_string())
}

fn is_loopback_host(host: &str) -> bool {
	// Without the port: "localhost:8010", "[::1]:8010", "127.0.0.1:8010".
	let name = if let Some(rest) = host.strip_prefix('[') { rest.split(']').next().unwrap_or("") } else { host.rsplit_once(':').map(|(h, _)| h).unwrap_or(host) };
	name == "localhost" || name.ends_with(".localhost") || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

// ----- WebSocket -----

/// Sends a hub client's messages to its WebSocket.  `blocking_send` makes the client's sender thread wait while the
/// network is slow, so messages pile up in the client's queue, which batches live results and has a limit.
struct WsSink(tokio::sync::mpsc::Sender<Message>);

impl ClientSink for WsSink {
	fn send_json(&self, json: String) -> bool {
		self.0.blocking_send(Message::text(json)).is_ok()
	}
	fn send_binary(&self, data: Vec<u8>) -> bool {
		self.0.blocking_send(Message::binary(data)).is_ok()
	}
}

async fn serve_websocket(server: &WebServer, stream: TcpStream, peer: SocketAddr) {
	let Some(hub) = server.hub.upgrade() else { return };
	let mut config = WebSocketConfig::default();
	config.max_message_size = Some(4 << 20);
	config.max_frame_size = Some(4 << 20);
	let ws = WebSocketStream::from_raw_socket(stream, Role::Server, Some(config)).await;
	let (mut sink, mut incoming) = ws.split();
	let (tx, mut rx) = tokio::sync::mpsc::channel::<Message>(64);
	let id = hub.connect(&format!("web {peer}"), Box::new(WsSink(tx.clone())), false);
	// Pings go through a weak sender, so that when the hub drops the client (and with it the sink's sender), the writer
	// sees the end of its messages and closes the socket.
	let ping_tx = tx.downgrade();
	drop(tx);
	let mut writer = crate::rt::spawn(async move {
		while let Some(m) = rx.recv().await {
			if sink.send(m).await.is_err() {
				return;
			}
		}
		let _ = sink.close().await;
	});
	let mut ping = tokio::time::interval(WS_PING_INTERVAL);
	ping.tick().await;
	let mut last_heard = Instant::now();
	loop {
		tokio::select! {
			m = incoming.next() => match m {
				Some(Ok(Message::Text(t))) => {
					last_heard = Instant::now();
					if !hub.receive(&id, t.to_string()) {
						break;
					}
				}
				Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
				Some(Ok(_)) => last_heard = Instant::now(),
			},
			_ = ping.tick() => {
				if last_heard.elapsed() > WS_PING_INTERVAL * 3 {
					break;
				}
				if let Some(tx) = ping_tx.upgrade() {
					let _ = tx.try_send(Message::Ping(Vec::new().into()));
				}
			}
			// The hub dropped the client (it could not keep up), or the socket failed.
			_ = &mut writer => break,
		}
	}
	hub.disconnect(&id);
	writer.abort();
}

#[cfg(test)]
mod tests {
	use super::*;

	fn s(v: &[&str]) -> Vec<String> {
		v.iter().map(|x| x.to_string()).collect()
	}

	#[test]
	fn normalizes_and_resolves_interface_entries() {
		assert_eq!(normalize(&[]), s(&["loopback"]));
		assert_eq!(normalize(&s(&[" LoopBack ", "ANY", "any", ""])), s(&["loopback", "any"]));
		let nic = NetInterface {
			id: "{ABC}".into(),
			name: "Ethernet".into(),
			description: String::new(),
			is_up: true,
			is_loopback: false,
			addresses: vec!["fe80::1".parse().unwrap(), "2001:db8::5".parse().unwrap(), "10.0.0.5".parse().unwrap()],
		};
		let nics = [nic];
		let a = resolve_addresses(&s(&["nic:{abc}", "192.168.1.9", "[::1]", "nonsense", "nic:{missing}"]), &nics);
		// IPv4 first; no link-local; brackets allowed; unknown entries skipped.
		assert_eq!(a, ["10.0.0.5", "192.168.1.9", "2001:db8::5", "::1"].map(|x| x.parse::<IpAddr>().unwrap()));
		assert_eq!(resolve_addresses(&s(&["loopback", "any"]), &nics), ["0.0.0.0", "::"].map(|x| x.parse::<IpAddr>().unwrap()));
		assert_eq!(describe(&s(&["loopback"])), "This computer only");
		assert_eq!(describe(&s(&["loopback", "nic:x"])), "This computer and 1 network interface");
		assert_eq!(describe(&s(&["nic:x", "1.2.3.4"])), "2 network interfaces");
	}

	fn upgrade(host: &str, origin: Option<&str>) -> Request {
		let mut headers = vec![
			("Host".to_string(), host.to_string()),
			("Upgrade".into(), "websocket".into()),
			("Connection".into(), "keep-alive, Upgrade".into()),
			("Sec-WebSocket-Version".into(), "13".into()),
			("Sec-WebSocket-Key".into(), "dGhlIHNhbXBsZSBub25jZQ==".into()),
		];
		if let Some(o) = origin {
			headers.push(("Origin".into(), o.into()));
		}
		Request { method: "GET".into(), path: "/ws".into(), http10: false, headers }
	}

	#[test]
	fn refuses_foreign_pages_and_dns_rebinding() {
		let lo: SocketAddr = "127.0.0.1:8010".parse().unwrap();
		let lan: SocketAddr = "10.0.0.5:8010".parse().unwrap();
		assert!(check_websocket(&upgrade("localhost:8010", Some("http://localhost:8010")), &lo).is_ok());
		assert!(check_websocket(&upgrade("[::1]:8010", Some("http://[::1]:8010")), &lo).is_ok());
		assert!(check_websocket(&upgrade("127.0.0.1:8010", None), &lo).is_ok());
		// Another site's page.
		assert!(check_websocket(&upgrade("localhost:8010", Some("https://evil.example")), &lo).is_err());
		// A site whose name points at 127.0.0.1.
		assert!(check_websocket(&upgrade("evil.example:8010", Some("http://evil.example:8010")), &lo).is_err());
		// On a network address, any name the user reaches it by.
		assert!(check_websocket(&upgrade("mypc.lan:8010", Some("http://mypc.lan:8010")), &lan).is_ok());
		assert!(check_websocket(&upgrade("mypc.lan:8010", Some("http://evil.example")), &lan).is_err());
	}

	#[test]
	fn picks_an_address_this_computer_can_open() {
		let a = |v: &[&str]| v.iter().map(|x| x.parse::<SocketAddr>().unwrap()).collect::<Vec<_>>();
		assert_eq!(local_url(&a(&[])), None);
		assert_eq!(local_url(&a(&["10.0.0.5:8010", "[::1]:8010"])).as_deref(), Some("http://localhost:8010/"));
		assert_eq!(local_url(&a(&["0.0.0.0:8010"])).as_deref(), Some("http://localhost:8010/"));
		assert_eq!(local_url(&a(&["[2001:db8::5]:8010", "10.0.0.5:8010"])).as_deref(), Some("http://10.0.0.5:8010/"));
		assert_eq!(local_url(&a(&["[2001:db8::5]:8010"])).as_deref(), Some("http://[2001:db8::5]:8010/"));
	}

	#[test]
	fn reads_accepted_encodings() {
		assert_eq!(accepted_encodings("gzip, deflate, br;q=0.9"), ["gzip", "deflate", "br"]);
		assert_eq!(accepted_encodings("GZIP;q=1.0, br; q=0"), ["gzip"]);
		assert!(accepted_encodings("").is_empty());
	}

	#[test]
	fn sends_embedded_files_in_every_encoding() {
		let files = WebFiles { disk: None };
		assert!(files.get("nothing.js", |_| true).is_none());
		// (Nothing is embedded when the browser interface has not been built.)
		for f in embedded::WEB_FILES {
			let plain = files.get(f.path, |_| false).unwrap();
			let gz = files.get(f.path, |e| e == "gzip").unwrap();
			let br = files.get(f.path, |_| true).unwrap();
			assert_eq!((plain.encoding, gz.encoding, br.encoding), (None, Some("gzip"), Some("br")));
			let mut unzipped = Vec::new();
			io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz.data[..]), &mut unzipped).unwrap();
			assert!(unzipped == *plain.data, "{}", f.path);
			assert_ne!(content_type(f.path), "application/octet-stream", "{}", f.path);
		}
	}
}
