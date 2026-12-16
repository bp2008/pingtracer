//! ICMP on Linux.  Two kinds of socket can send pings, and PingTracer uses the first one Linux allows:
//!
//! 1. "Ping sockets" (`socket(AF_INET, SOCK_DGRAM, IPPROTO_ICMP)`): unprivileged ICMP, allowed when the user's group is
//!    inside the kernel setting `net.ipv4.ping_group_range`.  systemd opens it to every group on most distributions
//!    (Fedora, Arch, Ubuntu 22.04), but Ubuntu 24.04 and the distributions based on it leave it closed.  Each ping gets its
//!    own socket; the kernel gives every ping socket its own ICMP identifier and delivers only the replies that carry it,
//!    so replies never need sorting, and "TTL expired" replies arrive through the socket's error queue (IP_RECVERR) with
//!    the address of the router that sent them.
//! 2. Raw ICMP sockets, which need the CAP_NET_RAW capability: running as root, a systemd service granted it, or the
//!    executable given it once with `setcap cap_net_raw=ep PingTracer` (as `ping` itself is installed).  A raw socket
//!    receives every ICMP packet that reaches the computer, so one shared socket per address family receives for all
//!    pings and hands each reply to the ping it answers, by identifier and sequence number.
//!
//! Round trip times come from the kernel's receive timestamps (SO_TIMESTAMPNS), so they do not include the time the
//! program takes to notice the reply.

use super::{BoxFuture, PingOutcome, PingOutcomeKind, Pinger};
use std::collections::HashMap;
use std::io;
use std::mem::{size_of, size_of_val, zeroed};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicBool, AtomicU16, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::Interest;
use tokio::io::unix::AsyncFd;
use tokio::sync::oneshot;

const ICMP_ECHO_REQUEST: u8 = 8;
const ICMP_ECHO_REPLY: u8 = 0;
const ICMP_DEST_UNREACHABLE: u8 = 3;
const ICMP_TIME_EXCEEDED: u8 = 11;
const ICMP6_DEST_UNREACHABLE: u8 = 1;
const ICMP6_TIME_EXCEEDED: u8 = 3;
const ICMP6_ECHO_REQUEST: u8 = 128;
const ICMP6_ECHO_REPLY: u8 = 129;

/// How long to wait before checking again whether Linux allows pings, after it did not.
const RECHECK_PERMISSION: Duration = Duration::from_secs(60);

/// The sequence number of the next ping.
static SEQUENCE: AtomicU16 = AtomicU16::new(0);

/// Whether the log already says that raw sockets are used, or that neither kind is allowed (said once for both address
/// families, which share the same permissions).
static LOGGED_RAW: AtomicBool = AtomicBool::new(false);
static LOGGED_NOT_PERMITTED: AtomicBool = AtomicBool::new(false);

/// The kind of socket that works, for each address family (IPv4, IPv6).
static METHODS: [Mutex<Method>; 2] = [Mutex::new(Method::Unknown), Mutex::new(Method::Unknown)];

#[derive(Clone)]
enum Method {
	Unknown,
	Datagram,
	Raw(Arc<RawSocket>),
	/// Neither kind is allowed; checked again after this time.
	NotPermitted(Instant),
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
		let size = (self.payload_size)().min(65_000);
		Box::pin(async move {
			let ping = async {
				match method(target.is_ipv6()) {
					Method::Datagram => ping_datagram(target, ttl, size).await,
					Method::Raw(raw) => raw.ping(target, ttl, size).await,
					Method::Unknown | Method::NotPermitted(_) => Ok(PingOutcome::LOST),
				}
			};
			match tokio::time::timeout(Duration::from_millis(timeout_ms as u64), ping).await {
				Ok(Ok(outcome)) => outcome,
				Ok(Err(_)) => PingOutcome::LOST, // such as no route to the host
				Err(_) => PingOutcome::LOST,     // timed out
			}
		})
	}

	fn reverse_lookup(&self, ip: IpAddr) -> BoxFuture<Option<String>> {
		super::system_reverse_lookup(ip)
	}
}

/// The kind of socket to use for this address family, finding out the first time (and again a minute after Linux
/// refused both kinds, in case the setting was changed).  Must run inside the tokio runtime (a raw socket registers
/// with it).
fn method(ipv6: bool) -> Method {
	let mut m = METHODS[ipv6 as usize].lock().unwrap();
	if let Method::NotPermitted(since) = *m {
		if since.elapsed() < RECHECK_PERMISSION {
			return m.clone();
		}
	} else if !matches!(*m, Method::Unknown) {
		return m.clone();
	}
	*m = match open_datagram(ipv6, 64) {
		Ok(_) => Method::Datagram,
		Err(datagram_error) => match RawSocket::open(ipv6) {
			Ok(raw) => {
				if !LOGGED_RAW.swap(true, Ordering::Relaxed) {
					crate::logger::info(format!(
						"Pings use raw ICMP sockets: unprivileged ping sockets are not allowed ({datagram_error}), but \
						 PingTracer has the CAP_NET_RAW capability."
					));
				}
				Method::Raw(raw)
			}
			Err(raw_error) => {
				if !LOGGED_NOT_PERMITTED.swap(true, Ordering::Relaxed) {
					let exe = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "PingTracer".into());
					crate::logger::info(format!(
						"Linux does not allow PingTracer to send pings: unprivileged ping sockets are not allowed \
						 ({datagram_error}) and raw sockets need the CAP_NET_RAW capability ({raw_error}).  Either allow ping \
						 sockets for every user: sudo sysctl -w net.ipv4.ping_group_range=\"0 2147483647\" (and to keep that \
						 after a restart, put net.ipv4.ping_group_range = 0 2147483647 in a file in /etc/sysctl.d), or give \
						 PingTracer the capability: sudo setcap cap_net_raw=ep \"{exe}\""
					));
				}
				Method::NotPermitted(Instant::now())
			}
		},
	};
	m.clone()
}

/// The ICMP echo request header (type, code, checksum, identifier, sequence) and a payload of zeros, as Windows sends.
fn echo_request(ipv6: bool, identifier: u16, sequence: u16, payload_size: usize) -> Vec<u8> {
	let mut packet = vec![0u8; 8 + payload_size];
	packet[0] = if ipv6 { ICMP6_ECHO_REQUEST } else { ICMP_ECHO_REQUEST };
	packet[4..6].copy_from_slice(&identifier.to_be_bytes());
	packet[6..8].copy_from_slice(&sequence.to_be_bytes());
	packet
}

async fn ping_datagram(target: IpAddr, ttl: u8, payload_size: usize) -> io::Result<PingOutcome> {
	let ipv6 = target.is_ipv6();
	let socket = open_datagram(ipv6, ttl)?;
	let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
	// The kernel fills in the identifier and the checksum.
	let packet = echo_request(ipv6, 0, sequence, payload_size);
	let sent_ns = realtime_ns();
	send_to(&socket, &packet, target)?;

	// SAFETY: OwnedFd always returns the descriptor it owns, which stays open until the AsyncFd drops it.
	let socket = unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE | Interest::ERROR)? };
	loop {
		let mut guard = socket.ready(Interest::READABLE | Interest::ERROR).await?;
		if let Some(outcome) = receive_error(socket.get_ref(), target, sent_ns)? {
			return Ok(outcome);
		}
		match receive_reply(socket.get_ref(), ipv6, sequence, target, sent_ns) {
			Ok(Some(outcome)) => return Ok(outcome),
			Ok(None) => {} // not the reply to this ping
			Err(e) if e.kind() == io::ErrorKind::WouldBlock => guard.clear_ready(),
			Err(e) => return Err(e),
		}
	}
}

/// A ping sent on a raw socket and not answered yet.
struct Pending {
	target: IpAddr,
	sent_ns: i64,
	done: oneshot::Sender<PingOutcome>,
}

/// One raw ICMP socket for an address family, shared by all pings of that family.  A task reads everything it
/// receives and hands each reply to its ping.
struct RawSocket {
	ipv6: bool,
	socket: AsyncFd<OwnedFd>,
	/// The ICMP identifier of this program's pings (from the process id, as `ping` does), to tell its replies from those
	/// of other programs.
	identifier: u16,
	pending: Mutex<HashMap<u16, Pending>>,
}

impl RawSocket {
	fn open(ipv6: bool) -> io::Result<Arc<RawSocket>> {
		let (domain, protocol) = if ipv6 { (libc::AF_INET6, libc::IPPROTO_ICMPV6) } else { (libc::AF_INET, libc::IPPROTO_ICMP) };
		// SAFETY: socket() takes plain integers and returns a new descriptor or -1.
		let fd = unsafe { libc::socket(domain, libc::SOCK_RAW | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, protocol) };
		if fd < 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: fd is a new descriptor that nothing else owns; OwnedFd closes it when dropped.
		let socket = unsafe { OwnedFd::from_raw_fd(fd) };
		// Receive only the message types that answer pings (the kernel would otherwise pass along every ICMP packet).
		// A set bit blocks that type.
		if ipv6 {
			let mut filter = [u32::MAX; 8];
			for t in [ICMP6_DEST_UNREACHABLE, ICMP6_TIME_EXCEEDED, ICMP6_ECHO_REPLY] {
				filter[t as usize >> 5] &= !(1 << (t & 31));
			}
			set_option_bytes(&socket, libc::IPPROTO_ICMPV6, 1 /* ICMP6_FILTER */, &filter)?;
			set_option(&socket, libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG, 1)?;
		} else {
			let filter: u32 = !((1 << ICMP_ECHO_REPLY) | (1 << ICMP_DEST_UNREACHABLE) | (1 << ICMP_TIME_EXCEEDED));
			set_option_bytes(&socket, 255 /* SOL_RAW */, 1 /* ICMP_FILTER */, &[filter])?;
			set_option(&socket, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, libc::IP_PMTUDISC_DO)?;
		}
		set_option(&socket, libc::SOL_SOCKET, libc::SO_TIMESTAMPNS, 1)?;
		// SAFETY: OwnedFd always returns the descriptor it owns, which stays open until the AsyncFd drops it.
		let socket = unsafe { AsyncFd::register_with_interest(socket, Interest::READABLE | Interest::WRITABLE)? };
		let raw = Arc::new(RawSocket { ipv6, socket, identifier: std::process::id() as u16, pending: Mutex::new(HashMap::new()) });
		tokio::spawn(Arc::clone(&raw).receive_all());
		Ok(raw)
	}

	async fn ping(self: Arc<Self>, target: IpAddr, ttl: u8, payload_size: usize) -> io::Result<PingOutcome> {
		let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
		let mut packet = echo_request(self.ipv6, self.identifier, sequence, payload_size);
		if !self.ipv6 {
			// The kernel computes ICMPv6 checksums for raw sockets, but not ICMP (IPv4) ones.
			let sum = checksum(&packet);
			packet[2..4].copy_from_slice(&sum.to_be_bytes());
		}
		let (done, outcome) = oneshot::channel();
		self.pending.lock().unwrap().insert(sequence, Pending { target, sent_ns: realtime_ns(), done });
		// Forget the ping when this future ends, answered or not (a timeout drops it).
		struct Forget<'a>(&'a RawSocket, u16);
		impl Drop for Forget<'_> {
			fn drop(&mut self) {
				self.0.pending.lock().unwrap().remove(&self.1);
			}
		}
		let _forget = Forget(&self, sequence);
		loop {
			let mut guard = self.socket.writable().await?;
			match guard.try_io(|s| send_with_ttl(s.get_ref(), &packet, target, ttl)) {
				Ok(result) => {
					result?;
					break;
				}
				Err(_would_block) => continue,
			}
		}
		Ok(outcome.await.unwrap_or(PingOutcome::LOST))
	}

	/// Reads every packet the socket receives, for as long as the program runs.
	async fn receive_all(self: Arc<Self>) {
		loop {
			let mut guard = match self.socket.readable().await {
				Ok(guard) => guard,
				Err(e) => {
					crate::logger::debug("Raw ICMP socket", e);
					return;
				}
			};
			loop {
				match receive(self.socket.get_ref(), 0) {
					Ok(r) => self.dispatch(&r),
					Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
						guard.clear_ready();
						break;
					}
					Err(_) => break,
				}
			}
		}
	}

	/// Hands a received packet to the ping it answers, if it answers one of this program's pings.
	fn dispatch(&self, r: &Received) {
		let mut data = &r.data[..r.length];
		if !self.ipv6 {
			// IPv4 raw sockets receive the IP header too.
			let Some(header_length) = data.first().map(|b| (b & 0x0F) as usize * 4) else { return };
			data = data.get(header_length..).unwrap_or(&[]);
		}
		let Some(from) = address_of(&r.from) else { return };
		let (reply, error) = if self.ipv6 { (ICMP6_ECHO_REPLY, [ICMP6_TIME_EXCEEDED, ICMP6_DEST_UNREACHABLE]) } else { (ICMP_ECHO_REPLY, [ICMP_TIME_EXCEEDED, ICMP_DEST_UNREACHABLE]) };
		let Some(&kind) = data.first() else { return };
		// The echo header of the ping this answers, and where that ping was going.
		let (echo, destination) = if kind == reply {
			(data, from)
		} else if error.contains(&kind) {
			// An error carries the start of the packet that caused it: the IP header, then the echo request header.
			let original = data.get(8..).unwrap_or(&[]);
			if self.ipv6 {
				let Some(d) = original.get(24..40) else { return };
				(original.get(40..).unwrap_or(&[]), IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(d).unwrap())))
			} else {
				let Some(header_length) = original.first().map(|b| (b & 0x0F) as usize * 4) else { return };
				let Some(d) = original.get(16..20) else { return };
				(original.get(header_length..).unwrap_or(&[]), IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(d).unwrap())))
			}
		} else {
			return;
		};
		if echo.len() < 8 || echo[4..6] != self.identifier.to_be_bytes() {
			return;
		}
		if kind != reply && echo[0] != if self.ipv6 { ICMP6_ECHO_REQUEST } else { ICMP_ECHO_REQUEST } {
			return;
		}
		let sequence = u16::from_be_bytes([echo[6], echo[7]]);
		let mut pending = self.pending.lock().unwrap();
		if pending.get(&sequence).is_none_or(|p| p.target != destination) {
			return;
		}
		let p = pending.remove(&sequence).unwrap();
		drop(pending);
		let rtt = rtt_ms(p.sent_ns, parse_control(r).received_ns);
		let outcome = if kind == reply || from == p.target {
			// An echo reply, or the destination itself answering "TTL expired".
			PingOutcome { kind: PingOutcomeKind::EchoReply, from: Some(from), rtt_ms: rtt }
		} else if kind == error[0] {
			PingOutcome { kind: PingOutcomeKind::TtlExpired, from: Some(from), rtt_ms: rtt }
		} else {
			PingOutcome::LOST // unreachable
		};
		let _ = p.done.send(outcome);
	}
}

/// The Internet checksum (RFC 1071) of an ICMP message.
fn checksum(data: &[u8]) -> u16 {
	let mut sum: u32 = data.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)]) as u32).sum();
	while sum > 0xFFFF {
		sum = (sum & 0xFFFF) + (sum >> 16);
	}
	!(sum as u16)
}

/// Opens a non-blocking ping socket that sends with the given TTL (hop limit), sets "don't fragment" as Windows does,
/// and reports ICMP errors and receive timestamps.
fn open_datagram(ipv6: bool, ttl: u8) -> io::Result<OwnedFd> {
	let (domain, protocol) = if ipv6 { (libc::AF_INET6, libc::IPPROTO_ICMPV6) } else { (libc::AF_INET, libc::IPPROTO_ICMP) };
	// SAFETY: socket() takes plain integers and returns a new descriptor or -1.
	let fd = unsafe { libc::socket(domain, libc::SOCK_DGRAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC, protocol) };
	if fd < 0 {
		return Err(io::Error::last_os_error());
	}
	// SAFETY: fd is a new descriptor that nothing else owns; OwnedFd closes it when dropped.
	let socket = unsafe { OwnedFd::from_raw_fd(fd) };
	if ipv6 {
		set_option(&socket, libc::IPPROTO_IPV6, libc::IPV6_UNICAST_HOPS, ttl as libc::c_int)?;
		set_option(&socket, libc::IPPROTO_IPV6, libc::IPV6_RECVERR, 1)?;
		set_option(&socket, libc::IPPROTO_IPV6, libc::IPV6_DONTFRAG, 1)?;
	} else {
		set_option(&socket, libc::IPPROTO_IP, libc::IP_TTL, ttl as libc::c_int)?;
		set_option(&socket, libc::IPPROTO_IP, libc::IP_RECVERR, 1)?;
		set_option(&socket, libc::IPPROTO_IP, libc::IP_MTU_DISCOVER, libc::IP_PMTUDISC_DO)?;
	}
	set_option(&socket, libc::SOL_SOCKET, libc::SO_TIMESTAMPNS, 1)?;
	Ok(socket)
}

fn set_option(socket: &OwnedFd, level: libc::c_int, name: libc::c_int, value: libc::c_int) -> io::Result<()> {
	// SAFETY: the value pointer and length describe a live c_int.
	let r = unsafe {
		libc::setsockopt(socket.as_raw_fd(), level, name, &value as *const libc::c_int as *const libc::c_void, size_of::<libc::c_int>() as libc::socklen_t)
	};
	if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

fn set_option_bytes<T>(socket: &OwnedFd, level: libc::c_int, name: libc::c_int, value: &[T]) -> io::Result<()> {
	// SAFETY: the value pointer and length describe a live slice of plain data.
	let r = unsafe { libc::setsockopt(socket.as_raw_fd(), level, name, value.as_ptr() as *const libc::c_void, size_of_val(value) as libc::socklen_t) };
	if r < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// The socket address structure for an IP address (port 0).
fn socket_address(target: IpAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
	// SAFETY: sockaddr_storage is plain data, valid when zeroed, and large enough for either address type.
	let mut address: libc::sockaddr_storage = unsafe { zeroed() };
	let length = match target {
		IpAddr::V4(a) => {
			// SAFETY: sockaddr_storage is larger than and aligned for sockaddr_in.
			let sin = unsafe { &mut *(&mut address as *mut libc::sockaddr_storage as *mut libc::sockaddr_in) };
			sin.sin_family = libc::AF_INET as libc::sa_family_t;
			sin.sin_addr.s_addr = u32::from_ne_bytes(a.octets());
			size_of::<libc::sockaddr_in>()
		}
		IpAddr::V6(a) => {
			// SAFETY: as above, for sockaddr_in6.
			let sin6 = unsafe { &mut *(&mut address as *mut libc::sockaddr_storage as *mut libc::sockaddr_in6) };
			sin6.sin6_family = libc::AF_INET6 as libc::sa_family_t;
			sin6.sin6_addr.s6_addr = a.octets();
			size_of::<libc::sockaddr_in6>()
		}
	};
	(address, length as libc::socklen_t)
}

fn send_to(socket: &OwnedFd, packet: &[u8], target: IpAddr) -> io::Result<()> {
	let (address, length) = socket_address(target);
	// SAFETY: the packet and address pointers and lengths describe live buffers.
	let n = unsafe {
		libc::sendto(socket.as_raw_fd(), packet.as_ptr() as *const libc::c_void, packet.len(), 0, &address as *const libc::sockaddr_storage as *const libc::sockaddr, length)
	};
	if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Sends a packet with its own TTL (hop limit), given in a control message, so pings with different TTLs can share a
/// socket.
fn send_with_ttl(socket: &OwnedFd, packet: &[u8], target: IpAddr, ttl: u8) -> io::Result<()> {
	let (mut address, length) = socket_address(target);
	let (level, kind) = if target.is_ipv6() { (libc::IPPROTO_IPV6, libc::IPV6_HOPLIMIT) } else { (libc::IPPROTO_IP, libc::IP_TTL) };
	// SAFETY (whole block): msghdr points at live buffers during sendmsg; the control buffer is aligned (u64) and larger
	// than CMSG_SPACE of one c_int, and the CMSG macros write inside it.
	unsafe {
		let mut control = [0u64; 4];
		let mut iov = libc::iovec { iov_base: packet.as_ptr() as *mut libc::c_void, iov_len: packet.len() };
		let mut msg: libc::msghdr = zeroed();
		msg.msg_name = &mut address as *mut libc::sockaddr_storage as *mut libc::c_void;
		msg.msg_namelen = length;
		msg.msg_iov = &mut iov;
		msg.msg_iovlen = 1;
		msg.msg_control = control.as_mut_ptr() as *mut libc::c_void;
		msg.msg_controllen = libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) as _;
		let cmsg = libc::CMSG_FIRSTHDR(&msg);
		(*cmsg).cmsg_level = level;
		(*cmsg).cmsg_type = kind;
		(*cmsg).cmsg_len = libc::CMSG_LEN(size_of::<libc::c_int>() as u32) as _;
		std::ptr::write_unaligned(libc::CMSG_DATA(cmsg) as *mut libc::c_int, ttl as libc::c_int);
		let n = libc::sendmsg(socket.as_raw_fd(), &msg, 0);
		if n < 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
	}
}

/// What one recvmsg call returned: the start of the message, who sent it, and its control messages.
struct Received {
	data: [u8; 128],
	length: usize,
	from: libc::sockaddr_storage,
	/// Room for the control messages: a receive timestamp, and an extended error with the sender's address.
	control: [u64; 32],
	control_length: usize,
}

/// Receives one message from the socket, or from its error queue.  Only the start of the message is kept: the headers
/// are all that is needed, and the kernel discards the rest of a datagram that does not fit.
fn receive(socket: &OwnedFd, flags: libc::c_int) -> io::Result<Received> {
	// SAFETY (whole function): Received is plain data, valid when zeroed; msghdr points into it only during recvmsg.
	unsafe {
		let mut r: Received = zeroed();
		let mut iov = libc::iovec { iov_base: r.data.as_mut_ptr() as *mut libc::c_void, iov_len: r.data.len() };
		let mut msg: libc::msghdr = zeroed();
		msg.msg_name = &mut r.from as *mut libc::sockaddr_storage as *mut libc::c_void;
		msg.msg_namelen = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
		msg.msg_iov = &mut iov;
		msg.msg_iovlen = 1;
		msg.msg_control = r.control.as_mut_ptr() as *mut libc::c_void;
		msg.msg_controllen = size_of::<[u64; 32]>() as _;
		let n = libc::recvmsg(socket.as_raw_fd(), &mut msg, flags);
		if n < 0 {
			return Err(io::Error::last_os_error());
		}
		r.length = (n as usize).min(r.data.len());
		r.control_length = msg.msg_controllen as usize;
		Ok(r)
	}
}

/// What the control messages of a received message said.
#[derive(Default)]
struct Control {
	received_ns: Option<i64>,
	/// The ICMP error's origin, type, and the address of the router that sent it.
	error: Option<(u8, u8, Option<IpAddr>)>,
}

fn parse_control(r: &Received) -> Control {
	let mut control = Control::default();
	// SAFETY (whole block): the CMSG macros walk the control buffer that recvmsg filled, within the length it reported;
	// each payload is read with read_unaligned at the size its type guarantees.
	unsafe {
		let mut msg: libc::msghdr = zeroed();
		msg.msg_control = r.control.as_ptr() as *mut libc::c_void;
		msg.msg_controllen = r.control_length as _;
		let mut cmsg = libc::CMSG_FIRSTHDR(&msg);
		while !cmsg.is_null() {
			let c = &*cmsg;
			let data = libc::CMSG_DATA(cmsg);
			if c.cmsg_level == libc::SOL_SOCKET && c.cmsg_type == libc::SCM_TIMESTAMPNS {
				let t = std::ptr::read_unaligned(data as *const libc::timespec);
				control.received_ns = Some(t.tv_sec as i64 * 1_000_000_000 + t.tv_nsec as i64);
			} else if (c.cmsg_level == libc::SOL_IP && c.cmsg_type == libc::IP_RECVERR)
				|| (c.cmsg_level == libc::SOL_IPV6 && c.cmsg_type == libc::IPV6_RECVERR)
			{
				let e = std::ptr::read_unaligned(data as *const libc::sock_extended_err);
				// The sender's address follows the extended error (SO_EE_OFFENDER in the C headers).
				let offender = std::ptr::read_unaligned(data.add(size_of::<libc::sock_extended_err>()) as *const libc::sockaddr_storage);
				control.error = Some((e.ee_origin, e.ee_type, address_of(&offender)));
			}
			cmsg = libc::CMSG_NXTHDR(&msg, cmsg);
		}
	}
	control
}

fn address_of(a: &libc::sockaddr_storage) -> Option<IpAddr> {
	// SAFETY: the family says which address structure the storage holds; both fit inside it.
	unsafe {
		match a.ss_family as libc::c_int {
			libc::AF_INET => {
				let sin = &*(a as *const libc::sockaddr_storage as *const libc::sockaddr_in);
				Some(IpAddr::V4(Ipv4Addr::from(sin.sin_addr.s_addr.to_ne_bytes())))
			}
			libc::AF_INET6 => {
				let sin6 = &*(a as *const libc::sockaddr_storage as *const libc::sockaddr_in6);
				Some(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)))
			}
			_ => None,
		}
	}
}

/// Reads the error queue: a "time exceeded" from a router, or another ICMP error (unreachable and the like, a lost ping
/// at once, as on Windows).  Ok(None) when the queue is empty.
fn receive_error(socket: &OwnedFd, target: IpAddr, sent_ns: i64) -> io::Result<Option<PingOutcome>> {
	let r = match receive(socket, libc::MSG_ERRQUEUE) {
		Ok(r) => r,
		Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(None),
		Err(e) => return Err(e),
	};
	let control = parse_control(&r);
	let Some((origin, kind, from)) = control.error else { return Ok(Some(PingOutcome::LOST)) };
	let time_exceeded = (origin == libc::SO_EE_ORIGIN_ICMP && kind == ICMP_TIME_EXCEEDED)
		|| (origin == libc::SO_EE_ORIGIN_ICMP6 && kind == ICMP6_TIME_EXCEEDED);
	match (time_exceeded, from) {
		(true, Some(from)) => {
			// The destination itself answering "TTL expired" is still the destination.
			let kind = if from == target { PingOutcomeKind::EchoReply } else { PingOutcomeKind::TtlExpired };
			Ok(Some(PingOutcome { kind, from: Some(from), rtt_ms: rtt_ms(sent_ns, control.received_ns) }))
		}
		_ => Ok(Some(PingOutcome::LOST)),
	}
}

/// Reads an echo reply.  Ok(None) for anything that is not the reply to this ping.
fn receive_reply(socket: &OwnedFd, ipv6: bool, sequence: u16, target: IpAddr, sent_ns: i64) -> io::Result<Option<PingOutcome>> {
	let r = receive(socket, 0)?;
	let reply_type = if ipv6 { ICMP6_ECHO_REPLY } else { ICMP_ECHO_REPLY };
	if r.length < 8 || r.data[0] != reply_type || r.data[6..8] != sequence.to_be_bytes() {
		return Ok(None);
	}
	let from = address_of(&r.from).filter(|a| !a.is_unspecified()).unwrap_or(target);
	Ok(Some(PingOutcome { kind: PingOutcomeKind::EchoReply, from: Some(from), rtt_ms: rtt_ms(sent_ns, parse_control(&r).received_ns) }))
}

/// Whole milliseconds between sending and the kernel receiving the reply (truncated, as Windows reports them).
fn rtt_ms(sent_ns: i64, received_ns: Option<i64>) -> i64 {
	let received = received_ns.unwrap_or_else(realtime_ns);
	((received - sent_ns) / 1_000_000).max(0)
}

/// The wall clock in nanoseconds: the clock the kernel's receive timestamps use.
fn realtime_ns() -> i64 {
	// SAFETY: clock_gettime writes one timespec.
	let mut t: libc::timespec = unsafe { zeroed() };
	unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut t) };
	t.tv_sec as i64 * 1_000_000_000 + t.tv_nsec as i64
}

/// This uses the real network, so it runs only when asked: cargo test ping::linux -- --ignored --nocapture
/// (Run it as root with ping sockets turned off, sudo sysctl -w net.ipv4.ping_group_range="1 0", to test raw sockets.)
#[cfg(test)]
mod tests {
	use super::*;

	/// Pings the loopback addresses, then prints every hop to two public DNS servers, all TTLs at once as PingTracer
	/// sends them.  One test, because a raw socket stays registered with the runtime of the test that opened it.
	#[tokio::test]
	#[ignore]
	async fn real_network() {
		let p = IcmpPinger::new(Arc::new(|| 32));
		for target in ["127.0.0.1", "::1"] {
			let target: IpAddr = target.parse().unwrap();
			let outcome = p.ping(target, 64, 1000).await;
			println!("{target}: {outcome:?}");
			assert_eq!(outcome.kind, PingOutcomeKind::EchoReply);
			assert_eq!(outcome.from, Some(target));
		}
		for target in ["8.8.8.8", "2001:4860:4860::8888"] {
			let target: IpAddr = target.parse().unwrap();
			let pings: Vec<_> = (1..=16u8).map(|ttl| p.ping(target, ttl, 2000)).collect();
			println!("{target}:");
			for (ttl, ping) in (1..).zip(pings) {
				println!("  ttl {ttl:2}: {:?}", ping.await);
			}
		}
	}
}
