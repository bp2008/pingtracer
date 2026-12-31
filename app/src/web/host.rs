//! What the window needs from the page it is in, in place of the program's host.rs: the connection to the PingTracer that
//! served the page (its WebSocket, `/ws`).

use crate::gui::conn::{Inbound, Inbox, Transport};
use crate::shared::WindowState;
use crate::window_args::WindowOptions;
use send_wrapper::SendWrapper;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use wasm_bindgen::prelude::*;
use web_sys::{BinaryType, MessageEvent, WebSocket};

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
	m.lock().unwrap_or_else(|e| e.into_inner())
}

pub struct Host {
	/// The page's current connection: its number (messages of earlier ones are ignored) and how to close it.
	current: Mutex<Option<Arc<Socket>>>,
	next_epoch: AtomicU64,
	/// A page has none of the program's arguments (see window_args.rs), nor a window before it to restore.
	pub options: WindowOptions,
	pub restore: Option<WindowState>,
	pub is_reopened: bool,
}

/// A WebSocket and the functions it calls, all of which end with it.  (There is only one thread; `SendWrapper` says so to
/// the code shared with the program.)
struct Socket(SendWrapper<SocketParts>);

struct SocketParts {
	ws: WebSocket,
	_on_open: Closure<dyn FnMut()>,
	_on_message: Closure<dyn FnMut(MessageEvent)>,
	_on_close: Closure<dyn FnMut()>,
}

impl Transport for Socket {
	fn send(&self, message: String) -> bool {
		self.0.ws.ready_state() == WebSocket::OPEN && self.0.ws.send_with_str(&message).is_ok()
	}

	fn close(&self) {
		let ws = &self.0.ws;
		ws.set_onopen(None);
		ws.set_onmessage(None);
		ws.set_onclose(None);
		let _ = ws.close();
	}
}

impl Host {
	pub fn new() -> Arc<Host> {
		Arc::new(Host { current: Mutex::new(None), next_epoch: AtomicU64::new(1), options: WindowOptions::default(), restore: None, is_reopened: false })
	}

	/// The preferences are in localStorage, not in a folder.
	pub fn folder(&self) -> &'static Path {
		Path::new("")
	}

	pub fn is_client(&self) -> bool {
		true
	}

	/// Connects (again): the result arrives in the inbox as [`Inbound::Connected`] or [`Inbound::ConnectFailed`], then the
	/// messages.  Ends the previous connection.
	pub fn connect(self: &Arc<Self>, inbox: Arc<Inbox>) -> u64 {
		self.disconnect();
		let epoch = self.next_epoch.fetch_add(1, Ordering::Relaxed);
		match self.open(epoch, &inbox) {
			Ok(s) => *lock(&self.current) = Some(Arc::new(s)),
			Err(e) => {
				inbox.push(Inbound::ConnectFailed(epoch, format!("{e:?}")));
			}
		}
		epoch
	}

	fn open(self: &Arc<Self>, epoch: u64, inbox: &Arc<Inbox>) -> Result<Socket, JsValue> {
		let location = web_sys::window().ok_or("no window")?.location();
		let scheme = if location.protocol()? == "https:" { "wss" } else { "ws" };
		let ws = WebSocket::new(&format!("{scheme}://{}/ws", location.host()?))?;
		ws.set_binary_type(BinaryType::Arraybuffer);
		let opened = std::rc::Rc::new(std::cell::Cell::new(false));
		let on_open = {
			let (host, inbox, opened) = (Arc::downgrade(self), Arc::clone(inbox), opened.clone());
			Closure::<dyn FnMut()>::new(move || {
				opened.set(true);
				let Some(host) = host.upgrade() else { return };
				if let Some(s) = lock(&host.current).as_ref() {
					let transport: Arc<dyn Transport> = s.clone();
					inbox.push(Inbound::Connected(epoch, transport));
				}
			})
		};
		let on_message = {
			let inbox = Arc::clone(inbox);
			let mut first = true;
			Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
				let data = e.data();
				if let Some(text) = data.as_string() {
					// The first message is the hub's "hello".
					if std::mem::take(&mut first) {
						super::reload_if_outdated(&text);
					}
					inbox.push(Inbound::Json(epoch, text));
				} else if let Ok(buffer) = data.dyn_into::<js_sys::ArrayBuffer>() {
					inbox.push(Inbound::Binary(epoch, js_sys::Uint8Array::new(&buffer).to_vec()));
				}
			})
		};
		let on_close = {
			let inbox = Arc::clone(inbox);
			Closure::<dyn FnMut()>::new(move || {
				inbox.push(if opened.get() { Inbound::Lost(epoch) } else { Inbound::ConnectFailed(epoch, "PingTracer is not reachable.".into()) });
			})
		};
		ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
		ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
		ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
		Ok(Socket(SendWrapper::new(SocketParts { ws, _on_open: on_open, _on_message: on_message, _on_close: on_close })))
	}

	/// Ends the connection (its last messages are ignored).
	pub fn disconnect(&self) {
		if let Some(s) = lock(&self.current).take() {
			s.close();
		}
	}
}

/// Whether a media query matches, such as `(prefers-reduced-motion: reduce)`.
pub fn media_matches(query: &str) -> bool {
	web_sys::window().and_then(|w| w.match_media(query).ok().flatten()).is_some_and(|m| m.matches())
}

/// Copies text where the page has no clipboard API: true if it did (or tried to).
pub fn copy_without_clipboard(text: &str) -> bool {
	let Some(window) = web_sys::window().filter(|w| !w.is_secure_context()) else { return false };
	let copy = || -> Result<bool, JsValue> {
		let document = window.document().ok_or("no document")?;
		let focused = document.active_element();
		let area: web_sys::HtmlTextAreaElement = document.create_element("textarea")?.dyn_into()?;
		area.set_value(text);
		area.style().set_property("position", "fixed")?;
		area.style().set_property("opacity", "0")?;
		document.body().ok_or("no body")?.append_child(&area)?;
		area.select();
		let done = document.dyn_ref::<web_sys::HtmlDocument>().ok_or("no document")?.exec_command("copy");
		area.remove();
		if let Some(e) = focused.and_then(|e| e.dyn_into::<web_sys::HtmlElement>().ok()) {
			e.focus()?;
		}
		done
	};
	match copy() {
		Ok(true) => {}
		Ok(false) => super::logger::info("The browser did not let the page copy."),
		Err(e) => super::logger::info(format!("The text could not be copied: {e:?}")),
	}
	true
}

// The buttons for these are not shown in a browser: the files are the server's.

pub fn shell_open(_target: &str) -> Result<(), String> {
	Err("A browser cannot open the server's files.".into())
}

pub fn open_log_file(_folder: &str) -> Result<(), String> {
	shell_open("")
}
