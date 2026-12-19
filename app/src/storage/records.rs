//! Ping records and the small types shared by the storage layer.

use std::collections::HashMap;
use std::net::IpAddr;

/// Largest representable round trip time.
pub const MAX_RTT: u16 = 65000;
/// The ping was sent, but later determined to be meaningless for its TTL (e.g. an echo reply from the destination at a TTL
/// beyond the destination's actual hop number).  Excluded from all statistics.
pub const RTT_VOID: u16 = 0xFFFD;
/// The ping was sent and no result is known yet.
pub const RTT_PENDING: u16 = 0xFFFE;
/// The ping timed out or failed.
pub const RTT_LOST: u16 = 0xFFFF;

pub fn clamp_rtt(rtt: i64) -> u16 {
	rtt.clamp(0, MAX_RTT as i64) as u16
}

/// Address id meaning "no address" (e.g. for lost pings).
pub const ADDR_NONE: u16 = 0xFFFF;

/// Storage form of one ping sent to one TTL position: 8 bytes.  The time is relative to the base time of the chunk that
/// holds it.  (`#[derive(Clone, Copy)]` makes it a plain value type, like a C# struct.)
#[derive(Clone, Copy, Default)]
pub struct PingRecord {
	pub offset_ms: u32,
	pub rtt: u16,
	pub addr: u16,
}

/// One ping with its session-relative time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PingSample {
	/// Time the ping was sent, in milliseconds since the session start.
	pub time_ms: i64,
	pub rtt: u16,
	pub addr: u16,
}

impl PingSample {
	pub fn new(time_ms: i64, rtt: u16, addr: u16) -> PingSample {
		PingSample { time_ms, rtt, addr }
	}
	pub fn is_success(&self) -> bool {
		self.rtt <= MAX_RTT
	}
	pub fn is_lost(&self) -> bool {
		self.rtt == RTT_LOST
	}
	/// True if this sample was completed (success or loss) and is not void.
	pub fn is_completed(&self) -> bool {
		self.rtt <= MAX_RTT || self.rtt == RTT_LOST
	}
}

/// Identifies the exact position of a record in a hop series.  Logical chunk indices are stable when old chunks are pruned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecordHandle {
	pub chunk: i64,
	pub slot: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RouteEventKind {
	/// An address replied from a hop where it had not been seen recently.
	HopAddress = 1,
	/// The destination's hop number changed (or was discovered).
	DestinationTtl = 2,
	/// The host name now resolves to a different address, which is pinged from then on.  Ttl is 0 and Value is the new
	/// address's id.
	Target = 3,
	/// The slot was given to another host (or the same host in the other mode).  Ttl is 0; Value is [`HOST_CONFIGURED`]
	/// when the change was made by editing the configuration, else 0.
	Host = 4,
	/// The ping interval in effect changed, or a run began: Value is the interval in milliseconds, or 0 while pinging is
	/// paused.  Ttl is 0.  Tells the graph when each ping was due, so that a long wait after a change of interval is not
	/// mistaken for missing pings.  Always marked initial, so that it is not shown as a route change.
	Interval = 5,
}

/// [`RouteEventKind::Host`]: the change was made by editing the configuration.
pub const HOST_CONFIGURED: u32 = 1;

impl RouteEventKind {
	pub fn from_u8(v: u8) -> Option<RouteEventKind> {
		match v {
			1 => Some(RouteEventKind::HopAddress),
			2 => Some(RouteEventKind::DestinationTtl),
			3 => Some(RouteEventKind::Target),
			4 => Some(RouteEventKind::Host),
			5 => Some(RouteEventKind::Interval),
			_ => None,
		}
	}
	pub fn json_name(self) -> &'static str {
		match self {
			RouteEventKind::HopAddress => "addr",
			RouteEventKind::Target => "target",
			RouteEventKind::DestinationTtl => "dest",
			RouteEventKind::Host => "host",
			RouteEventKind::Interval => "interval",
		}
	}

	/// True if the event's value is an address id (else a number).
	pub fn has_address(self) -> bool {
		matches!(self, RouteEventKind::HopAddress | RouteEventKind::Target)
	}
}

/// A notable change in the route, used to draw route-change markers.
#[derive(Clone, Copy, Debug)]
pub struct RouteEvent {
	/// Session-relative time in milliseconds.
	pub time_ms: i64,
	pub kind: RouteEventKind,
	/// HopAddress: the hop's TTL.  DestinationTtl: the new destination TTL.
	pub ttl: u8,
	/// HopAddress and Target: the new address id.  DestinationTtl: the previous destination TTL (0 if unknown).  Host:
	/// flags ([`HOST_CONFIGURED`]).  Interval: milliseconds, 0 while paused.
	pub value: u32,
	/// True if this event is part of initial route discovery rather than a change.
	pub initial: bool,
}

/// Maps IP addresses seen during a session to compact 16-bit ids, and holds their reverse-DNS host names.
#[derive(Default)]
pub struct AddressTable {
	entries: Vec<(IpAddr, Option<String>)>,
	id_by_address: HashMap<IpAddr, u16>,
}

impl AddressTable {
	/// Returns the id for `address` and whether it was added; [`ADDR_NONE`] if the table is full.
	pub fn get_or_add(&mut self, address: IpAddr) -> (u16, bool) {
		if let Some(&id) = self.id_by_address.get(&address) {
			return (id, false);
		}
		if self.entries.len() >= ADDR_NONE as usize {
			return (ADDR_NONE, false);
		}
		let id = self.entries.len() as u16;
		self.entries.push((address, None));
		self.id_by_address.insert(address, id);
		(id, true)
	}

	pub fn address(&self, id: u16) -> Option<IpAddr> {
		self.entries.get(id as usize).map(|e| e.0)
	}

	pub fn hostname(&self, id: u16) -> Option<&str> {
		self.entries.get(id as usize).and_then(|e| e.1.as_deref())
	}

	pub fn set_hostname(&mut self, id: u16, hostname: String) {
		if let Some(e) = self.entries.get_mut(id as usize) {
			e.1 = Some(hostname);
		}
	}

	/// Every entry: (id, address, host name).
	pub fn all(&self) -> impl Iterator<Item = (u16, IpAddr, Option<&str>)> {
		self.entries.iter().enumerate().map(|(i, e)| (i as u16, e.0, e.1.as_deref()))
	}
}
