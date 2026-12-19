//! Waterfalls: the compact view of a configuration on the overview page (a port of the browser interface's
//! Waterfall.js, where the design is explained at length).
//!
//! A waterfall is a grid of cells: a row per host (each hop of a traced route, the destination twice as tall), a column
//! per slice of time, the newest at the right.  A cell's color is the host's average round trip time on a green →
//! yellow → orange ramp anchored at the configuration's thresholds, blended toward red by loss; gray for a hop that
//! ignores pings while the destination answers.
//!
//! Every waterfall shares one time scale (see [`SCALES`]); columns are aligned to absolute time, so they all step left
//! together once per newest column.  A waterfall is recomputed only when its data changed or a column boundary passed:
//! a few hundred cells, expanded to device pixels and uploaded as one small texture.

use super::conn::Connection;
use super::data::{ADDR_NONE, CHUNK_COLS, DataStore, Session};
use super::model::Config;
use eframe::egui::{self, Color32};
use std::collections::HashMap;

/// Width (and minimum height) of a cell, in points; rounded to whole device pixels.
pub const CELL_PT: f32 = 2.0;
/// Height of a waterfall, in points, unless it has too many rows to fit.
pub const HEIGHT_PT: f32 = 48.0;
/// Results never fill forward further than this (ms) into columns without results of their own.
const MAX_FILL_MS: f64 = 30000.0;
/// A program's waterfall (process monitoring) shows only its hosts that had pings this recently (ms): it shows the
/// program's recent health, not every host it talked to in the time shown.
const RECENT_MS: f64 = 60000.0;
/// A destination row is this many times as tall as a hop on the way to it.
const DEST_WEIGHT: usize = 2;

pub struct Scale {
	pub id: &'static str,
	/// Column durations (ms), newest (rightmost) first.
	pub levels: &'static [i64],
}

pub const SCALES: &[Scale] = &[
	Scale { id: "1000", levels: &[1000] },
	Scale { id: "2000", levels: &[2000] },
	Scale { id: "5000", levels: &[5000] },
	Scale { id: "10000", levels: &[10000] },
	Scale { id: "30000", levels: &[30000] },
	Scale { id: "60000", levels: &[60000] },
	Scale { id: "300000", levels: &[300000] },
	Scale { id: "900000", levels: &[900000] },
	Scale { id: "3600000", levels: &[3600000] },
	Scale { id: "step-1s-1m", levels: &[1000, 5000, 10000, 30000, 60000] },
	Scale { id: "step-1s-1h", levels: &[1000, 5000, 30000, 60000, 300000, 900000, 3600000] },
	Scale { id: "step-5s-15m", levels: &[5000, 30000, 60000, 300000, 900000] },
	Scale { id: "step-1m-1h", levels: &[60000, 300000, 900000, 3600000] },
];

pub fn scale_by_id(id: &str) -> &'static Scale {
	SCALES.iter().find(|s| s.id == id).unwrap_or(&SCALES[2])
}

/// How many columns each level of a scale gets, newest level first: an even split, the remainder to the oldest.
pub fn columns_per_level(levels: &[i64], cols: usize) -> Vec<usize> {
	let l = levels.len().min(cols).max(1);
	let per = cols / l;
	let mut out = vec![per; l];
	out[l - 1] += cols - per * l;
	out
}

/// The time a waterfall of `cols` columns shows at a scale (approximately).
pub fn scale_span_ms(levels: &[i64], cols: usize) -> f64 {
	columns_per_level(levels, cols).iter().zip(levels).map(|(n, ms)| (*n as i64 * ms) as f64).sum()
}

/// A newest column of a coarser level still filling up, made of the finer level's columns a..=b.
#[derive(Clone, Copy, Debug)]
pub struct Partial {
	pub x: usize,
	pub ms: i64,
	pub a: i64,
	pub b: i64,
	pub t0: f64,
	pub t1: f64,
}

/// Screen columns x0.. hold columns lc..=rc at `ms` per column.
#[derive(Clone, Copy, Debug)]
pub struct Segment {
	pub ms: i64,
	pub lc: i64,
	pub rc: i64,
	pub x0: usize,
	pub partial: Option<Partial>,
}

/// Places the columns of a scale: segments of whole columns of one level each, right to left (see Waterfall.js).
pub fn plan_columns(levels: &[i64], cols: usize, now: f64) -> Vec<Segment> {
	let counts = columns_per_level(levels, cols);
	let mut segs = Vec::new();
	let mut x1 = cols;
	let mut b: i64 = 0;
	for (k, &count) in counts.iter().enumerate() {
		let ms = levels[k];
		let mut n = count;
		let mut partial = None;
		let rc;
		if k == 0 {
			rc = (now / ms as f64).floor() as i64;
		} else {
			let p = b.div_euclid(ms) * ms;
			if p < b && n > 0 {
				let m = levels[k - 1];
				partial = Some(Partial { x: x1 - 1, ms: m, a: p / m, b: b / m - 1, t0: p as f64, t1: b as f64 });
				n -= 1;
				x1 -= 1;
			}
			rc = p / ms - 1;
		}
		let lc = rc - n as i64 + 1;
		segs.push(Segment { ms, lc, rc, x0: x1 - n, partial });
		x1 -= n;
		b = lc * ms;
	}
	segs
}

const DARK_GREEN: [u8; 3] = [24, 84, 24];
const GREEN: [u8; 3] = [64, 150, 64];
const OLIVE: [u8; 3] = [150, 150, 0];
const YELLOW: [u8; 3] = [240, 230, 0];
const ORANGE: [u8; 3] = [255, 120, 0];
const RED: [u8; 3] = [255, 0, 0];
pub const C_OUTSIDE: Color32 = Color32::from_rgb(12, 12, 17);
pub const C_EMPTY: Color32 = Color32::from_rgb(30, 30, 38);
pub const C_SILENT: Color32 = Color32::from_rgb(62, 62, 72);
const C_SEP: Color32 = Color32::BLACK;
const C_LOST: Color32 = Color32::from_rgb(255, 0, 0);
const RAMP_SIZE: usize = 1024;
const LOSS_STEPS: usize = 16;

/// The latency ramp for a configuration's thresholds, and the same colors blended toward red for each loss step.
pub struct Ramp {
	key: (i64, i64, i64),
	colors: Vec<Color32>,
	loss: Vec<Color32>,
	scale: f64,
}

fn mix_loss(c: [u8; 3], f: f64) -> [u8; 3] {
	let w = 0.35 + 0.65 * f.min(1.0);
	let m = |a: u8, b: u8| (a as f64 + (b as f64 - a as f64) * w).round() as u8;
	[m(c[0], RED[0]), m(c[1], RED[1]), m(c[2], RED[2])]
}

impl Ramp {
	pub fn new(cfg: &Config) -> Ramp {
		let bad = cfg.bad_threshold.max(1) as f64;
		let worse = (cfg.worse_threshold as f64).max(bad + 1.0);
		let top = (worse * 1.5).max(cfg.upper_limit as f64);
		let stops = [(0.0, DARK_GREEN), (bad / 2.0, GREEN), (bad, OLIVE), (worse, YELLOW), (top, ORANGE)];
		let mut rgb = Vec::with_capacity(RAMP_SIZE);
		let mut k = 0;
		for i in 0..RAMP_SIZE {
			let v = i as f64 / (RAMP_SIZE - 1) as f64 * top;
			while k < stops.len() - 2 && v > stops[k + 1].0 {
				k += 1;
			}
			let ((v0, c0), (v1, c1)) = (stops[k], stops[k + 1]);
			let f = ((v - v0) / (v1 - v0)).clamp(0.0, 1.0);
			let m = |j: usize| (c0[j] as f64 + (c1[j] as f64 - c0[j] as f64) * f).round() as u8;
			rgb.push([m(0), m(1), m(2)]);
		}
		let colors = rgb.iter().map(|c| Color32::from_rgb(c[0], c[1], c[2])).collect();
		let mut loss = Vec::with_capacity(LOSS_STEPS * RAMP_SIZE);
		for step in 1..=LOSS_STEPS {
			for c in &rgb {
				let m = mix_loss(*c, step as f64 / LOSS_STEPS as f64);
				loss.push(Color32::from_rgb(m[0], m[1], m[2]));
			}
		}
		Ramp { key: (cfg.bad_threshold, cfg.worse_threshold, cfg.upper_limit), colors, loss, scale: (RAMP_SIZE - 1) as f64 / top }
	}

	/// The color of a latency and loss fraction (avg None: all lost).
	pub fn color(&self, avg: Option<f64>, loss: f64) -> Color32 {
		let Some(avg) = avg else { return C_LOST };
		let i = ((avg * self.scale).round() as usize).min(RAMP_SIZE - 1);
		if loss <= 0.0 {
			return self.colors[i];
		}
		let c = self.colors[i];
		let m = mix_loss([c.r(), c.g(), c.b()], loss);
		Color32::from_rgb(m[0], m[1], m[2])
	}
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
	Outside,
	Empty,
	Data,
	Filled,
}

#[derive(Clone)]
pub struct WfRow {
	pub sid: u32,
	pub ttl: u8,
	pub dest: bool,
	/// A host pinged directly (row 1 of a slot whose rows are not hops).
	pub direct: bool,
	pub unreached: bool,
	pub silent: bool,
	succ: u32,
	/// The end (ms) of the newest cell with pings; negative infinity if none is in view.
	last: f64,
	pub y0: usize,
	pub h: usize,
}

/// The card's one-line summary.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Summary {
	pub dests: usize,
	pub n: u64,
	pub lost: u64,
	/// Recent round trip time to the destination (the slowest, with several).
	pub avg: Option<f64>,
	pub overdue: bool,
	pub recent_loss: f64,
	pub recent_n: u32,
	pub span_ms: f64,
}

/// What a tooltip says about a cell.
pub struct CellText {
	pub group: Option<String>,
	pub title: String,
	pub time: String,
	pub value: String,
	pub bad: bool,
}

pub struct Waterfall {
	pub channel: String,
	viewers: HashMap<i64, u64>,
	pub rows: Vec<WfRow>,
	segs: Vec<Segment>,
	cols: usize,
	cell_w: usize,
	x_off: usize,
	w: usize,
	pub h: usize,
	dpr: f32,
	kind: Vec<Kind>,
	n: Vec<u16>,
	lost: Vec<u16>,
	avg: Vec<f32>,
	ramp: Option<Ramp>,
	texture: Option<egui::TextureHandle>,
	pub summary: Summary,
	pub has_sessions: bool,
	/// What the last drawing was made of: (newest column, meta version, width, levels, change sequence).
	drawn: Option<(i64, u64, usize, &'static [i64], u64)>,
	seen_change: u64,
	/// A program's waterfall: only its recently active hosts, and no rows without pings (see `RECENT_MS`).
	recent_only: bool,
}

impl Waterfall {
	pub fn new(channel: String) -> Waterfall {
		Waterfall {
			channel,
			viewers: HashMap::new(),
			rows: Vec::new(),
			segs: Vec::new(),
			cols: 0,
			cell_w: 1,
			x_off: 0,
			w: 0,
			h: 0,
			dpr: 1.0,
			kind: Vec::new(),
			n: Vec::new(),
			lost: Vec::new(),
			avg: Vec::new(),
			ramp: None,
			texture: None,
			summary: Summary::default(),
			has_sessions: false,
			drawn: None,
			seen_change: 0,
			recent_only: false,
		}
	}

	/// The columns a width in device pixels has room for.
	pub fn columns_for(w_dev: usize, dpr: f32) -> usize {
		w_dev / ((CELL_PT * dpr).round().max(1.0) as usize)
	}

	/// The height (points) the waterfall needs.
	pub fn height_pt(&self) -> f32 {
		if self.h == 0 { HEIGHT_PT } else { self.h as f32 / self.dpr }
	}

	/// Brings the waterfall up to date for time `now` at `levels`, `w_dev` device pixels wide; returns whether it changed.
	#[allow(clippy::too_many_arguments)]
	pub fn update(&mut self, ctx: &egui::Context, data: &mut DataStore, conn: &Connection, cfg: &Config, now: f64, levels: &'static [i64], w_dev: usize) -> bool {
		let dpr = ctx.pixels_per_point();
		let recent_only = !cfg.process_name.is_empty();
		if recent_only != self.recent_only {
			self.recent_only = recent_only;
			self.drawn = None;
		}
		if self.ramp.as_ref().is_none_or(|r| r.key != (cfg.bad_threshold, cfg.worse_threshold, cfg.upper_limit)) {
			self.ramp = Some(Ramp::new(cfg));
			self.drawn = None;
		}
		let sids = data.session_ids_of(&self.channel);
		let mut changed = false;
		match data.changes_since(self.seen_change) {
			None => changed = true,
			Some(it) => {
				for c in it {
					if sids.contains(&c.session) && levels.contains(&c.ms) {
						changed = true;
					}
				}
			}
		}
		self.seen_change = data.change_seq();
		let key = ((now / levels[0] as f64).floor() as i64, data.meta_version_of(&self.channel), w_dev, levels, 0);
		if !changed && self.drawn == Some(key) && dpr == self.dpr {
			// The data still loading is asked for again (a no-op once it is here).
			return false;
		}
		self.drawn = Some(key);
		self.dpr = dpr;
		self.w = w_dev.max(1);
		self.draw(data, conn, now, levels);
		self.upload(ctx);
		true
	}

	fn draw(&mut self, data: &mut DataStore, conn: &Connection, now: f64, levels: &[i64]) {
		let cw = (CELL_PT * self.dpr).round().max(1.0) as usize;
		self.cell_w = cw;
		let cols = (self.w / cw).max(1);
		self.cols = cols;
		self.x_off = self.w - cols * cw;
		let segs = plan_columns(levels, cols, now);
		// The columns needed of each level: its segment, and the finer columns making up the next one's partial column.
		let mut ranges: Vec<(i64, i64, i64)> = segs.iter().map(|g| (g.ms, g.lc, g.rc)).collect();
		for k in 1..segs.len() {
			if let Some(p) = segs[k].partial {
				ranges[k - 1].1 = ranges[k - 1].1.min(p.a);
			}
		}
		let sids = data.session_ids_of(&self.channel);
		self.has_sessions = !sids.is_empty();
		for &sid in &sids {
			for &(ms, lo, hi) in &ranges {
				if hi >= lo {
					let next = super::layout::new_id();
					let viewer = *self.viewers.entry(ms).or_insert(next);
					data.ensure(sid, ms, lo, hi, now, viewer, false, conn);
				}
			}
		}
		let data: &DataStore = data;
		let mut rows = Vec::new();
		let mut session_count = 0;
		for s in data.sessions_of(&self.channel) {
			let sr = session_rows(s, &ranges);
			if !sr.is_empty() {
				session_count += 1;
			}
			rows.extend(sr);
		}
		if self.recent_only && !rows.is_empty() {
			// Read once to see which hosts had pings lately, then keep those hosts' rows that have pings in view.
			self.layout_rows(&mut rows, session_count);
			self.gather(data, &mut rows, &segs, cols);
			let active: std::collections::HashSet<u32> = rows.iter().filter(|r| r.last >= now - RECENT_MS).map(|r| r.sid).collect();
			rows.retain(|r| active.contains(&r.sid) && r.last > f64::NEG_INFINITY);
			session_count = active.len();
		}
		let h = self.layout_rows(&mut rows, session_count);
		self.gather(data, &mut rows, &segs, cols);
		self.segs = segs;
		self.h = h;
		self.summary = self.summarize(data, &rows, cols, now);
		self.rows = rows;
	}

	fn layout_rows(&self, rows: &mut [WfRow], session_count: usize) -> usize {
		let cw = self.cell_w;
		let r = rows.len();
		let want = (HEIGHT_PT * self.dpr).round() as usize;
		if r == 0 {
			return cw.max(want);
		}
		let sep_px = if session_count > 1 && (want.saturating_sub(session_count - 1)) / r >= 3 { 1 } else { 0 };
		let seps = sep_px * (session_count.saturating_sub(1));
		let avail = want.saturating_sub(seps).max(r * cw);
		let has_hops = rows.iter().any(|r| !r.dest);
		let weights: Vec<usize> = rows.iter().map(|r| if r.dest && has_hops { DEST_WEIGHT } else { 1 }).collect();
		let total: usize = weights.iter().sum();
		let mut hs: Vec<usize> = weights.iter().map(|w| cw.max(avail * w / total)).collect();
		let mut left = avail as i64 - hs.iter().sum::<usize>() as i64;
		let mut order: Vec<usize> = (0..r).collect();
		order.sort_by_key(|i| std::cmp::Reverse(weights[*i]));
		let mut k = 0;
		while left != 0 && k < 10000 {
			let i = order[k % r];
			if left > 0 {
				hs[i] += 1;
				left -= 1;
			} else if hs[i] > cw {
				hs[i] -= 1;
				left += 1;
			}
			k += 1;
		}
		let mut y = 0;
		for i in 0..r {
			if i > 0 && rows[i].sid != rows[i - 1].sid {
				y += sep_px;
			}
			rows[i].y0 = y;
			rows[i].h = hs[i];
			y += hs[i];
		}
		y
	}

	/// Reads every cell's statistics, filling short gaps forward.
	fn gather(&mut self, data: &DataStore, rows: &mut [WfRow], segs: &[Segment], cols: usize) {
		let need = rows.len() * cols;
		self.kind.resize(need, Kind::Outside);
		self.n.resize(need, 0);
		self.lost.resize(need, 0);
		self.avg.resize(need, 0.0);
		let cc = CHUNK_COLS as i64;
		for (r, row) in rows.iter_mut().enumerate() {
			let Some(s) = data.sessions.get(&row.sid) else { continue };
			let base = r * cols;
			let (start, end) = (s.meta.start_ms, s.meta.end_ms);
			let gaps = &s.meta.gaps;
			let interval = if s.meta.interval_ms > 0.0 { s.meta.interval_ms } else { 1000.0 };
			let (mut last_t0, mut last_end, mut spacing) = (f64::NEG_INFINITY, f64::NEG_INFINITY, 0.0);
			let (mut l_n, mut l_lost, mut l_avg) = (0u16, 0u16, 0f32);
			let mut succ = 0u32;
			let mut last = f64::NEG_INFINITY;
			let mut gi = 0;
			for k in (0..segs.len()).rev() {
				let seg = segs[k];
				let ms = seg.ms as f64;
				let fill_base = (interval / ms).ceil() * ms;
				let fill_max = fill_base.max((MAX_FILL_MS / ms).ceil() * ms);
				let mut no_result = |o: usize, t0: f64, t1: f64, kind: &mut Vec<Kind>, n: &mut Vec<u16>, lost: &mut Vec<u16>, avg: &mut Vec<f32>, last_t0: &mut f64, last_end: &mut f64, spacing: &mut f64, l: (u16, u16, f32)| {
					while gi < gaps.len() && gaps[gi].1 <= t0 {
						gi += 1;
					}
					let in_gap = gi < gaps.len() && gaps[gi].0 <= t0 && t1 <= gaps[gi].1;
					if t1 <= start || end.is_some_and(|e| t0 >= e) || in_gap {
						kind[o] = Kind::Outside;
						*last_end = f64::NEG_INFINITY;
						*last_t0 = f64::NEG_INFINITY;
						*spacing = 0.0;
					} else if t0 - *last_end < fill_base.max(fill_max.min(*spacing)) {
						kind[o] = Kind::Filled;
						n[o] = l.0;
						lost[o] = l.1;
						avg[o] = l.2;
					} else {
						kind[o] = Kind::Empty;
					}
				};
				let x_end = seg.x0 + (seg.rc - seg.lc + 1).max(0) as usize;
				let mut x = seg.x0;
				while x < x_end {
					let c = seg.lc + (x - seg.x0) as i64;
					let ci = c.div_euclid(cc);
					let mut i = (c - ci * cc) as usize;
					let i_end = CHUNK_COLS.min(i + (x_end - x));
					let h = s.hops(seg.ms, ci).and_then(|h| h.get(&row.ttl));
					while i < i_end {
						let o = base + x;
						let t0 = (seg.lc + (x - seg.x0) as i64) as f64 * ms;
						let nn = h.map_or(0, |h| h.n[i]);
						if nn > 0 {
							let h = h.unwrap();
							let lo = h.lost[i].min(nn);
							let a = if nn > lo { (h.sum[i] / (nn - lo) as f64) as f32 } else { 0.0 };
							self.kind[o] = Kind::Data;
							self.n[o] = nn;
							self.lost[o] = lo;
							self.avg[o] = a;
							spacing = if last_t0 == f64::NEG_INFINITY { 0.0 } else { t0 - last_t0 };
							last_t0 = t0;
							last_end = t0 + ms;
							(l_n, l_lost, l_avg) = (nn, lo, a);
							succ += (nn - lo) as u32;
							last = last.max(t0 + ms);
						} else {
							no_result(o, t0, t0 + ms, &mut self.kind, &mut self.n, &mut self.lost, &mut self.avg, &mut last_t0, &mut last_end, &mut spacing, (l_n, l_lost, l_avg));
						}
						i += 1;
						x += 1;
					}
				}
				if let Some(p) = seg.partial {
					let o = base + p.x;
					match combine(s, row.ttl, p.ms, p.a, p.b) {
						Some(st) => {
							let a = if st.n > st.lost { (st.sum / (st.n - st.lost) as f64) as f32 } else { 0.0 };
							self.kind[o] = Kind::Data;
							self.n[o] = st.n.min(0xFFFF) as u16;
							self.lost[o] = st.lost.min(0xFFFF) as u16;
							self.avg[o] = a;
							spacing = if last_t0 == f64::NEG_INFINITY { 0.0 } else { p.t0 - last_t0 };
							last_t0 = p.t0;
							last_end = p.t1;
							(l_n, l_lost, l_avg) = (self.n[o], self.lost[o], a);
							succ += st.n - st.lost;
							last = last.max(p.t1);
						}
						None => no_result(o, p.t0, p.t1, &mut self.kind, &mut self.n, &mut self.lost, &mut self.avg, &mut last_t0, &mut last_end, &mut spacing, (l_n, l_lost, l_avg)),
					}
				}
			}
			row.succ = succ;
			row.last = last;
		}
		// A hop with no replies in view while its destination answers is ignoring pings: gray, not red.
		let dest_ok: Vec<u32> = rows.iter().filter(|r| r.dest && r.succ > 0).map(|r| r.sid).collect();
		for row in rows.iter_mut() {
			row.silent = !row.dest && row.succ == 0 && dest_ok.contains(&row.sid);
		}
	}

	fn summarize(&self, data: &DataStore, rows: &[WfRow], cols: usize, now: f64) -> Summary {
		let mut s = Summary::default();
		for (r, row) in rows.iter().enumerate() {
			if !row.dest {
				continue;
			}
			s.dests += 1;
			for o in r * cols..(r + 1) * cols {
				if self.kind[o] == Kind::Data {
					s.n += self.n[o] as u64;
					s.lost += self.lost[o] as u64;
				}
			}
			let Some(h) = data.sessions.get(&row.sid).and_then(|x| x.recent_health(row.ttl, now)) else { continue };
			if let Some(a) = h.avg {
				if s.avg.is_none_or(|x| a > x) {
					s.avg = Some(a);
				}
			}
			s.overdue |= h.overdue;
			if h.n > 0 {
				s.recent_loss = s.recent_loss.max(h.lost as f64 / h.n as f64);
			}
			s.recent_n += h.n;
		}
		if let (Some(first), Some(last)) = (self.segs.first(), self.segs.last()) {
			let oldest = if last.rc >= last.lc { (last.lc * last.ms) as f64 } else if let Some(p) = last.partial { p.t0 } else { ((last.rc + 1) * last.ms) as f64 };
			s.span_ms = ((first.rc + 1) * first.ms) as f64 - oldest;
		}
		s
	}

	fn upload(&mut self, ctx: &egui::Context) {
		let (w, h, cw, cols) = (self.w, self.h.max(1), self.cell_w, self.cols);
		let mut px = vec![C_OUTSIDE; w * h];
		let Some(ramp) = &self.ramp else { return };
		for (r, row) in self.rows.iter().enumerate() {
			let line = row.y0 * w;
			for x in 0..cols {
				let o = r * cols + x;
				let c = match self.kind[o] {
					Kind::Outside => C_OUTSIDE,
					Kind::Empty => C_EMPTY,
					Kind::Data | Kind::Filled => {
						let (n, lost) = (self.n[o], self.lost[o]);
						if lost >= n {
							if row.silent { C_SILENT } else { C_LOST }
						} else {
							let li = ((self.avg[o] as f64 * ramp.scale).round() as usize).min(RAMP_SIZE - 1);
							if lost == 0 {
								ramp.colors[li]
							} else {
								let step = ((lost as f64 / n as f64 * LOSS_STEPS as f64).round() as usize).max(1);
								ramp.loss[(step - 1) * RAMP_SIZE + li]
							}
						}
					}
				};
				let p = line + self.x_off + x * cw;
				px[p..p + cw].fill(c);
			}
			for y in 1..row.h {
				px.copy_within(line..line + w, line + y * w);
			}
			let next = self.rows.get(r + 1).map_or(h, |n| n.y0);
			if next > row.y0 + row.h {
				px[(row.y0 + row.h) * w..next * w].fill(C_SEP);
			}
		}
		let image = egui::ColorImage::new([w, h], px);
		match &mut self.texture {
			Some(t) => t.set(image, egui::TextureOptions::NEAREST),
			None => self.texture = Some(ctx.load_texture(format!("wf:{}", self.channel), image, egui::TextureOptions::NEAREST)),
		}
	}

	pub fn texture(&self) -> Option<&egui::TextureHandle> {
		self.texture.as_ref()
	}

	/// Forgets the data the waterfall asked for (when its card goes away).
	pub fn forget(&mut self, data: &mut DataStore) {
		for (_, v) in self.viewers.drain() {
			data.forget_viewer(v);
		}
	}

	/// Describes the cell at a device-pixel position in the waterfall.
	pub fn describe(&self, data: &DataStore, x: f32, y: f32) -> Option<CellText> {
		let col = ((x - self.x_off as f32) / self.cell_w as f32).floor();
		if col < 0.0 || col as usize >= self.cols {
			return None;
		}
		let col = col as usize;
		let row = self.rows.iter().find(|r| y >= r.y0 as f32 && y < (r.y0 + r.h) as f32)?;
		let mut hit = None;
		for g in &self.segs {
			if let Some(p) = g.partial.filter(|p| p.x == col) {
				hit = Some((p.ms, p.a, p.b, p.t0, p.t1));
				break;
			}
			if col >= g.x0 && (col as i64) <= g.x0 as i64 + g.rc - g.lc {
				let c = g.lc + (col - g.x0) as i64;
				hit = Some((g.ms, c, c, (c * g.ms) as f64, ((c + 1) * g.ms) as f64));
				break;
			}
		}
		let (ms, a, b, t0, t1) = hit?;
		let s = data.sessions.get(&row.sid)?;
		let st = combine(s, row.ttl, ms, a, b);
		let addr = st.as_ref().map_or(ADDR_NONE, |x| x.addr);
		// The slot's host may have changed since: name the one it had then.
		let m = &s.meta;
		let name = m.name_at(t1 - 1.0).to_string();
		let host = if row.direct {
			if name == m.display_name && !m.target.is_empty() && m.target != name { format!("{name} [{}]", m.target) } else { name.clone() }
		} else if row.unreached {
			format!("{}: not reached", m.host_at(t1 - 1.0))
		} else if let Some(a) = s.addresses.get(&addr) {
			a.label()
		} else {
			s.hop_name(row.ttl).unwrap_or_else(|| "No reply".into())
		};
		let title = if row.direct { host } else { format!("Hop {}{}: {}", row.ttl, if row.dest { " (destination)" } else { "" }, host) };
		let group = (data.sessions_of(&self.channel).len() > 1 && !row.direct).then_some(name);
		let (value, bad) = match st {
			None => ("No results".to_string(), false),
			Some(st) if st.n == st.lost => {
				if row.silent {
					(format!("{} (this router does not answer pings)", if st.n == 1 { "No reply".to_string() } else { format!("No replies to {} pings", st.n) }), false)
				} else {
					(if st.n == 1 { "Lost".to_string() } else { format!("All {} pings lost", st.n) }, true)
				}
			}
			Some(st) => {
				let succ = st.n - st.lost;
				let mut v = if succ == 1 { format!("{} ms", st.max) } else { format!("{} ms average ({}–{} ms, {} replies)", (st.sum / succ as f64).round(), st.min, st.max, succ) };
				if st.lost > 0 {
					v += &format!(" · {} of {} lost", st.lost, st.n);
				}
				(v, st.lost > 0)
			}
		};
		Some(CellText { group, title, time: super::format::column_range(t0, t1, t1 - t0, super::conn::local_now_ms()), value, bad })
	}
}

/// The rows of a session for the columns of `ranges` (ms, lo, hi).
fn session_rows(s: &Session, ranges: &[(i64, i64, i64)]) -> Vec<WfRow> {
	let row = |ttl: u8, dest: bool, unreached: bool| WfRow { sid: s.id, ttl, dest, direct: false, unreached, silent: false, succ: 0, last: f64::NEG_INFINITY, y0: 0, h: 0 };
	let mut max_ttl = 0u8;
	let cc = CHUNK_COLS as i64;
	for &(ms, lo, hi) in ranges {
		if hi < lo {
			continue;
		}
		for ci in lo.div_euclid(cc)..=hi.div_euclid(cc) {
			if let Some(h) = s.hops(ms, ci) {
				if let Some((&t, _)) = h.iter().next_back() {
					max_ttl = max_ttl.max(t);
				}
			}
		}
	}
	// A host pinged directly is in row 1; but where the slot had a traced route in view, its rows are hops.
	if s.meta.mode == "direct" && !(s.meta.ever_traced() && max_ttl > 1) {
		return vec![WfRow { direct: true, ..row(1, true, false) }];
	}
	let dest = s.meta.dest_ttl;
	let last = if dest > 0 { dest } else { max_ttl };
	let mut out = Vec::new();
	let mut last_replied = 0;
	for ttl in 1..=last {
		if ttl == dest || s.replied_ttls.contains(&ttl) {
			out.push(row(ttl, ttl == dest, false));
			last_replied = ttl;
		}
	}
	// The destination has not answered (yet): the first hop beyond the last that answers stands for it.
	if dest == 0 && max_ttl > last_replied {
		out.push(row(last_replied + 1, true, true));
	}
	out
}

struct Combined {
	n: u32,
	lost: u32,
	sum: f64,
	min: u16,
	max: u16,
	addr: u16,
}

/// Combines columns a..=b of a hop at a zoom level; None if none has results.
fn combine(s: &Session, ttl: u8, ms: i64, a: i64, b: i64) -> Option<Combined> {
	let mut c = Combined { n: 0, lost: 0, sum: 0.0, min: u16::MAX, max: 0, addr: ADDR_NONE };
	let cc = CHUNK_COLS as i64;
	for col in a..=b {
		let ci = col.div_euclid(cc);
		let i = (col - ci * cc) as usize;
		let Some(h) = s.hops(ms, ci).and_then(|h| h.get(&ttl)) else { continue };
		if h.n[i] == 0 {
			continue;
		}
		c.n += h.n[i] as u32;
		c.lost += h.lost[i].min(h.n[i]) as u32;
		if h.n[i] > h.lost[i] {
			c.sum += h.sum[i];
			c.min = c.min.min(h.min[i]);
			c.max = c.max.max(h.max[i]);
			if h.addr[i] != ADDR_NONE {
				c.addr = h.addr[i];
			}
		}
	}
	(c.n > 0).then_some(c)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn plan_stepped() {
		// 10 columns over 1 s and 5 s levels, at t = 12.5 s: five 1 s columns 8..12, then a partial 5 s column [5, 8) s,
		// then four 5 s columns 0..... (negative times are fine for the arithmetic).
		let segs = plan_columns(&[1000, 5000], 10, 12500.0);
		assert_eq!((segs[0].lc, segs[0].rc, segs[0].x0), (8, 12, 5));
		let p = segs[1].partial.unwrap();
		assert_eq!((p.x, p.a, p.b), (4, 5, 7));
		assert_eq!((segs[1].lc, segs[1].rc, segs[1].x0), (-3, 0, 0));
	}
}
