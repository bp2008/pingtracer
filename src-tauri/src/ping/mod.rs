//! Sending pings.  [`Pinger`] is implemented by the operating system's ICMP (Windows: IcmpSendEcho2, which reports accurate
//! round trip times for "TTL expired" replies; Linux: unprivileged ping sockets) and by a simulated network for
//! demonstrations and testing.

#[cfg(target_os = "linux")]
pub mod linux;
pub mod simulated;
#[cfg(windows)]
pub mod windows;

use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;

/// A future that can move between threads.  Trait methods cannot simply be `async fn` when the trait is used as `dyn Pinger`
/// (a trait object), so they return this boxed future instead.
pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PingOutcomeKind {
	/// No usable reply (timeout, unreachable, or error).
	Lost,
	/// An echo reply from the destination itself.
	EchoReply,
	/// A "time exceeded" reply from an intermediate router.
	TtlExpired,
}

#[derive(Clone, Copy, Debug)]
pub struct PingOutcome {
	pub kind: PingOutcomeKind,
	pub from: Option<IpAddr>,
	pub rtt_ms: i64,
}

impl PingOutcome {
	pub const LOST: PingOutcome = PingOutcome { kind: PingOutcomeKind::Lost, from: None, rtt_ms: 0 };
}

/// Sends a single ICMP echo request.  Implementations must be safe for concurrent use.
pub trait Pinger: Send + Sync {
	fn ping(&self, target: IpAddr, ttl: u8, timeout_ms: u32) -> BoxFuture<PingOutcome>;

	/// Resolves a reverse-DNS host name for an address, or None.
	fn reverse_lookup(&self, ip: IpAddr) -> BoxFuture<Option<String>>;
}

/// Looks up the host name of an address with the operating system's resolver (getnameinfo), on a blocking thread.
pub fn system_reverse_lookup(ip: IpAddr) -> BoxFuture<Option<String>> {
	Box::pin(async move { tokio::task::spawn_blocking(move || dns_lookup::lookup_addr(&ip).ok()).await.ok().flatten() })
}

/// The real network's pinger for this platform.
pub fn system_pinger(payload_size: std::sync::Arc<dyn Fn() -> usize + Send + Sync>) -> std::sync::Arc<dyn Pinger> {
	#[cfg(windows)]
	{
		std::sync::Arc::new(windows::IcmpPinger::new(payload_size))
	}
	#[cfg(target_os = "linux")]
	{
		std::sync::Arc::new(linux::IcmpPinger::new(payload_size))
	}
	#[cfg(not(any(windows, target_os = "linux")))]
	{
		let _ = payload_size;
		std::sync::Arc::new(Unsupported)
	}
}

/// Placeholder until macOS and other systems have an ICMP implementation: every ping is lost.
#[cfg(not(any(windows, target_os = "linux")))]
struct Unsupported;

#[cfg(not(any(windows, target_os = "linux")))]
impl Pinger for Unsupported {
	fn ping(&self, _target: IpAddr, _ttl: u8, timeout_ms: u32) -> BoxFuture<PingOutcome> {
		Box::pin(async move {
			tokio::time::sleep(std::time::Duration::from_millis(timeout_ms as u64)).await;
			PingOutcome::LOST
		})
	}
	fn reverse_lookup(&self, ip: IpAddr) -> BoxFuture<Option<String>> {
		system_reverse_lookup(ip)
	}
}
