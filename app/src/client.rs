//! One connected user interface.  All outbound messages go through a queue drained by a dedicated sender thread, so
//! producers (ping callbacks, which run while holding a session's lock) never wait for the user interface.  Consecutive live
//! ping results are coalesced into a single binary frame.
//!
//! The transport is a [`ClientSink`]: the window's in-process connection (gui/conn.rs), a WebSocket (web_server.rs) or the local link to the background
//! service (local_link.rs).

use crate::frames::{FrameWriter, LIVE_BATCH, LiveItem};
use crate::logger;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

/// A client that falls this far behind is disconnected rather than allowed to consume unbounded memory.
const MAX_QUEUED_ITEMS: usize = 200_000;
const MAX_LIVE_ITEMS_PER_FRAME: u16 = 4096;

/// Where a client's messages go.  Each method returns false once the client is gone.
pub trait ClientSink: Send + Sync + 'static {
	fn send_json(&self, json: String) -> bool;
	fn send_binary(&self, data: Vec<u8>) -> bool;
}

enum OutItem {
	Json(String),
	Binary(Vec<u8>),
	Live(LiveItem),
}

pub struct ClientConnection {
	pub id: String,
	/// What the client runs in (a window, or a browser page), so that one that reconnects replaces its previous connection.
	pub owner: String,
	/// A client on this computer that PingTracer trusts: the application's own window (in process, or over the local
	/// link to the service).  Only these may change where the web interface listens; a browser may not.
	pub local: bool,
	/// The client asked to be told of pings as they are sent (live items of kinds 2 and 3, see [`LiveItem`]).  The browser
	/// interface does not: it would take them for results.
	pub wants_sent: AtomicBool,
	queue: Mutex<VecDeque<OutItem>>,
	signal: Condvar,
	closed: AtomicBool,
	/// Messages from the client, handled one at a time in order (see the hub).  None once closed.
	pub inbound: Mutex<Option<tokio::sync::mpsc::UnboundedSender<String>>>,
}

impl ClientConnection {
	pub fn new(id: String, owner: String, local: bool, sink: Box<dyn ClientSink>, inbound: tokio::sync::mpsc::UnboundedSender<String>) -> Arc<ClientConnection> {
		let c = Arc::new(ClientConnection {
			id,
			owner,
			local,
			wants_sent: AtomicBool::new(false),
			queue: Mutex::new(VecDeque::new()),
			signal: Condvar::new(),
			closed: AtomicBool::new(false),
			inbound: Mutex::new(Some(inbound)),
		});
		let me = Arc::clone(&c);
		std::thread::Builder::new()
			.name(format!("client sender {}", c.id))
			.spawn(move || me.send_loop(sink))
			.expect("failed to start a thread");
		c
	}

	pub fn is_closed(&self) -> bool {
		self.closed.load(Ordering::Relaxed)
	}

	pub fn enqueue_json(&self, json: impl Into<String>) {
		self.enqueue(OutItem::Json(json.into()));
	}

	pub fn enqueue_binary(&self, data: Vec<u8>) {
		self.enqueue(OutItem::Binary(data));
	}

	pub fn enqueue_live(&self, item: LiveItem) {
		self.enqueue(OutItem::Live(item));
	}

	fn enqueue(&self, item: OutItem) {
		if self.is_closed() {
			return;
		}
		let mut q = self.queue.lock().unwrap();
		if q.len() >= MAX_QUEUED_ITEMS {
			drop(q);
			logger::info(format!("Client {} is not keeping up; disconnecting it.", self.id));
			self.close();
			return;
		}
		q.push_back(item);
		drop(q);
		self.signal.notify_one();
	}

	fn send_loop(&self, sink: Box<dyn ClientSink>) {
		let mut batch: VecDeque<OutItem> = VecDeque::new();
		let mut live: Option<FrameWriter> = None;
		let mut live_count: u16 = 0;
		while !self.is_closed() {
			{
				let mut q = self.queue.lock().unwrap();
				if q.is_empty() {
					q = self.signal.wait_timeout(q, Duration::from_secs(1)).unwrap().0;
				}
				// Take everything queued at once, so producers are blocked only for a moment.
				std::mem::swap(&mut *q, &mut batch);
			}
			let mut ok = true;
			for item in batch.drain(..) {
				if !ok || self.is_closed() {
					break;
				}
				match item {
					OutItem::Live(li) => {
						let w = live.get_or_insert_with(|| {
							let mut w = FrameWriter::with_capacity(16 + 16 * 64);
							w.u8(LIVE_BATCH);
							w.u16(0);
							live_count = 0;
							w
						});
						w.live_item(&li);
						live_count += 1;
						if live_count >= MAX_LIVE_ITEMS_PER_FRAME {
							ok = flush_live(&*sink, &mut live, &mut live_count);
						}
					}
					other => {
						// Preserve ordering: send any accumulated live items before a different message.
						ok = flush_live(&*sink, &mut live, &mut live_count)
							&& match other {
								OutItem::Json(j) => sink.send_json(j),
								OutItem::Binary(b) => sink.send_binary(b),
								OutItem::Live(_) => unreachable!(),
							};
					}
				}
			}
			if ok {
				ok = flush_live(&*sink, &mut live, &mut live_count);
			}
			if !ok {
				self.close();
			}
		}
	}

	pub fn close(&self) {
		if self.closed.swap(true, Ordering::Relaxed) {
			return;
		}
		self.inbound.lock().unwrap().take();
		self.queue.lock().unwrap().clear();
		self.signal.notify_one();
	}
}

fn flush_live(sink: &dyn ClientSink, live: &mut Option<FrameWriter>, count: &mut u16) -> bool {
	let Some(mut w) = live.take() else { return true };
	if *count == 0 {
		return true;
	}
	w.patch_u16(1, *count);
	*count = 0;
	sink.send_binary(w.0)
}
