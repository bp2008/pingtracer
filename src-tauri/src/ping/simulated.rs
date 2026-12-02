//! A fake network for demonstrations and for testing the user interface without depending on real network conditions.
//! Used for host names that begin with `sim:` (e.g. `sim:demo`).
//!
//! The simulated path has the behaviors that make traceroute monitoring hard to visualize: a hop that never answers, a hop
//! that load-balances between two routers, a hop that rate-limits its replies, a periodic route change to a longer path, and
//! periodic loss bursts, latency spikes and brief outages.  All addresses are from documentation ranges (RFC 5737).

use super::{BoxFuture, PingOutcome, PingOutcomeKind, Pinger};
use crate::clock;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

pub const PREFIX: &str = "sim:";
pub const DESTINATION: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 10);

pub fn is_simulated_host(host: &str) -> bool {
	host.trim().to_ascii_lowercase().starts_with(PREFIX)
}

struct SimHop {
	addresses: &'static [Ipv4Addr],
	rtt_ms: f64,
	jitter_ms: f64,
	/// Probability that this hop does not send a TTL-expired reply (ICMP rate limiting).
	reply_loss: f64,
	silent: bool,
}

const fn hop(addresses: &'static [Ipv4Addr], rtt_ms: f64, jitter_ms: f64) -> SimHop {
	SimHop { addresses, rtt_ms, jitter_ms, reply_loss: 0.0, silent: false }
}

const fn ip(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
	Ipv4Addr::new(a, b, c, d)
}

static PATH_A: [SimHop; 12] = [
	hop(&[ip(192, 0, 2, 1)], 0.6, 0.3),
	SimHop { addresses: &[ip(192, 0, 2, 254)], rtt_ms: 0.0, jitter_ms: 0.0, reply_loss: 0.0, silent: true },
	hop(&[ip(203, 0, 113, 17)], 8.0, 1.5),
	hop(&[ip(203, 0, 113, 33)], 9.0, 2.0),
	hop(&[ip(203, 0, 113, 65), ip(203, 0, 113, 66)], 11.0, 2.5),
	hop(&[ip(203, 0, 113, 97)], 14.0, 2.0),
	SimHop { addresses: &[ip(203, 0, 113, 129)], rtt_ms: 18.0, jitter_ms: 3.0, reply_loss: 0.25, silent: false },
	hop(&[ip(198, 51, 100, 193)], 24.0, 2.0),
	hop(&[ip(198, 51, 100, 161)], 25.0, 2.0),
	hop(&[ip(198, 51, 100, 129)], 27.0, 3.0),
	hop(&[ip(198, 51, 100, 65)], 28.0, 2.0),
	hop(&[DESTINATION], 29.0, 2.0),
];

/// Path B shares the first seven hops of path A.
static PATH_B_TAIL: [SimHop; 6] = [
	hop(&[ip(192, 0, 2, 201)], 36.0, 3.0),
	hop(&[ip(192, 0, 2, 209)], 39.0, 4.0),
	hop(&[ip(192, 0, 2, 217)], 41.0, 3.0),
	hop(&[ip(192, 0, 2, 225)], 43.0, 3.0),
	hop(&[ip(198, 51, 100, 65)], 44.0, 3.0),
	hop(&[DESTINATION], 45.0, 3.0),
];

fn hostname(a: Ipv4Addr) -> Option<&'static str> {
	Some(match a.octets() {
		[192, 0, 2, 1] => "gateway.home.example",
		[203, 0, 113, 17] => "lo0.bras1.isp.example",
		[203, 0, 113, 33] => "agg1.city.isp.example",
		[203, 0, 113, 65] => "core1a.city.isp.example",
		[203, 0, 113, 66] => "core1b.city.isp.example",
		[203, 0, 113, 97] => "core2.region.isp.example",
		[203, 0, 113, 129] => "edge1.ix.isp.example",
		[198, 51, 100, 193] => "ae1.transit-a.example",
		[198, 51, 100, 161] => "ae7.transit-a.example",
		[198, 51, 100, 129] => "ae3.transit-a.example",
		[192, 0, 2, 201] => "be10.transit-b.example",
		[192, 0, 2, 209] => "be22.transit-b.example",
		[192, 0, 2, 217] => "be31.transit-b.example",
		[198, 51, 100, 65] => "dc-edge.hosting.example",
		[198, 51, 100, 10] => "www.service.example",
		_ => return None,
	})
}

/// Length of one full simulation period in seconds, and the part of it during which path B is used.
const ROUTE_PERIOD_SEC: i64 = 300;
const PATH_B_START_SEC: i64 = 180;
const PATH_B_END_SEC: i64 = 260;

/// A small, fast random number generator (xorshift64*), so the simulation needs no extra crate.
fn random() -> f64 {
	static STATE: AtomicU64 = AtomicU64::new(0);
	let mut x = STATE.load(Ordering::Relaxed);
	if x == 0 {
		x = clock::wall_clock_unix_ms() as u64 | 1;
	}
	x ^= x >> 12;
	x ^= x << 25;
	x ^= x >> 27;
	STATE.store(x, Ordering::Relaxed);
	(x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
}

fn gaussian() -> f64 {
	let u1 = 1.0 - random();
	let u2 = random();
	(-2.0 * u1.ln()).sqrt() * (2.0 * std::f64::consts::PI * u2).sin()
}

pub struct SimulatedNetwork;

impl Pinger for SimulatedNetwork {
	fn ping(&self, _target: IpAddr, ttl: u8, timeout_ms: u32) -> BoxFuture<PingOutcome> {
		Box::pin(async move {
			let now = clock::now_unix_ms();
			let sec = now as f64 / 1000.0;
			let phase = (now / 1000) % ROUTE_PERIOD_SEC;
			let on_b = (PATH_B_START_SEC..PATH_B_END_SEC).contains(&phase);
			let path_len = if on_b { 7 + PATH_B_TAIL.len() } else { PATH_A.len() };
			let hop_at = |i: usize| if on_b && i >= 7 { &PATH_B_TAIL[i - 7] } else { &PATH_A[i] };

			let reach = (ttl as usize).min(path_len);
			let is_destination = ttl as usize >= path_len;

			// Path-wide impairments.
			let mut forward_loss = 0.002;
			let mut extra_latency = 0.0;
			if sec % 97.0 < 6.0 {
				forward_loss = 0.3; // loss burst
			}
			if sec % 293.0 < 3.0 && reach > 4 {
				forward_loss = 1.0; // brief outage beyond hop 4
			}
			if sec % 61.0 < 8.0 && reach >= 7 {
				extra_latency = 60.0 + 40.0 * sec.sin(); // congestion spike
			}

			let h = hop_at(reach - 1);
			let mut lost = reach >= 5 && random() < forward_loss;
			if !is_destination && (h.silent || random() < h.reply_loss) {
				lost = true;
			}
			let timeout = Duration::from_millis(timeout_ms as u64);
			if lost {
				tokio::time::sleep(timeout).await;
				return PingOutcome::LOST;
			}
			let mut rtt = h.rtt_ms + extra_latency + gaussian().abs() * h.jitter_ms;
			if !is_destination && random() < 0.03 {
				rtt += 5.0 + (random() * 35.0).floor(); // routers answer TTL-expired on their slow path
			}
			if rtt > timeout_ms as f64 {
				tokio::time::sleep(timeout).await;
				return PingOutcome::LOST;
			}
			if rtt >= 20.0 {
				tokio::time::sleep(Duration::from_millis(rtt as u64)).await;
			} else {
				tokio::task::yield_now().await;
			}
			let from = if h.addresses.len() == 1 { h.addresses[0] } else { h.addresses[(random() * h.addresses.len() as f64) as usize % h.addresses.len()] };
			PingOutcome {
				kind: if is_destination { PingOutcomeKind::EchoReply } else { PingOutcomeKind::TtlExpired },
				from: Some(IpAddr::V4(from)),
				rtt_ms: rtt.round() as i64,
			}
		})
	}

	fn reverse_lookup(&self, ip: IpAddr) -> BoxFuture<Option<String>> {
		let name = match ip {
			IpAddr::V4(a) => hostname(a).map(str::to_string),
			_ => None,
		};
		Box::pin(async move { name })
	}
}
