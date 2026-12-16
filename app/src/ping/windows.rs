//! ICMP on Windows with IcmpSendEcho2 and Icmp6SendEcho2 (iphlpapi.dll), the same API SmartPing and .NET use.  Unlike raw
//! sockets it needs no administrator rights, and it reports the real round trip time of "TTL expired" replies (.NET 10's
//! Ping class reports 0 for those, which is why the .NET build uses SmartPing).
//!
//! Each ping is asynchronous: IcmpSendEcho2 signals an event when the reply (or timeout) arrives, and a Windows thread pool
//! wait (RegisterWaitForSingleObject) runs a callback that decodes the reply and hands it to the waiting Rust future.  No
//! thread is blocked while pings are in flight.
//!
//! The request owns every buffer the driver writes to, and only the completion callback frees it, so the memory stays valid
//! for the whole operation even if the Rust future that started it is dropped.

use super::{BoxFuture, PingOutcome, PingOutcomeKind, Pinger};
use std::ffi::c_void;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::NetworkManagement::IpHelper::{
	IP_OPTION_INFORMATION, Icmp6CreateFile, Icmp6SendEcho2, IcmpCloseHandle, IcmpCreateFile, IcmpSendEcho2,
};
use windows_sys::Win32::Networking::WinSock::{AF_INET6, SOCKADDR_IN6};
use windows_sys::Win32::System::Threading::{
	CreateEventW, INFINITE, RegisterWaitForSingleObject, UnregisterWait, UnregisterWaitEx, WT_EXECUTEONLYONCE,
};

const ERROR_IO_PENDING: u32 = 997;
const IP_SUCCESS: u32 = 0;
/// IP_TTL_EXPIRED_TRANSIT (also IP_HOP_LIMIT_EXCEEDED for IPv6).
const IP_TTL_EXPIRED_TRANSIT: u32 = 11013;
/// IP_TIME_EXCEEDED, which .NET reports as IPStatus.TimeExceeded.
const IP_TIME_EXCEEDED: u32 = 11041;

/// ICMP handles, reused: one per request in flight (as .NET pools its Ping objects).  Stored as `usize` because raw
/// pointers are not `Send` (the compiler will not let them cross threads); these are plain kernel handles.
static POOL_V4: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static POOL_V6: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn take_handle(ipv6: bool) -> Option<HANDLE> {
	let pool = if ipv6 { &POOL_V6 } else { &POOL_V4 };
	if let Some(h) = pool.lock().unwrap().pop() {
		return Some(h as HANDLE);
	}
	// SAFETY: these functions take no arguments and return a handle or INVALID_HANDLE_VALUE.
	let h = unsafe { if ipv6 { Icmp6CreateFile() } else { IcmpCreateFile() } };
	(h != INVALID_HANDLE_VALUE && !h.is_null()).then_some(h)
}

fn recycle_handle(ipv6: bool, h: HANDLE) {
	let pool = if ipv6 { &POOL_V6 } else { &POOL_V4 };
	pool.lock().unwrap().push(h as usize);
}

/// Everything one request needs until it completes.  Heap-allocated (boxed) so its address never changes while the
/// driver and the thread pool hold pointers into it.
struct Request {
	ipv6: bool,
	icmp: HANDLE,
	event: HANDLE,
	wait: HANDLE,
	payload: Vec<u8>,
	reply: Vec<u8>,
	options: IP_OPTION_INFORMATION,
	source: SOCKADDR_IN6,
	dest: SOCKADDR_IN6,
	target: IpAddr,
	done: Option<oneshot::Sender<PingOutcome>>,
}

pub struct IcmpPinger {
	payload_size: Arc<dyn Fn() -> usize + Send + Sync>,
}

impl IcmpPinger {
	/// `payload_size` is read for every ping, so a change of the setting applies at once.
	pub fn new(payload_size: Arc<dyn Fn() -> usize + Send + Sync>) -> IcmpPinger {
		IcmpPinger { payload_size }
	}
}

impl Pinger for IcmpPinger {
	fn ping(&self, target: IpAddr, ttl: u8, timeout_ms: u32) -> BoxFuture<PingOutcome> {
		let size = (self.payload_size)().min(65500);
		let rx = start(target, ttl, timeout_ms, size);
		Box::pin(async move {
			match rx {
				Some(rx) => rx.await.unwrap_or(PingOutcome::LOST),
				None => PingOutcome::LOST,
			}
		})
	}

	fn reverse_lookup(&self, ip: IpAddr) -> BoxFuture<Option<String>> {
		super::system_reverse_lookup(ip)
	}
}

/// Starts a ping.  Returns the receiver of its outcome, or None if it could not be sent.
fn start(target: IpAddr, ttl: u8, timeout_ms: u32, payload_size: usize) -> Option<oneshot::Receiver<PingOutcome>> {
	let ipv6 = target.is_ipv6();
	let icmp = take_handle(ipv6)?;
	let (tx, rx) = oneshot::channel();
	// SAFETY (whole block): the request is leaked into a raw pointer here and reclaimed exactly once, by the completion
	// callback or by the failure path below, never both: the callback runs only after the event is signaled, which happens
	// only if IcmpSendEcho2 started the operation.
	unsafe {
		let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
		if event.is_null() {
			recycle_handle(ipv6, icmp);
			return None;
		}
		let mut dest: SOCKADDR_IN6 = std::mem::zeroed();
		let mut source: SOCKADDR_IN6 = std::mem::zeroed();
		source.sin6_family = AF_INET6;
		if let IpAddr::V6(a) = target {
			dest.sin6_family = AF_INET6;
			dest.sin6_addr.u.Byte = a.octets();
			dest.Anonymous.sin6_scope_id = 0;
		}
		let req = Box::into_raw(Box::new(Request {
			ipv6,
			icmp,
			event,
			wait: std::ptr::null_mut(),
			payload: vec![0u8; payload_size],
			// Room for the reply structure, the echoed data, and the ICMP error data that "TTL expired" replies carry.
			reply: vec![0u8; (payload_size + 1024).max(4096)],
			// TTL, no type of service, "don't fragment" (flag 2), as the .NET build sends.
			options: IP_OPTION_INFORMATION { Ttl: ttl, Tos: 0, Flags: 2, OptionsSize: 0, OptionsData: std::ptr::null_mut() },
			source,
			dest,
			target,
			done: Some(tx),
		}));
		let r = &mut *req;
		if RegisterWaitForSingleObject(&mut r.wait, event, Some(on_complete), req as *const c_void, INFINITE, WT_EXECUTEONLYONCE) == 0 {
			free(req, false);
			return None;
		}
		let result = if ipv6 {
			Icmp6SendEcho2(
				icmp,
				event,
				None,
				std::ptr::null(),
				&r.source,
				&r.dest,
				r.payload.as_ptr() as *const c_void,
				r.payload.len() as u16,
				&r.options,
				r.reply.as_mut_ptr() as *mut c_void,
				r.reply.len() as u32,
				timeout_ms,
			)
		} else {
			let IpAddr::V4(a) = target else { unreachable!() };
			IcmpSendEcho2(
				icmp,
				event,
				None,
				std::ptr::null(),
				u32::from_ne_bytes(a.octets()),
				r.payload.as_ptr() as *const c_void,
				r.payload.len() as u16,
				&r.options,
				r.reply.as_mut_ptr() as *mut c_void,
				r.reply.len() as u32,
				timeout_ms,
			)
		};
		if result == 0 && GetLastError() != ERROR_IO_PENDING {
			// Not started: the event will never be signaled.  Wait for the registration to be removed, then free.
			free(req, true);
			return Some(rx); // the sender was dropped, so the receiver reports an error, read as a lost ping
		}
	}
	Some(rx)
}

/// Frees a request that never started, removing its thread pool wait first.
unsafe fn free(req: *mut Request, registered: bool) {
	unsafe {
		let r = Box::from_raw(req);
		if registered {
			// INVALID_HANDLE_VALUE: wait until the registration is gone (allowed here, outside the callback).
			UnregisterWaitEx(r.wait, INVALID_HANDLE_VALUE);
		}
		CloseHandle(r.event);
		recycle_handle(r.ipv6, r.icmp);
	}
}

/// Runs on a thread pool thread when the request's event is signaled.
unsafe extern "system" fn on_complete(context: *mut c_void, _timed_out: bool) {
	unsafe {
		let mut r = Box::from_raw(context as *mut Request);
		let outcome = decode(&r);
		if let Some(tx) = r.done.take() {
			let _ = tx.send(outcome); // fails only if nobody is waiting any more
		}
		// Within the callback the wait may only be unregistered without waiting; it is not signaled again (execute once).
		UnregisterWait(r.wait);
		CloseHandle(r.event);
		recycle_handle(r.ipv6, r.icmp);
	}
}

fn read_u32(b: &[u8], offset: usize) -> u32 {
	u32::from_ne_bytes(b[offset..offset + 4].try_into().unwrap())
}

/// Decodes the reply buffer.  IPv4: ICMP_ECHO_REPLY (Address u32 at 0, Status at 4, RoundTripTime at 8).  IPv6:
/// ICMPV6_ECHO_REPLY (a packed IPV6_ADDRESS_EX of 26 bytes: port, flow info, 16 address bytes at 6, scope id; then Status
/// at 28 and RoundTripTime at 32).
fn decode(r: &Request) -> PingOutcome {
	let b = &r.reply;
	let (status, rtt, from) = if r.ipv6 {
		let addr: [u8; 16] = b[6..22].try_into().unwrap();
		(read_u32(b, 28), read_u32(b, 32), IpAddr::V6(Ipv6Addr::from(addr)))
	} else {
		(read_u32(b, 4), read_u32(b, 8), IpAddr::V4(Ipv4Addr::from(b[0..4].try_into().map(|a: [u8; 4]| a).unwrap())))
	};
	let rtt = rtt as i64;
	match status {
		IP_SUCCESS => PingOutcome { kind: PingOutcomeKind::EchoReply, from: Some(if from.is_unspecified() { r.target } else { from }), rtt_ms: rtt },
		IP_TTL_EXPIRED_TRANSIT | IP_TIME_EXCEEDED => {
			// The destination itself answering "TTL expired" is still the destination.
			let kind = if from == r.target { PingOutcomeKind::EchoReply } else { PingOutcomeKind::TtlExpired };
			PingOutcome { kind, from: Some(from), rtt_ms: rtt }
		}
		_ => PingOutcome::LOST,
	}
}

/// Closes the pooled ICMP handles (at exit; not required, the operating system closes them anyway).
#[allow(dead_code)]
pub fn close_pool() {
	for pool in [&POOL_V4, &POOL_V6] {
		for h in pool.lock().unwrap().drain(..) {
			unsafe {
				IcmpCloseHandle(h as HANDLE);
			}
		}
	}
}
