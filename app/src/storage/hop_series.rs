//! All pings sent to one TTL position of a session, in send order.
//!
//! Every record carries the id of the address that replied, so a hop whose responding router changes (route change) or
//! alternates (ECMP load balancing) remains a single, gap-free series.  Series are keyed by TTL, never by (TTL, address).
//!
//! Records live in fixed-size chunks so that appends are O(1), lookups by [`RecordHandle`] are O(1), time-range lookups are
//! O(log n), and old data can be pruned by dropping whole chunks.  Each chunk has a 64-bit base time and its records store
//! 32-bit offsets from it, so records stay 8 bytes while sessions can run indefinitely.
//!
//! Not thread safe: the owning session's lock guards it.

use super::records::*;

pub const CHUNK_SIZE: usize = 4096;
/// Width of the time buckets whose statistics are cached (aligned to multiples of it in Unix time).
pub const BUCKET_MS: i64 = 60_000;
/// Columns at least this wide are aggregated from bucket summaries.
pub const MIN_BUCKETED_COLUMN_MS: i64 = BUCKET_MS;

pub const FLAG_MULTIPLE_ADDRESSES: u8 = 1;

struct Chunk {
	records: Box<[PingRecord]>,
	base: i64,
	/// Used slots.  Chunks other than the last are normally full, but a chunk is started early if its 32-bit offsets would
	/// overflow.
	used: usize,
}

/// Statistics of the completed records in one bucket, computed when first needed and kept until a record in the bucket
/// changes.  The address is the Boyer-Moore majority candidate with its remaining votes.
#[derive(Clone, Copy, Default)]
struct BucketSummary {
	valid: bool,
	flags: u8,
	min: u16,
	max: u16,
	addr: u16,
	n: i64,
	lost: i64,
	votes: i64,
	sum: f64,
}

pub struct HopSeries {
	/// TTL of this hop (1-255), or 0 for a direct (non-traceroute) series.
	pub ttl: u8,
	chunks: Vec<Chunk>,
	first_logical_chunk: i64,
	last_time_ms: i64,
	/// Record slots currently held (including pending and void records).
	pub count: i64,
	/// Successful replies currently recorded (excluding voided ones).
	pub reply_count: i64,
	/// Session time of the most recent successful reply, or -1 if none.
	pub last_reply_time_ms: i64,
	/// Pings sent since the most recent successful reply.
	pub sent_since_last_reply: i32,

	buckets: Vec<BucketSummary>,
	/// Unix bucket index of buckets[0].
	bucket_first: i64,
	bucket_count: usize,
	/// Unix time of session time 0, which aligns buckets to Unix time; set by the first bucketed query.
	bucket_origin_unix: i64,
	/// Records before this session time are ignored: they are saved on disk, which answers for them (see
	/// [`super::session::SessionState::disk_floor_unix`]).
	floor_ms: i64,
}

/// Per-column aggregation results for one hop.  Arrays are indexed by column offset.
pub struct ColumnStats {
	/// Completed pings (successes + losses).
	pub n: Vec<u32>,
	pub lost: Vec<u32>,
	pub min: Vec<u16>,
	pub max: Vec<u16>,
	/// Sum of successful RTTs.
	pub sum: Vec<f64>,
	/// Dominant responding address id.
	pub addr: Vec<u16>,
	pub flags: Vec<u8>,
	votes: Vec<i64>,
}

impl ColumnStats {
	pub fn new(len: usize) -> ColumnStats {
		ColumnStats {
			n: vec![0; len],
			lost: vec![0; len],
			min: vec![0; len],
			max: vec![0; len],
			sum: vec![0.0; len],
			addr: vec![ADDR_NONE; len],
			flags: vec![0; len],
			votes: vec![0; len],
		}
	}
	pub fn len(&self) -> usize {
		self.n.len()
	}

	/// Adds statistics read from disk (with the address mapped to a session address id) to column `col`.  Returns true if
	/// the column was empty before.
	pub fn add_stats(&mut self, col: usize, s: &super::stats::Stats, addr: u16) -> bool {
		if s.n == 0 {
			return false;
		}
		let summary = BucketSummary {
			valid: true,
			flags: if s.multi() { FLAG_MULTIPLE_ADDRESSES } else { 0 },
			min: s.min,
			max: s.max,
			addr,
			n: s.n as i64,
			lost: s.lost as i64,
			votes: s.votes as i64,
			sum: s.sum as f64,
		};
		let mut non_empty = 0;
		add_bucket(self, col, &summary, &mut non_empty);
		non_empty > 0
	}
}

fn floor_div(a: i64, b: i64) -> i64 {
	a.div_euclid(b)
}

impl HopSeries {
	pub fn new(ttl: u8) -> HopSeries {
		HopSeries {
			ttl,
			chunks: Vec::new(),
			first_logical_chunk: 0,
			last_time_ms: 0,
			count: 0,
			reply_count: 0,
			last_reply_time_ms: -1,
			sent_since_last_reply: 0,
			buckets: Vec::new(),
			bucket_first: 0,
			bucket_count: 0,
			bucket_origin_unix: 0,
			floor_ms: i64::MIN,
		}
	}

	/// Ignores records before session time `floor_ms` from now on, and frees the chunks that hold only such records.
	pub fn set_floor(&mut self, floor_ms: i64) {
		if floor_ms == self.floor_ms {
			return;
		}
		self.floor_ms = floor_ms;
		// The summaries of the buckets around the floor counted records on both sides of it.
		self.bucket_count = 0;
		if floor_ms != i64::MAX {
			self.prune_older_than(floor_ms);
		}
	}

	/// The completed records (not void) in session time [from, to) that are not below the floor.
	pub fn records_in(&self, from: i64, to: i64, out: &mut Vec<PingSample>) {
		let mut index = self.lower_bound(from.max(self.floor_ms));
		let end = self.end_index();
		while index < end {
			let Some((li, slot)) = self.locate(&mut index) else { return };
			let c = &self.chunks[li];
			let r = c.records[slot];
			let t = c.base + r.offset_ms as i64;
			if t >= to {
				return;
			}
			if r.rtt != RTT_PENDING && r.rtt != RTT_VOID {
				out.push(PingSample::new(t, r.rtt, r.addr));
			}
			index += 1;
		}
	}

	/// Logical index of the first record still held.  Increases as chunks are pruned.
	pub fn first_index(&self) -> i64 {
		self.first_logical_chunk * CHUNK_SIZE as i64
	}

	/// Logical index one past the last record.
	pub fn end_index(&self) -> i64 {
		match self.chunks.last() {
			None => self.first_index(),
			Some(last) => self.first_index() + (self.chunks.len() as i64 - 1) * CHUNK_SIZE as i64 + last.used as i64,
		}
	}

	/// The time of the newest record (that of a record just appended, after clamping).
	pub fn last_time_ms(&self) -> i64 {
		self.last_time_ms
	}

	/// Appends a pending record.  Times are clamped to be non-decreasing so that binary search remains valid.
	pub fn begin(&mut self, time_ms: i64) -> RecordHandle {
		self.sent_since_last_reply += 1;
		self.append(time_ms, RTT_PENDING, ADDR_NONE)
	}

	/// Appends an already-completed sample (used when loading from disk).
	pub fn append_completed(&mut self, s: PingSample) {
		self.append(s.time_ms, s.rtt, s.addr);
		self.note_completion(PingSample::new(s.time_ms.max(self.last_time_ms), s.rtt, s.addr));
	}

	fn append(&mut self, time_ms: i64, rtt: u16, addr: u16) -> RecordHandle {
		let time_ms = time_ms.max(self.last_time_ms);
		self.last_time_ms = time_ms;
		let need_new = match self.chunks.last() {
			None => true,
			Some(c) => c.used == CHUNK_SIZE || time_ms - c.base > u32::MAX as i64,
		};
		if need_new {
			self.chunks.push(Chunk { records: vec![PingRecord::default(); CHUNK_SIZE].into_boxed_slice(), base: time_ms, used: 0 });
		}
		let list_index = self.chunks.len() - 1;
		let c = &mut self.chunks[list_index];
		let slot = c.used;
		c.used += 1;
		c.records[slot] = PingRecord { offset_ms: (time_ms - c.base) as u32, rtt, addr };
		self.count += 1;
		self.invalidate_bucket(time_ms);
		RecordHandle { chunk: self.first_logical_chunk + list_index as i64, slot }
	}

	/// Sets the result of a pending record.  Returns the completed sample, or None if the record no longer exists (pruned)
	/// or was already completed.
	pub fn complete(&mut self, h: RecordHandle, rtt: u16, addr: u16) -> Option<PingSample> {
		let (li, slot) = self.try_get_slot(h)?;
		let c = &mut self.chunks[li];
		let r = &mut c.records[slot];
		if r.rtt != RTT_PENDING {
			return None;
		}
		r.rtt = rtt;
		r.addr = addr;
		let completed = PingSample::new(c.base + r.offset_ms as i64, rtt, addr);
		self.invalidate_bucket(completed.time_ms);
		self.note_completion(completed);
		Some(completed)
	}

	fn note_completion(&mut self, s: PingSample) {
		if s.is_success() {
			self.reply_count += 1;
			if s.time_ms > self.last_reply_time_ms {
				self.last_reply_time_ms = s.time_ms;
			}
			self.sent_since_last_reply = 0;
		}
	}

	/// Marks a record as void (excluded from all statistics).  Returns the sample as it was before, or None if the record
	/// does not exist or is already void.
	pub fn make_void(&mut self, h: RecordHandle) -> Option<PingSample> {
		let (li, slot) = self.try_get_slot(h)?;
		let c = &mut self.chunks[li];
		let r = &mut c.records[slot];
		if r.rtt == RTT_VOID {
			return None;
		}
		let previous = PingSample::new(c.base + r.offset_ms as i64, r.rtt, r.addr);
		r.rtt = RTT_VOID;
		if previous.is_success() {
			self.reply_count -= 1;
		}
		self.invalidate_bucket(previous.time_ms);
		Some(previous)
	}

	pub fn try_get(&self, h: RecordHandle) -> Option<PingSample> {
		let (li, slot) = self.try_get_slot(h)?;
		let c = &self.chunks[li];
		let r = c.records[slot];
		Some(PingSample::new(c.base + r.offset_ms as i64, r.rtt, r.addr))
	}

	fn try_get_slot(&self, h: RecordHandle) -> Option<(usize, usize)> {
		let li = h.chunk - self.first_logical_chunk;
		if li < 0 || li as usize >= self.chunks.len() {
			return None;
		}
		let li = li as usize;
		(h.slot < self.chunks[li].used).then_some((li, h.slot))
	}

	/// Converts a logical index to (chunk, slot), skipping the unused tail of a chunk that was started early.  Updates
	/// `index` past skipped slots.  None past the end.
	fn locate(&self, index: &mut i64) -> Option<(usize, usize)> {
		loop {
			let rel = *index - self.first_index();
			let li = (rel / CHUNK_SIZE as i64) as usize;
			let slot = (rel % CHUNK_SIZE as i64) as usize;
			if li >= self.chunks.len() {
				return None;
			}
			if slot < self.chunks[li].used {
				return Some((li, slot));
			}
			*index = self.first_index() + (li as i64 + 1) * CHUNK_SIZE as i64;
		}
	}

	fn last_time_of(&self, li: usize) -> i64 {
		let c = &self.chunks[li];
		c.base + c.records[c.used - 1].offset_ms as i64
	}

	/// The logical index of the first record with time >= `time_ms`, or [`end_index`](Self::end_index) if none.
	pub fn lower_bound(&self, time_ms: i64) -> i64 {
		if self.chunks.is_empty() {
			return self.first_index();
		}
		let (mut lo, mut hi) = (0usize, self.chunks.len() - 1);
		if self.last_time_of(hi) < time_ms {
			return self.end_index();
		}
		while lo < hi {
			let mid = (lo + hi) / 2;
			if self.last_time_of(mid) < time_ms {
				lo = mid + 1;
			} else {
				hi = mid;
			}
		}
		let c = &self.chunks[lo];
		// partition_point: the first record whose time is not below `time_ms`.
		let a = c.records[..c.used].partition_point(|r| c.base + (r.offset_ms as i64) < time_ms);
		self.first_index() + lo as i64 * CHUNK_SIZE as i64 + a as i64
	}

	/// Aggregates completed records into time-aligned columns.  Column `k` covers absolute Unix time
	/// [(start_col + k) * ms_per_col, (start_col + k + 1) * ms_per_col).  Columns of at least [`MIN_BUCKETED_COLUMN_MS`]
	/// are made mostly from cached statistics of whole buckets, so the cost of a zoomed-out query does not grow with the
	/// number of records it covers.  Returns the number of non-empty columns.
	pub fn aggregate(&mut self, session_start_unix_ms: i64, start_col: i64, ms_per_col: i64, target: &mut ColumnStats) -> usize {
		let col_count = target.len() as i64;
		let range_start_unix = start_col * ms_per_col;
		let rel_start = range_start_unix - session_start_unix_ms;
		let rel_end = (start_col + col_count) * ms_per_col - session_start_unix_ms;
		if rel_end <= 0 || self.chunks.is_empty() || col_count == 0 {
			return 0;
		}
		let mut non_empty = 0;
		if ms_per_col < MIN_BUCKETED_COLUMN_MS {
			self.aggregate_records(rel_start, rel_end, rel_start, ms_per_col, target, &mut non_empty);
			return non_empty;
		}

		self.set_bucket_origin(session_start_unix_ms);
		// Only columns that overlap the data can hold anything.
		let data_start = self.chunks[0].base + self.chunks[0].records[0].offset_ms as i64;
		let data_end = self.last_time_ms + 1;
		let k0 = floor_div(data_start - rel_start, ms_per_col).clamp(0, col_count);
		let k1 = (floor_div(data_end - 1 - rel_start, ms_per_col) + 1).clamp(k0, col_count);
		if k0 >= k1 {
			return 0;
		}
		self.ensure_buckets(self.bucket_of(rel_start.max(data_start)), self.bucket_of(rel_end.min(data_end) - 1) + 1);
		for k in k0..k1 {
			let u0 = range_start_unix + k * ms_per_col;
			let u1 = u0 + ms_per_col;
			// Whole buckets [b0, b1) lie inside the column; the rest of it is read record by record.
			let b0 = floor_div(u0 + BUCKET_MS - 1, BUCKET_MS);
			let b1 = floor_div(u1, BUCKET_MS);
			if b0 >= b1 {
				self.aggregate_records(u0 - session_start_unix_ms, u1 - session_start_unix_ms, rel_start, ms_per_col, target, &mut non_empty);
				continue;
			}
			if u0 < b0 * BUCKET_MS {
				self.aggregate_records(u0 - session_start_unix_ms, b0 * BUCKET_MS - session_start_unix_ms, rel_start, ms_per_col, target, &mut non_empty);
			}
			let b_from = b0.max(self.bucket_first);
			let b_to = b1.min(self.bucket_first + self.bucket_count as i64);
			for b in b_from..b_to {
				let i = (b - self.bucket_first) as usize;
				if !self.buckets[i].valid {
					self.buckets[i] = self.compute_bucket(b);
				}
				let s = self.buckets[i];
				add_bucket(target, k as usize, &s, &mut non_empty);
			}
			if b1 * BUCKET_MS < u1 {
				self.aggregate_records(b1 * BUCKET_MS - session_start_unix_ms, u1 - session_start_unix_ms, rel_start, ms_per_col, target, &mut non_empty);
			}
		}
		non_empty
	}

	/// Adds the completed records in session time [rel_from, rel_to) to the columns of `ms_per_col` that start at session
	/// time `rel_column0`.
	fn aggregate_records(&self, rel_from: i64, rel_to: i64, rel_column0: i64, ms_per_col: i64, t: &mut ColumnStats, non_empty: &mut usize) {
		let col_count = t.len() as i64;
		let mut index = self.lower_bound(rel_from);
		let end = self.end_index();
		while index < end {
			let Some((li, mut slot)) = self.locate(&mut index) else { break };
			let c = &self.chunks[li];
			while slot < c.used {
				let r = c.records[slot];
				let time = c.base + r.offset_ms as i64;
				if time >= rel_to {
					return;
				}
				slot += 1;
				index += 1;
				let rtt = r.rtt;
				if rtt == RTT_PENDING || rtt == RTT_VOID || time < self.floor_ms {
					continue;
				}
				let col_l = (time - rel_column0) / ms_per_col;
				if col_l < 0 || col_l >= col_count || time < rel_column0 {
					continue;
				}
				let col = col_l as usize;
				if t.n[col] == 0 {
					*non_empty += 1;
					t.min[col] = u16::MAX;
					t.max[col] = 0;
					t.addr[col] = ADDR_NONE;
				}
				t.n[col] += 1;
				if rtt == RTT_LOST {
					t.lost[col] += 1;
					continue;
				}
				t.sum[col] += rtt as f64;
				t.min[col] = t.min[col].min(rtt);
				t.max[col] = t.max[col].max(rtt);
				// Boyer-Moore majority vote for the dominant responding address.
				let a = r.addr;
				if t.votes[col] == 0 {
					if t.addr[col] != ADDR_NONE && t.addr[col] != a {
						t.flags[col] |= FLAG_MULTIPLE_ADDRESSES;
					}
					t.addr[col] = a;
					t.votes[col] = 1;
				} else if t.addr[col] == a {
					t.votes[col] += 1;
				} else {
					t.flags[col] |= FLAG_MULTIPLE_ADDRESSES;
					t.votes[col] -= 1;
				}
			}
		}
	}

	/// Unix bucket index of a session time.
	fn bucket_of(&self, rel_ms: i64) -> i64 {
		floor_div(rel_ms + self.bucket_origin_unix, BUCKET_MS)
	}

	fn set_bucket_origin(&mut self, session_start_unix_ms: i64) {
		if self.bucket_origin_unix == session_start_unix_ms && self.bucket_count > 0 {
			return;
		}
		self.bucket_origin_unix = session_start_unix_ms;
		self.bucket_count = 0;
	}

	/// Makes the summary array cover Unix buckets [lo, hi).
	fn ensure_buckets(&mut self, lo: i64, hi: i64) {
		if hi <= lo {
			return;
		}
		if self.bucket_count == 0 {
			self.bucket_first = lo;
		}
		let new_first = lo.min(self.bucket_first);
		let new_end = hi.max(self.bucket_first + self.bucket_count as i64);
		let shift = (self.bucket_first - new_first) as usize;
		let new_count = (new_end - new_first) as usize;
		if shift == 0 && new_count <= self.buckets.len() {
			// Slots past the old end may hold summaries from before a prune or reset.
			for b in &mut self.buckets[self.bucket_count..new_count] {
				*b = BucketSummary::default();
			}
			self.bucket_count = new_count;
			return;
		}
		// Room to grow at the end, where a running session adds a bucket every minute.
		let mut grown = vec![BucketSummary::default(); new_count + 64.max(new_count / 2)];
		grown[shift..shift + self.bucket_count].copy_from_slice(&self.buckets[..self.bucket_count]);
		self.buckets = grown;
		self.bucket_first = new_first;
		self.bucket_count = new_count;
	}

	/// After records were pruned: drops the summaries of buckets before the first record and forgets that record's (now
	/// partial) bucket.
	fn trim_buckets(&mut self) {
		if self.bucket_count == 0 || self.chunks.is_empty() {
			return;
		}
		let first = self.bucket_of(self.chunks[0].base + self.chunks[0].records[0].offset_ms as i64);
		let drop = first - self.bucket_first;
		if drop >= self.bucket_count as i64 {
			self.bucket_count = 0;
			return;
		}
		if drop > 0 {
			let d = drop as usize;
			self.buckets.copy_within(d..self.bucket_count, 0);
			self.bucket_count -= d;
			self.bucket_first = first;
		}
		if first >= self.bucket_first {
			self.buckets[(first - self.bucket_first) as usize].valid = false;
		}
	}

	/// Forgets the summary of the bucket holding a record that changed.
	fn invalidate_bucket(&mut self, rel_ms: i64) {
		if self.bucket_count == 0 {
			return;
		}
		let i = self.bucket_of(rel_ms) - self.bucket_first;
		if i >= 0 && (i as usize) < self.bucket_count {
			self.buckets[i as usize].valid = false;
		}
	}

	fn compute_bucket(&self, b: i64) -> BucketSummary {
		let mut s = BucketSummary { valid: true, min: u16::MAX, addr: ADDR_NONE, ..Default::default() };
		let rel0 = b * BUCKET_MS - self.bucket_origin_unix;
		let rel1 = rel0 + BUCKET_MS;
		let mut index = self.lower_bound(rel0);
		let end = self.end_index();
		while index < end {
			let Some((li, mut slot)) = self.locate(&mut index) else { break };
			let c = &self.chunks[li];
			while slot < c.used {
				let r = c.records[slot];
				let time = c.base + r.offset_ms as i64;
				if time >= rel1 {
					return s;
				}
				slot += 1;
				index += 1;
				let rtt = r.rtt;
				if rtt == RTT_PENDING || rtt == RTT_VOID || time < self.floor_ms {
					continue;
				}
				s.n += 1;
				if rtt == RTT_LOST {
					s.lost += 1;
					continue;
				}
				s.sum += rtt as f64;
				s.min = s.min.min(rtt);
				s.max = s.max.max(rtt);
				let a = r.addr;
				if s.votes == 0 {
					if s.addr != ADDR_NONE && s.addr != a {
						s.flags |= FLAG_MULTIPLE_ADDRESSES;
					}
					s.addr = a;
					s.votes = 1;
				} else if s.addr == a {
					s.votes += 1;
				} else {
					s.flags |= FLAG_MULTIPLE_ADDRESSES;
					s.votes -= 1;
				}
			}
		}
		s
	}

	/// Drops leading chunks whose records are all older than `cutoff_ms`.  The final chunk is never dropped.
	pub fn prune_older_than(&mut self, cutoff_ms: i64) {
		let mut drop = 0;
		while drop + 1 < self.chunks.len() && self.last_time_of(drop) < cutoff_ms {
			drop += 1;
		}
		if drop == 0 {
			return;
		}
		for c in &self.chunks[..drop] {
			self.count -= c.used as i64;
		}
		self.chunks.drain(..drop);
		self.first_logical_chunk += drop as i64;
		self.trim_buckets();
	}

	/// The time of the first record still pending at or after logical index `cursor` and before `before`, or `before`: the
	/// records before the returned time can no longer change.
	pub fn stable_end(&self, cursor: i64, before: i64) -> i64 {
		let mut index = cursor.max(self.first_index());
		let end = self.end_index();
		while index < end {
			let Some((li, slot)) = self.locate(&mut index) else { break };
			let c = &self.chunks[li];
			let r = c.records[slot];
			let t = c.base + r.offset_ms as i64;
			if t >= before {
				break;
			}
			if r.rtt == RTT_PENDING {
				return t;
			}
			index += 1;
		}
		before
	}

	/// Copies completed records starting at logical index `cursor` into `output`, stopping at the first record that is still
	/// pending or that is not older than `stable_before_ms`.  Void records are skipped.  Advances `cursor` past everything
	/// consumed.
	pub fn copy_stable_records(&self, cursor: &mut i64, stable_before_ms: i64, output: &mut Vec<PingSample>) {
		if *cursor < self.first_index() {
			*cursor = self.first_index();
		}
		let end = self.end_index();
		while *cursor < end {
			let Some((li, slot)) = self.locate(cursor) else { return };
			let c = &self.chunks[li];
			let r = c.records[slot];
			let t = c.base + r.offset_ms as i64;
			if t >= stable_before_ms || r.rtt == RTT_PENDING {
				return;
			}
			if r.rtt != RTT_VOID {
				output.push(PingSample::new(t, r.rtt, r.addr));
			}
			*cursor += 1;
		}
	}
}

/// Adds a bucket summary to column `col`, the same as adding its records one by one.
fn add_bucket(t: &mut ColumnStats, col: usize, s: &BucketSummary, non_empty: &mut usize) {
	if s.n == 0 {
		return;
	}
	if t.n[col] == 0 {
		*non_empty += 1;
		t.min[col] = u16::MAX;
		t.max[col] = 0;
		t.addr[col] = ADDR_NONE;
	}
	t.n[col] = (t.n[col] as i64 + s.n).min(u32::MAX as i64) as u32;
	t.lost[col] = (t.lost[col] as i64 + s.lost).min(u32::MAX as i64) as u32;
	t.flags[col] |= s.flags;
	if s.n == s.lost {
		return;
	}
	t.sum[col] += s.sum;
	t.min[col] = t.min[col].min(s.min);
	t.max[col] = t.max[col].max(s.max);
	// Merge the majority candidates as weighted votes.
	if t.votes[col] == 0 {
		if t.addr[col] != ADDR_NONE && t.addr[col] != s.addr {
			t.flags[col] |= FLAG_MULTIPLE_ADDRESSES;
		}
		t.addr[col] = s.addr;
		t.votes[col] = s.votes;
	} else if t.addr[col] == s.addr {
		t.votes[col] += s.votes;
	} else {
		t.flags[col] |= FLAG_MULTIPLE_ADDRESSES;
		if s.votes > t.votes[col] {
			t.addr[col] = s.addr;
			t.votes[col] = s.votes - t.votes[col];
		} else {
			t.votes[col] -= s.votes;
		}
	}
}
