//! Reads .ptrc files (see [`super::data_file`]), either into a new read-only session or appended to an existing session (to
//! rebuild a configuration's history from its segments).

use super::data_file::*;
use super::records::*;
use super::session::MonitoringSession;
use std::io::{self, BufReader, Read};
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

pub struct LoadResult {
	pub session: Arc<MonitoringSession>,
	/// True if the file ended in the middle of a block (e.g. after a crash).  Everything before it was loaded.
	pub truncated: bool,
}

/// Loads a file into a new read-only session (for viewing one saved file).
pub fn load(path: &Path) -> io::Result<LoadResult> {
	let mut r = BufReader::with_capacity(1 << 16, open_read(path)?);
	let h = read_header(&mut r)?;
	let session = MonitoringSession::new(
		h.target.unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
		&h.display_name,
		h.mode,
		h.interval_ms,
		h.timeout_ms,
		h.start_unix_ms,
		true,
		Some(&h.host_key),
	);
	read_body(session, r, h)
}

/// Appends a file's data to `session`.  Addresses are matched by IP, so the file's address ids need not agree with the
/// session's.  Records must be appended in time order, so call this for a session's files oldest first.
pub fn load_into(session: &Arc<MonitoringSession>, path: &Path) -> io::Result<LoadResult> {
	let mut r = BufReader::with_capacity(1 << 16, open_read(path)?);
	let h = read_header(&mut r)?;
	read_body(Arc::clone(session), r, h)
}

fn read_body<R: Read>(session: Arc<MonitoringSession>, after_header: R, h: Header) -> io::Result<LoadResult> {
	if let Some(t) = h.target.filter(|t| !t.is_unspecified()) {
		session.note_target(t);
	}
	// Version 3 times are relative to the file's start; version 4 times are absolute.
	let file_to_unix = if h.version == LEGACY_VERSION { h.start_unix_ms } else { 0 };
	let mut sink = BlockSink { session: &session, file_to_unix, unix_to_session: -session.start_unix_ms, address_map: Vec::new() };
	// `Box<dyn Read>` lets one variable hold either reader type (decompressing or not).
	let body: Box<dyn Read> = match h.compression {
		Compression::None => Box::new(after_header),
		Compression::Brotli => Box::new(brotli::Decompressor::new(after_header, 1 << 16)),
	};
	let mut body = BufReader::with_capacity(1 << 16, body);
	let mut buf = Vec::new();
	let mut truncated = false;
	let result: io::Result<()> = (|| {
		loop {
			let mut t = [0u8; 1];
			// The end of the data between blocks is a clean end: a segment that is still being written (or that was left
			// unfinished by a crash) ends with a flushed but unfinished Brotli stream, which the decompressor reports as an
			// error when it runs out of input.
			if !matches!(body.read(&mut t), Ok(1)) {
				return Ok(());
			}
			let typ = t[0];
			let length: u64 = if h.version == LEGACY_VERSION {
				let mut lb = [0u8; 4];
				if read_fully(&mut body, &mut lb)? < 4 {
					truncated = true;
					return Ok(());
				}
				u32::from_le_bytes(lb) as u64
			} else {
				match read_varint(&mut body)? {
					Some(v) => v,
					None => {
						truncated = true;
						return Ok(());
					}
				}
			};
			if length > MAX_BLOCK_LENGTH {
				return Err(io::Error::new(io::ErrorKind::InvalidData, "Block too long."));
			}
			buf.resize(length as usize, 0);
			if read_fully(&mut body, &mut buf)? < buf.len() {
				truncated = true;
				return Ok(());
			}
			if h.version == LEGACY_VERSION {
				sink.legacy_block(typ, &buf)?;
			} else {
				sink.block(typ, &buf)?;
			}
		}
	})();
	if result.is_err() {
		// A partial or damaged block at the end (e.g. after a crash, or while another process is writing the file).
		truncated = true;
	}
	Ok(LoadResult { session, truncated })
}

/// Reads until `buf` is full or the stream ends; returns the number of bytes read.
fn read_fully(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
	let mut n = 0;
	while n < buf.len() {
		match r.read(&mut buf[n..]) {
			Ok(0) => break,
			Ok(k) => n += k,
			Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
			Err(e) => return Err(e),
		}
	}
	Ok(n)
}

/// Reads a varint.  Ok(None) at a clean or partial end of stream.
fn read_varint(r: &mut impl Read) -> io::Result<Option<u64>> {
	let mut v = 0u64;
	let mut shift = 0;
	loop {
		let mut b = [0u8; 1];
		if r.read(&mut b)? == 0 {
			return Ok(None);
		}
		v |= ((b[0] & 0x7F) as u64) << shift;
		if b[0] < 0x80 {
			return Ok(Some(v));
		}
		shift += 7;
		if shift > 63 {
			return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid varint."));
		}
	}
}

/// Applies decoded blocks to a session.
struct BlockSink<'a> {
	session: &'a Arc<MonitoringSession>,
	file_to_unix: i64,
	unix_to_session: i64,
	/// File address id -> session address id.
	address_map: Vec<u16>,
}

impl BlockSink<'_> {
	fn map_address(&self, file_id: u16) -> u16 {
		if file_id == ADDR_NONE {
			return ADDR_NONE;
		}
		self.address_map.get(file_id as usize).copied().unwrap_or(ADDR_NONE)
	}

	fn add_address(&mut self, file_id: u16, ip: IpAddr) {
		let sid = self.session.load_address(ip);
		let i = file_id as usize;
		if self.address_map.len() <= i {
			self.address_map.resize(i + 1, ADDR_NONE);
		}
		self.address_map[i] = sid;
	}

	fn block(&mut self, typ: u8, b: &[u8]) -> io::Result<()> {
		match typ {
			BLOCK_ADDRESS | BLOCK_HOSTNAME | BLOCK_ROUTE_EVENT => self.common_block(typ, b),
			BLOCK_STATE => {
				if let Some(&ttl) = b.first() {
					self.session.load_destination_ttl(ttl);
				}
				Ok(())
			}
			BLOCK_RECORDS => {
				if b.len() < 10 {
					return Err(io::Error::new(io::ErrorKind::InvalidData, "Records block too short."));
				}
				let mut r = ByteReader::new(b);
				let ttl = r.u8()?;
				let base = r.i64()?;
				let count = r.varint()?;
				if count > b.len() as u64 {
					return Err(io::Error::new(io::ErrorKind::InvalidData, "Invalid record count."));
				}
				let count = count as usize;
				let mut times = Vec::with_capacity(count);
				let (mut t, mut d) = (base, 0i64);
				for _ in 0..count {
					d += unzigzag(r.varint()?);
					t += d;
					times.push(t);
				}
				let mut rtts = Vec::with_capacity(count);
				let mut c = 0i64;
				for _ in 0..count {
					c += unzigzag(r.varint()?);
					rtts.push(if c <= 0 { RTT_LOST } else if c - 1 > MAX_RTT as i64 { MAX_RTT } else { (c - 1) as u16 });
				}
				let mut samples = Vec::with_capacity(count);
				for k in 0..count {
					let a = r.varint()?;
					let addr = if a == 0 { ADDR_NONE } else { self.map_address(((a - 1) & 0xFFFF) as u16) };
					samples.push(PingSample::new(times[k] + self.unix_to_session, rtts[k], addr));
				}
				self.session.load_records(ttl, &samples);
				Ok(())
			}
			_ => Ok(()),
		}
	}

	fn legacy_block(&mut self, typ: u8, b: &[u8]) -> io::Result<()> {
		match typ {
			BLOCK_ADDRESS | BLOCK_HOSTNAME | BLOCK_ROUTE_EVENT => self.common_block(typ, b),
			BLOCK_RECORDS => {
				if b.len() < 11 {
					return Err(io::Error::new(io::ErrorKind::InvalidData, "Records block too short."));
				}
				let ttl = b[0];
				let base = i64::from_le_bytes(b[1..9].try_into().unwrap()) + self.file_to_unix;
				let count = u16::from_le_bytes(b[9..11].try_into().unwrap()) as usize;
				if 11 + count * 6 > b.len() {
					return Err(io::Error::new(io::ErrorKind::InvalidData, "Records block too short."));
				}
				let mut samples = Vec::with_capacity(count);
				for k in 0..count {
					let o = 11 + k * 6;
					let t = base + u16::from_le_bytes(b[o..o + 2].try_into().unwrap()) as i64;
					let rtt = u16::from_le_bytes(b[o + 2..o + 4].try_into().unwrap());
					let addr = self.map_address(u16::from_le_bytes(b[o + 4..o + 6].try_into().unwrap()));
					if rtt > MAX_RTT && rtt != RTT_LOST {
						continue;
					}
					samples.push(PingSample::new(t + self.unix_to_session, rtt, addr));
				}
				self.session.load_records(ttl, &samples);
				Ok(())
			}
			_ => Ok(()),
		}
	}

	fn common_block(&mut self, typ: u8, b: &[u8]) -> io::Result<()> {
		let mut r = ByteReader::new(b);
		match typ {
			BLOCK_ADDRESS => {
				let id = r.u16()?;
				if let Some(ip) = r.ip()? {
					if id != ADDR_NONE {
						self.add_address(id, ip);
					}
				}
			}
			BLOCK_HOSTNAME => {
				let id = r.u16()?;
				let host = r.string()?;
				let sid = self.map_address(id);
				if sid != ADDR_NONE {
					self.session.load_hostname(sid, &host);
				}
			}
			BLOCK_ROUTE_EVENT => {
				let t = r.i64()? + self.file_to_unix;
				let kind = r.u8()?;
				let ttl = r.u8()?;
				let mut value = r.u16()?;
				let initial = r.u8()? != 0;
				let Some(kind) = RouteEventKind::from_u8(kind) else { return Ok(()) };
				if kind != RouteEventKind::DestinationTtl {
					value = self.map_address(value);
					if value == ADDR_NONE {
						return Ok(());
					}
				}
				self.session.load_route_event(RouteEvent { time_ms: t + self.unix_to_session, kind, ttl, value, initial });
			}
			_ => {}
		}
		Ok(())
	}
}
