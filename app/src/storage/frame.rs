//! The container of PingTracer's data files (format version 6; see `docs/storage.md`): an 8-byte file header followed by
//! frames, each of which checks itself.
//!
//! ```text
//! File header:  "PTRC"  u16 version (= 6)  u8 kind (1 = full-resolution day file, 2 = summary file)  u8 reserved (0)
//! Frame:
//!   0  4  sync      A5 5A 46 72
//!   4  1  type      what the payload holds (see codec.rs)
//!   5  1  flags     bit 0: the payload is Brotli-compressed
//!   6  2  reserved  0
//!   8  4  length    of the stored payload (u32, at most MAX_PAYLOAD)
//!  12  8  from      start of the time the frame covers (Unix ms, i64)
//!  20  8  to        end of that time (exclusive)
//!  28  4  CRC-32C of bytes 0..28
//!  32  n  payload
//!  32+n 4 CRC-32C of the stored payload
//! ```
//!
//! All integers are little-endian.  Files are only ever appended to: no byte of a frame changes once it is written.
//! Readers skip what they cannot verify: a frame whose header or payload fails its check is passed over, and the reader
//! searches the following bytes for the next sync marker, so damage costs the frames it touches and nothing more.  A crash
//! while appending can leave an incomplete frame at the end, which the next writer cuts off before appending.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

pub const MAGIC: &[u8; 4] = b"PTRC";
pub const FORMAT_VERSION: u16 = 6;
/// Version 5 files are read only to convert them (the container is the same; the payloads differ).
pub const FORMAT_VERSION_V5: u16 = 5;
pub const FILE_HEADER_LEN: u64 = 8;
pub const FRAME_SYNC: [u8; 4] = [0xA5, 0x5A, 0x46, 0x72];
pub const FRAME_HEADER_LEN: usize = 32;
pub const FRAME_TRAILER_LEN: usize = 4;
/// The largest stored payload accepted.  Writers keep frames far smaller.
pub const MAX_PAYLOAD: u32 = 16 << 20;
pub const FLAG_BROTLI: u8 = 1;
/// The largest payload accepted after decompression.
pub const MAX_DECOMPRESSED: usize = 64 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FileKind {
	Raw = 1,
	Summary = 2,
}

impl FileKind {
	pub fn from_u8(v: u8) -> Option<FileKind> {
		match v {
			1 => Some(FileKind::Raw),
			2 => Some(FileKind::Summary),
			_ => None,
		}
	}
}

// ----- CRC-32C (Castagnoli) -----

const fn crc_table() -> [u32; 256] {
	let mut t = [0u32; 256];
	let mut i = 0;
	while i < 256 {
		let mut c = i as u32;
		let mut k = 0;
		while k < 8 {
			c = if c & 1 != 0 { 0x82F6_3B78 ^ (c >> 1) } else { c >> 1 };
			k += 1;
		}
		t[i] = c;
		i += 1;
	}
	t
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32C of `data` (the checksum iSCSI and ext4 use; "123456789" gives 0xE3069283).
pub fn crc32c(data: &[u8]) -> u32 {
	let mut c = !0u32;
	for &b in data {
		c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
	}
	!c
}

// ----- Frames -----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
	pub kind: u8,
	pub flags: u8,
	/// Length of the stored payload.
	pub len: u32,
	pub from: i64,
	pub to: i64,
}

impl FrameHeader {
	/// Bytes the whole frame takes in the file.
	pub fn total_len(&self) -> u64 {
		FRAME_HEADER_LEN as u64 + self.len as u64 + FRAME_TRAILER_LEN as u64
	}
}

/// A frame found in a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameInfo {
	/// Where the frame starts in the file.
	pub offset: u64,
	pub header: FrameHeader,
}

impl FrameInfo {
	pub fn end(&self) -> u64 {
		self.offset + self.header.total_len()
	}
}

/// Builds a frame.  With `quality` (a Brotli quality, 0 to 11) the payload is compressed when that makes it smaller.
pub fn encode_frame(kind: u8, from: i64, to: i64, payload: &[u8], quality: Option<u32>) -> Vec<u8> {
	let compressed = quality.and_then(|q| {
		let c = brotli_compress(payload, q);
		(c.len() < payload.len()).then_some(c)
	});
	let (flags, stored) = match &compressed {
		Some(c) => (FLAG_BROTLI, c.as_slice()),
		None => (0, payload),
	};
	assert!(stored.len() <= MAX_PAYLOAD as usize, "frame payload too large");
	let mut f = Vec::with_capacity(FRAME_HEADER_LEN + stored.len() + FRAME_TRAILER_LEN);
	f.extend_from_slice(&FRAME_SYNC);
	f.push(kind);
	f.push(flags);
	f.extend_from_slice(&[0, 0]);
	f.extend_from_slice(&(stored.len() as u32).to_le_bytes());
	f.extend_from_slice(&from.to_le_bytes());
	f.extend_from_slice(&to.to_le_bytes());
	let hc = crc32c(&f[..28]);
	f.extend_from_slice(&hc.to_le_bytes());
	f.extend_from_slice(stored);
	f.extend_from_slice(&crc32c(stored).to_le_bytes());
	f
}

/// Parses and checks a frame header.  None if it is not a valid one.
pub fn parse_header(b: &[u8]) -> Option<FrameHeader> {
	if b.len() < FRAME_HEADER_LEN || b[..4] != FRAME_SYNC {
		return None;
	}
	let stored_crc = u32::from_le_bytes(b[28..32].try_into().unwrap());
	if crc32c(&b[..28]) != stored_crc {
		return None;
	}
	let len = u32::from_le_bytes(b[8..12].try_into().unwrap());
	if len > MAX_PAYLOAD || b[6] != 0 || b[7] != 0 || b[5] & !FLAG_BROTLI != 0 {
		return None;
	}
	Some(FrameHeader {
		kind: b[4],
		flags: b[5],
		len,
		from: i64::from_le_bytes(b[12..20].try_into().unwrap()),
		to: i64::from_le_bytes(b[20..28].try_into().unwrap()),
	})
}

/// Checks a stored payload against its trailer and decompresses it.
pub fn decode_payload(h: &FrameHeader, stored_and_crc: &[u8]) -> io::Result<Vec<u8>> {
	let n = h.len as usize;
	if stored_and_crc.len() != n + FRAME_TRAILER_LEN {
		return Err(invalid("Frame length mismatch."));
	}
	let stored = &stored_and_crc[..n];
	let crc = u32::from_le_bytes(stored_and_crc[n..].try_into().unwrap());
	if crc32c(stored) != crc {
		return Err(invalid("Frame checksum mismatch."));
	}
	if h.flags & FLAG_BROTLI != 0 { brotli_decompress(stored) } else { Ok(stored.to_vec()) }
}

pub fn brotli_compress(data: &[u8], quality: u32) -> Vec<u8> {
	let mut out = Vec::with_capacity(data.len() / 3 + 16);
	{
		let mut w = brotli::CompressorWriter::new(&mut out, 4096, quality, 22);
		io::Write::write_all(&mut w, data).expect("writing to memory");
	}
	out
}

pub fn brotli_decompress(data: &[u8]) -> io::Result<Vec<u8>> {
	let mut out = Vec::with_capacity(data.len() * 4);
	let mut r = brotli::Decompressor::new(data, 4096);
	let mut buf = [0u8; 16384];
	loop {
		let n = io::Read::read(&mut r, &mut buf)?;
		if n == 0 {
			break;
		}
		if out.len() + n > MAX_DECOMPRESSED {
			return Err(invalid("Frame payload too large."));
		}
		out.extend_from_slice(&buf[..n]);
	}
	Ok(out)
}

fn invalid(msg: &str) -> io::Error {
	io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

// ----- Positioned file access -----

pub fn read_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
	#[cfg(windows)]
	{
		std::os::windows::fs::FileExt::seek_read(file, buf, offset)
	}
	#[cfg(unix)]
	{
		std::os::unix::fs::FileExt::read_at(file, buf, offset)
	}
}

pub fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
	#[cfg(windows)]
	{
		std::os::windows::fs::FileExt::seek_write(file, buf, offset)
	}
	#[cfg(unix)]
	{
		std::os::unix::fs::FileExt::write_at(file, buf, offset)
	}
}

/// Reads until `buf` is full or the file ends; returns how many bytes were read.
pub fn read_full_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<usize> {
	let mut n = 0;
	while n < buf.len() {
		match read_at(file, &mut buf[n..], offset + n as u64) {
			Ok(0) => break,
			Ok(k) => n += k,
			Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
			Err(e) => return Err(e),
		}
	}
	Ok(n)
}

pub fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> io::Result<()> {
	while !buf.is_empty() {
		match write_at(file, buf, offset) {
			Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
			Ok(n) => {
				buf = &buf[n..];
				offset += n as u64;
			}
			Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
			Err(e) => return Err(e),
		}
	}
	Ok(())
}

/// Reads and checks one frame's payload.
pub fn read_frame(file: &File, info: &FrameInfo) -> io::Result<Vec<u8>> {
	let mut b = vec![0u8; info.header.len as usize + FRAME_TRAILER_LEN];
	if read_full_at(file, &mut b, info.offset + FRAME_HEADER_LEN as u64)? < b.len() {
		return Err(io::ErrorKind::UnexpectedEof.into());
	}
	decode_payload(&info.header, &b)
}

// ----- Files in memory -----

/// A data file kept in memory instead of on disk, while saving is off (see `store.rs`): its frames, as they would be in a
/// file, by offset.  Frames can be removed from it one by one.
#[derive(Default)]
pub struct MemFile {
	inner: Mutex<(BTreeMap<u64, Arc<[u8]>>, u64)>,
}

impl MemFile {
	fn lock(&self) -> std::sync::MutexGuard<'_, (BTreeMap<u64, Arc<[u8]>>, u64)> {
		self.inner.lock().unwrap_or_else(|e| e.into_inner())
	}

	/// Adds a frame (from [`encode_frame`]).
	pub fn append(&self, frame: &[u8]) -> io::Result<FrameInfo> {
		let header = parse_header(frame).ok_or_else(|| invalid("Not a frame."))?;
		let mut m = self.lock();
		let offset = m.1;
		m.0.insert(offset, frame.into());
		m.1 += frame.len() as u64;
		Ok(FrameInfo { offset, header })
	}

	/// Every frame, oldest first: (offset, the frame).
	pub fn frames(&self) -> Vec<(u64, Arc<[u8]>)> {
		self.lock().0.iter().map(|(o, f)| (*o, Arc::clone(f))).collect()
	}

	pub fn remove(&self, offset: u64) {
		self.lock().0.remove(&offset);
	}

	pub fn is_empty(&self) -> bool {
		self.lock().0.is_empty()
	}

	/// How many frames it holds.
	pub fn count(&self) -> usize {
		self.lock().0.len()
	}

	/// The size of the frames held.
	pub fn len(&self) -> u64 {
		self.lock().0.values().map(|f| f.len() as u64).sum()
	}
}

/// A data file opened for reading, wherever it is.
pub enum Source {
	Disk(File),
	Memory(Arc<MemFile>),
}

impl Source {
	/// Reads and checks one frame's payload.
	pub fn read_frame(&self, info: &FrameInfo) -> io::Result<Vec<u8>> {
		match self {
			Source::Disk(f) => read_frame(f, info),
			Source::Memory(m) => {
				let f = m.lock().0.get(&info.offset).cloned().ok_or(io::ErrorKind::NotFound)?;
				decode_payload(&info.header, &f[FRAME_HEADER_LEN..])
			}
		}
	}
}

// ----- Scanning -----

/// What a scan found in a file.
#[derive(Debug, Default)]
pub struct Scan {
	pub kind: Option<FileKind>,
	/// Frames whose header checked (and payload too, when the scan verified payloads), in file order.
	pub frames: Vec<FrameInfo>,
	/// End of the last good frame (or of the file header): where a writer appends.
	pub valid_end: u64,
	pub file_len: u64,
	/// Byte ranges that held no good frame (damage, or an incomplete frame at the end).
	pub damaged: Vec<(u64, u64)>,
	/// The file header was damaged, and the file was recognized by its frames (see [`scan_as`]).
	pub header_damaged: bool,
}

impl Scan {
	/// Bytes after the last good frame: an incomplete or damaged end.
	pub fn has_bad_tail(&self) -> bool {
		self.file_len > self.valid_end
	}
}

/// Reads the file header.  Err(InvalidData) for a file that is not a version 6 PingTracer file; Err(Unsupported) for a
/// newer version.
pub fn read_file_header(file: &File) -> io::Result<FileKind> {
	read_file_header_of(file, FORMAT_VERSION)
}

/// [`read_file_header`] for a file of the given version.
pub fn read_file_header_of(file: &File, expected_version: u16) -> io::Result<FileKind> {
	let mut h = [0u8; FILE_HEADER_LEN as usize];
	if read_full_at(file, &mut h, 0)? < h.len() || &h[..4] != MAGIC {
		return Err(invalid("Not a PingTracer data file."));
	}
	let version = u16::from_le_bytes([h[4], h[5]]);
	if version > expected_version {
		return Err(io::Error::new(io::ErrorKind::Unsupported, format!("This data file was written by a newer version of PingTracer (format {version}).")));
	}
	if version != expected_version {
		return Err(invalid(&format!("Not a version {expected_version} PingTracer data file.")));
	}
	FileKind::from_u8(h[6]).ok_or_else(|| invalid("Unknown kind of data file."))
}

pub fn file_header_bytes(kind: FileKind) -> [u8; FILE_HEADER_LEN as usize] {
	let v = FORMAT_VERSION.to_le_bytes();
	[MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], v[0], v[1], kind as u8, 0]
}

/// Finds the frames of a file.  With `verify_payloads`, each frame's payload checksum is checked too (reading the whole
/// file); otherwise only headers are read, and a damaged payload is found when it is read.
pub fn scan(file: &File, verify_payloads: bool) -> io::Result<Scan> {
	scan_as(file, verify_payloads, None)
}

/// [`scan`], but a file whose 8-byte header is damaged is still read as an `expected` file if it holds at least one frame
/// whose payload checks, so that damage to the header costs no more than damage anywhere else.  (A newer format would
/// use other file names, so a file of this name with frames of this format is of this version.)
pub fn scan_as(file: &File, verify_payloads: bool, expected: Option<FileKind>) -> io::Result<Scan> {
	scan_version(file, verify_payloads, expected, FORMAT_VERSION)
}

/// [`scan_as`] for a file of the given version (5, to convert it).
pub fn scan_version(file: &File, verify_payloads: bool, expected: Option<FileKind>, version: u16) -> io::Result<Scan> {
	let file_len = file.metadata()?.len();
	let mut s = Scan { file_len, valid_end: FILE_HEADER_LEN.min(file_len), ..Default::default() };
	match (read_file_header_of(file, version), expected) {
		(Ok(k), _) => s.kind = Some(k),
		(Err(e), Some(k)) if e.kind() == io::ErrorKind::InvalidData && file_len >= FILE_HEADER_LEN => {
			s.kind = Some(k);
			s.header_damaged = true;
		}
		(Err(e), _) => return Err(e),
	}
	let mut pos = FILE_HEADER_LEN;
	let mut head = [0u8; FRAME_HEADER_LEN];
	let mut payload = Vec::new();
	let mut bad_from: Option<u64> = None;
	while pos < file_len {
		let n = read_full_at(file, &mut head, pos)?;
		let good = if n < FRAME_HEADER_LEN {
			None
		} else if let Some(h) = parse_header(&head) {
			let end = pos + h.total_len();
			if end > file_len {
				None
			} else if verify_payloads {
				payload.resize(h.len as usize + FRAME_TRAILER_LEN, 0);
				let ok = read_full_at(file, &mut payload, pos + FRAME_HEADER_LEN as u64)? == payload.len() && {
					let crc = u32::from_le_bytes(payload[h.len as usize..].try_into().unwrap());
					crc32c(&payload[..h.len as usize]) == crc
				};
				ok.then_some(h)
			} else {
				Some(h)
			}
		} else {
			None
		};
		match good {
			Some(h) => {
				if let Some(b) = bad_from.take() {
					s.damaged.push((b, pos));
				}
				s.frames.push(FrameInfo { offset: pos, header: h });
				pos += h.total_len();
				s.valid_end = pos;
			}
			None => {
				bad_from.get_or_insert(pos);
				match find_sync(file, pos + 1, file_len)? {
					Some(next) => pos = next,
					None => {
						pos = file_len;
					}
				}
			}
		}
	}
	if let Some(b) = bad_from {
		s.damaged.push((b, file_len));
	}
	if s.header_damaged {
		let checks = |f: &FrameInfo| verify_payloads || read_frame(file, f).is_ok();
		if !s.frames.iter().any(checks) {
			return Err(invalid("Not a PingTracer data file."));
		}
		s.damaged.insert(0, (0, FILE_HEADER_LEN));
	}
	Ok(s)
}

/// The position of the next sync marker at or after `from`, or None.
fn find_sync(file: &File, from: u64, file_len: u64) -> io::Result<Option<u64>> {
	const CHUNK: usize = 64 * 1024;
	let mut buf = vec![0u8; CHUNK + 3];
	let mut pos = from;
	while pos < file_len {
		let n = read_full_at(file, &mut buf, pos)?;
		if n < 4 {
			return Ok(None);
		}
		if let Some(i) = buf[..n].windows(4).position(|w| w == FRAME_SYNC) {
			return Ok(Some(pos + i as u64));
		}
		// The last three bytes may begin a marker that the next read completes.
		pos += (n - 3) as u64;
	}
	Ok(None)
}

// ----- Appending -----

/// A data file opened for appending frames.  Each append is written and flushed to the disk before it returns; if it fails,
/// the file is cut back to where it was, so a failed append leaves nothing behind (or, if even that fails, an incomplete
/// frame that the next writer cuts off and readers skip).
pub struct AppendFile {
	file: File,
	end: u64,
	/// An append failed and the file could not be cut back: scan it again before the next append.
	dirty: bool,
}

/// What opening a file for appending found.
pub struct Opened {
	pub file: AppendFile,
	/// The frames already in the file (empty for a new file).
	pub frames: Vec<FrameInfo>,
	#[cfg(test)]
	pub created: bool,
	/// Damage found in an existing file (the incomplete end that was cut off is listed too).
	pub damaged: Vec<(u64, u64)>,
	/// A file that was not readable as a PingTracer file was moved aside to this path, and a new file made.
	pub moved_aside: Option<PathBuf>,
}

impl AppendFile {
	/// Opens `path` for appending, or creates it with `first_frames` (built by the caller; typically the file's info) if it
	/// does not exist.  A new file appears complete or not at all: it is written under a temporary name, flushed and
	/// renamed.  An existing file is scanned (payloads verified) and any incomplete frame at its end is cut off.  A file
	/// with a damaged header, or of a different kind, is renamed aside rather than overwritten.
	pub fn open(path: &Path, kind: FileKind, first_frames: &[Vec<u8>]) -> io::Result<Opened> {
		let mut moved_aside = None;
		if path.exists() {
			let file = OpenOptions::new().read(true).write(true).open(path)?;
			match scan_as(&file, true, Some(kind)) {
				Ok(s) if s.kind == Some(kind) => {
					let mut damaged = s.damaged.clone();
					let mut end = s.valid_end;
					if s.header_damaged {
						// The one place a file is written but at its end: the header, as it was made.
						write_all_at(&file, &file_header_bytes(kind), 0)?;
						file.sync_all()?;
					}
					if s.has_bad_tail() {
						file.set_len(s.valid_end)?;
						file.sync_all()?;
						end = s.valid_end;
						if damaged.last().is_none_or(|d| d.1 != s.file_len) {
							damaged.push((s.valid_end, s.file_len));
						}
					}
					return Ok(Opened { file: AppendFile { file, end, dirty: false }, frames: s.frames, #[cfg(test)]
						created: false, damaged, moved_aside: None });
				}
				// Never move aside a file that a newer PingTracer wrote.
				Err(e) if e.kind() == io::ErrorKind::Unsupported => return Err(e),
				Ok(_) | Err(_) => {
					drop(file);
					let aside = unused_path(path, "damaged");
					std::fs::rename(path, &aside)?;
					moved_aside = Some(aside);
				}
			}
		}
		let mut bytes = file_header_bytes(kind).to_vec();
		for f in first_frames {
			bytes.extend_from_slice(f);
		}
		let tmp = unused_path(path, "new");
		{
			let f = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
			let r = write_all_at(&f, &bytes, 0).and_then(|_| f.sync_all());
			if let Err(e) = r {
				drop(f);
				let _ = std::fs::remove_file(&tmp);
				return Err(e);
			}
		}
		if let Err(e) = std::fs::rename(&tmp, path) {
			let _ = std::fs::remove_file(&tmp);
			return Err(e);
		}
		sync_dir(path);
		let file = OpenOptions::new().read(true).write(true).open(path)?;
		let s = scan(&file, false)?;
		Ok(Opened { file: AppendFile { file, end: bytes.len() as u64, dirty: false }, frames: s.frames, #[cfg(test)]
			created: true, damaged: Vec::new(), moved_aside })
	}

	/// Appends one frame (from [`encode_frame`]) and flushes it to the disk.  Returns where it was written.
	#[cfg(test)]
	pub fn append(&mut self, frame: &[u8]) -> io::Result<FrameInfo> {
		Ok(self.append_all(&[frame])?.remove(0))
	}

	/// Appends frames with one write and one flush to disk; all or none of them.
	pub fn append_all(&mut self, frames: &[&[u8]]) -> io::Result<Vec<FrameInfo>> {
		if self.dirty {
			let s = scan(&self.file, true)?;
			if s.has_bad_tail() {
				self.file.set_len(s.valid_end)?;
			}
			self.end = s.valid_end;
			self.dirty = false;
		}
		let at = self.end;
		let mut infos = Vec::with_capacity(frames.len());
		let mut offset = at;
		for f in frames {
			let header = parse_header(f).ok_or_else(|| invalid("Not a frame."))?;
			infos.push(FrameInfo { offset, header });
			offset += f.len() as u64;
		}
		let joined;
		let bytes: &[u8] = if frames.len() == 1 {
			frames[0]
		} else {
			joined = frames.concat();
			&joined
		};
		let result = write_all_at(&self.file, bytes, at).and_then(|_| self.file.sync_data());
		if let Err(e) = result {
			// Leave nothing half written behind.
			if self.file.set_len(at).and_then(|_| self.file.sync_data()).is_err() {
				self.dirty = true;
			}
			return Err(e);
		}
		self.end = offset;
		Ok(infos)
	}

	pub fn len(&self) -> u64 {
		self.end
	}
}

/// A path beside `path` that does not exist yet: `name.tag`, `name.tag2`, ...
pub fn unused_path(path: &Path, tag: &str) -> PathBuf {
	let base = path.as_os_str().to_owned();
	for i in 1.. {
		let mut p = base.clone();
		p.push(if i == 1 { format!(".{tag}") } else { format!(".{tag}{i}") });
		let p = PathBuf::from(p);
		if !p.exists() {
			return p;
		}
	}
	unreachable!()
}

/// Makes a new or renamed directory entry durable (Unix; Windows needs nothing).
pub fn sync_dir(path: &Path) {
	#[cfg(unix)]
	if let Some(dir) = path.parent() {
		if let Ok(d) = File::open(dir) {
			let _ = d.sync_all();
		}
	}
	#[cfg(not(unix))]
	let _ = path;
}

#[cfg(test)]
mod tests {
	use super::*;

	fn temp_dir(name: &str) -> PathBuf {
		let d = std::env::temp_dir().join(format!("pt-frame-test-{name}-{}", std::process::id()));
		let _ = std::fs::remove_dir_all(&d);
		std::fs::create_dir_all(&d).unwrap();
		d
	}

	#[test]
	fn crc32c_known_value() {
		assert_eq!(crc32c(b"123456789"), 0xE306_9283);
		assert_eq!(crc32c(b""), 0);
	}

	#[test]
	fn frame_round_trip_plain_and_compressed() {
		let payload: Vec<u8> = (0..5000u32).map(|i| (i % 7) as u8).collect();
		for q in [None, Some(5)] {
			let f = encode_frame(0x21, 100, 200, &payload, q);
			let h = parse_header(&f).unwrap();
			assert_eq!((h.kind, h.from, h.to), (0x21, 100, 200));
			assert_eq!(q.is_some(), h.flags & FLAG_BROTLI != 0);
			assert_eq!(decode_payload(&h, &f[FRAME_HEADER_LEN..]).unwrap(), payload);
		}
		// Incompressible data is stored as it is.
		let noise: Vec<u8> = (0..64u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
		let f = encode_frame(1, 0, 0, &noise, Some(11));
		assert_eq!(parse_header(&f).unwrap().flags, 0);
	}

	#[test]
	fn every_single_bit_flip_is_detected() {
		let f = encode_frame(0x10, 1, 2, b"some payload bytes", Some(5));
		for byte in 0..f.len() {
			for bit in 0..8 {
				let mut g = f.clone();
				g[byte] ^= 1 << bit;
				let ok = parse_header(&g).is_some_and(|h| decode_payload(&h, &g[FRAME_HEADER_LEN..]).is_ok_and(|p| p == b"some payload bytes"));
				assert!(!ok, "flip of byte {byte} bit {bit} went unnoticed");
			}
		}
	}

	fn write_file(path: &Path, frames: &[Vec<u8>]) {
		let mut b = file_header_bytes(FileKind::Summary).to_vec();
		for f in frames {
			b.extend_from_slice(f);
		}
		std::fs::write(path, b).unwrap();
	}

	#[test]
	fn scan_skips_damage_and_finds_later_frames() {
		let d = temp_dir("scan");
		let frames: Vec<Vec<u8>> = (0..5).map(|i| encode_frame(0x20, i * 10, i * 10 + 10, &vec![i as u8; 300], Some(5))).collect();
		let p = d.join("a.pts");
		write_file(&p, &frames);
		let mut bytes = std::fs::read(&p).unwrap();
		// Damage the second frame's payload and the fourth frame's header.
		let o1 = FILE_HEADER_LEN as usize + frames[0].len() + 40;
		bytes[o1] ^= 0xFF;
		let o3 = FILE_HEADER_LEN as usize + frames[..3].iter().map(Vec::len).sum::<usize>() + 13;
		bytes[o3] ^= 0x01;
		std::fs::write(&p, &bytes).unwrap();
		let f = File::open(&p).unwrap();
		let s = scan(&f, true).unwrap();
		let froms: Vec<i64> = s.frames.iter().map(|i| i.header.from).collect();
		assert_eq!(froms, vec![0, 20, 40]);
		assert_eq!(s.damaged.len(), 2);
		assert!(!s.has_bad_tail());
		// Without verifying payloads the damaged payload's frame is listed, and reading it fails.
		let s2 = scan(&f, false).unwrap();
		assert_eq!(s2.frames.len(), 4);
		assert!(read_frame(&f, &s2.frames[1]).is_err());
		assert_eq!(read_frame(&f, &s2.frames[2]).unwrap(), vec![2u8; 300]);
	}

	#[test]
	fn truncation_at_every_length_keeps_whole_frames() {
		let d = temp_dir("trunc");
		let frames: Vec<Vec<u8>> = (0..3).map(|i| encode_frame(0x20, i, i + 1, &vec![7u8; 100 + i as usize], None)).collect();
		let p = d.join("t.pts");
		write_file(&p, &frames);
		let full = std::fs::read(&p).unwrap();
		let mut ends = vec![FILE_HEADER_LEN as usize];
		for f in &frames {
			ends.push(ends.last().unwrap() + f.len());
		}
		for cut in FILE_HEADER_LEN as usize..=full.len() {
			std::fs::write(&p, &full[..cut]).unwrap();
			let f = File::open(&p).unwrap();
			let s = scan(&f, true).unwrap();
			let whole = ends.iter().filter(|&&e| e <= cut).count() - 1;
			assert_eq!(s.frames.len(), whole, "cut at {cut}");
			assert_eq!(s.valid_end as usize, ends[whole]);
		}
	}

	#[test]
	fn zeros_and_garbage_between_frames_are_skipped() {
		let d = temp_dir("zeros");
		let a = encode_frame(0x20, 1, 2, b"first", None);
		let b = encode_frame(0x20, 3, 4, b"second", None);
		let mut bytes = file_header_bytes(FileKind::Summary).to_vec();
		bytes.extend_from_slice(&a);
		bytes.extend_from_slice(&vec![0u8; 4096]);
		// A stray sync marker followed by junk.
		bytes.extend_from_slice(&FRAME_SYNC);
		bytes.extend_from_slice(&[0xEE; 50]);
		bytes.extend_from_slice(&b);
		let p = d.join("z.pts");
		std::fs::write(&p, &bytes).unwrap();
		let s = scan(&File::open(&p).unwrap(), true).unwrap();
		assert_eq!(s.frames.len(), 2);
		assert_eq!(s.damaged.len(), 1);
	}

	#[test]
	fn append_cuts_off_an_incomplete_end_and_continues() {
		let d = temp_dir("append");
		let p = d.join("x.pts");
		let info = encode_frame(1, 0, 0, b"info", None);
		let o = AppendFile::open(&p, FileKind::Summary, &[info.clone()]).unwrap();
		assert!(o.created);
		let mut w = o.file;
		w.append(&encode_frame(0x20, 0, 10, b"one", None)).unwrap();
		let two = encode_frame(0x20, 10, 20, b"two", None);
		w.append(&two).unwrap();
		drop(w);
		// A crash in the middle of a third frame.
		let mut bytes = std::fs::read(&p).unwrap();
		let three = encode_frame(0x20, 20, 30, b"three", None);
		bytes.extend_from_slice(&three[..20]);
		std::fs::write(&p, &bytes).unwrap();
		let o = AppendFile::open(&p, FileKind::Summary, &[info]).unwrap();
		assert!(!o.created);
		assert_eq!(o.frames.len(), 3);
		assert_eq!(o.damaged.len(), 1);
		let mut w = o.file;
		w.append(&three).unwrap();
		drop(w);
		let s = scan(&File::open(&p).unwrap(), true).unwrap();
		assert_eq!(s.frames.iter().map(|f| f.header.from).collect::<Vec<_>>(), vec![0, 0, 10, 20]);
		assert!(s.damaged.is_empty());
	}

	#[test]
	fn a_damaged_header_is_repaired_when_frames_check() {
		let d = temp_dir("header");
		let p = d.join("h.pts");
		let frames = [encode_frame(1, 0, 0, b"info", None), encode_frame(0x20, 5, 9, b"data", Some(5))];
		let o = AppendFile::open(&p, FileKind::Summary, &frames).unwrap();
		drop(o);
		let good = std::fs::read(&p).unwrap();
		// The magic, an older version, the kind.  (A version that reads as newer is left alone: never touched.)
		for (i, x) in [(0, 0x41), (1, 0x41), (2, 0x41), (3, 0x41), (4, 0x02), (6, 0x41)] {
			let mut b = good.clone();
			b[i] ^= x;
			std::fs::write(&p, &b).unwrap();
			// Read as is: the strict scan refuses it, the scan that knows what to expect finds every frame.
			assert!(scan(&File::open(&p).unwrap(), false).is_err());
			let s = scan_as(&File::open(&p).unwrap(), false, Some(FileKind::Summary)).unwrap();
			assert!(s.header_damaged);
			assert_eq!(s.frames.len(), 2);
			// Opened for appending: repaired in place, nothing moved aside.
			let o = AppendFile::open(&p, FileKind::Summary, &frames).unwrap();
			assert!(o.moved_aside.is_none());
			assert_eq!(o.frames.len(), 2);
			drop(o);
			assert_eq!(std::fs::read(&p).unwrap(), good);
		}
		// Nothing that checks: not recognized.
		std::fs::write(&p, [&b"XXXXXXXX"[..], &[0xA5, 0x5A, 0x46, 0x72], &[0u8; 40]].concat()).unwrap();
		assert!(scan_as(&File::open(&p).unwrap(), false, Some(FileKind::Summary)).is_err());
	}

	#[test]
	fn a_file_with_a_damaged_header_is_moved_aside() {
		let d = temp_dir("aside");
		let p = d.join("y.pts");
		std::fs::write(&p, b"garbage that is not a data file").unwrap();
		let o = AppendFile::open(&p, FileKind::Summary, &[encode_frame(1, 0, 0, b"info", None)]).unwrap();
		assert!(o.created);
		let aside = o.moved_aside.unwrap();
		assert_eq!(std::fs::read(&aside).unwrap(), b"garbage that is not a data file");
		assert_eq!(o.frames.len(), 1);
	}
}
