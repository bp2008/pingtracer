//! The window's connection to the hub: the same JSON and binary messages a browser exchanges over the WebSocket (see
//! hub.rs and frames.rs), whether the hub is in this process or in another PingTracer (see host.rs).
//!
//! Messages arrive on other threads and wait in the [`Inbox`] until the next frame takes them; arriving wakes the window.
//! The [`Connection`] lives on the window's thread: it connects again when the connection is lost, keeps an estimate of
//! the server's clock, and subscribes to the channels (a configuration's sessions, or a history file's) that the views
//! drawn in the last frame asked for.

use crate::host::{Host, lock};
use eframe::egui;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use web_time::Instant;

/// Carries the window's messages to the hub.
pub trait Transport: Send + Sync {
	/// False once the connection is gone.
	fn send(&self, message: String) -> bool;
	fn close(&self);
}

/// Something that arrived for the window.  The number is the connection it belongs to: messages of an earlier
/// connection are ignored.
pub enum Inbound {
	Connected(u64, Arc<dyn Transport>),
	ConnectFailed(u64, String),
	Json(u64, String),
	Binary(u64, Vec<u8>),
	Lost(u64),
}

/// Live results are drawn at most this long after they arrive: results that arrive meanwhile share the repaint (egui
/// keeps the earliest repaint asked for), so a trace of many hops costs a few repaints a second, not one per reply.
const LIVE_REPAINT: Duration = Duration::from_millis(150);

/// Messages waiting for the window's next frame.
pub struct Inbox {
	queue: Mutex<Vec<Inbound>>,
	ctx: egui::Context,
}

impl Inbox {
	pub fn new(ctx: egui::Context) -> Arc<Inbox> {
		Arc::new(Inbox { queue: Mutex::new(Vec::new()), ctx })
	}

	/// Always true (the window takes what it gets); the hub's client sender stops when its connection is closed.
	pub fn push(&self, m: Inbound) -> bool {
		let live = matches!(&m, Inbound::Binary(_, b) if b.first() == Some(&crate::shared::LIVE_BATCH));
		lock(&self.queue).push(m);
		if live { self.ctx.request_repaint_after(LIVE_REPAINT) } else { self.ctx.request_repaint() }
		true
	}

	fn take(&self) -> Vec<Inbound> {
		std::mem::take(&mut *lock(&self.queue))
	}
}

/// What the rest of the window hears from the connection.
pub enum Event {
	Connected,
	/// The connection was lost; everything the server sent is out of date.
	Disconnected,
	Json(Value),
	Binary(Vec<u8>),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
	Connecting,
	Connected,
	/// Waiting to try again.
	Waiting(Instant),
}

/// The milliseconds since 1970 on this computer's clock.
pub fn local_now_ms() -> f64 {
	web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// A subscription the views want: the frame that last asked for it, and since when nothing has.
struct Sub {
	frame: u64,
	unwanted_since: Option<Instant>,
}

/// A channel nobody shows is unsubscribed after this long (so that switching views back and forth does not reload).
const UNSUBSCRIBE_DELAY: Duration = Duration::from_secs(1);
/// Clock samples: a burst at first, then one every so often; the one with the fastest round trip wins.
const SYNC_BURST: usize = 5;
const SYNC_BURST_INTERVAL: Duration = Duration::from_millis(250);
const SYNC_INTERVAL: Duration = Duration::from_secs(30);
const SYNC_KEEP: usize = 12;

pub struct Connection {
	host: Arc<Host>,
	inbox: Arc<Inbox>,
	epoch: u64,
	transport: Option<Arc<dyn Transport>>,
	pub state: State,
	retry_delay: Duration,
	/// Why the last attempt to connect failed.
	pub last_error: Option<String>,
	/// The server's clock minus this computer's, in milliseconds.
	offset: f64,
	/// Clock samples (round trip, offset), newest last.
	samples: Vec<(f64, f64)>,
	next_sync: Option<Instant>,
	syncs_sent: usize,
	subs: HashMap<String, Sub>,
	/// Channels whose data the window must forget: see [`Connection::end_frame`].
	dropped: Vec<String>,
	frame: u64,
}

impl Connection {
	pub fn new(host: Arc<Host>, ctx: egui::Context) -> Connection {
		let inbox = Inbox::new(ctx);
		let epoch = host.connect(Arc::clone(&inbox));
		Connection {
			host,
			inbox,
			epoch,
			transport: None,
			state: State::Connecting,
			retry_delay: Duration::from_millis(500),
			last_error: None,
			offset: 0.0,
			samples: Vec::new(),
			next_sync: None,
			syncs_sent: 0,
			subs: HashMap::new(),
			dropped: Vec::new(),
			frame: 0,
		}
	}

	pub fn is_connected(&self) -> bool {
		self.state == State::Connected
	}

	/// The server's time now, in milliseconds since 1970.
	pub fn server_now(&self) -> f64 {
		local_now_ms() + self.offset
	}

	/// Sends an action; false if not connected (it is not sent later).
	pub fn send(&self, msg: Value) -> bool {
		match &self.transport {
			Some(t) if self.state == State::Connected => t.send(msg.to_string()),
			_ => false,
		}
	}

	/// Asks for a channel's sessions to keep arriving; call every frame while it is shown.
	pub fn want(&mut self, channel: &str) {
		match self.subs.get_mut(channel) {
			Some(s) => {
				s.frame = self.frame;
				s.unwanted_since = None;
			}
			None => {
				self.subs.insert(channel.to_string(), Sub { frame: self.frame, unwanted_since: None });
				self.send(json!({ "action": "subscribe", "channel": channel, "sent": true }));
				// The server sends the channel's sessions again.  Anything left of an earlier subscription (messages that
				// were on their way when it ended) is dropped before they arrive.
				self.dropped.push(channel.to_string());
			}
		}
	}

	/// Takes what has arrived, and connects again if it is time.  Call at the start of each frame.
	pub fn begin_frame(&mut self, ctx: &egui::Context) -> Vec<Event> {
		self.frame += 1;
		let mut events = Vec::new();
		for m in self.inbox.take() {
			match m {
				Inbound::Connected(e, t) if e == self.epoch => {
					self.transport = Some(t);
					self.state = State::Connected;
					self.retry_delay = Duration::from_millis(500);
					self.last_error = None;
					self.samples.clear();
					self.syncs_sent = 0;
					self.next_sync = Some(Instant::now());
					for channel in self.subs.keys() {
						if let Some(t) = &self.transport {
							t.send(json!({ "action": "subscribe", "channel": channel, "sent": true }).to_string());
						}
					}
					events.push(Event::Connected);
				}
				Inbound::ConnectFailed(e, error) if e == self.epoch => {
					self.last_error = Some(error);
					self.wait_and_retry(ctx);
				}
				Inbound::Lost(e) if e == self.epoch => {
					self.transport = None;
					self.wait_and_retry(ctx);
					events.push(Event::Disconnected);
				}
				Inbound::Json(e, text) if e == self.epoch => {
					let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
					match v.get("type").and_then(Value::as_str) {
						Some("time") => self.on_time(&v),
						Some("hello") => {
							if self.samples.is_empty() {
								if let Some(s) = v.get("serverTime").and_then(Value::as_f64) {
									self.offset = s - local_now_ms();
								}
							}
							events.push(Event::Json(v));
						}
						Some("connectionLost") => {
							self.transport = None;
							self.wait_and_retry(ctx);
							events.push(Event::Disconnected);
						}
						_ => events.push(Event::Json(v)),
					}
				}
				Inbound::Binary(e, data) if e == self.epoch => events.push(Event::Binary(data)),
				_ => {}
			}
		}
		if let State::Waiting(at) = self.state {
			let now = Instant::now();
			if now >= at {
				self.state = State::Connecting;
				self.epoch = self.host.connect(Arc::clone(&self.inbox));
			} else {
				ctx.request_repaint_after(at - now);
			}
		}
		if self.state == State::Connected {
			if let Some(at) = self.next_sync {
				let now = Instant::now();
				if now >= at {
					self.send(json!({ "action": "time", "c": local_now_ms() }));
					self.syncs_sent += 1;
					let wait = if self.syncs_sent < SYNC_BURST { SYNC_BURST_INTERVAL } else { SYNC_INTERVAL };
					self.next_sync = Some(now + wait);
					ctx.request_repaint_after(wait);
				} else {
					ctx.request_repaint_after(at - now);
				}
			}
		}
		events
	}

	/// Unsubscribes from the channels no view has asked for since [`UNSUBSCRIBE_DELAY`].  Call at the end of each frame.
	///
	/// Returns the channels whose sessions the window must drop: those unsubscribed, and those subscribed this frame.
	/// Without a subscription nothing about a channel arrives (live results, a session's end, the server unloading the
	/// data and loading it again later with new session ids), so data kept from before would have gaps, or show a session
	/// twice.  The server sends everything again when the channel is subscribed again.
	pub fn end_frame(&mut self, ctx: &egui::Context) -> Vec<String> {
		let now = Instant::now();
		let frame = self.frame;
		let mut gone = Vec::new();
		for (channel, s) in &mut self.subs {
			if s.frame == frame {
				continue;
			}
			let since = *s.unwanted_since.get_or_insert(now);
			if now - since >= UNSUBSCRIBE_DELAY {
				gone.push(channel.clone());
			} else {
				ctx.request_repaint_after(UNSUBSCRIBE_DELAY - (now - since));
			}
		}
		for channel in gone {
			self.subs.remove(&channel);
			self.send(json!({ "action": "unsubscribe", "channel": channel }));
			self.dropped.push(channel);
		}
		std::mem::take(&mut self.dropped)
	}

	fn wait_and_retry(&mut self, ctx: &egui::Context) {
		self.state = State::Waiting(Instant::now() + self.retry_delay);
		ctx.request_repaint_after(self.retry_delay);
		self.retry_delay = (self.retry_delay.mul_f64(1.6)).min(Duration::from_millis(2000));
	}

	fn on_time(&mut self, v: &Value) {
		let (Some(c), Some(s)) = (v.get("c").and_then(Value::as_f64), v.get("s").and_then(Value::as_f64)) else { return };
		let now = local_now_ms();
		let rtt = (now - c).max(0.0);
		self.samples.push((rtt, s - (c + rtt / 2.0)));
		if self.samples.len() > SYNC_KEEP {
			self.samples.remove(0);
		}
		if let Some(best) = self.samples.iter().min_by(|a, b| a.0.total_cmp(&b.0)) {
			self.offset = best.1;
		}
	}
}

impl Drop for Connection {
	fn drop(&mut self) {
		self.host.disconnect();
	}
}
