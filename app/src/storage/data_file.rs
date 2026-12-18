//! Constants and helpers for the .ptrc file format, shared with the .NET build.
//!
//! A file holds one **segment**: the data recorded for one host of one ping configuration during one run, within one local
//! calendar day.  A run that spans midnight continues in a new segment, and Start always begins a new segment, so old data
//! can be discarded by deleting whole files and no file ever needs to be modified after it is closed.
//!
//! Version 4 layout.  The header is never compressed:
//! ```text
//! Header:
//!   "PTRC"           4 bytes
//!   Version          u16  (= 4)
//!   Compression      u8   (0 = none, 1 = Brotli)
//!   Flags            u8   (reserved, 0)
//!   StartUnixMs      i64  when the segment began
//!   EndUnixMs        i64  latest record or event time written so far (0 = none).  Rewritten in place at each flush.
//!   InfoLength       u32  length of the info section that follows (readers skip fields they do not know)
//!   Info:
//!     Mode           u8   (1 = traceroute, 2 = direct)
//!     IntervalMs     i32
//!     TimeoutMs      i32
//!     TargetAddress  u8 length (4 or 16) + bytes
//!     DisplayName    u16 length + UTF-8
//!     ConfigGuid     u16 length + UTF-8
//!     HostKey        u16 length + UTF-8
//! Body (compressed as one stream): a sequence of blocks
//!   Type u8, BodyLength varint, Body
//!   0x10 Address     id u16, address (u8 length + bytes)
//!   0x11 Hostname    id u16, u16 length + UTF-8
//!   0x12 Records     ttl u8, baseTimeUnixMs i64, count varint, then three columns of count varints each:
//!                    time:    zigzag(d[k] - d[k-1]) where d[k] = t[k] - t[k-1], t[-1] = baseTime, d[-1] = 0
//!                    rtt:     zigzag(c[k] - c[k-1]) where c = 0 for a lost ping, else rtt + 1; c[-1] = 0
//!                    address: (addressId + 1) mod 65536, so "no address" is 0
//!   0x13 RouteEvent  timeUnixMs i64, kind u8, ttl u8, value u16, initial u8
//!   0x14 State       destinationTtl u8
//! ```
//! All fixed-size integers are little-endian and all times are absolute Unix milliseconds.  Every segment begins with the
//! complete address table.  Unknown block types are skipped.  A crash can leave a partial block at the end, which readers
//! ignore.  Version 3 files (single-session files with session-relative times and no compression) can still be read.

use super::session::SessionMode;
#[cfg(test)]
use crate::clock::local;
use std::fs::File;
use std::io::{self, Read};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

pub const MAGIC: &[u8; 4] = b"PTRC";
pub const CURRENT_VERSION: u16 = 4;
pub const LEGACY_VERSION: u16 = 3;
pub const FILE_EXTENSION: &str = ".ptrc";
/// Byte offset of the EndUnixMs header field in a version 4 file.
#[cfg(test)]
pub const END_TIME_OFFSET: u64 = 16;
/// Brotli quality used when writing.  Quality 5 to 6 compressed PingTracer data best per CPU cost in testing.
#[cfg(test)]
pub const BROTLI_QUALITY: u32 = 5;
/// Brotli window (log2 bytes).
#[cfg(test)]
pub const BROTLI_WINDOW: u32 = 22;

pub const BLOCK_ADDRESS: u8 = 0x10;
pub const BLOCK_HOSTNAME: u8 = 0x11;
pub const BLOCK_RECORDS: u8 = 0x12;
pub const BLOCK_ROUTE_EVENT: u8 = 0x13;
pub const BLOCK_STATE: u8 = 0x14;

#[cfg(test)]
pub const MAX_RECORDS_PER_BLOCK: usize = 8192;
/// Largest block body a reader accepts (protects against garbage lengths).
pub const MAX_BLOCK_LENGTH: u64 = 1 << 24;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compression {
	None = 0,
	Brotli = 1,
}

/// Builds a file name for a new segment.  Names sort by start time.
#[cfg(test)] // Version 4 files are only written by tests now (v4_writer.rs).
pub fn build_segment_file_name(host_key: &str, mode: SessionMode, start_unix_ms: i64) -> String {
	let mut host: String = host_key.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '-' }).collect();
	if host.len() > 60 {
		host.truncate(60);
	}
	if host.is_empty() {
		host = "host".into();
	}
	let t = local::from_unix_ms(start_unix_ms);
	format!(
		"{:04}{:02}{:02}-{:02}{:02}{:02}-{}-{}{}",
		t.year,
		t.month,
		t.day,
		t.hour,
		t.minute,
		t.second,
		host,
		mode.json_name(),
		FILE_EXTENSION
	)
}

#[derive(Clone, Debug)]
pub struct Header {
	pub version: u16,
	pub compression: Compression,
	pub start_unix_ms: i64,
	/// Latest time written (version 4 only; 0 if unknown).
	pub end_unix_ms: i64,
	pub mode: SessionMode,
	pub interval_ms: i32,
	pub timeout_ms: i32,
	pub target: Option<IpAddr>,
	pub display_name: String,
	pub config_guid: String,
	pub host_key: String,
}

/// Little-endian primitive writes into a byte vector.
pub trait PutBytes {
	fn put_u8(&mut self, v: u8);
	fn put_u16(&mut self, v: u16);
	fn put_i32(&mut self, v: i32);
	fn put_i64(&mut self, v: i64);
	fn put_ip(&mut self, ip: Option<IpAddr>);
	fn put_string(&mut self, s: &str);
	fn put_varint(&mut self, v: u64);
}

impl PutBytes for Vec<u8> {
	fn put_u8(&mut self, v: u8) {
		self.push(v);
	}
	fn put_u16(&mut self, v: u16) {
		self.extend_from_slice(&v.to_le_bytes());
	}
	fn put_i32(&mut self, v: i32) {
		self.extend_from_slice(&v.to_le_bytes());
	}
	fn put_i64(&mut self, v: i64) {
		self.extend_from_slice(&v.to_le_bytes());
	}
	fn put_ip(&mut self, ip: Option<IpAddr>) {
		match ip {
			Some(IpAddr::V4(a)) => {
				self.push(4);
				self.extend_from_slice(&a.octets());
			}
			Some(IpAddr::V6(a)) => {
				self.push(16);
				self.extend_from_slice(&a.octets());
			}
			None => self.push(0),
		}
	}
	fn put_string(&mut self, s: &str) {
		let mut b = s.as_bytes();
		if b.len() > u16::MAX as usize {
			b = &b[..u16::MAX as usize];
		}
		self.put_u16(b.len() as u16);
		self.extend_from_slice(b);
	}
	fn put_varint(&mut self, mut v: u64) {
		while v >= 0x80 {
			self.push((v as u8) | 0x80);
			v >>= 7;
		}
		self.push(v as u8);
	}
}

pub fn zigzag(v: i64) -> u64 {
	((v << 1) ^ (v >> 63)) as u64
}

pub fn unzigzag(v: u64) -> i64 {
	((v >> 1) as i64) ^ -((v & 1) as i64)
}

fn invalid(msg: &str) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// Reads little-endian values from a byte slice, failing with UnexpectedEof past its end.
pub struct ByteReader<'a> {
	pub buf: &'a [u8],
	pub pos: usize,
}

impl<'a> ByteReader<'a> {
	pub fn new(buf: &'a [u8]) -> Self {
		ByteReader { buf, pos: 0 }
	}
	pub fn bytes(&mut self, n: usize) -> io::Result<&'a [u8]> {
		if self.pos + n > self.buf.len() {
			return Err(io::ErrorKind::UnexpectedEof.into());
		}
		let s = &self.buf[self.pos..self.pos + n];
		self.pos += n;
		Ok(s)
	}
	pub fn u8(&mut self) -> io::Result<u8> {
		Ok(self.bytes(1)?[0])
	}
	pub fn u16(&mut self) -> io::Result<u16> {
		Ok(u16::from_le_bytes(self.bytes(2)?.try_into().unwrap()))
	}
	pub fn u32(&mut self) -> io::Result<u32> {
		Ok(u32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
	}
	pub fn i32(&mut self) -> io::Result<i32> {
		Ok(i32::from_le_bytes(self.bytes(4)?.try_into().unwrap()))
	}
	pub fn i64(&mut self) -> io::Result<i64> {
		Ok(i64::from_le_bytes(self.bytes(8)?.try_into().unwrap()))
	}
	pub fn ip(&mut self) -> io::Result<Option<IpAddr>> {
		let len = self.u8()? as usize;
		match len {
			0 => Ok(None),
			4 => Ok(Some(IpAddr::V4(Ipv4Addr::from(<[u8; 4]>::try_from(self.bytes(4)?).unwrap())))),
			16 => Ok(Some(IpAddr::V6(Ipv6Addr::from(<[u8; 16]>::try_from(self.bytes(16)?).unwrap())))),
			_ => Err(invalid(&format!("Invalid address length {len}."))),
		}
	}
	pub fn string(&mut self) -> io::Result<String> {
		let len = self.u16()? as usize;
		Ok(String::from_utf8_lossy(self.bytes(len)?).into_owned())
	}
	pub fn varint(&mut self) -> io::Result<u64> {
		let mut v = 0u64;
		let mut shift = 0;
		loop {
			let b = self.u8()?;
			v |= ((b & 0x7F) as u64) << shift;
			if b < 0x80 {
				return Ok(v);
			}
			shift += 7;
			if shift > 63 {
				return Err(invalid("Invalid varint."));
			}
		}
	}
}

/// Serializes a version 4 header.
#[cfg(test)]
pub fn header_bytes(h: &Header) -> Vec<u8> {
	let mut info = Vec::new();
	info.put_u8(h.mode as u8);
	info.put_i32(h.interval_ms);
	info.put_i32(h.timeout_ms);
	info.put_ip(h.target);
	info.put_string(&h.display_name);
	info.put_string(&h.config_guid);
	info.put_string(&h.host_key);
	let mut w = Vec::with_capacity(32 + info.len());
	w.extend_from_slice(MAGIC);
	w.put_u16(CURRENT_VERSION);
	w.put_u8(h.compression as u8);
	w.put_u8(0);
	w.put_i64(h.start_unix_ms);
	w.put_i64(h.end_unix_ms);
	w.extend_from_slice(&(info.len() as u32).to_le_bytes());
	w.extend_from_slice(&info);
	w
}

fn read_exact_vec(r: &mut impl Read, n: usize) -> io::Result<Vec<u8>> {
	let mut b = vec![0u8; n];
	r.read_exact(&mut b)?;
	Ok(b)
}

/// Reads a header (version 3 or 4), leaving the reader at the start of the body.  Fails with InvalidData for a file that
/// is not a PingTracer data file, and Unsupported for a newer version or an unknown compression method.
pub fn read_header(r: &mut impl Read) -> io::Result<Header> {
	let magic = read_exact_vec(r, 4).map_err(|_| invalid("Not a PingTracer data file."))?;
	if magic != MAGIC {
		return Err(invalid("Not a PingTracer data file."));
	}
	let version = u16::from_le_bytes(read_exact_vec(r, 2)?.try_into().unwrap());
	if version == LEGACY_VERSION {
		// StartUnixMs i64, Mode u8, IntervalMs i32, TimeoutMs i32, Target, DisplayName: read field by field.
		let fixed = read_exact_vec(r, 8 + 1 + 4 + 4 + 1)?;
		let mut br = ByteReader::new(&fixed);
		let start = br.i64()?;
		let mode = SessionMode::from_u8(br.u8()?);
		let interval = br.i32()?;
		let timeout = br.i32()?;
		let ip_len = br.u8()? as usize;
		let ip_bytes = read_exact_vec(r, ip_len)?;
		let mut ipb = vec![ip_len as u8];
		ipb.extend_from_slice(&ip_bytes);
		let target = ByteReader::new(&ipb).ip()?;
		let name_len = u16::from_le_bytes(read_exact_vec(r, 2)?.try_into().unwrap()) as usize;
		let name = String::from_utf8_lossy(&read_exact_vec(r, name_len)?).into_owned();
		return Ok(Header {
			version,
			compression: Compression::None,
			start_unix_ms: start,
			end_unix_ms: 0,
			mode,
			interval_ms: interval,
			timeout_ms: timeout,
			target,
			display_name: name,
			config_guid: String::new(),
			host_key: String::new(),
		});
	}
	if version != CURRENT_VERSION {
		return Err(io::Error::new(
			io::ErrorKind::Unsupported,
			format!("This data file was written by a newer version of PingTracer (file format version {version})."),
		));
	}
	let fixed = read_exact_vec(r, 1 + 1 + 8 + 8 + 4)?;
	let mut br = ByteReader::new(&fixed);
	let compression = br.u8()?;
	br.u8()?;
	let start = br.i64()?;
	let end = br.i64()?;
	let info_len = br.u32()?;
	if info_len > 1 << 20 {
		return Err(invalid("Corrupt data file header."));
	}
	let info = read_exact_vec(r, info_len as usize)?;
	let mut ir = ByteReader::new(&info);
	let mode = SessionMode::from_u8(ir.u8()?);
	let interval = ir.i32()?;
	let timeout = ir.i32()?;
	let target = ir.ip()?;
	let display_name = ir.string()?;
	let config_guid = ir.string()?;
	let host_key = ir.string()?;
	let compression = match compression {
		0 => Compression::None,
		1 => Compression::Brotli,
		c => {
			return Err(io::Error::new(
				io::ErrorKind::Unsupported,
				format!("This data file uses a compression method ({c}) that this version of PingTracer does not support."),
			));
		}
	};
	Ok(Header {
		version,
		compression,
		start_unix_ms: start,
		end_unix_ms: end,
		mode,
		interval_ms: interval,
		timeout_ms: timeout,
		target,
		display_name,
		config_guid,
		host_key,
	})
}

/// Opens a data file for reading.  On Windows this permits another process to write or delete it meanwhile, as the .NET
/// build does (Rust opens files with read, write and delete sharing on Windows by default).
pub fn open_read(path: &Path) -> io::Result<File> {
	File::open(path)
}

/// Describes a data file without loading its data.
#[derive(Clone, Debug)]
pub struct FileInfoSummary {
	/// Path relative to the directory that was listed, with forward slashes.
	pub file_name: String,
	pub size_bytes: u64,
	pub start_unix_ms: i64,
	pub last_write_unix_ms: i64,
	/// Time of the latest record or route event.
	pub end_unix_ms: i64,
	pub display_name: String,
	pub target: String,
	pub mode: SessionMode,
	pub version: u16,
	pub config_guid: String,
	/// The host entry the file is for (trimmed and lower-cased), or the target address.
	pub host_key: String,
}

/// Reads the header of one file into a summary.  A version 3 file's end time is found by scanning it.  None if the file
/// cannot be read.
pub fn describe(path: &Path, relative_name: Option<String>) -> Option<FileInfoSummary> {
	let meta = std::fs::metadata(path).ok()?;
	let f = open_read(path).ok()?;
	let mut r = io::BufReader::with_capacity(1 << 16, f);
	let h = read_header(&mut r).ok()?;
	let last_write = meta
		.modified()
		.ok()
		.and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
		.map(|d| d.as_millis() as i64)
		.unwrap_or(0);
	let end = if h.version == LEGACY_VERSION {
		h.start_unix_ms + read_legacy_last_time_ms(&mut r)
	} else if h.end_unix_ms > 0 {
		h.end_unix_ms.max(h.start_unix_ms)
	} else {
		h.start_unix_ms
	};
	Some(FileInfoSummary {
		file_name: relative_name.unwrap_or_else(|| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()),
		size_bytes: meta.len(),
		start_unix_ms: h.start_unix_ms,
		last_write_unix_ms: last_write,
		end_unix_ms: end,
		display_name: h.display_name,
		target: h.target.map(|t| t.to_string()).unwrap_or_else(|| "0.0.0.0".into()),
		host_key: if h.host_key.trim().is_empty() {
			super::session::normalize_host_key(&h.target.map(|t| t.to_string()).unwrap_or_else(|| "0.0.0.0".into()))
		} else {
			h.host_key
		},
		mode: h.mode,
		version: h.version,
		config_guid: h.config_guid,
	})
}

/// Lists readable data files in a directory (and its subdirectories if `recursive`), newest first.
pub fn list_session_files(directory: &Path, recursive: bool) -> Vec<FileInfoSummary> {
	let mut list = Vec::new();
	let Ok(root) = std::path::absolute(directory) else { return list };
	if !root.is_dir() {
		return list;
	}
	let mut stack = vec![root.clone()];
	while let Some(dir) = stack.pop() {
		let Ok(entries) = std::fs::read_dir(&dir) else { continue };
		for e in entries.flatten() {
			let p = e.path();
			let Ok(ft) = e.file_type() else { continue };
			if ft.is_dir() {
				if recursive {
					stack.push(p);
				}
			} else if is_data_file(&p) {
				let rel = p.strip_prefix(&root).map(|r| r.to_string_lossy().replace('\\', "/")).unwrap_or_default();
				if let Some(s) = describe(&p, Some(rel)) {
					list.push(s);
				}
			}
		}
	}
	list.sort_by(|a, b| b.start_unix_ms.cmp(&a.start_unix_ms));
	list
}

pub fn is_data_file(p: &Path) -> bool {
	p.extension().is_some_and(|e| e.eq_ignore_ascii_case("ptrc"))
}

/// The data files directly in a directory.
pub fn data_files_in(dir: &Path) -> Vec<PathBuf> {
	std::fs::read_dir(dir).map(|it| it.flatten().map(|e| e.path()).filter(|p| p.is_file() && is_data_file(p)).collect()).unwrap_or_default()
}

/// Scans the blocks of a version 3 file body for the latest record or route event time (relative ms, 0 if none).
fn read_legacy_last_time_ms(r: &mut impl Read) -> i64 {
	let mut last = 0i64;
	let mut head = [0u8; 5];
	let mut body = Vec::new();
	loop {
		if r.read_exact(&mut head).is_err() {
			break;
		}
		let typ = head[0];
		let len = i32::from_le_bytes(head[1..5].try_into().unwrap());
		if len < 0 || len as u64 > MAX_BLOCK_LENGTH {
			break;
		}
		body.resize(len as usize, 0);
		if r.read_exact(&mut body).is_err() {
			break;
		}
		let len = len as usize;
		if typ == BLOCK_ROUTE_EVENT && len >= 8 {
			last = last.max(i64::from_le_bytes(body[0..8].try_into().unwrap()));
		} else if typ == BLOCK_RECORDS && len >= 11 {
			let base = i64::from_le_bytes(body[1..9].try_into().unwrap());
			let count = u16::from_le_bytes(body[9..11].try_into().unwrap()) as usize;
			let mut max_dt = -1i64;
			let mut o = 11;
			for _ in 0..count {
				if o + 2 > len {
					break;
				}
				max_dt = max_dt.max(u16::from_le_bytes(body[o..o + 2].try_into().unwrap()) as i64);
				o += 6;
			}
			if max_dt >= 0 {
				last = last.max(base + max_dt);
			}
		}
	}
	last
}
