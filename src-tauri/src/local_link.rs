//! The local link between the PingTracer that monitors a data folder (the one holding its lock: a window, the background
//! service, or `--service` in a terminal) and the other PingTracer windows using that data folder on the same computer: a
//! named pipe on Windows, a Unix socket in the data folder elsewhere.
//!
//! A window that finds another PingTracer monitoring its data folder does not monitor by itself; it connects through this
//! link and passes its page's messages along, so the page works exactly as when the window monitors by itself.  A client of the link is a
//! local client of the hub (like the window's own page), so it may also change where the web interface listens, which a
//! browser may not.
//!
//! Only this computer can connect: the pipe refuses remote clients, and it (or the socket) may be used only by people
//! signed in to this computer (Windows) or by the data folder's owner (elsewhere).
//!
//! Messages in both directions are frames: `[kind u8][length u32, little-endian][payload]`.  Kind 1 is JSON text, kind 2
//! a binary frame (see frames.rs); the window sends only JSON.

use crate::client::ClientSink;
use crate::hub::Hub;
use crate::logger;
use std::collections::HashMap;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tauri::async_runtime::JoinHandle;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const KIND_JSON: u8 = 1;
pub const KIND_BINARY: u8 = 2;
const MAX_FRAME: usize = 64 << 20;

/// The pipe's or socket's name for a data folder.  On Windows, a hash of the folder, so that services and headless
/// instances for different data folders do not collide.
pub fn endpoint_name(data_folder: &Path) -> String {
	#[cfg(windows)]
	{
		let folder = data_folder.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
		let mut h: u64 = 0xcbf29ce484222325;
		for b in folder.as_bytes() {
			h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
		}
		format!(r"\\.\pipe\PingTracer-{h:016x}")
	}
	#[cfg(not(windows))]
	{
		data_folder.join("PingTracer.sock").to_string_lossy().into_owned()
	}
}

pub async fn write_frame<W: AsyncWrite + Unpin>(w: &mut W, kind: u8, payload: &[u8]) -> io::Result<()> {
	let mut head = [0u8; 5];
	head[0] = kind;
	head[1..].copy_from_slice(&(payload.len() as u32).to_le_bytes());
	w.write_all(&head).await?;
	w.write_all(payload).await?;
	w.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> io::Result<(u8, Vec<u8>)> {
	let mut head = [0u8; 5];
	r.read_exact(&mut head).await?;
	let len = u32::from_le_bytes([head[1], head[2], head[3], head[4]]) as usize;
	if len > MAX_FRAME {
		return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
	}
	let mut payload = vec![0u8; len];
	r.read_exact(&mut payload).await?;
	Ok((head[0], payload))
}

// ----- The server (in the PingTracer that monitors) -----

/// Sends a hub client's messages over the link.  `blocking_send` makes the client's sender thread wait while the window
/// reads slowly, so messages pile up in the client's queue, which batches live results and has a limit.
struct FrameSink(tokio::sync::mpsc::Sender<(u8, Vec<u8>)>);

impl ClientSink for FrameSink {
	fn send_json(&self, json: String) -> bool {
		self.0.blocking_send((KIND_JSON, json.into_bytes())).is_ok()
	}
	fn send_binary(&self, data: Vec<u8>) -> bool {
		self.0.blocking_send((KIND_BINARY, data)).is_ok()
	}
}

pub struct LocalServer {
	accept_task: JoinHandle<()>,
	connections: Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>>,
}

impl LocalServer {
	/// Starts accepting connections for the hub's data folder.
	pub fn start(hub: &Arc<Hub>, data_folder: &Path) -> io::Result<LocalServer> {
		let name = endpoint_name(data_folder);
		let connections: Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>> = Arc::new(Mutex::new(HashMap::new()));
		let accept_task = platform::start(Arc::clone(hub), name, data_folder, Arc::clone(&connections))?;
		Ok(LocalServer { accept_task, connections })
	}

	pub fn stop(&self) {
		self.accept_task.abort();
		for (_, c) in self.connections.lock().unwrap().drain() {
			c.abort();
		}
	}
}

static NEXT_CONNECTION: AtomicU64 = AtomicU64::new(1);

/// Serves one window: its messages go to the hub, the hub's go back.
fn spawn_connection<S>(hub: Arc<Hub>, stream: S, connections: &Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>>)
where
	S: AsyncRead + AsyncWrite + Send + 'static,
{
	let n = NEXT_CONNECTION.fetch_add(1, Ordering::Relaxed);
	let conns = Arc::clone(connections);
	let task = tauri::async_runtime::spawn(async move {
		let (mut r, mut w) = tokio::io::split(stream);
		let (tx, mut rx) = tokio::sync::mpsc::channel::<(u8, Vec<u8>)>(64);
		let id = hub.connect(&format!("local {n}"), Box::new(FrameSink(tx)), true);
		let mut writer = tauri::async_runtime::spawn(async move {
			while let Some((kind, payload)) = rx.recv().await {
				if write_frame(&mut w, kind, &payload).await.is_err() {
					return;
				}
			}
		});
		loop {
			tokio::select! {
				f = read_frame(&mut r) => match f {
					Ok((KIND_JSON, p)) => {
						if !hub.receive(&id, String::from_utf8_lossy(&p).into_owned()) {
							break;
						}
					}
					Ok(_) => {}
					Err(_) => break,
				},
				// The hub dropped the client, or writing failed.
				_ = &mut writer => break,
			}
		}
		hub.disconnect(&id);
		writer.abort();
		conns.lock().unwrap().remove(&n);
	});
	connections.lock().unwrap().insert(n, task.inner().abort_handle());
}

#[cfg(windows)]
mod platform {
	use super::*;
	use tokio::net::windows::named_pipe::ServerOptions;
	use windows_sys::Win32::Foundation::LocalFree;
	use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
	use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;

	/// Full control for SYSTEM, administrators and the pipe's owner; read and write for people signed in to this computer
	/// (the interactive group).  Network logons get nothing.
	const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GA;;;OW)(A;;GRGW;;;IU)";

	/// A security descriptor made from SDDL, freed when dropped.
	struct SecurityDescriptor(*mut core::ffi::c_void);
	// SAFETY: the descriptor is plain memory that nothing else refers to.
	unsafe impl Send for SecurityDescriptor {}
	unsafe impl Sync for SecurityDescriptor {}
	impl Drop for SecurityDescriptor {
		fn drop(&mut self) {
			// SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW with LocalAlloc.
			unsafe { LocalFree(self.0) };
		}
	}

	fn security_descriptor() -> io::Result<SecurityDescriptor> {
		let sddl: Vec<u16> = PIPE_SDDL.encode_utf16().chain(std::iter::once(0)).collect();
		let mut sd: *mut core::ffi::c_void = std::ptr::null_mut();
		// SAFETY: a zero-terminated string; the function allocates the descriptor.
		let ok = unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) };
		if ok == 0 {
			return Err(io::Error::last_os_error());
		}
		Ok(SecurityDescriptor(sd))
	}

	fn create(name: &str, sd: &SecurityDescriptor, first: bool) -> io::Result<tokio::net::windows::named_pipe::NamedPipeServer> {
		let mut sa = SECURITY_ATTRIBUTES { nLength: size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd.0, bInheritHandle: 0 };
		// SAFETY: the security attributes are valid for the call.
		unsafe {
			ServerOptions::new()
				// Fails if another process already has a pipe of this name, so no other program can pose as PingTracer.
				.first_pipe_instance(first)
				.reject_remote_clients(true)
				.create_with_security_attributes_raw(name, &mut sa as *mut SECURITY_ATTRIBUTES as *mut core::ffi::c_void)
		}
	}

	pub fn start(
		hub: Arc<Hub>,
		name: String,
		_data_folder: &Path,
		connections: Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>>,
	) -> io::Result<JoinHandle<()>> {
		let sd = security_descriptor()?;
		Ok(tauri::async_runtime::spawn(async move {
			// The PingTracer that monitored before this one may still be closing its pipe for a moment after it released the
			// data folder.
			let started = std::time::Instant::now();
			let mut said = false;
			let mut server = loop {
				match create(&name, &sd, true) {
					Ok(s) => break s,
					Err(e) => {
						if !said && started.elapsed() > std::time::Duration::from_secs(3) {
							logger::debug("Unable to accept PingTracer windows yet", e);
							said = true;
						}
						tokio::time::sleep(std::time::Duration::from_millis(100)).await;
					}
				}
			};
			logger::info(format!("Accepting PingTracer windows on {name}"));
			loop {
				if let Err(e) = server.connect().await {
					logger::debug("Local link", e);
				}
				// The next client connects to a new instance of the pipe.
				let next = loop {
					match create(&name, &sd, false) {
						Ok(s) => break s,
						Err(e) => {
							logger::debug("Local link: unable to create the pipe", e);
							tokio::time::sleep(std::time::Duration::from_secs(1)).await;
						}
					}
				};
				let connected = std::mem::replace(&mut server, next);
				spawn_connection(Arc::clone(&hub), connected, &connections);
			}
		}))
	}

	pub async fn connect(name: &str) -> io::Result<tokio::net::windows::named_pipe::NamedPipeClient> {
		use tokio::net::windows::named_pipe::ClientOptions;
		const ERROR_PIPE_BUSY: i32 = 231;
		let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
		loop {
			match ClientOptions::new().open(name) {
				Ok(c) => return Ok(c),
				// Every instance is connecting to another window at this moment.
				Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) && std::time::Instant::now() < deadline => {
					tokio::time::sleep(std::time::Duration::from_millis(50)).await;
				}
				Err(e) => return Err(e),
			}
		}
	}
}

#[cfg(unix)]
mod platform {
	use super::*;
	use std::os::unix::fs::PermissionsExt;

	pub fn start(
		hub: Arc<Hub>,
		name: String,
		data_folder: &Path,
		connections: Arc<Mutex<HashMap<u64, tokio::task::AbortHandle>>>,
	) -> io::Result<JoinHandle<()>> {
		// Left behind by a process that crashed (this process holds the data folder's lock, so no other one is using it).
		let _ = std::fs::remove_file(&name);
		let listener = tauri::async_runtime::block_on(async { tokio::net::UnixListener::bind(&name) })?;
		// Only the data folder's owner may connect (a service running as root uses a user's data folder).
		std::fs::set_permissions(&name, std::fs::Permissions::from_mode(0o600))?;
		if let Ok(meta) = std::fs::metadata(data_folder) {
			use std::os::unix::fs::MetadataExt;
			let _ = std::os::unix::fs::chown(&name, Some(meta.uid()), Some(meta.gid()));
		}
		logger::info(format!("Accepting PingTracer windows on {name}"));
		Ok(tauri::async_runtime::spawn(async move {
			loop {
				match listener.accept().await {
					Ok((stream, _)) => spawn_connection(Arc::clone(&hub), stream, &connections),
					Err(e) => {
						logger::debug("Local link", e);
						tokio::time::sleep(std::time::Duration::from_millis(500)).await;
					}
				}
			}
		}))
	}

	pub async fn connect(name: &str) -> io::Result<tokio::net::UnixStream> {
		tokio::net::UnixStream::connect(name).await
	}
}

// ----- The client (in a window) -----

/// Connects to the PingTracer that monitors a data folder.
pub async fn connect(data_folder: &Path) -> io::Result<impl AsyncRead + AsyncWrite + Send + 'static> {
	platform::connect(&endpoint_name(data_folder)).await
}

/// True if another PingTracer monitors this data folder and answers.
pub fn is_served(data_folder: &Path) -> bool {
	tauri::async_runtime::block_on(async { connect(data_folder).await.is_ok() })
}

/// Sends one message over a new connection, then closes it, waiting up to 2 seconds.  For a window that is closing.
pub fn send_once(data_folder: &Path, json: String) {
	tauri::async_runtime::block_on(async {
		let _ = tokio::time::timeout(std::time::Duration::from_secs(2), async {
			let mut c = connect(data_folder).await?;
			write_frame(&mut c, KIND_JSON, json.as_bytes()).await?;
			// Wait for the hub's greeting, so the message has been read before the connection closes.
			read_frame(&mut c).await?;
			io::Result::Ok(())
		})
		.await;
	});
}
