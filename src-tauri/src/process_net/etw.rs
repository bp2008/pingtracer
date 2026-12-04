//! A real-time event trace session for the Microsoft-Windows-TCPIP provider, decoding the few events that say which
//! process sends to or receives from which remote address, and how much.
//!
//! The events' fields are found through each event's schema (TdhGetEventInformation, cached per event id and version)
//! rather than fixed offsets, so a Windows version that adds fields does not break decoding.  The provider is told to send
//! only those events (an event id filter), which keeps the cost low even while a lot of data is transferred.

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
use windows_sys::Win32::System::Diagnostics::Etw::{
	CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, ENABLE_TRACE_PARAMETERS, ENABLE_TRACE_PARAMETERS_VERSION_2, EVENT_CONTROL_CODE_ENABLE_PROVIDER,
	EVENT_FILTER_DESCRIPTOR, EVENT_FILTER_TYPE_EVENT_ID, EVENT_HEADER_FLAG_32_BIT_HEADER, EVENT_PROPERTY_INFO, EVENT_RECORD,
	EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE, EnableTraceEx2, OpenTraceW,
	PROCESS_TRACE_MODE_EVENT_RECORD, PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE, ProcessTrace, PropertyParamCount,
	PropertyParamLength, PropertyStruct, QueryAllTracesW, StartTraceW, TRACE_EVENT_INFO, TdhGetEventInformation, WNODE_FLAG_TRACED_GUID,
};

/// Microsoft-Windows-TCPIP.
const TCPIP_PROVIDER: windows_sys::core::GUID = windows_sys::core::GUID::from_u128(0x2F07E2EE_15DB_40F1_90EF_9D7BA282188A);
/// The provider's SendPath, ReceivePath and ConnectPath keywords.
const KEYWORDS: u64 = 0x1_0000_0000 | 0x2_0000_0000 | 0x4_0000_0000;
const TRACE_LEVEL_VERBOSE: u8 = 5;

const EV_ACCEPT_COMPLETE: u16 = 1017; // TcpAcceptListenerComplete
const EV_CONNECT_COMPLETE: u16 = 1033; // TcpConnectTcbComplete
const EV_TCP_RECEIVE: u16 = 1074; // TcpDataTransferReceive
const EV_UDP_SEND: u16 = 1169; // UdpEndpointSendMessages
const EV_UDP_RECEIVE: u16 = 1170; // UdpEndpointReceiveMessages
const EV_TCP_RUNDOWN: u16 = 1300; // TcpConnectionRundown: every open connection, when tracing starts
/// TcpSendPosted: each send by the program, with its size.  (TcpDataTransferSend reports 0 bytes for some sends.)
const EV_TCP_SEND: u16 = 1159;
const EVENT_IDS: [u16; 7] = [EV_ACCEPT_COMPLETE, EV_CONNECT_COMPLETE, EV_TCP_RECEIVE, EV_UDP_SEND, EV_UDP_RECEIVE, EV_TCP_RUNDOWN, EV_TCP_SEND];

const SESSION_PREFIX: &str = "PingTracer network activity, process ";

/// What the trace reports.
#[derive(Clone, Copy, Debug)]
pub enum NetEvent {
	Udp { pid: u32, remote: SocketAddr, sent: bool, bytes: u32 },
	/// A TCP connection (identified by its control block address) belongs to a process and remote address.
	TcpOpen { tcb: u64, pid: u32, remote: SocketAddr },
	TcpData { tcb: u64, sent: bool, bytes: u32 },
}

/// Events seen and events the trace could not decode, for diagnostics.
pub static EVENTS_SEEN: AtomicU64 = AtomicU64::new(0);
pub static EVENTS_UNDECODED: AtomicU64 = AtomicU64::new(0);

pub struct Tracer {
	handle: CONTROLTRACE_HANDLE,
	name: Vec<u16>,
	thread: Option<std::thread::JoinHandle<()>>,
}

fn wide(s: &str) -> Vec<u16> {
	s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// An EVENT_TRACE_PROPERTIES followed by room for the session and file names, in an 8-byte aligned buffer.
struct Properties(Vec<u64>);

impl Properties {
	const NAMES_BYTES: usize = 2 * 1024 * 2;

	fn new() -> Properties {
		let size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() + Self::NAMES_BYTES;
		let mut p = Properties(vec![0u64; size.div_ceil(8)]);
		let props = p.props();
		props.Wnode.BufferSize = size as u32;
		props.LoggerNameOffset = std::mem::size_of::<EVENT_TRACE_PROPERTIES>() as u32;
		props.LogFileNameOffset = (std::mem::size_of::<EVENT_TRACE_PROPERTIES>() + Self::NAMES_BYTES / 2) as u32;
		p
	}

	fn props(&mut self) -> &mut EVENT_TRACE_PROPERTIES {
		// SAFETY: the buffer is larger than the structure and suitably aligned.
		unsafe { &mut *(self.0.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES) }
	}

	fn ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
		self.0.as_mut_ptr() as *mut EVENT_TRACE_PROPERTIES
	}

	fn logger_name(&self) -> String {
		// SAFETY: LoggerNameOffset points into the buffer, at a string ending with a zero (or zeros, if none was written).
		unsafe {
			let base = self.0.as_ptr() as *const u8;
			let props = &*(base as *const EVENT_TRACE_PROPERTIES);
			let start = base.add(props.LoggerNameOffset as usize) as *const u16;
			let max = (self.0.len() * 8 - props.LoggerNameOffset as usize) / 2;
			let s = std::slice::from_raw_parts(start, max);
			let len = s.iter().position(|&c| c == 0).unwrap_or(max);
			String::from_utf16_lossy(&s[..len])
		}
	}
}

fn stop_session_named(name: &[u16]) -> u32 {
	let mut p = Properties::new();
	// SAFETY: a valid properties buffer and a zero-terminated name.
	unsafe { ControlTraceW(CONTROLTRACE_HANDLE { Value: 0 }, name.as_ptr(), p.ptr(), EVENT_TRACE_CONTROL_STOP) }
}

/// Stops sessions left behind by PingTracer processes that ended without stopping them (a trace session outlives its
/// process, and Windows allows only 64 at once).
fn stop_abandoned_sessions() {
	const MAX: usize = 64;
	let mut buffers: Vec<Properties> = (0..MAX).map(|_| Properties::new()).collect();
	let mut ptrs: Vec<*mut EVENT_TRACE_PROPERTIES> = buffers.iter_mut().map(|b| b.ptr()).collect();
	let mut count = 0u32;
	// SAFETY: MAX valid, separately allocated property buffers.
	let r = unsafe { QueryAllTracesW(ptrs.as_mut_ptr(), MAX as u32, &mut count) };
	if r != ERROR_SUCCESS && r != windows_sys::Win32::Foundation::ERROR_MORE_DATA {
		return;
	}
	let alive: std::collections::HashSet<u32> = super::tables::processes().into_iter().map(|(pid, _)| pid).collect();
	for b in buffers.iter().take(count as usize) {
		let name = b.logger_name();
		let Some(pid) = name.strip_prefix(SESSION_PREFIX).and_then(|p| p.trim().parse::<u32>().ok()) else { continue };
		if pid != std::process::id() && !alive.contains(&pid) {
			let r = stop_session_named(&wide(&name));
			crate::logger::info(format!("Stopped the abandoned trace session \"{name}\" (result {r})."));
		}
	}
}

impl Tracer {
	/// Starts the trace session and a thread that receives its events, calling `sink` for each one.
	pub fn start() -> Result<Tracer, String> {
		stop_abandoned_sessions();
		let name = wide(&format!("{SESSION_PREFIX}{}", std::process::id()));
		let mut handle = CONTROLTRACE_HANDLE { Value: 0 };
		let mut r = Self::start_session(&name, &mut handle);
		if r == ERROR_ALREADY_EXISTS {
			stop_session_named(&name);
			r = Self::start_session(&name, &mut handle);
		}
		if r != ERROR_SUCCESS {
			return Err(describe_error("start a network trace session", r));
		}
		let mut tracer = Tracer { handle, name, thread: None };

		// Receive events before enabling the provider, so that the connections it lists when enabled are not missed.
		let mut logfile: EVENT_TRACE_LOGFILEW = unsafe { std::mem::zeroed() };
		logfile.LoggerName = tracer.name.as_mut_ptr();
		logfile.Anonymous1.ProcessTraceMode = PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
		logfile.Anonymous2.EventRecordCallback = Some(on_event_record);
		// SAFETY: the structure is filled in as OpenTraceW requires; the name outlives the call.
		let trace = unsafe { OpenTraceW(&mut logfile) };
		if trace.Value == u64::MAX {
			let e = std::io::Error::last_os_error();
			tracer.stop_session();
			return Err(format!("Unable to receive network trace events: {e}"));
		}
		tracer.thread = Some(
			std::thread::Builder::new()
				.name("network trace".into())
				.spawn(move || {
					let handles = [PROCESSTRACE_HANDLE { Value: trace.Value }];
					// SAFETY: returns when the session stops; the handle is closed after.
					unsafe {
						ProcessTrace(handles.as_ptr(), 1, std::ptr::null(), std::ptr::null());
						CloseTrace(handles[0]);
					}
				})
				.map_err(|e| e.to_string())?,
		);

		// Only the events used here: [FilterIn, Reserved, Count (u16), ids (u16 each)].
		let mut filter: Vec<u8> = vec![1, 0];
		filter.extend_from_slice(&(EVENT_IDS.len() as u16).to_le_bytes());
		for id in EVENT_IDS {
			filter.extend_from_slice(&id.to_le_bytes());
		}
		let mut desc = EVENT_FILTER_DESCRIPTOR { Ptr: filter.as_ptr() as u64, Size: filter.len() as u32, Type: EVENT_FILTER_TYPE_EVENT_ID };
		let params = ENABLE_TRACE_PARAMETERS {
			Version: ENABLE_TRACE_PARAMETERS_VERSION_2,
			EnableFilterDesc: &mut desc,
			FilterDescCount: 1,
			..Default::default()
		};
		// SAFETY: the parameters and the filter they point to outlive the call.
		let r = unsafe { EnableTraceEx2(tracer.handle, &TCPIP_PROVIDER, EVENT_CONTROL_CODE_ENABLE_PROVIDER, TRACE_LEVEL_VERBOSE, KEYWORDS, 0, 0, &params) };
		if r != ERROR_SUCCESS {
			tracer.stop();
			return Err(describe_error("trace network activity", r));
		}
		Ok(tracer)
	}

	fn start_session(name: &[u16], handle: &mut CONTROLTRACE_HANDLE) -> u32 {
		let mut p = Properties::new();
		let props = p.props();
		props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
		props.Wnode.ClientContext = 1; // QueryPerformanceCounter time stamps
		props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE;
		props.BufferSize = 64; // KB
		props.MinimumBuffers = 4;
		props.MaximumBuffers = 64;
		props.FlushTimer = 1; // seconds: deliver events at least this often
		// SAFETY: a valid properties buffer with room for the name, which StartTraceW copies there.
		unsafe { StartTraceW(handle, name.as_ptr(), p.ptr()) }
	}

	fn stop_session(&mut self) {
		let mut p = Properties::new();
		// SAFETY: a valid properties buffer.
		unsafe {
			ControlTraceW(self.handle, std::ptr::null(), p.ptr(), EVENT_TRACE_CONTROL_STOP);
		}
	}

	/// Stops the session and waits for the receiving thread to end.
	pub fn stop(mut self) {
		self.stop_session();
		if let Some(t) = self.thread.take() {
			let _ = t.join();
		}
	}
}

fn describe_error(what: &str, code: u32) -> String {
	if code == ERROR_ACCESS_DENIED {
		format!(
			"Windows did not allow PingTracer to {what}, so only TCP connections are found, without traffic figures. \
			 To find UDP traffic too (which most games use), run PingTracer as administrator, or add your Windows account \
			 to the \"Performance Log Users\" group and sign in again."
		)
	} else {
		format!("Unable to {what} (error {code}), so only TCP connections are found, without traffic figures.")
	}
}

// ----- Decoding -----

#[derive(Clone, Copy)]
enum Size {
	Fixed(usize),
	Pointer,
	/// The length is the value of an earlier property.
	FromProperty(usize),
	/// A string ending with a zero of this many bytes per character.
	ZeroTerminated(usize),
	/// Something this decoder does not handle; fields after it cannot be found.
	Unsupported,
}

/// Where the fields this module uses are, in one event's properties.
struct Schema {
	sizes: Vec<Size>,
	pid: Option<usize>,
	bytes: Option<usize>,
	tcb: Option<usize>,
	remote: Option<usize>,
	status: Option<usize>,
}

thread_local! {
	/// Schemas by (event id, version); None if the event could not be described.  Used only on the trace thread.
	static SCHEMAS: std::cell::RefCell<HashMap<(u16, u8), Option<Schema>>> = std::cell::RefCell::new(HashMap::new());
}

unsafe fn read_wstr(p: *const u16) -> String {
	let mut len = 0;
	// SAFETY (caller): `p` points to a string ending with a zero.
	unsafe {
		while *p.add(len) != 0 {
			len += 1;
		}
		String::from_utf16_lossy(std::slice::from_raw_parts(p, len))
	}
}

/// Describes an event's top-level properties with TdhGetEventInformation.
unsafe fn build_schema(rec: *const EVENT_RECORD) -> Option<Schema> {
	// SAFETY (caller): `rec` is the record ProcessTrace passed to the callback.
	unsafe {
		let mut size = 0u32;
		if TdhGetEventInformation(rec, 0, std::ptr::null(), std::ptr::null_mut(), &mut size) != ERROR_INSUFFICIENT_BUFFER {
			return None;
		}
		let mut buf = vec![0u64; (size as usize).div_ceil(8)];
		let info = buf.as_mut_ptr() as *mut TRACE_EVENT_INFO;
		if TdhGetEventInformation(rec, 0, std::ptr::null(), info, &mut size) != ERROR_SUCCESS {
			return None;
		}
		let base = info as *const u8;
		let count = (*info).TopLevelPropertyCount as usize;
		let props = std::ptr::addr_of!((*info).EventPropertyInfoArray) as *const EVENT_PROPERTY_INFO;
		let mut s = Schema { sizes: Vec::with_capacity(count), pid: None, bytes: None, tcb: None, remote: None, status: None };
		for i in 0..count {
			let p = &*props.add(i);
			let name = read_wstr(base.add(p.NameOffset as usize) as *const u16);
			let flags = p.Flags;
			let in_type = p.Anonymous1.nonStructType.InType as i32;
			let size = if flags & PropertyStruct != 0 || flags & PropertyParamCount != 0 || p.Anonymous2.count != 1 {
				Size::Unsupported
			} else if flags & PropertyParamLength != 0 {
				Size::FromProperty(p.Anonymous3.lengthPropertyIndex as usize)
			} else {
				use windows_sys::Win32::System::Diagnostics::Etw::*;
				match in_type {
					TDH_INTYPE_INT8 | TDH_INTYPE_UINT8 | TDH_INTYPE_ANSICHAR => Size::Fixed(1),
					TDH_INTYPE_INT16 | TDH_INTYPE_UINT16 | TDH_INTYPE_UNICODECHAR => Size::Fixed(2),
					TDH_INTYPE_INT32 | TDH_INTYPE_UINT32 | TDH_INTYPE_HEXINT32 | TDH_INTYPE_BOOLEAN | TDH_INTYPE_FLOAT => Size::Fixed(4),
					TDH_INTYPE_INT64 | TDH_INTYPE_UINT64 | TDH_INTYPE_HEXINT64 | TDH_INTYPE_DOUBLE | TDH_INTYPE_FILETIME => Size::Fixed(8),
					TDH_INTYPE_GUID | TDH_INTYPE_SYSTEMTIME => Size::Fixed(16),
					TDH_INTYPE_POINTER | TDH_INTYPE_SIZET => Size::Pointer,
					TDH_INTYPE_BINARY => Size::Fixed(p.Anonymous3.length as usize),
					TDH_INTYPE_UNICODESTRING => Size::ZeroTerminated(2),
					TDH_INTYPE_ANSISTRING => Size::ZeroTerminated(1),
					_ => Size::Unsupported,
				}
			};
			match name.as_str() {
				"Pid" | "ProcessId" => s.pid = Some(i),
				"NumBytes" | "BytesSent" => s.bytes = Some(i),
				"Tcb" => s.tcb = Some(i),
				"RemoteAddress" | "RemoteSockAddr" => s.remote = Some(i),
				"Status" => s.status = Some(i),
				_ => {}
			}
			s.sizes.push(size);
		}
		Some(s)
	}
}

/// The byte range of each property up to `last`, or None if one could not be measured.
fn locate(s: &Schema, data: &[u8], pointer: usize, last: usize) -> Option<Vec<(usize, usize)>> {
	let mut ranges = Vec::with_capacity(last + 1);
	let mut off = 0usize;
	for i in 0..=last.min(s.sizes.len().saturating_sub(1)) {
		let len = match s.sizes[i] {
			Size::Fixed(n) => n,
			Size::Pointer => pointer,
			Size::FromProperty(j) => {
				let &(o, l) = ranges.get(j)?;
				uint(&data[o..o + l])? as usize
			}
			Size::ZeroTerminated(w) => {
				let mut n = 0;
				loop {
					let c = data.get(off + n..off + n + w)?;
					n += w;
					if c.iter().all(|&b| b == 0) {
						break;
					}
				}
				n
			}
			Size::Unsupported => return None,
		};
		if off + len > data.len() {
			return None;
		}
		ranges.push((off, len));
		off += len;
	}
	Some(ranges)
}

/// A little-endian unsigned integer of 1, 2, 4 or 8 bytes.
fn uint(b: &[u8]) -> Option<u64> {
	Some(match b.len() {
		1 => b[0] as u64,
		2 => u16::from_le_bytes(b.try_into().ok()?) as u64,
		4 => u32::from_le_bytes(b.try_into().ok()?) as u64,
		8 => u64::from_le_bytes(b.try_into().ok()?),
		_ => return None,
	})
}

/// A SOCKADDR_IN or SOCKADDR_IN6.  IPv4 addresses mapped into IPv6 are returned as IPv4.
pub fn parse_sockaddr(b: &[u8]) -> Option<SocketAddr> {
	if b.len() < 8 {
		return None;
	}
	let family = u16::from_le_bytes([b[0], b[1]]);
	let port = u16::from_be_bytes([b[2], b[3]]);
	match family {
		2 => Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::new(b[4], b[5], b[6], b[7])), port)),
		23 if b.len() >= 24 => {
			let bytes: [u8; 16] = b[8..24].try_into().ok()?;
			Some(SocketAddr::new(Ipv6Addr::from(bytes).to_canonical(), port))
		}
		_ => None,
	}
}

fn decode(rec: &EVENT_RECORD, s: &Schema) -> Option<NetEvent> {
	let id = rec.EventHeader.EventDescriptor.Id;
	let pointer = if rec.EventHeader.Flags as u32 & EVENT_HEADER_FLAG_32_BIT_HEADER != 0 { 4 } else { 8 };
	if rec.UserData.is_null() {
		return None;
	}
	// SAFETY: ProcessTrace guarantees UserData holds UserDataLength bytes during the callback.
	let data = unsafe { std::slice::from_raw_parts(rec.UserData as *const u8, rec.UserDataLength as usize) };
	let wanted: Vec<usize> = match id {
		EV_UDP_SEND | EV_UDP_RECEIVE => vec![s.pid?, s.bytes?, s.remote?],
		EV_TCP_RUNDOWN => vec![s.tcb?, s.pid?, s.remote?],
		EV_CONNECT_COMPLETE | EV_ACCEPT_COMPLETE => vec![s.tcb?, s.pid?, s.remote?, s.status?],
		EV_TCP_SEND | EV_TCP_RECEIVE => vec![s.tcb?, s.bytes?],
		_ => return None,
	};
	let ranges = locate(s, data, pointer, *wanted.iter().max()?)?;
	let field = |i: usize| -> &[u8] {
		let (o, l) = ranges[i];
		&data[o..o + l]
	};
	let int = |i: Option<usize>| -> Option<u64> { uint(field(i?)) };
	match id {
		EV_UDP_SEND | EV_UDP_RECEIVE => Some(NetEvent::Udp {
			pid: int(s.pid)? as u32,
			remote: parse_sockaddr(field(s.remote?))?,
			sent: id == EV_UDP_SEND,
			bytes: int(s.bytes)? as u32,
		}),
		EV_TCP_RUNDOWN | EV_CONNECT_COMPLETE | EV_ACCEPT_COMPLETE => {
			if id != EV_TCP_RUNDOWN && int(s.status)? != 0 {
				return None; // the connection failed
			}
			Some(NetEvent::TcpOpen { tcb: int(s.tcb)?, pid: int(s.pid)? as u32, remote: parse_sockaddr(field(s.remote?))? })
		}
		EV_TCP_SEND | EV_TCP_RECEIVE => Some(NetEvent::TcpData { tcb: int(s.tcb)?, sent: id == EV_TCP_SEND, bytes: int(s.bytes)? as u32 }),
		_ => None,
	}
}

unsafe extern "system" fn on_event_record(rec: *mut EVENT_RECORD) {
	// SAFETY: ProcessTrace passes a valid record for the duration of the call.
	let r = unsafe { &*rec };
	let g = &r.EventHeader.ProviderId;
	let t = &TCPIP_PROVIDER;
	if (g.data1, g.data2, g.data3, g.data4) != (t.data1, t.data2, t.data3, t.data4) {
		return;
	}
	EVENTS_SEEN.fetch_add(1, Ordering::Relaxed);
	let key = (r.EventHeader.EventDescriptor.Id, r.EventHeader.EventDescriptor.Version);
	let event = SCHEMAS.with(|cache| {
		let mut cache = cache.borrow_mut();
		// SAFETY: as above.
		let schema = cache.entry(key).or_insert_with(|| unsafe { build_schema(rec) });
		schema.as_ref().and_then(|s| decode(r, s))
	});
	match event {
		Some(e) => super::flows::on_event(e),
		None => {
			EVENTS_UNDECODED.fetch_add(1, Ordering::Relaxed);
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_socket_addresses() {
		let v4 = [2, 0, 0x01, 0xbb, 8, 8, 4, 4, 0, 0, 0, 0, 0, 0, 0, 0];
		assert_eq!(parse_sockaddr(&v4), Some("8.8.4.4:443".parse().unwrap()));
		let mut v6 = vec![23, 0, 0x00, 0x35, 0, 0, 0, 0];
		v6.extend_from_slice(&"2600:6c67:3f00:300::ffdf".parse::<Ipv6Addr>().unwrap().octets());
		v6.extend_from_slice(&[0, 0, 0, 0]);
		assert_eq!(parse_sockaddr(&v6), Some("[2600:6c67:3f00:300::ffdf]:53".parse().unwrap()));
		let mut mapped = vec![23, 0, 0x6e, 0x24, 0, 0, 0, 0];
		mapped.extend_from_slice(&"::ffff:127.0.0.1".parse::<Ipv6Addr>().unwrap().octets());
		mapped.extend_from_slice(&[0, 0, 0, 0]);
		assert_eq!(parse_sockaddr(&mapped), Some("127.0.0.1:28196".parse().unwrap()));
	}
}
