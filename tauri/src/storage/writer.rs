//! Saves the data a live session receives during one run to segment files (see [`super::data_file`]) in a configuration's
//! data directory, flushing periodically.  A new segment starts at each local midnight.  Data the session already held when
//! the writer was created (from earlier runs) is not written again.
//!
//! Only "stable" records are written: completed records older than the ping timeout plus a margin.  A record is therefore
//! never written and then changed (completed or voided), which keeps the files append-only.
//!
//! Lock ordering: the writer's file state, then the session's lock, then the writer's queue.

use super::data_file::*;
use super::records::*;
use super::session::{MonitoringSession, SessionEvent, SessionListener, SessionState};
use crate::clock::{self, local};
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

/// Events queued between flushes.
#[derive(Default)]
struct Pending {
	addresses: Vec<(u16, IpAddr)>,
	hostnames: Vec<(u16, String)>,
	events: Vec<RouteEvent>,
}

/// Queues the session events the writer saves.  Runs under the session's lock, so it only queues.
struct WriterListener {
	queue: Arc<Mutex<Pending>>,
}

impl SessionListener for WriterListener {
	fn on_event(&self, _s: &MonitoringSession, _st: &SessionState, event: &SessionEvent) {
		let mut q = self.queue.lock().unwrap();
		match event {
			SessionEvent::AddressAdded { id, ip } => q.addresses.push((*id, *ip)),
			SessionEvent::HostnameResolved { id, host } => q.hostnames.push((*id, host.to_string())),
			SessionEvent::RouteEvent(e) => q.events.push(*e),
			_ => {}
		}
	}
}

/// Writes at explicit positions of a shared file, so that the header's end time can be rewritten (through the same file)
/// without disturbing the position where the body is appended.
struct PosWriter {
	file: Arc<File>,
	pos: u64,
}

fn write_at(file: &File, buf: &[u8], offset: u64) -> io::Result<usize> {
	#[cfg(windows)]
	{
		std::os::windows::fs::FileExt::seek_write(file, buf, offset)
	}
	#[cfg(unix)]
	{
		std::os::unix::fs::FileExt::write_at(file, buf, offset)
	}
}

impl Write for PosWriter {
	fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
		let n = write_at(&self.file, buf, self.pos)?;
		self.pos += n as u64;
		Ok(n)
	}
	fn flush(&mut self) -> io::Result<()> {
		Ok(())
	}
}

enum Output {
	Plain(PosWriter),
	Brotli(brotli::CompressorWriter<PosWriter>),
}

impl Output {
	fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
		match self {
			Output::Plain(w) => w.write_all(b),
			Output::Brotli(w) => w.write_all(b),
		}
	}
	/// Pushes everything written so far to the file, so readers can decode it.
	fn flush(&mut self) -> io::Result<()> {
		match self {
			Output::Plain(_) => Ok(()),
			Output::Brotli(w) => w.flush(),
		}
	}
	/// Finishes the compressed stream.
	fn finish(self) -> io::Result<()> {
		match self {
			Output::Plain(_) => Ok(()),
			Output::Brotli(w) => {
				// into_inner finishes the stream (writes its final block) and returns the underlying writer.
				let _ = w.into_inner();
				Ok(())
			}
		}
	}
}

/// The segment being written (guarded by the writer's file mutex).
struct Segment {
	file: Arc<File>,
	output: Output,
	path: PathBuf,
	end_unix_ms: i64,
	next_midnight_unix_ms: i64,
	items: u64,
}

struct FileState {
	segment: Option<Segment>,
	cursors: Vec<i64>,
	disposed: bool,
}

pub type WriteFailedFn = Box<dyn Fn(&str) + Send + Sync>;
pub type SegmentClosedFn = Box<dyn Fn(Option<&Path>) + Send + Sync>;

pub struct PingDataWriter {
	session: Arc<MonitoringSession>,
	directory: PathBuf,
	config_guid: String,
	compression: Compression,
	queue: Arc<Mutex<Pending>>,
	listener_id: u64,
	file: Mutex<FileState>,
	write_failed: Option<WriteFailedFn>,
	/// Called (with the file mutex held) after a segment is closed, with its path, or None if it was empty and deleted.
	segment_closed: Option<SegmentClosedFn>,
}

impl PingDataWriter {
	/// Starts saving `session` to a new segment in `directory`.
	///
	/// `first_segment_start_unix_ms`: start time of the first segment (0 = now); used when importing older data.
	pub fn new(
		session: Arc<MonitoringSession>,
		directory: &Path,
		config_guid: &str,
		flush_interval_seconds: i32,
		compression: Compression,
		first_segment_start_unix_ms: i64,
		write_failed: Option<WriteFailedFn>,
		segment_closed: Option<SegmentClosedFn>,
	) -> io::Result<Arc<PingDataWriter>> {
		std::fs::create_dir_all(directory)?;
		let queue = Arc::new(Mutex::new(Pending::default()));
		let cursors = {
			// Resume after whatever the session already holds.
			let st = session.lock();
			let mut c = vec![0i64; 256];
			for h in st.hops() {
				c[h.ttl as usize] = h.end_index();
			}
			c
		};
		let listener_id = session.add_listener(Arc::new(WriterListener { queue: Arc::clone(&queue) }));
		let w = Arc::new(PingDataWriter {
			session,
			directory: directory.to_path_buf(),
			config_guid: config_guid.to_string(),
			compression,
			queue,
			listener_id,
			file: Mutex::new(FileState { segment: None, cursors, disposed: false }),
			write_failed,
			segment_closed,
		});
		{
			let mut fs = w.file.lock().unwrap();
			let start = if first_segment_start_unix_ms > 0 { first_segment_start_unix_ms } else { clock::now_unix_ms() };
			if let Err(e) = w.open_segment(&mut fs, start) {
				drop(fs);
				w.session.remove_listener(w.listener_id);
				return Err(e);
			}
		}
		// Flush periodically.  The task holds only a weak reference, so it ends once the writer is gone or disposed.
		let weak: Weak<PingDataWriter> = Arc::downgrade(&w);
		let period = std::time::Duration::from_secs(flush_interval_seconds.max(1) as u64);
		tauri::async_runtime::spawn(async move {
			let mut interval = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
			loop {
				interval.tick().await;
				let Some(w) = weak.upgrade() else { return };
				if w.file.lock().unwrap().disposed {
					return;
				}
				// File I/O blocks, so it runs on a thread meant for that rather than an async worker thread.
				let _ = tokio::task::spawn_blocking(move || w.safe_flush()).await;
			}
		});
		Ok(w)
	}


	fn safe_flush(&self) {
		if let Err(e) = self.flush(false) {
			self.fail(e);
		}
	}

	fn fail(&self, e: io::Error) {
		{
			let mut fs = self.file.lock().unwrap();
			if fs.disposed {
				return;
			}
			fs.disposed = true;
			fs.segment = None; // closes the file
		}
		self.session.remove_listener(self.listener_id);
		if let Some(f) = &self.write_failed {
			f(&e.to_string());
		}
	}

	// ----- Segments -----

	fn open_segment(&self, fs: &mut FileState, start_unix_ms: i64) -> io::Result<()> {
		let name = build_segment_file_name(&self.session.host_key, self.session.mode, start_unix_ms);
		let mut path = self.directory.join(&name);
		let stem = name.trim_end_matches(FILE_EXTENSION).to_string();
		let mut i = 2;
		while path.exists() {
			path = self.directory.join(format!("{stem}-{i}{FILE_EXTENSION}"));
			i += 1;
		}
		let (addresses, header, dest_ttl) = {
			let st = self.session.lock();
			let addresses: Vec<(u16, IpAddr, Option<String>)> = st.addresses.all().map(|(id, ip, h)| (id, ip, h.map(str::to_string))).collect();
			let header = Header {
				version: CURRENT_VERSION,
				compression: self.compression,
				start_unix_ms,
				end_unix_ms: 0,
				mode: self.session.mode,
				interval_ms: st.interval_ms,
				timeout_ms: st.timeout_ms,
				target: Some(st.target),
				display_name: st.display_name.clone(),
				config_guid: self.config_guid.clone(),
				host_key: self.session.host_key.clone(),
			};
			(addresses, header, st.destination_ttl)
		};
		let file = Arc::new(OpenOptions::new().write(true).create_new(true).open(&path)?);
		let header_bytes = header_bytes(&header);
		if let Err(e) = write_at(&file, &header_bytes, 0).and_then(|n| if n == header_bytes.len() { Ok(()) } else { Err(io::ErrorKind::WriteZero.into()) }) {
			drop(file);
			let _ = std::fs::remove_file(&path);
			return Err(e);
		}
		let pw = PosWriter { file: Arc::clone(&file), pos: header_bytes.len() as u64 };
		let output = match self.compression {
			Compression::Brotli => Output::Brotli(brotli::CompressorWriter::new(pw, 1 << 16, BROTLI_QUALITY, BROTLI_WINDOW)),
			Compression::None => Output::Plain(pw),
		};
		let mut seg = Segment { file, output, path, end_unix_ms: 0, next_midnight_unix_ms: local::next_midnight_unix_ms(start_unix_ms), items: 0 };
		// Each segment stands on its own: it starts with the whole address table and the current destination TTL.
		let mut body = Vec::new();
		for (id, ip, host) in addresses {
			body.clear();
			body.put_u16(id);
			body.put_ip(Some(ip));
			write_block(&mut seg.output, BLOCK_ADDRESS, &body)?;
			if let Some(h) = host.filter(|h| !h.is_empty()) {
				body.clear();
				body.put_u16(id);
				body.put_string(&h);
				write_block(&mut seg.output, BLOCK_HOSTNAME, &body)?;
			}
		}
		if dest_ttl > 0 {
			write_block(&mut seg.output, BLOCK_STATE, &[dest_ttl])?;
		}
		commit_to_disk(&mut seg)?;
		fs.segment = Some(seg);
		Ok(())
	}

	/// Finishes the current segment.  Deletes it if it holds no records or events.
	fn close_segment(&self, fs: &mut FileState) {
		let Some(seg) = fs.segment.take() else { return };
		let Segment { file, output, path, end_unix_ms, items, .. } = seg;
		let _ = output.finish();
		write_end_time(&file, end_unix_ms);
		let _ = file.sync_all();
		drop(file);
		let closed = if items == 0 {
			let _ = std::fs::remove_file(&path);
			None
		} else {
			Some(path)
		};
		if let Some(f) = &self.segment_closed {
			f(closed.as_deref());
		}
	}

	// ----- Writing -----

	/// Writes everything that is ready.  If `final_flush`, all completed records are written regardless of age (call only
	/// after the monitor has stopped and in-flight pings have completed or been voided).
	pub fn flush(&self, final_flush: bool) -> io::Result<()> {
		let mut fs = self.file.lock().unwrap();
		if fs.disposed || fs.segment.is_none() {
			return Ok(());
		}
		let mut batches: Vec<(u8, Vec<PingSample>)> = Vec::new();
		let pending = {
			let st = self.session.lock();
			let stable_before = if final_flush { i64::MAX } else { self.session.now_ms() - (self.session.longest_pending_timeout_ms(&st) as i64 + 2000) };
			for hop in st.hops() {
				let mut list = Vec::new();
				hop.copy_stable_records(&mut fs.cursors[hop.ttl as usize], stable_before, &mut list);
				if !list.is_empty() {
					batches.push((hop.ttl, list));
				}
			}
			std::mem::take(&mut *self.queue.lock().unwrap())
		};
		let origin = self.session.start_unix_ms;
		let mut events = pending.events;
		{
			let seg = fs.segment.as_mut().unwrap();
			// Addresses and host names first: records and events refer to them.
			let mut body = Vec::new();
			for (id, ip) in &pending.addresses {
				body.clear();
				body.put_u16(*id);
				body.put_ip(Some(*ip));
				write_block(&mut seg.output, BLOCK_ADDRESS, &body)?;
			}
			for (id, host) in &pending.hostnames {
				body.clear();
				body.put_u16(*id);
				body.put_string(host);
				write_block(&mut seg.output, BLOCK_HOSTNAME, &body)?;
			}
		}
		// Split the data at local midnight(s).  Times are stable from here on, so each part can be written in order.
		loop {
			let seg = fs.segment.as_mut().unwrap();
			let boundary = seg.next_midnight_unix_ms - origin; // session time
			let mut earliest_after = i64::MAX;
			for e in &events {
				if e.time_ms >= boundary {
					earliest_after = earliest_after.min(e.time_ms);
				}
			}
			for (_, records) in &batches {
				let idx = records.partition_point(|r| r.time_ms < boundary);
				if idx < records.len() {
					earliest_after = earliest_after.min(records[idx].time_ms);
				}
			}
			self.write_events(seg, &events, boundary)?;
			for (ttl, records) in &batches {
				let end = records.partition_point(|r| r.time_ms < boundary);
				self.write_records(seg, *ttl, &records[..end])?;
			}
			if earliest_after == i64::MAX {
				break;
			}
			// The day ended: the rest goes into a segment that starts at the beginning of its own day.
			let next_start = seg.next_midnight_unix_ms.max(local::day_start_unix_ms(origin + earliest_after));
			self.close_segment(&mut fs);
			self.open_segment(&mut fs, next_start)?;
			events.retain(|e| e.time_ms >= boundary);
			for (_, records) in batches.iter_mut() {
				let n = records.partition_point(|r| r.time_ms < boundary);
				records.drain(..n);
			}
		}
		commit_to_disk(fs.segment.as_mut().unwrap())
	}

	fn note_time(&self, seg: &mut Segment, session_ms: i64) {
		let unix = self.session.start_unix_ms + session_ms;
		if unix > seg.end_unix_ms {
			seg.end_unix_ms = unix;
		}
		seg.items += 1;
	}

	/// Writes the events before `to_ms` (session time).
	fn write_events(&self, seg: &mut Segment, events: &[RouteEvent], to_ms: i64) -> io::Result<()> {
		let mut body = Vec::with_capacity(16);
		for e in events.iter().filter(|e| e.time_ms < to_ms) {
			body.clear();
			body.put_i64(self.session.start_unix_ms + e.time_ms);
			body.put_u8(e.kind as u8);
			body.put_u8(e.ttl);
			body.put_u16(e.value);
			body.put_u8(e.initial as u8);
			write_block(&mut seg.output, BLOCK_ROUTE_EVENT, &body)?;
			self.note_time(seg, e.time_ms);
		}
		Ok(())
	}

	fn write_records(&self, seg: &mut Segment, ttl: u8, records: &[PingSample]) -> io::Result<()> {
		let mut body = Vec::new();
		for chunk in records.chunks(MAX_RECORDS_PER_BLOCK) {
			let base = chunk[0].time_ms;
			body.clear();
			body.put_u8(ttl);
			body.put_i64(self.session.start_unix_ms + base);
			body.put_varint(chunk.len() as u64);
			let (mut prev_t, mut prev_d) = (base, 0i64);
			for r in chunk {
				let d = r.time_ms - prev_t;
				body.put_varint(zigzag(d - prev_d));
				prev_d = d;
				prev_t = r.time_ms;
			}
			let mut prev_c = 0i64;
			for r in chunk {
				let c = if r.is_lost() { 0 } else { r.rtt as i64 + 1 };
				body.put_varint(zigzag(c - prev_c));
				prev_c = c;
			}
			for r in chunk {
				body.put_varint(r.addr.wrapping_add(1) as u64);
			}
			write_block(&mut seg.output, BLOCK_RECORDS, &body)?;
			self.note_time(seg, chunk[chunk.len() - 1].time_ms);
		}
		Ok(())
	}

	/// Writes all remaining data and closes the file.  Call after the monitor has stopped.
	pub fn dispose(&self) {
		self.close(true);
	}

	/// Stops saving while the session keeps running: writes the records that can no longer change and closes the file.
	pub fn stop_while_running(&self) {
		self.close(false);
	}

	fn close(&self, final_flush: bool) {
		self.session.remove_listener(self.listener_id);
		if self.file.lock().unwrap().disposed {
			return;
		}
		let _ = self.flush(final_flush);
		let mut fs = self.file.lock().unwrap();
		if fs.disposed {
			return;
		}
		fs.disposed = true;
		self.close_segment(&mut fs);
	}
}

fn write_block(out: &mut Output, typ: u8, content: &[u8]) -> io::Result<()> {
	let mut block = Vec::with_capacity(content.len() + 6);
	block.put_u8(typ);
	block.put_varint(content.len() as u64);
	block.extend_from_slice(content);
	out.write_all(&block)
}

fn write_end_time(file: &File, end_unix_ms: i64) {
	if end_unix_ms > 0 {
		let _ = write_at(file, &end_unix_ms.to_le_bytes(), END_TIME_OFFSET);
	}
}

fn commit_to_disk(seg: &mut Segment) -> io::Result<()> {
	seg.output.flush()?;
	write_end_time(&seg.file, seg.end_unix_ms);
	Ok(())
}
