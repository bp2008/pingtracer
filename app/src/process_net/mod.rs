//! Which remote hosts a running program communicates with, for configurations that monitor a process instead of a list of
//! hosts.  Windows only for now: [`supported`] is false elsewhere, and the other functions then find nothing.
//!
//! Two sources, combined per remote address:
//! - The TCP connection table (GetExtendedTcpTable), which lists every TCP connection with its owning process and needs no
//!   special rights.  It knows nothing of UDP, which most games use.
//! - Event tracing (ETW) of the Microsoft-Windows-TCPIP provider, which reports every UDP datagram and TCP transfer with
//!   its process, remote address and size, so it finds UDP flows and measures traffic like Resource Monitor does.  Starting
//!   a trace session needs administrator rights or membership in the Performance Log Users group; without them only TCP
//!   connections are found, and [`tracing_status`] says why.
//!
//! One trace session serves the whole program.  It runs while any [`Lease`] is held (one per running process
//! configuration), and for a minute after the process list was last requested (the configuration editor's picker).

#[cfg(windows)]
mod etw;
#[cfg(windows)]
mod flows;
#[cfg(windows)]
mod tables;

#[cfg(windows)]
pub use tables::processes;

use serde_json::json;
#[cfg(windows)]
use serde_json::Value;
use std::net::{IpAddr, Ipv6Addr};

/// What is known about one remote address a process communicates with (all of the process's instances combined).
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct Flow {
	pub remote: IpAddr,
	pub tcp: bool,
	pub udp: bool,
	/// Remote ports seen, at most a few.
	pub ports: Vec<u16>,
	/// TCP connections open to this address now.
	pub tcp_connections: u32,
	/// Bytes per second over the last few seconds (traced traffic only).
	pub sent_bps: f64,
	pub recv_bps: f64,
	/// Bytes since tracing started.
	pub sent_total: u64,
	pub recv_total: u64,
	/// Milliseconds since traffic was last seen, or None if no traffic has been traced.
	pub idle_ms: Option<u64>,
}

impl Flow {
	#[cfg_attr(not(windows), allow(dead_code))]
	pub fn rate(&self) -> f64 {
		self.sent_bps + self.recv_bps
	}
}

/// True where processes can be monitored (Windows).
pub fn supported() -> bool {
	cfg!(windows)
}

/// Keeps network tracing running while held.
pub struct Lease {
	_private: (),
}

#[cfg(windows)]
impl Drop for Lease {
	fn drop(&mut self) {
		flows::release();
	}
}

/// Starts network tracing (if it can) and keeps it running until the lease is dropped.
pub fn acquire() -> Lease {
	#[cfg(windows)]
	flows::acquire();
	Lease { _private: () }
}

/// Whether traffic is being traced, and if not, why (a sentence for the user).
pub fn tracing_status() -> Result<(), String> {
	#[cfg(windows)]
	{
		flows::tracing_status()
	}
	#[cfg(not(windows))]
	{
		Err("Monitoring a process is only available on Windows.".into())
	}
}

/// Stops tracing at exit.  A trace session is a system-wide object that outlives the process that started it.
pub fn shutdown() {
	#[cfg(windows)]
	flows::shutdown();
}

/// Normalizes a process name for comparison: lower case, without a path, with ".exe" added if it has no extension.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn normalize_process_name(name: &str) -> String {
	let n = name.trim().rsplit(['\\', '/']).next().unwrap_or("").to_lowercase();
	if n.is_empty() || n.contains('.') { n } else { format!("{n}.exe") }
}

/// The ids of the running processes with this executable name (case does not matter; ".exe" may be left out).
pub fn processes_named(name: &str) -> Vec<u32> {
	#[cfg(windows)]
	{
		let wanted = normalize_process_name(name);
		tables::processes().into_iter().filter(|(_, n)| n.to_lowercase() == wanted).map(|(pid, _)| pid).collect()
	}
	#[cfg(not(windows))]
	{
		let _ = name;
		Vec::new()
	}
}

/// The remote addresses the given processes communicate with or have recently communicated with, busiest first.
pub fn flows_for(pids: &[u32]) -> Vec<Flow> {
	#[cfg(windows)]
	{
		flows::flows_for(pids)
	}
	#[cfg(not(windows))]
	{
		let _ = pids;
		Vec::new()
	}
}

/// Whether PingTracer should ping this address when a process communicates with it: not loopback, link-local, multicast,
/// broadcast or unspecified.
pub fn is_monitorable(ip: IpAddr) -> bool {
	match ip.to_canonical() {
		IpAddr::V4(a) => !(a.is_unspecified() || a.is_loopback() || a.is_link_local() || a.is_multicast() || a.is_broadcast() || a.octets()[0] == 0),
		IpAddr::V6(a) => !(a.is_unspecified() || a.is_loopback() || a.is_multicast() || is_v6_link_local(&a)),
	}
}

fn is_v6_link_local(a: &Ipv6Addr) -> bool {
	(a.segments()[0] & 0xffc0) == 0xfe80
}

/// The running processes that use the network, for the configuration editor's picker, as the "processes" message.  Keeps
/// tracing running for a minute so the traffic figures stay current while the picker is open.
pub fn processes_json() -> String {
	#[cfg(windows)]
	{
		flows::touch_picker();
		let items: Vec<Value> = flows::process_summaries()
			.into_iter()
			.map(|p| {
				json!({
					"name": p.name,
					"instances": p.instances,
					"remotes": p.remotes,
					"tcpConnections": p.tcp_connections,
					"sentBps": p.sent_bps.round(),
					"recvBps": p.recv_bps.round(),
					"recent": p.recent,
				})
			})
			.collect();
		let note = flows::tracing_status().err();
		json!({ "type": "processes", "supported": true, "tracing": note.is_none(), "note": note, "items": items }).to_string()
	}
	#[cfg(not(windows))]
	{
		json!({ "type": "processes", "supported": false, "tracing": false, "note": "Monitoring a process is only available on Windows.", "items": [] })
			.to_string()
	}
}

/// One row of the process picker.
#[derive(Clone, Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct ProcessSummary {
	pub name: String,
	pub instances: usize,
	/// Remote addresses with open TCP connections or recent traffic.
	pub remotes: usize,
	pub tcp_connections: u32,
	pub sent_bps: f64,
	pub recv_bps: f64,
	/// One of the programs with windows the user switched to most recently (listed first, perhaps without network use).
	pub recent: bool,
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn names_are_normalized() {
		assert_eq!(normalize_process_name("Wow"), "wow.exe");
		assert_eq!(normalize_process_name(" C:\\Games\\WoW.exe "), "wow.exe");
		assert_eq!(normalize_process_name("svc.bin"), "svc.bin");
		assert_eq!(normalize_process_name(""), "");
	}

	#[test]
	fn monitorable_addresses() {
		for a in ["8.8.8.8", "10.30.0.183", "2600:9000:2162:f600:15:44a1:c40:93a1", "::ffff:1.2.3.4"] {
			assert!(is_monitorable(a.parse().unwrap()), "{a}");
		}
		for a in ["127.0.0.1", "0.0.0.0", "169.254.1.1", "224.0.0.251", "255.255.255.255", "::1", "::", "fe80::1", "ff02::1", "::ffff:127.0.0.1"] {
			assert!(!is_monitorable(a.parse().unwrap()), "{a}");
		}
	}
}
