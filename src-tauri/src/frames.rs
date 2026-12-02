//! Binary frames sent to the user interface (the data plane).  All numbers are little-endian.
//!
//! - LiveBatch (0x11): `[count u16]`, then per item `{sessionId u16, ttl u8, kind u8, timeUnixMs f64, rtt u16, addr u16}`.
//! - QueryResult (0x12): `[queryId u32][sessionId u16][msPerCol u32][startCol f64][colCount u16][hopCount u16]`, then per hop
//!   `{ttl u8, nonEmpty u16, then per non-empty column {col u16, n u16, lost u16, min u16, max u16, sum f32, addr u16, flags u8}}`.

use crate::storage::hop_series::ColumnStats;

pub const LIVE_BATCH: u8 = 0x11;
pub const QUERY_RESULT: u8 = 0x12;

/// One live ping result: kind 0 = a completed sample, 1 = a void (retracts a sample sent before).
#[derive(Clone, Copy, Debug)]
pub struct LiveItem {
	pub session_id: u16,
	pub ttl: u8,
	pub kind: u8,
	pub time_unix_ms: f64,
	pub rtt: u16,
	pub addr: u16,
}

/// Appends little-endian values to a byte vector.
pub struct FrameWriter(pub Vec<u8>);

impl FrameWriter {
	pub fn with_capacity(n: usize) -> FrameWriter {
		FrameWriter(Vec::with_capacity(n))
	}
	pub fn u8(&mut self, v: u8) {
		self.0.push(v);
	}
	pub fn u16(&mut self, v: u16) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}
	pub fn u32(&mut self, v: u32) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}
	pub fn f32(&mut self, v: f32) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}
	pub fn f64(&mut self, v: f64) {
		self.0.extend_from_slice(&v.to_le_bytes());
	}
	pub fn patch_u16(&mut self, offset: usize, v: u16) {
		self.0[offset..offset + 2].copy_from_slice(&v.to_le_bytes());
	}

	pub fn live_item(&mut self, li: &LiveItem) {
		self.u16(li.session_id);
		self.u8(li.ttl);
		self.u8(li.kind);
		self.f64(li.time_unix_ms);
		self.u16(li.rtt);
		self.u16(li.addr);
	}
}

pub fn build_query_frame(query_id: u32, session_id: u32, ms_per_col: i64, start_col: i64, col_count: usize, results: &[(u8, ColumnStats, usize)]) -> Vec<u8> {
	let estimate = 32 + results.iter().map(|r| 3 + r.2 * 17).sum::<usize>();
	let mut w = FrameWriter::with_capacity(estimate);
	w.u8(QUERY_RESULT);
	w.u32(query_id);
	w.u16(session_id as u16);
	w.u32(ms_per_col as u32);
	w.f64(start_col as f64);
	w.u16(col_count as u16);
	w.u16(results.len() as u16);
	for (ttl, st, non_empty) in results {
		w.u8(*ttl);
		w.u16(*non_empty as u16);
		for c in 0..st.n.len() {
			if st.n[c] == 0 {
				continue;
			}
			w.u16(c as u16);
			w.u16(st.n[c]);
			w.u16(st.lost[c]);
			w.u16(st.min[c]);
			w.u16(st.max[c]);
			w.f32(st.sum[c]);
			w.u16(st.addr[c]);
			w.u8(st.flags[c]);
		}
	}
	w.0
}
