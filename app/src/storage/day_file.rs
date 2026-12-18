//! Viewing one full-resolution day file (`raw-YYYY-MM-DD.ptday`, format version 6) on its own, from the History list: a
//! read-only session per graph slot the file holds.

use super::codec::*;
use super::config_data::merge_intervals;
use super::frame::{self, FILE_HEADER_LEN, FRAME_HEADER_LEN, FileKind, FrameInfo};
use super::records::*;
use super::session::MonitoringSession;
use super::stats::NO_ADDR;
use std::fs::File;
use std::io;
use std::net::{IpAddr, Ipv4Addr};
use std::path::Path;
use std::sync::Arc;

/// What the History list shows of a day file.
pub struct DayFileInfo {
	pub config_guid: String,
	pub config_name: String,
	pub start_unix_ms: i64,
	pub end_unix_ms: i64,
}

/// Reads a day file's information frame (the file's first), without reading its data.
pub fn describe(path: &Path) -> Option<DayFileInfo> {
	let file = File::open(path).ok()?;
	if frame::read_file_header(&file).ok()? != FileKind::Raw {
		return None;
	}
	let mut h = [0u8; FRAME_HEADER_LEN];
	if frame::read_full_at(&file, &mut h, FILE_HEADER_LEN).ok()? < h.len() {
		return None;
	}
	let header = frame::parse_header(&h)?;
	if header.kind != FRAME_INFO {
		return None;
	}
	let payload = frame::read_frame(&file, &FrameInfo { offset: FILE_HEADER_LEN, header }).ok()?;
	let info = FileInfo::decode(&payload).ok()?;
	Some(DayFileInfo { config_guid: info.config_guid, config_name: info.config_name, start_unix_ms: header.from, end_unix_ms: header.to })
}

pub struct Opened {
	pub sessions: Vec<Arc<MonitoringSession>>,
	/// Damaged parts were skipped.
	pub damaged: bool,
}

/// Reads a day file into read-only sessions.
pub fn open(path: &Path) -> io::Result<Opened> {
	let file = File::open(path)?;
	let scan = frame::scan(&file, false)?;
	if scan.kind != Some(FileKind::Raw) {
		return Err(io::Error::new(io::ErrorKind::InvalidData, "Not a full-resolution data file."));
	}
	let mut damaged = !scan.damaged.is_empty();
	let mut frames: Vec<FrameInfo> = scan.frames.into_iter().filter(|f| f.header.kind == FRAME_RAW && f.header.to >= f.header.from).collect();
	// Overlapping frames (see "Coverage" in super::store): the one met first is used.
	frames.sort_by(|a, b| a.header.from.cmp(&b.header.from).then(b.header.to.cmp(&a.header.to)).then(b.offset.cmp(&a.offset)));
	let mut covered_to = i64::MIN;
	frames.retain(|f| {
		let keep = f.header.from >= covered_to;
		if keep {
			covered_to = f.header.to;
		}
		keep
	});
	let origin = frames.first().map_or(0, |f| f.header.from);
	let mut sessions: Vec<Arc<MonitoringSession>> = Vec::new();
	let mut coverage = Vec::new();
	for info in &frames {
		let batch = match frame::read_frame(&file, info).and_then(|p| RawBatch::decode(&p, info.header.from)) {
			Ok(b) => b,
			Err(_) => {
				damaged = true;
				continue;
			}
		};
		coverage.push((info.header.from, info.header.to));
		let mut map: Vec<Arc<MonitoringSession>> = Vec::with_capacity(batch.hosts.len());
		for d in &batch.hosts {
			let s = match sessions.iter().find(|s| s.slot == d.slot) {
				Some(s) => Arc::clone(s),
				None => {
					let target = d.targets.last().copied().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
					let s = MonitoringSession::new(target, &d.display_name, d.mode, d.interval_ms, d.timeout_ms, origin, true, Some(&d.key), d.slot);
					let i = sessions.partition_point(|x| x.slot < d.slot);
					sessions.insert(i, Arc::clone(&s));
					s
				}
			};
			s.load_descriptor(d, i64::MIN);
			map.push(s);
		}
		let ids = |s: &MonitoringSession| -> Vec<u16> {
			batch
				.addrs
				.iter()
				.map(|a| {
					let id = s.load_address(a.ip);
					if !a.host.is_empty() {
						s.load_hostname(id, &a.host);
					}
					id
				})
				.collect()
		};
		let mut addr_ids: Vec<Option<Vec<u16>>> = vec![None; map.len()];
		for series in &batch.series {
			let s = &map[series.host];
			let ids = addr_ids[series.host].get_or_insert_with(|| ids(s));
			let records: Vec<PingSample> = series
				.pings
				.iter()
				.map(|p| PingSample::new(p.time - s.start_unix_ms, p.rtt, if p.addr == NO_ADDR { ADDR_NONE } else { ids[p.addr as usize] }))
				.collect();
			s.load_records(series.ttl, &records);
		}
		for e in &batch.events {
			let s = &map[e.host];
			let value = if e.kind == RouteEventKind::DestinationTtl {
				e.value as u16
			} else {
				addr_ids[e.host].get_or_insert_with(|| ids(s))[e.value as usize]
			};
			s.load_route_event(RouteEvent { time_ms: e.time - s.start_unix_ms, kind: e.kind, ttl: e.ttl, value, initial: e.initial });
		}
	}
	for s in &sessions {
		let tolerance = super::config_data::MIN_GAP_MS.max(2 * s.lock().interval_ms as i64);
		let merged = merge_intervals(coverage.clone(), tolerance);
		let gaps = merged.windows(2).map(|w| (w[0].1, w[1].0)).collect();
		s.set_history(merged.first().map_or(origin, |m| m.0), gaps);
	}
	Ok(Opened { sessions, damaged })
}
