//! The graph's model of what is on screen: the view (zoom level, right edge, live), the rows and their layout, and the
//! column buffer the bars are painted from.  A port of the browser interface's GraphRenderer.js; the comments there
//! explain the design in more depth.
//!
//! - One device pixel column is one time column.  Columns are aligned to absolute time (column c covers
//!   [c * ms, (c + 1) * ms)), so scrolling is always a whole number of pixels.
//! - The visible data is reduced to one small record per (row, column) in a column buffer, a ring indexed by absolute
//!   column modulo the view width.  Only columns that are newly exposed or whose data changed are recomputed.
//! - Rows move smoothly from one layout to the next (hops appearing, scales changing), and a zoom step is shown as a quick
//!   continuous zoom between two layers of bars (see [`ZoomAnim`]).

use super::bars::{self, Columns, FrameParams, Layer, RowParams};
use crate::gui::data::{ADDR_NONE, CHUNK_COLS, DataStore, FLAG_MULTI_ADDR, HOST_CONFIGURED, HopChunk, RouteKind, Session};
use crate::gui::model::Config;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Instant;

/// Milliseconds per device-pixel column for each zoom step.
pub const ZOOM_LEVELS: [i64; 28] = [
	10, 20, 50, 100, 200, 250, 500, 1000, 2000, 5000, 10000, 15000, 30000, 60000, 120000, 300000, 600000, 900000, 1800000, 3600000, 7200000, 14400000,
	21600000, 43200000, 86400000, 172800000, 345600000, 604800000,
];
const SCALING_ZOOM: i64 = 1;
const SCALING_ZOOM_UNLIMITED: i64 = 2;
const SCALING_FIXED: i64 = 3;
/// While the view merely follows the clock, row statistics are refreshed at most this often.
pub const STATS_INTERVAL_MS: f64 = 250.0;
pub const ZOOM_ANIM_MS: f64 = 200.0;
const LAYOUT_ANIM_MS: f64 = 200.0;
const SLIDE_MS: f64 = 260.0;
const SLIDE_MAX_SCREENS: i64 = 3;
/// In a zoom animation, the finer image on top fades out over this last part of the animation.
const ZOOM_FADE_FROM: f64 = 0.6;

pub fn is_valid_zoom(ms: i64) -> bool {
	ms >= ZOOM_LEVELS[0] && ms <= ZOOM_LEVELS[ZOOM_LEVELS.len() - 1]
}

/// The smallest tidy zoom level (two significant digits) of at least `want` ms per column.
fn fit_zoom(want: f64) -> i64 {
	let (lo, hi) = (ZOOM_LEVELS[0], ZOOM_LEVELS[ZOOM_LEVELS.len() - 1]);
	if !(want > lo as f64) {
		return lo;
	}
	let p = 10f64.powf(want.log10().floor() - 1.0);
	(((want / p - 1e-9).ceil() * p) as i64).clamp(lo, hi)
}

const NICE_STEPS: [f64; 10] = [1.0, 1.5, 2.0, 2.5, 3.0, 4.0, 5.0, 6.0, 8.0, 10.0];

fn nice_ceil(v: f64) -> f64 {
	if !(v > 0.0) {
		return 1.0;
	}
	let p = 10f64.powf(v.log10().floor());
	NICE_STEPS.iter().map(|s| s * p).find(|x| *x >= v - 1e-9).unwrap_or(10.0 * p)
}

fn nice_floor(v: f64) -> f64 {
	if !(v > 0.0) {
		return 0.0;
	}
	let p = 10f64.powf(v.log10().floor());
	NICE_STEPS.iter().rev().map(|s| s * p).find(|x| *x <= v + 1e-9).unwrap_or(0.0)
}

fn ease(p: f64) -> f64 {
	1.0 - (1.0 - p).powi(3)
}

fn ms_since(t: Instant) -> f64 {
	t.elapsed().as_secs_f64() * 1000.0
}

/// A row's statistics over the columns in view.
#[derive(Clone, Debug)]
pub struct Stats {
	pub n: u32,
	pub lost: u32,
	pub succ: u32,
	pub sum: f64,
	pub min: f64,
	pub max: f64,
	pub last: Option<f64>,
	last_col: i64,
	/// The newest column with pings (answered or not).
	pub seen_col: i64,
	pub jitter_sum: f64,
	pub jitter_n: u32,
	prev_avg: Option<f64>,
}

impl Default for Stats {
	fn default() -> Self {
		Stats { n: 0, lost: 0, succ: 0, sum: 0.0, min: f64::INFINITY, max: f64::NEG_INFINITY, last: None, last_col: i64::MIN, seen_col: i64::MIN, jitter_sum: 0.0, jitter_n: 0, prev_avg: None }
	}
}

pub type RowKey = (u32, u8);

/// A row of the graph: one hop of one session (ttl 0 for a session that pings its host directly).
#[derive(Clone, Debug)]
pub struct Row {
	pub key: RowKey,
	pub sid: u32,
	pub ttl: u8,
	pub stats: Stats,
	/// Address id -> replies in view.
	pub votes: HashMap<u16, u32>,
	pub dominant_addr: u16,
	/// The address the label shows (the one answering most near the right edge).
	pub label_addr: u16,
	/// When the row's newest data in view is from (the end of its column): the host then in the slot names the row.
	pub seen_ms: f64,
	pub silent: bool,
	/// A host pinged directly (row 1 of a slot whose rows are not hops).
	pub direct: bool,
	/// The first hop beyond the last that answers, while the destination has never answered.
	pub unreached: bool,
	pub collapsed: bool,
	pub y0: i32,
	pub h: i32,
	pub plot_h: i32,
	pub strip: i32,
	strip_f: f64,
	pub lo: f64,
	pub hi: f64,
	pub y_worse: i32,
	pub y_bad: i32,
	pub tex_row: i32,
	pub pend_x0: i32,
	pub pend_x1: i32,
}

impl Row {
	fn new(key: RowKey) -> Row {
		Row {
			key,
			sid: key.0,
			ttl: key.1,
			stats: Stats::default(),
			votes: HashMap::new(),
			dominant_addr: ADDR_NONE,
			label_addr: ADDR_NONE,
			seen_ms: f64::INFINITY,
			silent: false,
			direct: false,
			unreached: false,
			collapsed: false,
			y0: 0,
			h: 0,
			plot_h: 0,
			strip: 0,
			strip_f: 0.0,
			lo: 0.0,
			hi: 1.0,
			y_worse: 0,
			y_bad: 0,
			tex_row: 0,
			pend_x0: 0,
			pend_x1: -1,
		}
	}

	pub fn params(&self) -> RowParams {
		RowParams {
			tex_row: self.tex_row,
			y0: self.y0,
			h: self.h,
			plot_h: self.plot_h,
			strip: self.strip,
			collapsed: self.collapsed,
			y_worse: self.y_worse,
			y_bad: self.y_bad,
			pend_x0: self.pend_x0,
			pend_x1: self.pend_x1,
		}
	}

	/// The value (ms) at a device row of the graph, on this row's scale.
	pub fn value_at(&self, y_dev: i32) -> f64 {
		let (top, bottom) = ((self.y0 + self.strip) as f64, (self.y0 + self.plot_h) as f64);
		self.lo + (bottom - y_dev as f64) / (bottom - top).max(1.0) * (self.hi - self.lo)
	}
}

/// Row geometry in a layout (see [`Layout`]).
#[derive(Clone, Copy, Debug)]
struct Geo {
	tot: f64,
	strip: f64,
	lo: f64,
	hi: f64,
	collapsed: bool,
	sid: u32,
	ord: i64,
}

fn lerp_geo(f: Option<&Geo>, g: Option<&Geo>, e: f64) -> Geo {
	let (f, g) = match (f, g) {
		(Some(f), Some(g)) => (*f, *g),
		(None, Some(g)) => (Geo { tot: 0.0, ..*g }, *g),
		(Some(f), None) => (*f, Geo { tot: 0.0, ..*f }),
		(None, None) => unreachable!(),
	};
	if e >= 1.0 {
		return g;
	}
	Geo {
		tot: f.tot + (g.tot - f.tot) * e,
		strip: f.strip + (g.strip - f.strip) * e,
		lo: f.lo + (g.lo - f.lo) * e,
		hi: f.hi + (g.hi - f.hi) * e,
		collapsed: if g.tot > 0.0 { g.collapsed } else { f.collapsed },
		sid: g.sid,
		ord: g.ord,
	}
}

/// The animation from one row layout to the next.
#[derive(Default)]
struct Layout {
	from: HashMap<RowKey, Geo>,
	to: HashMap<RowKey, Geo>,
	order: Vec<RowKey>,
	/// The data of each row (the target rows, and rows that are going away).
	src: HashMap<RowKey, Row>,
	start: Option<Instant>,
	active: bool,
	built: bool,
	/// The rows on screen last frame: keys, and (y0, shape) of each.
	sig: Vec<(RowKey, i32, Shape)>,
}

/// What decides a row's column records: its plot height, strip, scale and collapsed state.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shape {
	plot_h: i32,
	strip: i32,
	lo: f64,
	hi: f64,
	collapsed: bool,
}

/// A slide of the view to a new position (going live, Home, the end of a stopped run).
#[derive(Clone, Copy, PartialEq)]
struct Slide {
	from: i64,
	to: i64,
	live: bool,
	start: Instant,
	dur: f64,
}

/// The view that graphs stacked in one column share (`Renderer::view_sync`): the zoom and the position, including a
/// slide in progress (copied with its start time, so that the graphs slide in step), and the focus marker.
#[derive(Clone, Copy, PartialEq)]
pub struct ViewSync {
	ms: i64,
	live: bool,
	right_col: i64,
	slide: Option<Slide>,
	focus_ms: Option<f64>,
}

/// The view on screen: its left edge in ms and ms per device column (fractional during a zoom animation).
#[derive(Clone, Copy, Debug)]
pub struct ShownView {
	pub t0: f64,
	pub ms: f64,
}

/// A zoom step being shown.  Columns exist only at whole zoom levels, so a zoom step cannot be drawn at in-between levels.
/// Instead the graph switches to the new level at once and, for [`ZOOM_ANIM_MS`], stretches two layers horizontally to
/// an in-between view: the new level, and another level already on screen (the second layer).  The finer of the two is
/// on top: it is the one that is shrunk, so the coarser one, being stretched, fills the edges around it.  Zooming out,
/// the finer old level keeps its detail on top and fades out at the end.
struct ZoomAnim {
	from: ShownView,
	shown: ShownView,
	start: Instant,
	layer_ms: Option<i64>,
	layer_lc: i64,
}

/// A layer's column buffer (see bars.rs).
struct ColBuf {
	data: Arc<Vec<u16>>,
	rows: i32,
	version: u64,
	/// The version the painter last received, and the texture columns changed since.
	sent: u64,
	ranges: Vec<(i32, i32)>,
}

impl ColBuf {
	fn new() -> ColBuf {
		ColBuf { data: Arc::new(Vec::new()), rows: 0, version: 1, sent: 0, ranges: Vec::new() }
	}

	fn columns(&mut self, w: i32) -> Columns {
		let c = Columns { data: Arc::clone(&self.data), w, rows: self.rows, version: self.version, prev_version: self.sent, ranges: std::mem::take(&mut self.ranges) };
		self.sent = self.version;
		c
	}

	/// Notes texture columns [x0, x1) as changed.
	fn changed(&mut self, x0: i32, x1: i32, full: bool) {
		if self.version == self.sent {
			self.version += 1;
		}
		if full {
			// The painter uploads everything when prev_version does not match.
			self.sent = 0;
			self.ranges.clear();
		} else {
			self.ranges.push((x0, x1));
		}
	}
}

/// What computing columns needs.
struct ColCtx<'a> {
	lc: i64,
	ms: i64,
	w: i32,
	fill_cols: i64,
	max_back: i64,
	bad: f64,
	worse: f64,
	min_curtain: i32,
	data: &'a DataStore,
}

pub struct Renderer {
	pub channel: String,
	/// Identifies this graph to the data store, and its layers to the painter.
	pub id: u64,
	pub w: i32,
	pub h: i32,
	pub axis_h: i32,
	pub dpr: f32,
	pub ms: i64,
	pub live: bool,
	pub right_col: i64,
	/// The time of the focus marker, which zooming keeps in place while the view is paused.
	pub focus_ms: Option<f64>,
	slide: Option<Slide>,
	zoom_anim: Option<ZoomAnim>,
	/// Whether every column in view was loaded at the last frame.
	pub view_loaded: bool,
	separators: bool,
	loaded_sessions: HashSet<u32>,
	was_running: bool,
	/// The rows as displayed this frame.
	pub rows: Vec<Row>,
	/// The rows and layout for the current view, as last computed from the data.
	pub target_rows: Vec<Row>,
	layout: Layout,
	layout_jump: bool,
	need_full: bool,
	dirty: (i32, i32),
	drawn_rc: Option<i64>,
	drawn_ms: i64,
	stats_dirty: bool,
	stats_stale: bool,
	last_stats: Option<Instant>,
	meta_seen: u64,
	extent_key: Vec<(u32, f64, Option<f64>, usize)>,
	config_key: Option<Config>,
	seen_change: u64,
	main: ColBuf,
	second: ColBuf,
	pub empty_message: String,
	/// The time this frame was drawn for.
	pub frame_now: f64,
	/// Labels' statistics of rows too short to show them at full size (for the tooltip).
	pub shrunk_stats: HashMap<RowKey, String>,
	/// Set when anything changed that the labels show.
	pub labels_changed: bool,
}

impl Renderer {
	pub fn new(channel: String, id: u64) -> Renderer {
		Renderer {
			channel,
			id,
			w: 0,
			h: 0,
			axis_h: 0,
			dpr: 1.0,
			ms: 500,
			live: true,
			right_col: 0,
			focus_ms: None,
			slide: None,
			zoom_anim: None,
			view_loaded: true,
			separators: true,
			loaded_sessions: HashSet::new(),
			was_running: false,
			rows: Vec::new(),
			target_rows: Vec::new(),
			layout: Layout::default(),
			layout_jump: false,
			need_full: true,
			dirty: (i32::MAX, i32::MIN),
			drawn_rc: None,
			drawn_ms: 0,
			stats_dirty: true,
			stats_stale: false,
			last_stats: None,
			meta_seen: u64::MAX,
			extent_key: Vec::new(),
			config_key: None,
			seen_change: 0,
			main: ColBuf::new(),
			second: ColBuf::new(),
			empty_message: String::new(),
			frame_now: 0.0,
			shrunk_stats: HashMap::new(),
			labels_changed: true,
		}
	}

	/// Sizes the graph to `w` x `total_h` device pixels (graph plus time axis).
	pub fn set_device_size(&mut self, w: i32, total_h: i32, dpr: f32) {
		let axis_h = (22.0 * dpr).round() as i32;
		let h = (total_h - axis_h).max(1);
		let w = w.max(1);
		if w != self.w || h != self.h || axis_h != self.axis_h || dpr != self.dpr {
			self.w = w;
			self.h = h;
			self.axis_h = axis_h;
			self.dpr = dpr;
			self.zoom_anim = None;
			self.main.data = Arc::new(Vec::new());
			self.main.rows = 0;
			// A new size is shown at once: rows following the window edge with a delay would look like lag.
			self.layout_jump = true;
			self.invalidate_all();
		}
	}

	pub fn invalidate_all(&mut self) {
		self.need_full = true;
		self.stats_dirty = true;
		self.labels_changed = true;
	}

	// ------------------------------------------------------------------------------------------------ view control

	pub fn now_col(&self, now: f64) -> i64 {
		(now / self.ms as f64).floor() as i64
	}

	/// The rightmost visible column.
	pub fn current_right_col(&self, now: f64) -> i64 {
		if self.live { self.now_col(now) } else { self.right_col }
	}

	/// The visible time range: (start, end) in ms.
	pub fn visible_range(&self, now: f64) -> (f64, f64) {
		let rc = self.current_right_col(now);
		let lc = rc - self.w as i64 + 1;
		((lc * self.ms) as f64, ((rc + 1) * self.ms) as f64)
	}

	fn sessions_running(&self, data: &DataStore) -> bool {
		data.sessions_of(&self.channel).iter().any(|s| s.meta.running)
	}

	/// True when sessions are displayed and none of them is still monitoring.
	pub fn all_stopped(&self, data: &DataStore) -> bool {
		let s = data.sessions_of(&self.channel);
		!s.is_empty() && !s.iter().any(|s| s.meta.running)
	}

	/// Some("live") while following a running session, Some("behind") while monitoring with the view scrolled back.
	pub fn live_state(&self, data: &DataStore) -> Option<bool> {
		if !self.sessions_running(data) {
			return None;
		}
		Some(self.live || self.slide.is_some_and(|s| s.live))
	}

	fn earliest_start(&self, data: &DataStore) -> Option<f64> {
		data.sessions_of(&self.channel).iter().map(|s| s.meta.start_ms).reduce(f64::min)
	}

	fn latest_end(&self, data: &DataStore, now: f64) -> Option<f64> {
		data.sessions_of(&self.channel).iter().map(|s| s.meta.end_ms.unwrap_or(now)).reduce(f64::max)
	}

	fn end_col(&self, data: &DataStore, now: f64) -> i64 {
		let end = self.latest_end(data, now).unwrap_or(now);
		(end / self.ms as f64).floor() as i64 + (self.w as f64 * 0.02).floor() as i64
	}

	/// Goes to the newest data: the live edge while monitoring, otherwise the end of the sessions.  Clears the focus marker.
	pub fn set_live(&mut self, data: &DataStore, now: f64) {
		self.focus_ms = None;
		if self.all_stopped(data) {
			let ec = self.end_col(data, now);
			self.set_right_col(ec, true, data, now);
			return;
		}
		if self.live || self.slide.is_some_and(|s| s.live) {
			return;
		}
		let nc = self.now_col(now);
		self.slide_to(nc, true, now);
	}

	fn slide_to(&mut self, rc: i64, live: bool, now: f64) {
		let from = self.current_right_col(now);
		self.slide = None;
		let dist = (rc - from).abs();
		if dist == 0 || self.zoom_anim.is_some() || dist > self.w as i64 * SLIDE_MAX_SCREENS {
			self.live = live;
			if !live {
				self.right_col = rc;
			}
			self.view_changed();
			return;
		}
		self.live = false;
		self.right_col = from;
		let dur = SLIDE_MS * (0.6 + 0.4 * (dist as f64 / self.w.max(1) as f64).min(1.0));
		self.slide = Some(Slide { from, to: rc, live, start: Instant::now(), dur });
		self.view_changed();
	}

	fn step_slide(&mut self, now: f64) {
		let Some(s) = self.slide else { return };
		let to = if s.live { self.now_col(now) } else { s.to };
		let p = (ms_since(s.start) / s.dur).min(1.0);
		if p >= 1.0 {
			self.end_slide(true);
			return;
		}
		let rc = (s.from as f64 + (to - s.from) as f64 * ease(p)).round() as i64;
		if rc != self.right_col {
			self.right_col = rc;
			self.view_changed();
		}
	}

	fn end_slide(&mut self, finish: bool) {
		let Some(s) = self.slide.take() else { return };
		if !finish {
			return;
		}
		if s.live {
			self.live = true;
		} else {
			self.right_col = s.to;
		}
		self.view_changed();
	}

	/// Stops following the clock, keeping the view where it is.
	pub fn pause(&mut self, now: f64) {
		self.end_slide(false);
		if !self.live {
			return;
		}
		self.right_col = self.now_col(now);
		self.live = false;
		self.view_changed();
	}

	/// Places the focus marker at a time (pausing a live view); None removes it.
	pub fn set_focus(&mut self, t: Option<f64>, now: f64) {
		if t.is_some() {
			self.pause(now);
		}
		self.focus_ms = t;
	}

	/// The view on screen (in between zoom levels while animating).
	pub fn shown_view(&self, now: f64) -> ShownView {
		match &self.zoom_anim {
			Some(a) => a.shown,
			None => ShownView { t0: ((self.current_right_col(now) - self.w as i64 + 1) * self.ms) as f64, ms: self.ms as f64 },
		}
	}

	/// The time at a device x position: the middle of the column drawn there.
	pub fn time_at_x(&self, x_dev: f64, now: f64) -> f64 {
		let v = self.shown_view(now);
		let col = (v.t0 / v.ms + x_dev).floor();
		(col + 0.5) * v.ms
	}

	/// The device x of the left edge of the column containing time `t`, in the view on screen.
	pub fn x_of_time(&self, t: f64, now: f64) -> f64 {
		let v = self.shown_view(now);
		if self.zoom_anim.is_some() { (t - v.t0) / v.ms } else { ((t - v.t0) / v.ms).floor() }
	}

	pub fn zooming(&self) -> bool {
		self.zoom_anim.is_some()
	}

	/// True while monitoring with the view paused at (or within a couple of columns of) the newest data.
	pub fn at_newest(&self, data: &DataStore, now: f64) -> bool {
		!self.live && !self.all_stopped(data) && self.sessions_running(data) && self.right_col >= self.now_col(now) - 2
	}

	/// Pans by device pixels (positive = towards older data).  Returns how many device pixels of a forward pan were left
	/// over at the newest data while monitoring (a pull towards live view).
	pub fn pan_by(&mut self, dx: f64, data: &DataStore, now: f64) -> i64 {
		let d = dx.round() as i64;
		if d == 0 || (self.live && d < 0) {
			return 0;
		}
		self.end_slide(false);
		let cur = self.current_right_col(now);
		let mut rc = cur - d;
		let (min, max) = self.pan_limits(data, now);
		let mut over = 0;
		if d < 0 && rc > cur.max(max) {
			over = rc - cur.max(max);
			rc = cur.max(max);
		}
		if d > 0 {
			rc = rc.max(cur.min(min));
		}
		let was_live = self.live;
		self.live = false;
		if was_live || rc != self.right_col {
			self.right_col = rc;
			self.view_changed();
		}
		if self.all_stopped(data) { 0 } else { over }
	}

	/// Keeps a paused view at the newest data there while a pull towards live view is held.
	pub fn hold_at_newest(&mut self, data: &DataStore, now: f64) {
		if self.live || self.slide.is_some() || self.all_stopped(data) || !self.sessions_running(data) {
			return;
		}
		let nc = self.now_col(now);
		if self.right_col < nc {
			self.right_col = nc;
			self.view_changed();
		}
	}

	fn pan_limits(&self, data: &DataStore, now: f64) -> (i64, i64) {
		let max = if self.all_stopped(data) { self.end_col(data, now) } else { self.now_col(now) };
		let mut min = i64::MIN;
		if let Some(start) = self.earliest_start(data) {
			min = (start / self.ms as f64).floor() as i64 + (self.w as f64 * 0.75).floor() as i64;
			if let Some(end) = self.latest_end(data, now) {
				min = min.min((end / self.ms as f64).floor() as i64 + (self.w as f64 * 0.02).floor() as i64);
			}
		}
		(min.min(max), max)
	}

	fn set_right_col(&mut self, rc: i64, slide: bool, data: &DataStore, now: f64) {
		let (min, max) = self.pan_limits(data, now);
		let rc = rc.clamp(min, max);
		if slide {
			self.slide_to(rc, false, now);
			return;
		}
		self.end_slide(false);
		self.live = false;
		self.right_col = rc;
		self.view_changed();
	}

	/// Moves the right edge of the view to a time, sliding there when it is near.
	pub fn go_to(&mut self, end_ms: f64, data: &DataStore, now: f64) {
		let rc = (end_ms / self.ms as f64).floor() as i64;
		self.set_right_col(rc, true, data, now);
	}

	/// Home: the oldest data.
	pub fn go_home(&mut self, data: &DataStore, now: f64) {
		if let Some(s) = self.earliest_start(data) {
			self.go_to(s + self.w as f64 * self.ms as f64 * 0.75, data, now);
		}
	}

	/// What graphs that zoom and scroll together share (see `follow`).
	pub fn view_sync(&self) -> ViewSync {
		ViewSync { ms: self.ms, live: self.live, right_col: self.right_col, slide: self.slide, focus_ms: self.focus_ms }
	}

	/// Shows what another graph of the same width shows: its zoom (animated from this graph's own view), position and
	/// focus marker.
	pub fn follow(&mut self, v: &ViewSync, now: f64) {
		if v.ms != self.ms {
			let from = self.shown_view(now);
			let old = self.ms;
			self.slide = None;
			self.ms = v.ms;
			self.begin_zoom_anim(from, old);
		}
		self.live = v.live;
		self.right_col = v.right_col;
		self.slide = v.slide;
		self.focus_ms = v.focus_ms;
		self.view_changed();
	}

	/// Changes the zoom level.  A live view stays live.  Otherwise the zoom keeps one time at a fixed screen position: the
	/// focus marker's if it is in view, else the time at `anchor_x` (device px), else the middle of the view.
	pub fn set_zoom(&mut self, ms: i64, anchor_x: Option<f64>, animate: bool, data: &DataStore, now: f64) {
		if ms == self.ms {
			return;
		}
		self.end_slide(true);
		let from_view = self.shown_view(now);
		let old = self.ms;
		let old_lc = self.current_right_col(now) - self.w as i64 + 1;
		self.ms = ms;
		if animate {
			self.begin_zoom_anim(from_view, old);
		} else {
			self.zoom_anim = None;
		}
		if self.live {
			self.view_changed();
			return;
		}
		let w = self.w as i64;
		let fx = self.focus_ms.map(|f| (f / old as f64).floor() as i64 - old_lc).unwrap_or(-1);
		let (ax, anchor_ms) = if fx >= 0 && fx < w {
			(fx, self.focus_ms.unwrap())
		} else {
			let ax = anchor_x.map(|a| (a.round() as i64).clamp(0, w - 1)).unwrap_or(w / 2);
			(ax, (old_lc as f64 + ax as f64 + 0.5) * old as f64)
		};
		let mut rc = (anchor_ms / ms as f64).floor() as i64 + (w - 1 - ax);
		if let (Some(start), Some(end)) = (self.earliest_start(data), self.latest_end(data, now)) {
			let newest = end.max(if self.all_stopped(data) { end } else { now });
			rc = rc.min((newest / ms as f64).floor() as i64 + w - 1).max((start / ms as f64).floor() as i64);
		}
		self.right_col = rc;
		self.view_changed();
	}

	pub fn zoom_step(&mut self, direction: i32, anchor_x: Option<f64>, animate: bool, data: &DataStore, now: f64) {
		let ms = self.ms;
		let next = if direction > 0 {
			ZOOM_LEVELS.iter().copied().find(|z| *z > ms).unwrap_or(ZOOM_LEVELS[ZOOM_LEVELS.len() - 1])
		} else {
			ZOOM_LEVELS.iter().rev().copied().find(|z| *z < ms).unwrap_or(ZOOM_LEVELS[0])
		};
		self.set_zoom(next, anchor_x, animate, data, now);
	}

	/// Zooms to show the whole time span of all sessions.
	pub fn fit_all(&mut self, data: &DataStore, now: f64) {
		let (Some(start), Some(end)) = (self.earliest_start(data), self.latest_end(data, now)) else { return };
		self.end_slide(true);
		let span = (end - start).max(1000.0);
		let level = fit_zoom(span / (self.w as f64 * 0.96));
		self.zoom_anim = None;
		self.ms = level;
		if self.live {
			self.view_changed();
		} else if self.all_stopped(data) {
			let rc = (end / level as f64).floor() as i64 + (self.w as f64 * 0.02).floor() as i64;
			self.set_right_col(rc, false, data, now);
		} else {
			let nc = self.now_col(now);
			self.set_right_col(nc, false, data, now);
		}
	}

	fn view_changed(&mut self) {
		self.stats_dirty = true;
		self.labels_changed = true;
		if self.drawn_ms != self.ms {
			self.need_full = true;
		}
	}

	/// The fill-forward distance at the interval set now: each ping's bar extends until the next ping is due (plus
	/// [`fill_slack`]).
	fn fill_cols(&self, data: &DataStore, ms: i64) -> i64 {
		let mut interval = 1000.0;
		for s in data.sessions_of(&self.channel) {
			if s.meta.interval_ms > 0.0 {
				interval = s.meta.interval_ms;
			}
		}
		interval_reach(interval, ms)
	}

	/// How far back (in columns) fill-forward looks for earlier pings: past the longest wait for a ping there has been.
	fn fill_lookback(&self, data: &DataStore, ms: i64) -> i64 {
		let longest = data.sessions_of(&self.channel).iter().map(|s| s.longest_interval).max().unwrap_or(0);
		(3 * (self.fill_cols(data, ms) + 1)).max(interval_reach(longest as f64, ms) + 1).max((30000.0 / ms as f64).ceil() as i64).min(4096)
	}

	// ------------------------------------------------------------------------------------------------------- frame

	/// Brings everything up to date for a frame at time `now` and returns the layers to paint.  `data` is mutable to ask
	/// for the columns in view.
	pub fn frame(&mut self, data: &mut DataStore, conn: &crate::gui::conn::Connection, cfg: &Config, now: f64) -> Vec<Layer> {
		if self.w <= 1 || self.h <= 1 {
			return Vec::new();
		}
		self.frame_now = now;
		if self.config_key.as_ref() != Some(cfg) {
			self.config_key = Some(cfg.clone());
			self.invalidate_all();
		}
		let meta = data.meta_version_of(&self.channel);
		if meta != self.meta_seen {
			self.meta_seen = meta;
			self.stats_dirty = true;
			self.labels_changed = true;
			let key: Vec<(u32, f64, Option<f64>, usize)> = data.sessions_of(&self.channel).iter().map(|s| (s.id, s.meta.start_ms, s.meta.end_ms, s.meta.gaps.len())).collect();
			// The sessions just arrived (the graph was opened): go straight to where they end, with no slide.
			let arrived = self.extent_key.is_empty() && !key.is_empty();
			if key != self.extent_key {
				self.extent_key = key;
				self.invalidate_all();
			}
			// When monitoring starts, follow it.  When it stops, a live view stays on the end of the data.
			let running = self.sessions_running(data);
			if running && !self.was_running {
				self.live = true;
				self.focus_ms = None;
				self.view_changed();
			} else if (self.live || self.slide.is_some_and(|s| s.live)) && self.all_stopped(data) {
				let ec = self.end_col(data, now);
				self.set_right_col(ec, !arrived, data, now);
			}
			self.was_running = running;
			// Route events and addresses change the markers and strips.
			self.need_full = true;
		}
		self.step_slide(now);
		let ms = self.ms;
		let w = self.w as i64;
		let rc = if self.live { self.now_col(now) } else { self.right_col };
		let lc = rc - w + 1;
		let sids = data.session_ids_of(&self.channel);
		let max_back = self.fill_lookback(data, ms);
		let mut loaded = true;
		self.loaded_sessions.clear();
		for &sid in &sids {
			if data.ensure(sid, ms, lc, rc, now, self.id, true, conn) {
				self.loaded_sessions.insert(sid);
			} else {
				loaded = false;
			}
			let cc = CHUNK_COLS as i64;
			// Fill-forward looks at the pings on both sides of the view (live, there are none after it yet).
			let ahead = if self.live { 0 } else { max_back };
			data.prepare(sid, ms, (lc - max_back).div_euclid(cc), (rc + ahead).div_euclid(cc));
		}
		// Data that arrived: the columns it changed (and those filled forward from them) need recomputing.
		let mut bulk_elsewhere = false;
		match data.changes_since(self.seen_change) {
			None => self.need_full = true,
			Some(changes) => {
				if let Some(drc) = self.drawn_rc {
					let dlc = drc - w + 1;
					for ch in changes {
						if !sids.contains(&ch.session) {
							continue;
						}
						if ch.ms != ms {
							if ch.bulk {
								bulk_elsewhere = true;
							}
							continue;
						}
						// Also the waits before it: whether they are filled depends on the two pings after them.
						let first = self.rows.iter().filter(|r| r.sid == ch.session).filter_map(|r| {
							let s = data.sessions.get(&r.sid)?;
							Some(recent_pings(s, ms, r.ttl, ch.c0, max_back).get(1).copied().unwrap_or(ch.c0 - max_back))
						});
						let x0 = (first.min().unwrap_or(ch.c0) - dlc).max(0);
						let x1 = (ch.c1 - dlc + max_back + 1).min(w);
						if x1 > x0 {
							self.mark_x(x0 as i32, x1 as i32);
						}
						if ch.bulk {
							self.stats_dirty = true;
						} else {
							self.stats_stale = true;
						}
					}
				}
			}
		}
		self.seen_change = data.change_seq();
		if bulk_elsewhere && !self.view_loaded {
			// Provisional data may be made from it.
			self.need_full = true;
			self.stats_dirty = true;
		}
		self.view_loaded = loaded;
		let data: &DataStore = data;
		if Some(rc) != self.drawn_rc {
			if self.live {
				self.stats_stale = true;
			} else {
				self.stats_dirty = true;
			}
		}
		let stats_due = self.last_stats.is_none_or(|t| ms_since(t) >= STATS_INTERVAL_MS);
		if self.stats_dirty || (self.stats_stale && stats_due) {
			self.compute_rows(data, lc, rc, cfg);
			self.set_layout_target();
			self.stats_dirty = false;
			self.stats_stale = false;
			self.last_stats = Some(Instant::now());
			self.labels_changed = true;
		}
		let moved = self.layout_frame(cfg);
		if let Some(m) = &moved {
			self.labels_changed = true;
			if m.is_none() {
				self.need_full = true;
			}
		}
		// The column buffer: room for every row on screen.
		let need_rows = ((self.rows.len() as i32 + 1 + 15) / 16 * 16).max(16);
		if self.main.rows < need_rows || self.main.data.len() != (self.main.rows * self.w * 4) as usize {
			self.main.rows = need_rows.max(self.main.rows);
			self.main.data = Arc::new(vec![0u16; (self.main.rows * self.w * 4) as usize]);
			self.need_full = true;
		}
		for (i, r) in self.rows.iter_mut().enumerate() {
			r.tex_row = i as i32;
		}
		let scrolled = self.drawn_rc.is_some_and(|d| d != rc);
		if !self.need_full && scrolled {
			let d = rc - self.drawn_rc.unwrap();
			if d.abs() >= w {
				self.need_full = true;
			} else {
				if self.dirty.0 != i32::MAX {
					self.dirty = (self.dirty.0 - d as i32, self.dirty.1 - d as i32);
				}
				if d > 0 {
					self.mark_x((w - d) as i32, w as i32);
				} else {
					self.mark_x(0, (-d) as i32);
				}
			}
		}
		Self::update_pending(&mut self.rows, data, now, lc, ms, self.w);
		let ctx = ColCtx {
			lc,
			ms,
			w: self.w,
			fill_cols: self.fill_cols(data, ms),
			max_back,
			bad: cfg.bad_threshold as f64,
			worse: cfg.worse_threshold as f64,
			min_curtain: self.dpr.round().max(1.0) as i32,
			data,
		};
		let full = self.need_full;
		let (x0, x1) = if full { (0, self.w) } else { (self.dirty.0.max(0), self.dirty.1.min(self.w)) };
		let reshaped: Vec<usize> = match (&moved, full) {
			(Some(Some(keys)), false) => self.rows.iter().enumerate().filter(|(_, r)| keys.contains(&r.key)).map(|(i, _)| i).collect(),
			_ => Vec::new(),
		};
		{
			let buf = Arc::make_mut(&mut self.main.data);
			if x1 > x0 {
				compute_columns(&ctx, &self.rows, buf, x0, x1);
			}
			for &i in &reshaped {
				compute_columns(&ctx, std::slice::from_ref(&self.rows[i]), buf, 0, self.w);
			}
		}
		if full || !reshaped.is_empty() {
			self.main.changed(0, self.w, true);
		} else if x1 > x0 {
			let tx0 = (lc + x0 as i64).rem_euclid(w) as i32;
			let n = x1 - x0;
			if tx0 + n <= self.w {
				self.main.changed(tx0, tx0 + n, false);
			} else {
				self.main.changed(tx0, self.w, false);
				self.main.changed(0, tx0 + n - self.w, false);
			}
		}
		self.need_full = false;
		self.dirty = (i32::MAX, i32::MIN);
		self.drawn_rc = Some(rc);
		self.drawn_ms = ms;
		let fp = self.frame_params(data, lc, ms, now);
		let main_rows: Vec<RowParams> = self.rows.iter().map(Row::params).collect();
		let main_layer = Layer { id: self.id * 2, cols: self.main.columns(self.w), fp, rows: main_rows, tx: 0.0, k: 1.0, alpha: 1.0 };
		let mut layers = vec![main_layer];
		if self.zoom_anim.is_some() {
			self.apply_zoom_anim(lc, now, cfg, &ctx, &mut layers);
		}
		layers
	}

	fn mark_x(&mut self, x0: i32, x1: i32) {
		self.dirty = (self.dirty.0.min(x0), self.dirty.1.max(x1));
	}

	/// Each row's range of view columns shaded as "awaiting reply".
	fn update_pending(rows: &mut [Row], data: &DataStore, now: f64, lc: i64, ms: i64, w: i32) {
		for row in rows.iter_mut() {
			row.pend_x0 = i32::MAX;
			row.pend_x1 = -1;
			let Some(s) = data.sessions.get(&row.sid) else { continue };
			// Only rows that are still being probed (not beyond the destination).
			let probed = s.meta.running && !(s.meta.mode == "trace" && s.meta.dest_ttl > 0 && row.ttl > s.meta.dest_ttl);
			if probed && !row.collapsed {
				let pending_from = now - s.meta.timeout_ms.max(1.0) - s.meta.interval_ms.max(1.0);
				row.pend_x0 = ((pending_from / ms as f64).ceil() as i64 - lc).clamp(-1, w as i64 + 1) as i32;
				row.pend_x1 = ((now / ms as f64).floor() as i64 - lc).clamp(-1, w as i64) as i32;
			}
		}
	}

	fn frame_params(&self, data: &DataStore, lc: i64, ms: i64, now: f64) -> FrameParams {
		let w = self.w as i64;
		let hatch_p = (7.0 * self.dpr).round().max(5.0) as i64;
		// Columns before the oldest and after the newest data (now, while monitoring) show the starfield.
		let (mut col0, mut col1) = (i64::MIN / 4, i64::MAX / 4);
		if let (Some(start), Some(end)) = (self.earliest_start(data), self.latest_end(data, now)) {
			col0 = (start / ms as f64).floor() as i64;
			col1 = (end / ms as f64).floor() as i64;
		}
		FrameParams {
			w: self.w,
			h: self.h,
			lc_mod: lc.rem_euclid(w) as i32,
			dash: (3.0 * self.dpr).round().max(2.0) as i32,
			void_l: (col0 - lc).clamp(-1, w) as i32,
			void_r: (col1 - lc).clamp(-1, w) as i32,
			hatch_p: hatch_p as i32,
			hatch_w: self.dpr.round().max(1.0) as i32,
			hatch_off: lc.rem_euclid(hatch_p) as i32,
		}
	}

	// ------------------------------------------------------------------------------------------ rows & statistics

	fn compute_rows(&mut self, data: &DataStore, lc: i64, rc: i64, cfg: &Config) {
		let ms = self.ms;
		let cc = CHUNK_COLS as i64;
		let mut rows: Vec<Row> = Vec::new();
		for s in data.sessions_of(&self.channel) {
			let mut max_ttl = 0u8;
			let mut any_data = false;
			for ci in lc.div_euclid(cc)..=rc.div_euclid(cc) {
				if let Some(hops) = s.hops(ms, ci) {
					for ttl in hops.keys() {
						any_data = true;
						max_ttl = max_ttl.max(*ttl);
					}
				}
			}
			if !any_data && !self.loaded_sessions.contains(&s.id) {
				// Nothing to show yet, but the data is on its way: keep the rows as they were.
				let prev: Vec<Row> = self.target_rows.iter().filter(|r| r.sid == s.id).cloned().collect();
				if !prev.is_empty() {
					rows.extend(prev);
					continue;
				}
			}
			// A slot that is not monitored has no rows where it has no data, unless the configuration has it now (a program's
			// hosts take slots as they come, so it has none).  Those its configuration no longer has disappear when their
			// data leaves the view.
			let hide_empty = !s.meta.running && (cfg.is_process() || s.meta.slot as usize > cfg.slot_count());
			let direct = s.meta.mode == "direct";
			let mut session_rows: Vec<Row> = Vec::new();
			let mut last_with_data = 0usize;
			if !direct || (s.meta.ever_traced() && max_ttl > 1) {
				for ttl in 1..=max_ttl {
					let row = self.row_for(s, ttl, lc, rc, ms);
					if row.stats.n > 0 {
						last_with_data = ttl as usize;
					}
					session_rows.push(row);
				}
			}
			// A host pinged directly is in row 1; but where the slot's traced route has data in view (hops beyond the first),
			// its rows are hops.  (The chunks read above can reach beyond the view, so this is decided by the rows.)
			if direct && last_with_data <= 1 {
				let mut row = if session_rows.is_empty() { self.row_for(s, 1, lc, rc, ms) } else { session_rows.swap_remove(0) };
				if row.stats.n == 0 && hide_empty {
					continue;
				}
				row.direct = true;
				rows.push(row);
				continue;
			}
			let mut row_count = last_with_data;
			if row_count == 0 && hide_empty {
				continue;
			}
			if row_count == 0 {
				// No data in view: keep a sensible set of (empty) rows rather than none.
				row_count = s.meta.dest_ttl as usize;
				for t in &s.replied_ttls {
					row_count = row_count.max(*t as usize);
				}
				for ttl in session_rows.len() + 1..=row_count {
					session_rows.push(self.row_for(s, ttl as u8, lc, rc, ms));
				}
			}
			session_rows.truncate(row_count);
			// Silent rows (shown collapsed): no replies in view, and either the hop has never replied or replies did reach
			// the destination during this time (so the silence is the router ignoring us, not an outage).
			let dest_replied = session_rows.iter().any(|r| r.stats.succ > 0 && s.is_target_addr(r.dominant_addr));
			for row in &mut session_rows {
				let never = !s.replied_ttls.contains(&row.ttl);
				row.silent = row.stats.succ == 0 && (never || dest_replied);
				row.collapsed = row.silent && !cfg.monitor_unresponsive_hops;
			}
			// Drop trailing silent rows, but while the destination has never been reached keep the first of them at full
			// size: it stands for the destination not answering.
			let mut trailing = session_rows.len();
			while trailing > 0 && session_rows[trailing - 1].silent {
				trailing -= 1;
			}
			if trailing < session_rows.len() && !dest_replied && s.meta.dest_ttl == 0 && session_rows[trailing].stats.n > 0 {
				let row = &mut session_rows[trailing];
				row.unreached = true;
				row.silent = false;
				row.collapsed = false;
				trailing += 1;
			}
			session_rows.truncate(trailing);
			rows.extend(session_rows);
		}
		// Heights (device pixels): the rows share the height, collapsed rows thinner.
		let dpr = self.dpr as f64;
		let h = self.h;
		let n = rows.len() as i32;
		self.separators = n == 0 || h / n.max(1) >= 3;
		let sep = if self.separators { 1 } else { 0 };
		let seps = (n - 1).max(0) * sep;
		let collapsed_h = ((15.0 * dpr).round() as i32).min((h - seps) / n.max(1)).max(1);
		let n_collapsed = rows.iter().filter(|r| r.collapsed).count() as i32;
		let n_normal = n - n_collapsed;
		let normal_h = if n_normal > 0 { ((h - seps - n_collapsed * collapsed_h) / n_normal).max(1) } else { 0 };
		let mut extra = if n_normal > 0 { (h - seps - n_collapsed * collapsed_h - normal_h * n_normal).max(0) } else { 0 };
		let strip_h = (3.0 * dpr).round().max(2.0) as i32;
		let mut y = 0;
		for i in 0..rows.len() {
			let collapsed = rows[i].collapsed;
			let mut rh = if collapsed { collapsed_h } else { normal_h };
			if !collapsed && extra > 0 {
				rh += 1;
				extra -= 1;
			}
			// The address strip: where the hop answered from more than one address in view.
			let multi = rows[i].votes.len() > 1;
			let row = &mut rows[i];
			row.y0 = y;
			row.plot_h = rh;
			row.h = rh + if (i as i32) < n - 1 { sep } else { 0 };
			row.strip = if !collapsed && multi { strip_h.min((rh / 4).max(1)) } else { 0 };
			row.strip_f = row.strip as f64;
			y += row.h;
			self.compute_scale(row, cfg);
		}
		self.empty_message = if rows.is_empty() && !data.sessions_of(&self.channel).is_empty() { "No data in this time range".into() } else { String::new() };
		self.target_rows = rows;
	}

	fn row_for(&self, s: &Session, ttl: u8, lc: i64, rc: i64, ms: i64) -> Row {
		let key = (s.id, ttl);
		let mut row = Row::new(key);
		let st = &mut row.stats;
		let cc = CHUNK_COLS as i64;
		// Addresses near the right edge of the view decide the label, so it describes the route "now" (in view terms).
		let recent_from = rc - 30.max((self.w as f64 * 0.1).floor() as i64);
		let mut recent_votes: HashMap<u16, u32> = HashMap::new();
		for ci in lc.div_euclid(cc)..=rc.div_euclid(cc) {
			let Some(h) = s.hops(ms, ci).and_then(|hops| hops.get(&ttl)) else { continue };
			let base = ci * cc;
			let i0 = (lc - base).max(0) as usize;
			let i1 = (rc - base).min(cc - 1) as usize;
			accumulate(h, base, i0, i1, st, &mut row.votes, recent_from, &mut recent_votes);
		}
		let mut dominant = ADDR_NONE;
		let mut best = 0;
		for (&a, &v) in &row.votes {
			if v > best || (v == best && a < dominant) {
				best = v;
				dominant = a;
			}
		}
		row.dominant_addr = dominant;
		if row.stats.seen_col != i64::MIN {
			row.seen_ms = ((row.stats.seen_col + 1) * ms - 1) as f64;
		}
		let prev_label = self.target_rows.iter().find(|r| r.key == key).map(|r| r.label_addr).unwrap_or(ADDR_NONE);
		row.label_addr = dominant;
		if !self.loaded_sessions.contains(&s.id) && prev_label != ADDR_NONE && row.votes.contains_key(&prev_label) {
			// While loading, keep the label as it was if that address is still in view.
			row.label_addr = prev_label;
		} else if !recent_votes.is_empty() {
			// Prefer the previous label on ties so that load-balanced hops do not flicker between addresses.
			let mut best_recent = 0;
			let mut pick = ADDR_NONE;
			let mut sorted: Vec<(&u16, &u32)> = recent_votes.iter().collect();
			sorted.sort();
			for (&a, &v) in sorted {
				if v > best_recent || (v == best_recent && a == prev_label) {
					best_recent = v;
					pick = a;
				}
			}
			row.label_addr = pick;
		}
		row
	}

	fn compute_scale(&self, row: &mut Row, cfg: &Config) {
		let st = &row.stats;
		let lower = cfg.lower_limit as f64;
		let upper = (cfg.upper_limit as f64).max(lower + 1.0);
		let plot_css = ((row.plot_h - row.strip) as f64 / self.dpr as f64).max(1.0);
		let has = st.succ > 0;
		let (lo, mut hi) = match cfg.scaling_method_id {
			SCALING_ZOOM => {
				if has {
					(lower.max(nice_floor(st.min * 0.9)), upper.min(nice_ceil(st.max * 1.05)))
				} else {
					(lower, lower + plot_css)
				}
			}
			SCALING_ZOOM_UNLIMITED => {
				if has {
					(nice_floor(st.min * 0.9), nice_ceil(st.max * 1.05))
				} else {
					(0.0, plot_css)
				}
			}
			SCALING_FIXED => (lower, upper),
			_ => {
				// Classic: one millisecond per CSS pixel, expanding (up to the upper limit) to fit the data.
				let lo = lower;
				let mut hi = lo + plot_css;
				if has && st.max > hi {
					hi = upper.min(nice_ceil(st.max * 1.1));
				}
				hi = hi.max(lo + 1.0).round();
				(lo, hi)
			}
		};
		if !(hi > lo) {
			hi = lo + 1.0;
		}
		row.lo = lo;
		row.hi = hi;
		row.y_worse = row_y(row, cfg.worse_threshold as f64);
		row.y_bad = row_y(row, cfg.bad_threshold as f64);
	}

	/// Makes the target rows the layout that the rows on screen move to (animating if the layout changed).
	fn set_layout_target(&mut self) {
		let now = Instant::now();
		let order: HashMap<u32, usize> = {
			let mut m = HashMap::new();
			let mut i = 0;
			for r in &self.target_rows {
				if !m.contains_key(&r.sid) {
					m.insert(r.sid, i);
					i += 1;
				}
			}
			m
		};
		let mut to: HashMap<RowKey, Geo> = HashMap::new();
		for r in &self.target_rows {
			to.insert(
				r.key,
				Geo {
					tot: r.h as f64,
					strip: r.strip as f64,
					lo: r.lo,
					hi: r.hi,
					collapsed: r.collapsed,
					sid: r.sid,
					ord: *order.get(&r.sid).unwrap_or(&0) as i64 * 1024 + r.ttl as i64,
				},
			);
			self.layout.src.insert(r.key, r.clone());
		}
		let l = &mut self.layout;
		let same = to.len() == l.to.len()
			&& to.iter().all(|(k, g)| l.to.get(k).is_some_and(|o| o.tot == g.tot && o.strip == g.strip && o.lo == g.lo && o.hi == g.hi && o.collapsed == g.collapsed));
		l.built = false;
		if same {
			return;
		}
		let old_sids: HashSet<u32> = l.to.values().map(|g| g.sid).collect();
		let shared = to.values().any(|g| old_sids.contains(&g.sid));
		let same_keys = to.len() == l.to.len() && to.keys().all(|k| l.to.contains_key(k));
		let resized = self.layout_jump && same_keys && !l.active;
		let jump = resized || self.rows.is_empty() || (!to.is_empty() && !shared);
		self.layout_jump = false;
		let mut from: HashMap<RowKey, Geo> = HashMap::new();
		if !jump {
			let e = if l.active { ease((l.start.map_or(1.0, |s| ms_since(s) / LAYOUT_ANIM_MS)).min(1.0)) } else { 1.0 };
			for k in &l.order {
				let g = lerp_geo(l.from.get(k), l.to.get(k), e);
				if g.tot > 0.0 {
					from.insert(*k, g);
				}
			}
		}
		let keys: HashSet<RowKey> = from.keys().chain(to.keys()).copied().collect();
		let mut sorted: Vec<RowKey> = to.keys().copied().collect();
		sorted.sort_by_key(|k| to[k].ord);
		// Rows that leave stay after the row they followed.
		let mut after: HashMap<Option<RowKey>, Vec<RowKey>> = HashMap::new();
		let mut prev: Option<RowKey> = None;
		for k in &l.order {
			if to.contains_key(k) {
				prev = Some(*k);
			} else if from.contains_key(k) {
				after.entry(prev).or_default().push(*k);
			}
		}
		l.order = if after.is_empty() {
			sorted
		} else {
			let mut o: Vec<RowKey> = after.get(&None).cloned().unwrap_or_default();
			for k in sorted {
				o.push(k);
				if let Some(a) = after.get(&Some(k)) {
					o.extend(a.iter().copied());
				}
			}
			o
		};
		l.from = if jump { to.clone() } else { from };
		l.to = to;
		l.start = Some(now);
		l.active = !jump;
		l.src.retain(|k, _| keys.contains(k));
	}

	/// Sets `rows` to the rows on screen now: positions and scales between the previous layout and the target.  Returns
	/// None if nothing moved; Some(None) when the set or order of rows changed; Some(Some(keys)) with the rows whose
	/// shape changed (their columns need recomputing).
	fn layout_frame(&mut self, cfg: &Config) -> Option<Option<HashSet<RowKey>>> {
		let l = &mut self.layout;
		if !l.active && l.built {
			return None;
		}
		let p = if l.active { l.start.map_or(1.0, |s| (ms_since(s) / LAYOUT_ANIM_MS).min(1.0)) } else { 1.0 };
		let e = ease(p);
		let mut rows: Vec<Row> = Vec::new();
		let mut cum = 0.0f64;
		for k in &l.order {
			let g = lerp_geo(l.from.get(k), l.to.get(k), e);
			let y0 = cum.round() as i32;
			cum += g.tot;
			let h = cum.round() as i32 - y0;
			if h <= 0 {
				continue;
			}
			let Some(src) = l.src.get(k) else { continue };
			let mut row = src.clone();
			row.y0 = y0;
			row.h = h;
			row.lo = g.lo;
			row.hi = g.hi;
			row.collapsed = g.collapsed;
			row.strip_f = g.strip;
			rows.push(row);
		}
		let n = rows.len();
		for (i, row) in rows.iter_mut().enumerate() {
			let sep = if i + 1 < n && row.h >= 2 && self.separators { 1 } else { 0 };
			row.plot_h = row.h - sep;
			row.strip = if row.collapsed { 0 } else { (row.strip_f.round() as i32).min(row.plot_h - 1).max(0) };
			row.y_worse = row_y(row, cfg.worse_threshold as f64);
			row.y_bad = row_y(row, cfg.bad_threshold as f64);
		}
		if p >= 1.0 {
			l.active = false;
			l.from = l.to.clone();
			let to = &l.to;
			l.order.retain(|k| to.contains_key(k));
			l.src.retain(|k, _| to.contains_key(k));
		}
		l.built = true;
		let shape = |r: &Row| Shape { plot_h: r.plot_h, strip: r.strip, lo: r.lo, hi: r.hi, collapsed: r.collapsed };
		let sig: Vec<(RowKey, i32, Shape)> = rows.iter().map(|r| (r.key, r.y0, shape(r))).collect();
		self.rows = rows;
		if sig == l.sig {
			return None;
		}
		let same_keys = sig.len() == l.sig.len() && sig.iter().zip(&l.sig).all(|(a, b)| a.0 == b.0);
		let result = if !same_keys {
			None
		} else {
			Some(sig.iter().zip(&l.sig).filter(|(a, b)| a.2 != b.2).map(|(a, _)| a.0).collect())
		};
		l.sig = sig;
		Some(result)
	}

	// ----------------------------------------------------------------------------------------------- zoom animation

	fn begin_zoom_anim(&mut self, from: ShownView, old_ms: i64) {
		if self.drawn_rc.is_none() {
			return;
		}
		let new_ms = self.ms;
		let shown_ms = from.ms;
		let mut candidates = vec![old_ms];
		if let Some(l) = self.zoom_anim.as_ref().and_then(|a| a.layer_ms) {
			candidates.push(l);
		}
		let mut layer_ms: Option<i64> = None;
		for c in candidates {
			if c == new_ms {
				continue;
			}
			let fits = if new_ms as f64 > shown_ms {
				(c as f64) <= shown_ms && layer_ms.is_none_or(|l| c > l)
			} else {
				(c as f64) >= shown_ms && layer_ms.is_none_or(|l| c < l)
			};
			if fits {
				layer_ms = Some(c);
			}
		}
		let w = self.w as i64;
		let layer_lc = layer_ms.map_or(0, |m| ((from.t0 + w as f64 * from.ms / 2.0) / m as f64).floor() as i64 - w / 2);
		self.zoom_anim = Some(ZoomAnim { from, shown: from, start: Instant::now(), layer_ms, layer_lc });
	}

	fn apply_zoom_anim(&mut self, lc: i64, now: f64, cfg: &Config, ctx: &ColCtx, layers: &mut Vec<Layer>) {
		let Some(a) = &mut self.zoom_anim else { return };
		let p = (ms_since(a.start) / ZOOM_ANIM_MS).min(1.0);
		if p >= 1.0 {
			self.zoom_anim = None;
			return;
		}
		let to = ShownView { t0: (lc * self.ms) as f64, ms: self.ms as f64 };
		let from = a.from;
		let e = ease(p);
		// Zoom geometrically about the screen position that shows the same time in both views.
		let ms = from.ms * (to.ms / from.ms).powf(e);
		let dms = from.ms - to.ms;
		let t0 = if dms.abs() > to.ms * 1e-9 { from.t0 + (to.t0 - from.t0) / dms * (from.ms - ms) } else { from.t0 + (to.t0 - from.t0) * e };
		a.shown = ShownView { t0, ms };
		let place = |view: ShownView| -> (f32, f32) { ((view.k_tx(t0, ms)) as f32, (view.ms / ms) as f32) };
		let (tx, k) = place(to);
		layers[0].tx = tx;
		layers[0].k = k;
		let Some(m) = a.layer_ms else { return };
		let lc2 = a.layer_lc;
		let on_top = m < self.ms;
		// The second layer: its own copies of the rows (the pending shading depends on the view).
		let mut rows = self.rows.clone();
		Self::update_pending(&mut rows, ctx.data, now, lc2, m, self.w);
		let need = (self.main.rows * self.w * 4) as usize;
		if self.second.data.len() != need {
			self.second.data = Arc::new(vec![0u16; need]);
		}
		self.second.rows = self.main.rows;
		let ctx2 = ColCtx { lc: lc2, ms: m, fill_cols: self.fill_cols(ctx.data, m), max_back: self.fill_lookback(ctx.data, m), ..*ctx };
		for s in ctx.data.session_ids_of(&self.channel) {
			let _ = s;
		}
		compute_columns(&ctx2, &rows, &mut Arc::make_mut(&mut self.second.data)[..], 0, self.w);
		self.second.changed(0, self.w, true);
		let mut fp = self.frame_params(ctx.data, lc2, m, now);
		if on_top {
			// Only the loaded columns around the middle (a column without data would hide the main layer's).
			let w = self.w as i64;
			let cc = CHUNK_COLS as i64;
			for s in ctx.data.sessions_of(&self.channel) {
				let (first, last) = (lc2.div_euclid(cc), (lc2 + w - 1).div_euclid(cc));
				let mid = (lc2 + w / 2).div_euclid(cc);
				if !s.is_loaded(m, mid) {
					fp.void_l = self.w;
					fp.void_r = -1;
					break;
				}
				let (mut c0, mut c1) = (mid, mid);
				while c0 > first && s.is_loaded(m, c0 - 1) {
					c0 -= 1;
				}
				while c1 < last && s.is_loaded(m, c1 + 1) {
					c1 += 1;
				}
				fp.void_l = fp.void_l.max((c0 * cc - lc2) as i32);
				fp.void_r = fp.void_r.min(((c1 + 1) * cc - 1 - lc2) as i32);
			}
		}
		let (tx2, k2) = place(ShownView { t0: (lc2 * m) as f64, ms: m as f64 });
		let alpha = if on_top && p > ZOOM_FADE_FROM { 1.0 - (p - ZOOM_FADE_FROM) / (1.0 - ZOOM_FADE_FROM) } else { 1.0 };
		let layer = Layer {
			id: self.id * 2 + 1,
			cols: self.second.columns(self.w),
			fp,
			rows: rows.iter().map(Row::params).collect(),
			tx: tx2,
			k: k2,
			alpha: alpha as f32,
		};
		let _ = cfg;
		if on_top {
			layers.push(layer);
		} else {
			layers.insert(0, layer);
		}
	}

	/// The device x of the left edge of the first column after now, in the view on screen, or None when not monitoring.
	pub fn live_edge_x(&self, data: &DataStore, now: f64) -> Option<f64> {
		self.live_state(data)?;
		let v = self.shown_view(now);
		let now = if self.frame_now > 0.0 { self.frame_now } else { now };
		let mut t = (((now / self.ms as f64).floor() + 1.0) * self.ms as f64) as f64;
		if let Some(m) = self.zoom_anim.as_ref().and_then(|a| a.layer_ms) {
			t = t.max(((now / m as f64).floor() + 1.0) * m as f64);
		}
		Some(((t - v.t0) / v.ms).ceil())
	}

	/// The time the view will next change by itself (a new column, or the statistics' refresh), in ms from now.
	pub fn next_tick_ms(&self, data: &DataStore, now: f64) -> Option<f64> {
		if self.zoom_anim.is_some() || self.slide.is_some() || self.layout.active {
			return Some(0.0);
		}
		if !self.sessions_running(data) {
			return None;
		}
		let ms = self.ms as f64;
		let next_col = ((now / ms).floor() + 1.0) * ms - now;
		Some(next_col.max(if self.live { 4.0 } else { 50.0 }))
	}

	// ------------------------------------------------------------------------------------------------ hit testing

	pub fn row_at(&self, y_dev: i32) -> Option<&Row> {
		self.rows.iter().find(|r| y_dev >= r.y0 && y_dev < r.y0 + r.h)
	}

	/// Describes absolute column `c` of a row, for tooltips.
	pub fn cell_info(&self, row: &Row, c: i64, data: &DataStore) -> Option<CellInfo> {
		let s = data.sessions.get(&row.sid)?;
		let ms = self.ms;
		let rc = self.drawn_rc.unwrap_or(0);
		let lc = rc - self.w as i64 + 1;
		let x = c - lc;
		let mut outside = c < (s.meta.start_ms / ms as f64).floor() as i64 || s.meta.end_ms.is_some_and(|e| c > (e / ms as f64).floor() as i64);
		if !outside {
			for (g0, g1) in &s.meta.gaps {
				if c >= (g0 / ms as f64).ceil() as i64 && c <= (g1 / ms as f64).floor() as i64 - 1 {
					outside = true;
					break;
				}
			}
		}
		let mut col = c;
		let mut d = s.column(ms, row.ttl, col).filter(|(h, i)| h.n[*i] > 0);
		if d.is_none() {
			let max_back = self.fill_lookback(data, ms);
			let fill_cols = self.fill_cols(data, ms);
			let fills = |back: &[i64; 3], next: &[i64; 2]| interval_fill(&s.intervals, back[0], c, ms).unwrap_or_else(|| fill_allows(c, *back, *next, fill_cols, max_back, ms));
			let unsent = |back: &[i64; 3]| next_sent_col(s, row.ttl, back[0], ms).is_none_or(|n| c < n);
			if let Some((back, _)) = pings_around(s, ms, row.ttl, c, max_back).filter(|(back, next)| c - back[0] <= max_back && unsent(back) && fills(back, next)) {
				col = back[0];
				d = s.column(ms, row.ttl, col).filter(|(h, i)| h.n[*i] > 0);
			}
		}
		let mut info = CellInfo {
			ttl: row.ttl,
			direct: row.direct,
			unreached: row.unreached,
			collapsed: row.collapsed,
			session_name: s.meta.name_at((col * ms) as f64).to_string(),
			target: s.meta.host_at((col * ms) as f64).to_string(),
			start_ms: (col * ms) as f64,
			end_ms: ((col + 1) * ms) as f64,
			ms_per_col: ms,
			n: 0,
			lost: 0,
			min: None,
			max: None,
			avg: None,
			address: None,
			host: String::new(),
			addr_id: ADDR_NONE,
			multi: false,
			is_destination: false,
			pending: d.is_none() && x >= row.pend_x0 as i64 && x <= row.pend_x1 as i64,
			outside,
			events: Vec::new(),
		};
		if let Some((h, i)) = d {
			info.n = h.n[i] as u32;
			info.lost = h.lost[i] as u32;
			let succ = info.n - info.lost.min(info.n);
			if succ > 0 {
				info.min = Some(h.min[i] as f64);
				info.max = Some(h.max[i] as f64);
				info.avg = Some(h.sum[i] / succ as f64);
			}
			let a = h.addr[i];
			if a != ADDR_NONE {
				let ad = s.addresses.get(&a);
				info.address = Some(ad.map_or("?".to_string(), |x| x.ip.clone()));
				info.host = ad.map_or(String::new(), |x| x.host.clone());
				info.is_destination = s.is_target_addr(a);
				info.addr_id = a;
			}
			info.multi = h.flags[i] & FLAG_MULTI_ADDR != 0;
		}
		let ip_of = |v: i64| s.addresses.get(&(v as u16)).map_or("?".to_string(), |a| a.ip.clone());
		for e in &s.route_events {
			if e.initial || e.t < info.start_ms || e.t >= info.end_ms {
				continue;
			}
			match e.kind {
				RouteKind::Dest => info.events.push(format!("Destination moved to hop {}{}", e.ttl, if e.value != 0 { format!(" (was {})", e.value) } else { String::new() })),
				RouteKind::Target => info.events.push(format!("Host now resolves to {}", ip_of(e.value))),
				RouteKind::Addr if e.ttl == row.ttl => info.events.push(format!("Now answering from {}", ip_of(e.value))),
				RouteKind::Host => {
					let name = s.meta.occupant_at(e.t).map_or(s.meta.display_name.as_str(), |o| o.display_name.as_str());
					let how = if e.value & HOST_CONFIGURED != 0 { "Configuration changed" } else { "Host changed" };
					info.events.push(format!("{how}: now {name}"));
				}
				_ => {}
			}
		}
		Some(info)
	}

	/// The absolute column at device x in the view drawn.
	pub fn col_at_x(&self, x_dev: i32) -> i64 {
		self.drawn_rc.unwrap_or(0) - self.w as i64 + 1 + x_dev as i64
	}
}

impl ShownView {
	/// The device x where this view's left edge is, in a view whose left edge is `t0` at `ms` per column.
	fn k_tx(&self, t0: f64, ms: f64) -> f64 {
		(self.t0 - t0) / ms
	}
}

/// What the tooltip says about one column of one row.
#[derive(Clone, Debug)]
pub struct CellInfo {
	pub ttl: u8,
	/// A host pinged directly (see [`Row::direct`]).
	pub direct: bool,
	pub unreached: bool,
	pub collapsed: bool,
	pub session_name: String,
	pub target: String,
	pub start_ms: f64,
	pub end_ms: f64,
	pub ms_per_col: i64,
	pub n: u32,
	pub lost: u32,
	pub min: Option<f64>,
	pub max: Option<f64>,
	pub avg: Option<f64>,
	pub address: Option<String>,
	pub host: String,
	pub addr_id: u16,
	pub multi: bool,
	pub is_destination: bool,
	pub pending: bool,
	pub outside: bool,
	pub events: Vec<String>,
}

/// The device row (relative to the top of the graph row) of a value on the row's scale, clamped to the plot.
fn row_y(row: &Row, v: f64) -> i32 {
	let (top, bottom) = (row.strip, row.plot_h);
	let y = (bottom as f64 - (v - row.lo) * (bottom - top) as f64 / (row.hi - row.lo)).round() as i32;
	y.clamp(top, bottom.max(top))
}

#[allow(clippy::too_many_arguments)]
fn accumulate(h: &HopChunk, base: i64, i0: usize, i1: usize, st: &mut Stats, votes: &mut HashMap<u16, u32>, recent_from: i64, recent: &mut HashMap<u16, u32>) {
	for i in i0..=i1 {
		let n = h.n[i] as u32;
		if n == 0 {
			continue;
		}
		let lost = (h.lost[i] as u32).min(n);
		let succ = n - lost;
		st.n += n;
		st.lost += lost;
		st.seen_col = st.seen_col.max(base + i as i64);
		if succ == 0 {
			continue;
		}
		st.succ += succ;
		st.sum += h.sum[i];
		st.min = st.min.min(h.min[i] as f64);
		st.max = st.max.max(h.max[i] as f64);
		let avg = h.sum[i] / succ as f64;
		let col = base + i as i64;
		if col > st.last_col {
			st.last_col = col;
			st.last = Some(if succ == 1 { h.sum[i] } else { avg });
		}
		if let Some(p) = st.prev_avg {
			st.jitter_sum += (avg - p).abs();
			st.jitter_n += 1;
		}
		st.prev_avg = Some(avg);
		let a = h.addr[i];
		if a != ADDR_NONE {
			*votes.entry(a).or_insert(0) += succ;
			if col >= recent_from {
				*recent.entry(a).or_insert(0) += succ;
			}
		}
	}
}

/// Columns (absolute, newest first) of up to the three most recent non-empty columns in [c - max_back, c).
fn recent_pings(s: &Session, ms: i64, ttl: u8, c: i64, max_back: i64) -> Vec<i64> {
	let mut out = Vec::with_capacity(3);
	let stop = c - max_back;
	let cc = CHUNK_COLS as i64;
	let mut col = c - 1;
	while col >= stop && out.len() < 3 {
		let ci = col.div_euclid(cc);
		let base = ci * cc;
		if let Some(h) = s.hops(ms, ci).and_then(|hops| hops.get(&ttl)) {
			let i_stop = (stop - base).max(0);
			let mut i = col - base;
			while i >= i_stop && out.len() < 3 {
				if h.n[i as usize] > 0 {
					out.push(base + i);
				}
				i -= 1;
			}
		}
		col = base - 1;
	}
	out
}

/// Columns (absolute, oldest first) of up to the two earliest non-empty columns in (c, c + max_fwd].
fn next_pings(s: &Session, ms: i64, ttl: u8, c: i64, max_fwd: i64) -> Vec<i64> {
	let mut out = Vec::with_capacity(2);
	let stop = c + max_fwd;
	let cc = CHUNK_COLS as i64;
	let mut col = c + 1;
	while col <= stop && out.len() < 2 {
		let ci = col.div_euclid(cc);
		let base = ci * cc;
		if let Some(h) = s.hops(ms, ci).and_then(|hops| hops.get(&ttl)) {
			let i_stop = (stop - base).min(cc - 1);
			let mut i = col - base;
			while i <= i_stop && out.len() < 2 {
				if h.n[i as usize] > 0 {
					out.push(base + i);
				}
				i += 1;
			}
		}
		col = base + cc;
	}
	out
}

/// True if a gap between runs (nothing monitored) begins after column `c0` and before column `c1`.
fn run_gap_between(s: &Session, ms: i64, c0: i64, c1: i64) -> bool {
	let (t0, t1) = (((c0 + 1) * ms) as f64, (c1 * ms) as f64);
	s.meta.gaps.iter().any(|(g0, _)| *g0 >= t0 && *g0 < t1)
}

/// The columns a ping's bar may extend past when the next ping is due: 10% for timing jitter, and at least as far as a
/// cycle can be moved when it is placed among the other hosts' cycles (on starting, resuming or a change of interval; see
/// [`crate::send_phase`]).  `per`: columns per interval.
fn fill_slack(per: f64, ms: i64) -> i64 {
	if per < 2.0 {
		return 0;
	}
	let shift = (crate::send_phase::MAX_SHIFT.as_millis() as f64 / ms as f64).ceil().min((per / 2.0).floor());
	(per * 0.1).ceil().max(shift) as i64
}

/// The column of the first ping after column `p1` that awaits its result (see [`Session::next_sent`]): a ping's bar
/// ends where the next ping was sent, whether its result has come or not, so that the result coming changes no column
/// before it.
fn next_sent_col(s: &Session, ttl: u8, p1: i64, ms: i64) -> Option<i64> {
	s.next_sent(ttl, ((p1 + 1) * ms) as f64).map(|t| (t / ms as f64).floor() as i64)
}

/// How many columns after a ping's column the next ping may still come at this interval (ms): one interval, plus 10% for
/// timing jitter and at least as far as a cycle can be moved when it is placed among other hosts' cycles (see
/// [`fill_slack`]).  Measured in time, so that a few milliseconds of lateness cannot cost a column when a ping fills
/// about one.
fn interval_reach(interval: f64, ms: i64) -> i64 {
	if interval <= 0.0 {
		return 0;
	}
	let slack = (interval * 0.1).max((crate::send_phase::MAX_SHIFT.as_millis() as f64).min(interval / 2.0));
	(((interval + slack) / ms as f64).ceil() as i64 - 1).max(0)
}

/// Fill-forward from the session's record of its ping interval (see [`crate::gui::data::RouteKind::Interval`]): whether
/// empty column x (absolute) shows the ping in column p1, that is, lies before the next ping could have been due at the
/// longest interval in effect from p1's column on.  None if the record does not go back to p1 (data saved before
/// intervals were recorded); [`fill_allows`] judges that from the pings.
fn interval_fill(intervals: &[(f64, i64)], p1: i64, x: i64, ms: i64) -> Option<bool> {
	let (t1, x1) = ((p1 * ms) as f64, ((x + 1) * ms) as f64);
	let i = intervals.partition_point(|e| e.0 <= t1);
	if i == 0 {
		return None;
	}
	let longest = intervals[i - 1..].iter().take_while(|e| e.0 < x1).map(|e| e.1).max().unwrap_or(0);
	Some(x - p1 <= interval_reach(longest as f64, ms))
}

/// Fill-forward rule for data without a record of the interval: an empty column x shows the most recent ping `back[0]`
/// when it lies where no newer ping was due yet, and never less far than `fill_cols` (the interval set now).  When that
/// was is judged from the spacing of the pings
/// around the wait (within `window` of x before it, and of `back[0]` after it):
/// - A wait that has ended (by the ping `next[0]`) is no gap if it is no longer than the spacing just before it or just
///   after it: the interval may have changed during it.  A wait longer than both (the computer slept, or the network
///   was down) is.
/// - Still waiting (the newest ping), the bar extends by the smaller of the last two spacings, so that one long wait
///   (a stall) does not extend the next.
///
/// `back` holds the last pings up to x, newest first; `next` the pings after `back[0]`, oldest first (none if a gap
/// between runs comes first); missing ones are `NO_PING_BACK` and `NO_PING_NEXT`.
fn fill_allows(x: i64, back: [i64; 3], next: [i64; 2], fill_cols: i64, window: i64, ms: i64) -> bool {
	let (lo, hi) = (x - window, back[0] + window);
	let reach = |spacing: i64| spacing - 1 + fill_slack(spacing as f64, ms);
	let mut allow = fill_cols;
	if back[1] >= lo {
		let mut before = back[0] - back[1];
		if next[0] > hi && back[2] >= lo {
			before = before.min(back[1] - back[2]);
		}
		allow = allow.max(reach(before));
	}
	if next[0] <= hi && next[1] <= hi {
		allow = allow.max(reach(next[1] - next[0]));
	}
	x - back[0] <= allow
}

/// A missing ping for [`fill_allows`]: far outside any window, without overflowing when subtracted.
const NO_PING_BACK: i64 = i64::MIN / 4;
const NO_PING_NEXT: i64 = i64::MAX / 4;

/// The pings around absolute column `c` for [`fill_allows`]: the last ones before it, and the ones after the last.
fn pings_around(s: &Session, ms: i64, ttl: u8, c: i64, window: i64) -> Option<([i64; 3], [i64; 2])> {
	let b = recent_pings(s, ms, ttl, c, window);
	let p1 = *b.first()?;
	let back = [p1, b.get(1).copied().unwrap_or(NO_PING_BACK), b.get(2).copied().unwrap_or(NO_PING_BACK)];
	Some((back, next_after(s, ms, ttl, p1, window)))
}

/// The pings after absolute column `p1` (the last one before a wait) for [`fill_allows`].
fn next_after(s: &Session, ms: i64, ttl: u8, p1: i64, window: i64) -> [i64; 2] {
	let n = next_pings(s, ms, ttl, p1, window);
	if n.first().is_some_and(|&n1| run_gap_between(s, ms, p1, n1)) {
		return [NO_PING_NEXT; 2];
	}
	[0, 1].map(|i| n.get(i).copied().unwrap_or(NO_PING_NEXT))
}

/// Markers of a row in columns [c0, c1]: column -> 1 (hop address change), 2 (route change: of the destination's hop,
/// its address or the host) or 3 (a change of host made by editing the configuration, drawn wider and solid).
fn markers_for(s: &Session, ttl: u8, c0: i64, c1: i64, ms: i64) -> Vec<(i64, u16)> {
	let ev = &s.route_events;
	let mut out: Vec<(i64, u16)> = Vec::new();
	if ev.is_empty() {
		return out;
	}
	let (t0, t1) = ((c0 * ms) as f64, ((c1 + 1) * ms) as f64);
	let a = ev.partition_point(|e| e.t < t0);
	for e in &ev[a..] {
		if e.t >= t1 {
			break;
		}
		if e.initial {
			continue;
		}
		let kind = match e.kind {
			RouteKind::Addr if e.ttl == ttl => 1,
			RouteKind::Dest | RouteKind::Target => 2,
			RouteKind::Host if e.value & HOST_CONFIGURED != 0 => 3,
			RouteKind::Host => 2,
			_ => continue,
		};
		let col = (e.t / ms as f64).floor() as i64;
		let cols = if kind == 3 { col..=col + 1 } else { col..=col };
		for col in cols {
			// The strongest marker of a column wins: 3, then 1, then 2.
			let rank = |k: u16| match k {
				3 => 3,
				1 => 2,
				_ => 1,
			};
			match out.iter_mut().find(|(c, _)| *c == col) {
				Some(m) => {
					if rank(kind) > rank(m.1) {
						m.1 = kind;
					}
				}
				None => out.push((col, kind)),
			}
		}
	}
	out
}

/// Reduces view columns [x0, x1) of every row to column-buffer records (see bars.rs).
fn compute_columns(ctx: &ColCtx, rows: &[Row], buf: &mut [u16], x0: i32, x1: i32) {
	let (lc, ms, w) = (ctx.lc, ctx.ms, ctx.w as i64);
	let cc = CHUNK_COLS as i64;
	let tx_start = (lc + x0 as i64).rem_euclid(w);
	for row in rows {
		if row.collapsed {
			continue;
		}
		let Some(s) = ctx.data.sessions.get(&row.sid) else { continue };
		let row_base = row.tex_row as i64 * w;
		if ((row_base + w) * 4) as usize > buf.len() {
			continue;
		}
		let (plot_top, plot_bottom) = (row.strip, row.plot_h);
		let plot_h = plot_bottom - plot_top;
		let (lo, scale) = (row.lo, plot_h as f64 / (row.hi - row.lo));
		let ttl = row.ttl;
		// View columns inside the session.
		let x_in0 = (s.meta.start_ms / ms as f64).floor() as i64 - lc;
		let x_in1 = s.meta.end_ms.map_or(i64::MAX, |e| (e / ms as f64).floor() as i64 - lc);
		// Gaps between runs, as ranges of view columns entirely inside a gap.
		let gaps: Vec<(i64, i64)> = s
			.meta
			.gaps
			.iter()
			.map(|(g0, g1)| ((g0 / ms as f64).ceil() as i64 - lc, (g1 / ms as f64).floor() as i64 - 1 - lc))
			.filter(|(a, b)| b >= a && *b >= x0 as i64 && *a < x1 as i64)
			.collect();
		let mut gi = 0;
		let is_strip = row.strip > 0;
		let markers = markers_for(s, ttl, lc + x0 as i64, lc + x1 as i64 - 1, ms);
		// Fill-forward state: the last three non-empty columns (as view x) and the values of the last one, and the pings
		// after the last one (as view x; found at the first empty column after it).
		let (mut last_x, mut p2, mut p3) = (i64::MIN / 2, i64::MIN / 2, i64::MIN / 2);
		let mut next: Option<[i64; 2]> = None;
		// The view x of the first ping after the last one that awaits its result: the last one's bar ends there.
		let mut sent_x: Option<i64> = None;
		let (mut l_n, mut l_lost, mut l_sum, mut l_max, mut l_addr, mut l_flags) = (0u16, 0u16, 0.0f64, 0u16, ADDR_NONE, 0u8);
		{
			let back = recent_pings(s, ms, ttl, lc + x0 as i64, ctx.max_back);
			if let Some(&b0) = back.first() {
				if let Some((h, i)) = s.column(ms, ttl, b0) {
					last_x = b0 - lc;
					l_n = h.n[i];
					l_lost = h.lost[i];
					l_sum = h.sum[i];
					l_max = h.max[i];
					l_addr = h.addr[i];
					l_flags = h.flags[i];
				}
				if back.len() > 1 {
					p2 = back[1] - lc;
				}
				if back.len() > 2 {
					p3 = back[2] - lc;
				}
			}
		}
		let mut tx = tx_start;
		let (mut pal_addr, mut pal_bits) = (u16::MAX - 1, 0u16);
		let mut x = x0 as i64;
		while x < x1 as i64 {
			let ci = (lc + x).div_euclid(cc);
			let mut i = (lc + x - ci * cc) as usize;
			let i_end = (CHUNK_COLS).min(i + (x1 as i64 - x) as usize);
			let hc = s.hops(ms, ci).and_then(|h| h.get(&ttl));
			while i < i_end {
				while gi < gaps.len() && x > gaps[gi].1 {
					gi += 1;
				}
				let in_gap = gi < gaps.len() && x >= gaps[gi].0;
				let (mut n, mut lost, mut sum, mut max, mut addr, mut flags) = (0u16, 0u16, 0.0f64, 0u16, ADDR_NONE, 0u8);
				match hc {
					Some(h) if h.n[i] > 0 => {
						n = h.n[i];
						lost = h.lost[i];
						sum = h.sum[i];
						max = h.max[i];
						addr = h.addr[i];
						flags = h.flags[i];
						p3 = p2;
						p2 = last_x;
						last_x = x;
						next = None;
						sent_x = None;
						l_n = n;
						l_lost = lost;
						l_sum = sum;
						l_max = max;
						l_addr = addr;
						l_flags = flags;
					}
					_ => {
						if in_gap {
							// Nothing was monitored: do not fill forward into or across the gap.
							last_x = i64::MIN / 2;
							p2 = i64::MIN / 2;
							p3 = i64::MIN / 2;
							next = None;
							sent_x = None;
						} else if x - last_x <= ctx.max_back
							&& x < *sent_x.get_or_insert_with(|| next_sent_col(s, ttl, lc + last_x, ms).map_or(i64::MAX, |c| c - lc))
							&& interval_fill(&s.intervals, lc + last_x, lc + x, ms).unwrap_or_else(|| {
								fill_allows(
									x,
									[last_x, p2, p3],
									*next.get_or_insert_with(|| next_after(s, ms, ttl, lc + last_x, ctx.max_back).map(|n| n - lc)),
									ctx.fill_cols,
									ctx.max_back,
									ms,
								)
							}) {
							n = l_n;
							lost = l_lost;
							sum = l_sum;
							max = l_max;
							addr = l_addr;
							flags = l_flags;
						}
					}
				}
				let o = ((row_base + tx) * 4) as usize;
				tx += 1;
				if tx == w {
					tx = 0;
				}
				let mut st: u16;
				let (mut b_top, mut r_top, mut c_bottom) = (plot_bottom, plot_bottom, plot_top);
				if n == 0 {
					st = if x < x_in0 || x > x_in1 || in_gap { bars::KIND_OUTSIDE } else { bars::KIND_EMPTY };
				} else {
					let succ = n - lost.min(n);
					if succ == 0 {
						st = bars::KIND_LOST;
					} else {
						let avg = sum / succ as f64;
						let mut bar_top = ((plot_bottom as f64 - (avg - lo) * scale).round() as i32).clamp(plot_top, plot_bottom);
						if bar_top == plot_bottom && avg > lo {
							bar_top = plot_bottom - 1; // always show at least one pixel
						}
						let range_top = ((plot_bottom as f64 - (max as f64 - lo) * scale).round() as i32).clamp(plot_top, bar_top.max(plot_top));
						b_top = bar_top;
						r_top = range_top;
						// Partial loss hangs from the top of the column like a curtain whose height is the loss fraction.
						if lost > 0 {
							c_bottom = plot_top + plot_h.min(ctx.min_curtain.max((lost as f64 / n as f64 * plot_h as f64).round() as i32));
						}
						let level = if avg >= ctx.worse {
							2
						} else if avg >= ctx.bad {
							1
						} else {
							0
						};
						st = bars::KIND_DATA | (level << bars::STATE_LEVEL_SHIFT);
					}
					if is_strip && addr != ADDR_NONE {
						if addr != pal_addr {
							pal_addr = addr;
							pal_bits = (((s.address_index_at_hop(ttl, addr) % bars::ADDRESS_PALETTE.len()) + 1) as u16) << bars::STATE_STRIP_SHIFT;
						}
						st |= pal_bits;
						// Columns where several addresses answered are dithered by absolute column parity.
						if flags & FLAG_MULTI_ADDR != 0 && (i & 1) == 1 {
							st |= bars::STATE_DIM;
						}
					}
				}
				if !markers.is_empty() {
					if let Some(m) = markers.iter().find(|(c, _)| *c == lc + x) {
						st |= m.1 << bars::STATE_MARKER_SHIFT;
					}
				}
				buf[o] = b_top.max(0) as u16;
				buf[o + 1] = r_top.max(0) as u16;
				buf[o + 2] = c_bottom.max(0) as u16;
				buf[o + 3] = st;
				i += 1;
				x += 1;
			}
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn zoom_fit() {
		assert_eq!(fit_zoom(5.0), 10);
		assert_eq!(fit_zoom(1234.0), 1300);
		assert_eq!(fit_zoom(1e12), 604800000);
		assert_eq!(fit_zoom(2.5e8), 250000000);
	}

	#[test]
	fn follow_shows_the_same_view() {
		let mut a = Renderer::new("cfg:a".into(), 1);
		let mut b = Renderer::new("cfg:b".into(), 2);
		a.w = 800;
		b.w = 800;
		let now = 1_700_000_000_000.0;
		a.ms = 2000;
		a.live = false;
		a.right_col = 850_000_000;
		assert!(b.view_sync() != a.view_sync());
		b.follow(&a.view_sync(), now);
		assert!(b.view_sync() == a.view_sync());
		assert_eq!(b.visible_range(now), a.visible_range(now));
		// Live again: both follow the clock.
		a.live = true;
		b.follow(&a.view_sync(), now);
		assert_eq!(b.visible_range(now + 5000.0), a.visible_range(now + 5000.0));
		// A column selected in one is selected in the other, and unselected with it.
		a.set_focus(Some(1_699_999_990_000.0), now);
		assert!(b.view_sync() != a.view_sync());
		b.follow(&a.view_sync(), now);
		assert_eq!(b.focus_ms, Some(1_699_999_990_000.0));
		assert!(!b.live);
		a.set_focus(None, now);
		b.follow(&a.view_sync(), now);
		assert_eq!(b.focus_ms, None);
	}

	#[test]
	fn fill_rule() {
		const NB: i64 = NO_PING_BACK;
		const NN: i64 = NO_PING_NEXT;
		let none = [NN; 2];
		// At 1 s per column.  Pings every 4 columns: column 4 after the last is filled (10% slack), 5 is not.
		assert!(fill_allows(14, [10, 6, 2], none, 0, 100, 1000));
		assert!(!fill_allows(15, [10, 6, 2], none, 0, 100, 1000));
		// The interval went from 2 columns to 10 after the ping in column 10: the wait until 20 is no gap, judged from the
		// pings after it, whatever the interval is now.
		assert!(fill_allows(19, [10, 8, 6], [20, 30], 0, 100, 1000));
		assert!(!fill_allows(19, [10, 8, 6], none, 0, 100, 1000));
		// A few pings at the slower interval between faster ones (fast at 8, 9, 10; slow at 14, 18; fast again from 20):
		// every wait is no gap.
		assert!(fill_allows(13, [10, 9, 8], [14, 18], 0, 100, 1000));
		assert!(fill_allows(17, [14, 10, 9], [18, 20], 0, 100, 1000));
		assert!(fill_allows(19, [18, 14, 10], [20, 21], 0, 100, 1000));
		// The newest ping after a long wait: its bar extends by the shorter spacing, not the long wait.
		assert!(!fill_allows(43, [40, 10, 8], none, 0, 100, 1000));
		// The computer slept: a wait longer than the spacing on both sides is a gap.
		assert!(!fill_allows(20, [10, 8, 6], [40, 42], 0, 100, 1000));
		// At 100 ms per column and a 1 s interval: a cycle placed among other hosts' may come 200 ms late (2 columns).
		assert_eq!(fill_slack(10.0, 100), 2);
		let fill_cols = 9 + fill_slack(10.0, 100);
		assert!(fill_allows(11, [0, NB, NB], [12, 22], fill_cols, 100, 100));
		assert!(fill_allows(11, [0, NB, NB], [12, 22], 0, 100, 100));
		assert!(!fill_allows(12, [0, NB, NB], none, fill_cols, 100, 100));
		// No more than half the interval: at 4 columns per interval, 2.
		assert_eq!(fill_slack(4.0, 100), 2);
		assert_eq!(fill_slack(1.0, 100), 0);
	}

	#[test]
	fn fill_from_recorded_intervals() {
		// One interval plus 10%, and at least as far as a cycle can be moved (200 ms, at most half an interval).
		assert_eq!(interval_reach(1000.0, 100), 11);
		assert_eq!(interval_reach(250.0, 100), 3);
		assert_eq!(interval_reach(20_000.0, 1000), 21);
		// A ping a column: a ping a few ms late still fills the column it skipped.
		assert_eq!(interval_reach(1000.0, 1000), 1);
		assert_eq!(interval_reach(0.0, 100), 0);
		// At 100 ms per column: 250 ms from column 0, 700 ms from column 30 (time 3000), 250 ms again from column 38.
		let iv = [(0.0, 250), (3000.0, 700), (3800.0, 250)];
		// Before the change, the next ping is due within 3 columns.
		assert_eq!(interval_fill(&iv, 10, 13, 100), Some(true));
		assert_eq!(interval_fill(&iv, 10, 14, 100), Some(false));
		// A wait that began before the change to 700 ms is judged by it: no gap, whatever the pings around it.
		assert_eq!(interval_fill(&iv, 29, 37, 100), Some(true));
		assert_eq!(interval_fill(&iv, 30, 38, 100), Some(true));
		// Back at 250 ms, a wait from a ping after the change is short again.
		assert_eq!(interval_fill(&iv, 39, 42, 100), Some(true));
		assert_eq!(interval_fill(&iv, 39, 43, 100), Some(false));
		// A change within the column of x counts already: the ping due may come in that column.
		assert_eq!(interval_fill(&iv, 27, 30, 100), Some(true));
		assert_eq!(interval_fill(&iv, 26, 30, 100), Some(true));
		// Before the first record: judged from the pings instead.
		assert_eq!(interval_fill(&[(5000.0, 1000)], 10, 12, 100), None);
	}
}
