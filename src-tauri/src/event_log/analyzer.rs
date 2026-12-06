//! Turns one host's ping results into the significant events of the event log: outages, packet loss and latency episodes
//! with hysteresis, route changes, and an hourly summary.  Pure logic, fed in send-time order, so it can be tested with
//! synthetic results.  See README.txt (next to this file) for what each event means.

use crate::clock::local;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::IpAddr;

/// A packet loss level.  It is entered when at least `percent` of the pings in its window were lost (and at least
/// [`LOSS_MIN_LOST`] of them), and left when the loss in that window falls below half of `percent` (hysteresis).  The window
/// is the last `pings` pings, but always at least `min_ms` long: long enough to measure the level reliably, so lower
/// levels are judged over longer windows.
struct LossLevel {
	percent: f64,
	pings: usize,
	min_ms: i64,
}

const LOSS_LEVELS: [LossLevel; 3] = [
	LossLevel { percent: 1.0, pings: 500, min_ms: 60_000 },
	LossLevel { percent: 10.0, pings: 50, min_ms: 20_000 },
	LossLevel { percent: 30.0, pings: 20, min_ms: 10_000 },
];
/// No loss window reaches further back than this, however slowly pings are sent.
const LOSS_WINDOW_MAX_MS: i64 = 15 * 60_000;
/// A loss level is entered only with at least this many pings lost, and this many pings in the window.
const LOSS_MIN_LOST: u32 = 3;
const LOSS_MIN_SENT: u32 = 10;
/// Where on the route loss starts is only told when the destination lost at least this many pings.
const LOCATE_MIN_LOST: u32 = 5;
/// A loss episode ends once every level has been left and no ping has been lost for this long.
const LOSS_END_QUIET_MS: i64 = 60_000;
/// An outage: at least this many pings in a row lost, spanning at least this long.
const OUTAGE_MIN_PINGS: u32 = 3;
const OUTAGE_MIN_MS: i64 = 5_000;

/// Latency levels: how far the median round trip time of the last [`LATENCY_WINDOW_MS`] is above the baseline.  Entered at
/// the value (and at least half the baseline again), left below half of it (hysteresis).
const LATENCY_LEVELS_MS: [i64; 3] = [50, 200, 1000];
/// The latency window: the replies of the last 10 seconds, or the last 5 replies if there were fewer.
const LATENCY_WINDOW_MS: i64 = 10_000;
const LATENCY_MIN_REPLIES: usize = 5;
const LATENCY_MAX_REPLIES: usize = 200;
/// Replies older than this never count towards the current latency.
const LATENCY_STALE_MS: i64 = 5 * 60_000;
/// A latency episode ends after this long below every level.
const LATENCY_END_QUIET_MS: i64 = 120_000;
/// The baseline is the lowest one-minute latency (the lowest latency window median of each minute) of the last 2 hours.
const BASELINE_MINUTES: i64 = 120;

/// Loss and latency are judged at most once per second of results.
const EVAL_INTERVAL_MS: i64 = 1000;
/// A traced route is logged this long after the destination is found (the route discovery time of MonitoringSession).
const PATH_DELAY_MS: i64 = 30_000;
/// At most this many ROUTE lines per host per hour; the rest are only counted in STATS.
const MAX_ROUTE_LINES_PER_HOUR: u32 = 10;
/// Route changes within this long of the first are one change (one ROUTE line).
const ROUTE_SETTLE_MS: i64 = 10_000;

/// The longest the loss windows reach (in pings, and in time) besides [`LOSS_WINDOW_MAX_MS`].
const RING_PINGS: usize = 500;
const RING_MIN_MS: i64 = 60_000;

/// What the analyzer is fed, in send-time order.  Times are Unix milliseconds.
#[derive(Clone, Debug)]
pub enum Item {
	/// A ping result.  `rtt` is None if the ping was lost.  `ttl` is 0 when pinging directly.  `dest` is true for a ping
	/// to the destination (always, when pinging directly), and `dest_ttl` is the destination's hop number when tracing (0 if
	/// not known yet).
	Sample { time: i64, ttl: u8, dest: bool, dest_ttl: u8, rtt: Option<u16>, addr: Option<IpAddr> },
	/// A hop of the route answers from a new address.
	HopChanged { time: i64, ttl: u8, addr: Option<IpAddr> },
	/// The destination is now this many hops away.
	HopCount { time: i64, hops: u8, previous: u8 },
	/// The host name now resolves to a different address, which is pinged from now on.
	Target { time: i64, ip: IpAddr },
}

impl Item {
	pub fn time(&self) -> i64 {
		match self {
			Item::Sample { time, .. } | Item::HopChanged { time, .. } | Item::HopCount { time, .. } | Item::Target { time, .. } => *time,
		}
	}
}

/// One line of the event log.
#[derive(Clone, Debug)]
pub struct Line {
	pub time: i64,
	/// The host, or "-" for the whole configuration.
	pub host: String,
	pub kind: &'static str,
	pub fields: String,
}

impl Line {
	pub fn to_text(&self) -> String {
		let mut s = format!("{} {} {}", fmt_datetime(self.time), self.host, self.kind);
		if !self.fields.is_empty() {
			s.push(' ');
			s.push_str(&self.fields);
		}
		s
	}
}

/// Counts of pings and a histogram of their round trip times (exact: one entry per distinct millisecond value).
#[derive(Default, Clone)]
struct Tally {
	sent: u32,
	lost: u32,
	rtts: BTreeMap<u16, u32>,
	max: u16,
}

impl Tally {
	fn add(&mut self, rtt: Option<u16>) {
		self.sent += 1;
		match rtt {
			Some(r) => {
				*self.rtts.entry(r).or_default() += 1;
				self.max = self.max.max(r);
			}
			None => self.lost += 1,
		}
	}

	fn merge(&mut self, other: Tally) {
		self.sent += other.sent;
		self.lost += other.lost;
		for (r, n) in other.rtts {
			*self.rtts.entry(r).or_default() += n;
		}
		self.max = self.max.max(other.max);
	}

	fn replies(&self) -> u32 {
		self.sent - self.lost
	}

	fn loss_percent(&self) -> f64 {
		percent(self.lost, self.sent)
	}

	/// The round trip time at percentile `p` (0 to 1) of the replies, by the nearest-rank method.
	fn percentile(&self, p: f64) -> Option<u16> {
		let n = self.replies();
		if n == 0 {
			return None;
		}
		let rank = ((p * n as f64).ceil() as u32).clamp(1, n);
		let mut seen = 0;
		for (&r, &c) in &self.rtts {
			seen += c;
			if seen >= rank {
				return Some(r);
			}
		}
		None
	}
}

fn percent(part: u32, whole: u32) -> f64 {
	if whole == 0 { 0.0 } else { 100.0 * part as f64 / whole as f64 }
}

/// The recent results of the destination, or of one hop of a traced route.
#[derive(Default)]
struct Series {
	/// Send time and round trip time (None: lost) of each ping, for the loss windows and loss episodes.
	ring: VecDeque<(i64, Option<u16>)>,
	/// Send time and round trip time of recent replies, for the latency window.
	recent: VecDeque<(i64, u16)>,
	/// The lowest latency window median of each minute (minute number, median), for the baseline.
	bins: VecDeque<(i64, u16)>,
	/// The latency window's median at the last evaluation.
	med: Option<u16>,
	replied: bool,
	last_addr: Option<IpAddr>,
	/// The address before `last_addr`.
	prev_addr: Option<IpAddr>,
	/// Addresses seen this hour, for the PATH line.
	hour_addrs: BTreeSet<IpAddr>,
	/// Counts since the current loss episode began, to find where on the route its loss starts.
	ep_sent: u32,
	ep_lost: u32,
	/// Counts while there is no loss episode (halved now and then, so recent ones count most): the loss that is normal here,
	/// such as a router that answers only some of the pings sent to it.
	norm_sent: u32,
	norm_lost: u32,
}

impl Series {
	/// Adds a result.  `normal`: no loss episode is open.
	fn add(&mut self, time: i64, rtt: Option<u16>, addr: Option<IpAddr>, normal: bool) {
		let lost = rtt.is_none();
		if normal {
			self.norm_sent += 1;
			if lost {
				self.norm_lost += 1;
			}
			if self.norm_sent >= 4000 {
				self.norm_sent /= 2;
				self.norm_lost /= 2;
			}
		}
		self.ring.push_back((time, rtt));
		while let Some(&(t0, _)) = self.ring.front() {
			let age = time - t0;
			if age > LOSS_WINDOW_MAX_MS || (self.ring.len() > RING_PINGS && age > RING_MIN_MS) {
				self.ring.pop_front();
			} else {
				break;
			}
		}
		self.ep_sent += 1;
		if lost {
			self.ep_lost += 1;
		}
		if let Some(r) = rtt {
			self.replied = true;
			self.recent.push_back((time, r));
			while self.recent.len() > LATENCY_MAX_REPLIES
				|| (self.recent.len() > LATENCY_MIN_REPLIES && self.recent.front().is_some_and(|&(t0, _)| time - t0 > LATENCY_WINDOW_MS))
			{
				self.recent.pop_front();
			}
		}
		if let Some(a) = addr {
			if self.last_addr != Some(a) {
				self.prev_addr = self.last_addr;
				self.last_addr = Some(a);
			}
			self.hour_addrs.insert(a);
		}
	}

	/// Lost and sent pings of the window of the last `pings` pings, made at least `min_ms` long, and the send time of the
	/// oldest ping in it.
	fn window(&self, pings: usize, min_ms: i64) -> (u32, u32, i64) {
		let Some(&(last, _)) = self.ring.back() else { return (0, 0, 0) };
		let (mut lost, mut sent, mut from) = (0u32, 0u32, last);
		for &(t, r) in self.ring.iter().rev() {
			if sent as usize >= pings && last - from >= min_ms {
				break;
			}
			sent += 1;
			if r.is_none() {
				lost += 1;
			}
			from = t;
		}
		(lost, sent, from)
	}

	/// Lost and sent pings sent at or after `from`.
	fn loss_since(&self, from: i64) -> (u32, u32) {
		let mut lost = 0;
		let mut sent = 0;
		for &(_, r) in self.ring.iter().rev().take_while(|&&(t, _)| t >= from) {
			sent += 1;
			if r.is_none() {
				lost += 1;
			}
		}
		(lost, sent)
	}

	/// The pings sent at or after `from`, with their round trip times.
	fn tally_since(&self, from: i64) -> Tally {
		let mut tally = Tally::default();
		for &(_, r) in self.ring.iter().filter(|&&(t, _)| t >= from) {
			tally.add(r);
		}
		tally
	}

	fn normal_loss(&self) -> f64 {
		percent(self.norm_lost, self.norm_sent)
	}

	/// The share of pings to this hop that normally go unanswered beyond what the destination loses: the router
	/// declining to answer some of them.
	fn rate_limiting(&self, dest_normal_loss: f64) -> f64 {
		(self.normal_loss() - dest_normal_loss).max(0.0)
	}

	fn first_lost_since(&self, from: i64) -> Option<i64> {
		self.ring.iter().find(|&&(t, r)| r.is_none() && t >= from).map(|&(t, _)| t)
	}

	fn last_lost(&self) -> Option<i64> {
		self.ring.iter().rev().find(|&&(_, r)| r.is_none()).map(|&(t, _)| t)
	}

	/// Computes the latency window's median and records it for the baseline.
	fn update_latency(&mut self, now: i64) {
		while self.recent.front().is_some_and(|&(t0, _)| now - t0 > LATENCY_STALE_MS) {
			self.recent.pop_front();
		}
		let in_window = self.recent.iter().rev().take_while(|&&(t0, _)| now - t0 <= LATENCY_WINDOW_MS).count();
		let n = in_window.max(LATENCY_MIN_REPLIES).min(self.recent.len());
		if n < LATENCY_MIN_REPLIES {
			self.med = None;
			return;
		}
		let mut v: Vec<u16> = self.recent.iter().rev().take(n).map(|x| x.1).collect();
		v.sort_unstable();
		let med = v[(v.len() - 1) / 2];
		self.med = Some(med);
		let minute = now.div_euclid(60_000);
		match self.bins.back_mut() {
			Some(b) if b.0 == minute => b.1 = b.1.min(med),
			_ => self.bins.push_back((minute, med)),
		}
		while self.bins.front().is_some_and(|b| b.0 <= minute - BASELINE_MINUTES) {
			self.bins.pop_front();
		}
	}

	fn baseline(&self) -> Option<u16> {
		self.bins.iter().map(|b| b.1).min()
	}

	/// How far the current latency is above the baseline, in milliseconds.
	fn added(&self) -> Option<i64> {
		Some(self.med? as i64 - self.baseline()? as i64)
	}

	fn first_reply_at_least(&self, rtt: i64) -> Option<i64> {
		self.recent.iter().find(|&&(_, r)| r as i64 >= rtt).map(|&(t, _)| t)
	}

	fn reset_latency(&mut self) {
		self.recent.clear();
		self.bins.clear();
		self.med = None;
	}
}

/// Pings lost in a row.
struct Run {
	start: i64,
	count: u32,
	/// True once the run qualified as an outage (and OUTAGE was logged).
	outage: bool,
}

struct LossEpisode {
	/// Send time of the first and the most recent lost ping.
	start: i64,
	last_lost: i64,
	/// Pings from the start to the most recent loss.
	stats: Tally,
	/// Pings after the most recent loss (added to `stats` when another is lost).
	tail: Tally,
	/// The highest level logged, or covered by an OUTAGE line.
	logged_level: usize,
	logged_any: bool,
	outages: u32,
	outage_lost: u32,
	/// The worst loss of the shortest window.
	peak: f64,
	/// The latency baseline when the episode began.
	base: Option<u16>,
}

struct LatencyEpisode {
	start: i64,
	/// The last time the latency was at a level.
	last_high: i64,
	base: u16,
	stats: Tally,
	tail: Tally,
	logged_level: usize,
	peak_med: u16,
	/// Where the latency rise started, at the highest level logged.
	from_hop: String,
}

/// A route change being collected (see [`ROUTE_SETTLE_MS`]).
struct RouteChange {
	first: i64,
	/// The destination's new and previous hop number, if it changed.
	hops: Option<(u8, u8)>,
	/// Hops answering from a new address, and the address.
	changed: BTreeMap<u8, Option<IpAddr>>,
	/// The destination's latency baseline was restarted for this change.
	dest_reset: bool,
}

#[derive(Default)]
struct HourStats {
	tally: Tally,
	outage_ms: i64,
	route_changes: u32,
}

/// Follows one host: the destination's results drive the events, and in a traced route the hops' results locate where a
/// problem starts.
pub struct HostAnalyzer {
	host: String,
	trace: bool,
	target: Option<IpAddr>,
	pending: Vec<Item>,
	dest: Series,
	hops: BTreeMap<u8, Series>,
	dest_ttl: u8,
	last_eval: i64,
	last_time: i64,
	period_start: i64,
	next_boundary: i64,
	hour: HourStats,
	loss_level: usize,
	run: Option<Run>,
	loss_ep: Option<LossEpisode>,
	/// A loss level was reached while pings were being lost in a row; it is logged when the run ends, unless the run
	/// becomes an outage (whose lines say it all).
	pending_escalation: bool,
	latency_level: usize,
	latency_ep: Option<LatencyEpisode>,
	path_due: Option<i64>,
	last_path: String,
	route_change: Option<RouteChange>,
	route_lines: u32,
	out: Vec<Line>,
}

impl HostAnalyzer {
	/// `host` is the name for the host column (no spaces), `start` the time monitoring starts.
	pub fn new(host: &str, trace: bool, target: Option<IpAddr>, start: i64) -> HostAnalyzer {
		HostAnalyzer {
			host: host.to_string(),
			trace,
			target,
			pending: Vec::new(),
			dest: Series::default(),
			hops: BTreeMap::new(),
			dest_ttl: 0,
			last_eval: i64::MIN,
			last_time: start,
			period_start: start,
			next_boundary: local::next_hour_unix_ms(start),
			hour: HourStats::default(),
			loss_level: 0,
			run: None,
			loss_ep: None,
			pending_escalation: false,
			latency_level: 0,
			latency_ep: None,
			path_due: None,
			last_path: String::new(),
			route_change: None,
			route_lines: 0,
			out: Vec::new(),
		}
	}

	pub fn push(&mut self, items: impl IntoIterator<Item = Item>) {
		self.pending.extend(items);
	}

	/// Processes the results sent up to `cutoff` (whose results are all in), and the hours that ended by then.  Returns the
	/// lines that produced.
	pub fn advance(&mut self, cutoff: i64) -> Vec<Line> {
		// Results arrive in completion order: a lost ping completes at its timeout, after newer replies.
		self.pending.sort_by_key(Item::time);
		let n = self.pending.partition_point(|i| i.time() <= cutoff);
		let items: Vec<Item> = self.pending.drain(..n).collect();
		for item in items {
			while item.time() >= self.next_boundary {
				self.hour_boundary(self.next_boundary);
			}
			self.process(item);
		}
		while cutoff >= self.next_boundary {
			self.hour_boundary(self.next_boundary);
		}
		std::mem::take(&mut self.out)
	}

	/// Processes every result, then closes what is open (as monitoring of the host ends at `time`): an outage, episodes, and
	/// the partial hour.
	pub fn finish(&mut self, time: i64, reason: &str) -> Vec<Line> {
		let mut lines = self.advance(time);
		let rest = std::mem::take(&mut self.pending);
		for item in rest {
			self.process(item);
		}
		let end = self.last_time.max(self.period_start);
		self.flush_route_change(end);
		if let Some(run) = self.run.take() {
			if run.outage {
				self.end_outage(&run, end, Some(reason));
			}
		}
		self.end_loss(end, Some(reason));
		self.end_latency(end, Some(reason));
		self.emit_stats(time.max(self.period_start));
		lines.append(&mut self.out);
		lines
	}

	fn emit(&mut self, time: i64, kind: &'static str, fields: String) {
		self.out.push(Line { time, host: self.host.clone(), kind, fields });
	}

	fn process(&mut self, item: Item) {
		if self.route_change.as_ref().is_some_and(|rc| item.time() - rc.first >= ROUTE_SETTLE_MS) {
			self.flush_route_change(item.time());
		}
		match item {
			Item::Sample { time, ttl, dest, dest_ttl, rtt, addr } => self.on_sample(time, ttl, dest, dest_ttl, rtt, addr),
			Item::HopChanged { time, ttl, addr } => self.on_hop_changed(time, ttl, addr),
			Item::HopCount { time, hops, previous } => {
				self.dest_ttl = hops;
				if previous > 0 {
					let rc = self.route_change(time);
					rc.hops = Some((hops, rc.hops.map_or(previous, |h| h.1)));
					self.reroute_destination(time);
				}
			}
			Item::Target { time, ip } => {
				let was = self.target.replace(ip);
				if was == Some(ip) {
					return;
				}
				let was = was.map(|w| w.to_string()).unwrap_or_else(|| "?".into());
				self.emit(time, "TARGET", format!("ip={ip} was={was}"));
				// A different server: its latency is not comparable with the old one's.
				self.end_latency(time, Some("target-change"));
				self.latency_level = 0;
				self.dest.reset_latency();
				self.hops.clear();
				if self.trace {
					self.path_due = Some(time + PATH_DELAY_MS);
				}
			}
		}
	}

	fn on_sample(&mut self, time: i64, ttl: u8, dest: bool, dest_ttl: u8, rtt: Option<u16>, addr: Option<IpAddr>) {
		if self.trace && dest_ttl > 0 && dest_ttl != self.dest_ttl {
			if self.dest_ttl == 0 && self.last_path.is_empty() && self.path_due.is_none() {
				self.path_due = Some(time + PATH_DELAY_MS);
			}
			self.dest_ttl = dest_ttl;
		}
		let normal = self.loss_ep.is_none();
		if !dest {
			self.hops.entry(ttl).or_default().add(time, rtt, addr, normal);
			return;
		}
		self.last_time = self.last_time.max(time);
		self.dest.add(time, rtt, addr, normal);
		self.hour.tally.add(rtt);
		if let Some(ep) = &mut self.loss_ep {
			if rtt.is_none() {
				let tail = std::mem::take(&mut ep.tail);
				ep.stats.merge(tail);
				ep.stats.add(None);
				ep.last_lost = time;
			} else {
				ep.tail.add(rtt);
			}
		}
		if let Some(ep) = &mut self.latency_ep {
			ep.tail.add(rtt);
		}

		match rtt {
			None => {
				let run = self.run.get_or_insert(Run { start: time, count: 0, outage: false });
				run.count += 1;
				let became_outage = !run.outage && run.count >= OUTAGE_MIN_PINGS && time - run.start >= OUTAGE_MIN_MS;
				let start = run.start;
				if became_outage {
					run.outage = true;
					if self.loss_ep.is_none() {
						self.open_loss_episode(start, time);
					}
					if let Some(ep) = &mut self.loss_ep {
						ep.outages += 1;
						ep.logged_level = ep.logged_level.max(self.loss_level);
					}
					self.pending_escalation = false;
					self.emit(time, "OUTAGE", format!("start={}", fmt_clock(start, time)));
				}
			}
			Some(_) => {
				if let Some(run) = self.run.take() {
					if run.outage {
						self.end_outage(&run, time, None);
					} else if std::mem::take(&mut self.pending_escalation) {
						if self.loss_ep.as_ref().is_some_and(|ep| self.loss_level > ep.logged_level) {
							self.log_loss_level(time);
						}
					}
				}
			}
		}

		if self.last_eval == i64::MIN || time - self.last_eval >= EVAL_INTERVAL_MS {
			self.last_eval = time;
			self.evaluate(time);
		}
		if self.path_due.is_some_and(|due| time >= due) {
			self.path_due = None;
			self.log_path(time);
		}
	}

	/// Ends an outage at `time` (the first reply, or the end of monitoring).
	fn end_outage(&mut self, run: &Run, time: i64, ended_by: Option<&str>) {
		self.hour.outage_ms += time - run.start.max(self.period_start);
		if let Some(ep) = &mut self.loss_ep {
			ep.outage_lost += run.count;
			// The loss levels the outage reached are covered by its lines.
			ep.logged_level = ep.logged_level.max(self.loss_level);
		}
		self.pending_escalation = false;
		self.emit(
			time,
			"OUTAGE_END",
			format!("start={} duration={} lost={}{}", fmt_clock(run.start, time), fmt_dur(time - run.start), run.count, ended_by_field(ended_by)),
		);
	}

	fn on_hop_changed(&mut self, time: i64, ttl: u8, addr: Option<IpAddr>) {
		let series = if ttl == self.dest_ttl && self.dest_ttl > 0 { Some(&self.dest) } else { self.hops.get(&ttl) };
		let was = series.and_then(|s| if s.last_addr == addr { s.prev_addr } else { s.last_addr });
		if was.is_some() && was == addr {
			return;
		}
		// A different router: its latency is not comparable with the old one's.
		if let Some(h) = self.hops.get_mut(&ttl) {
			h.reset_latency();
		}
		let rc = self.route_change(time);
		rc.changed.insert(ttl, addr);
		if rc.changed.len() >= 2 {
			self.reroute_destination(time);
		}
	}

	fn route_change(&mut self, time: i64) -> &mut RouteChange {
		self.route_change.get_or_insert_with(|| RouteChange { first: time, hops: None, changed: BTreeMap::new(), dest_reset: false })
	}

	/// The destination is reached by a different route (its hop count changed, or several hops did): its latency is
	/// measured from a new baseline, as LATENCY is about queues, not the length of the route (ROUTE lines tell of that).
	fn reroute_destination(&mut self, time: i64) {
		let Some(rc) = &mut self.route_change else { return };
		if std::mem::replace(&mut rc.dest_reset, true) {
			return;
		}
		self.end_latency(time, Some("route-change"));
		self.latency_level = 0;
		self.dest.reset_latency();
	}

	/// Logs the route change collected, as one ROUTE line.
	fn flush_route_change(&mut self, time: i64) {
		let Some(rc) = self.route_change.take() else { return };
		let mut fields = Vec::new();
		if let Some((hops, was)) = rc.hops.filter(|h| h.0 != h.1) {
			fields.push(format!("hops={hops} was={was}"));
		}
		for (ttl, addr) in rc.changed {
			fields.push(format!("{ttl}={}", addr.map(|a| a.to_string()).unwrap_or_else(|| "*".into())));
		}
		if fields.is_empty() {
			return;
		}
		self.hour.route_changes += 1;
		self.route_line(time, fields.join(" "));
	}

	fn route_line(&mut self, time: i64, mut fields: String) {
		if self.route_lines >= MAX_ROUTE_LINES_PER_HOUR {
			return;
		}
		self.route_lines += 1;
		if self.route_lines == MAX_ROUTE_LINES_PER_HOUR {
			fields.push_str(" more=counted-in-STATS");
		}
		self.emit(time, "ROUTE", fields);
	}

	fn evaluate(&mut self, time: i64) {
		self.dest.update_latency(time);
		for hop in self.hops.values_mut() {
			hop.update_latency(time);
		}
		self.evaluate_loss(time);
		self.evaluate_latency(time);
	}

	fn loss_windows(&self) -> [(u32, u32, i64); 3] {
		[0, 1, 2].map(|i| self.dest.window(LOSS_LEVELS[i].pings, LOSS_LEVELS[i].min_ms))
	}

	fn evaluate_loss(&mut self, time: i64) {
		let w = self.loss_windows();
		let last = self.dest.ring.back().map_or(time, |b| b.0);
		let pct = |i: usize| percent(w[i].0, w[i].1);
		// A level is judged only over a full window (as many pings, or as long, as it is defined to be), never over
		// the first few seconds of monitoring.
		let full = |i: usize| last - w[i].2 >= LOSS_LEVELS[i].min_ms;
		let enters = |i: usize| full(i) && w[i].1 >= LOSS_MIN_SENT && w[i].0 >= LOSS_MIN_LOST && pct(i) >= LOSS_LEVELS[i].percent;
		let stays = |i: usize| w[i].1 > 0 && pct(i) >= LOSS_LEVELS[i].percent / 2.0;
		let mut level = self.loss_level;
		if let Some(l) = (level + 1..=LOSS_LEVELS.len()).rev().find(|&l| enters(l - 1)) {
			level = l;
		} else if level > 0 && !stays(level - 1) {
			level = (1..level).rev().find(|&l| stays(l - 1)).unwrap_or(0);
		}
		self.loss_level = level;

		if level > 0 && self.loss_ep.is_none() {
			let from = w[level - 1].2;
			let start = self.dest.first_lost_since(from).unwrap_or(time);
			self.open_loss_episode(start, self.dest.last_lost().unwrap_or(time));
		}
		let short = pct(LOSS_LEVELS.len() - 1);
		let (logged_level, last_lost) = match &mut self.loss_ep {
			Some(ep) => {
				ep.peak = ep.peak.max(short);
				(ep.logged_level, ep.last_lost)
			}
			None => return,
		};
		if level > logged_level {
			match &self.run {
				Some(run) if run.outage => {
					if let Some(ep) = &mut self.loss_ep {
						ep.logged_level = level;
					}
				}
				Some(_) => self.pending_escalation = true,
				None => self.log_loss_level(time),
			}
		} else if level == 0 && self.run.is_none() && time - last_lost >= LOSS_END_QUIET_MS {
			self.end_loss(time, None);
		}
	}

	fn open_loss_episode(&mut self, start: i64, last_lost: i64) {
		// The episode is found some time in: its statistics begin with the results since it started.
		let stats = self.dest.tally_since(start);
		for s in self.hops.values_mut().chain(std::iter::once(&mut self.dest)) {
			(s.ep_lost, s.ep_sent) = s.loss_since(start);
		}
		self.loss_ep = Some(LossEpisode {
			start,
			last_lost,
			stats,
			tail: Tally::default(),
			logged_level: 0,
			logged_any: false,
			outages: 0,
			outage_lost: 0,
			peak: 0.0,
			base: self.dest.baseline(),
		});
	}

	fn log_loss_level(&mut self, time: i64) {
		let level = self.loss_level;
		if level == 0 {
			return;
		}
		let l = &LOSS_LEVELS[level - 1];
		let (lost, sent, from) = self.dest.window(l.pings, l.min_ms);
		let pct = percent(lost, sent);
		// The window's length, counting the interval after its last ping.
		let span = if sent > 1 { (self.dest.ring.back().map_or(time, |b| b.0) - from) * sent as i64 / (sent as i64 - 1) } else { 0 };
		let dest_normal = self.dest.normal_loss();
		let hop = self.first_affected_hop(lost >= LOCATE_MIN_LOST, |h| {
			let (lost, sent) = h.loss_since(from);
			(sent > 0).then(|| shows_loss(lost, sent, h.rate_limiting(dest_normal), pct))
		});
		let fields = format!(
			"level={}% loss={} lost={lost}/{sent} window={}{}{hop}",
			l.percent,
			fmt_pct(pct),
			fmt_dur(span),
			med_base(self.dest.med, self.dest.baseline())
		);
		if let Some(ep) = &mut self.loss_ep {
			ep.logged_level = level;
			ep.logged_any = true;
		}
		self.emit(time, "LOSS", fields);
	}

	fn end_loss(&mut self, time: i64, ended_by: Option<&str>) {
		let Some(ep) = self.loss_ep.take() else { return };
		self.pending_escalation = false;
		self.loss_level = 0;
		// An episode that was only outages has been described by its OUTAGE lines.
		if !ep.logged_any && ep.stats.lost.saturating_sub(ep.outage_lost) < LOSS_MIN_LOST {
			return;
		}
		let dest_pct = percent(self.dest.ep_lost, self.dest.ep_sent);
		let dest_normal = self.dest.normal_loss();
		let hop = self.first_affected_hop(self.dest.ep_lost >= LOCATE_MIN_LOST, |h| {
			(h.ep_sent > 0).then(|| shows_loss(h.ep_lost, h.ep_sent, h.rate_limiting(dest_normal), dest_pct))
		});
		let outages = if ep.outages > 0 { format!(" outages={}", ep.outages) } else { String::new() };
		let fields = format!(
			"start={} duration={} sent={} lost={} loss={} peak={}{outages}{}{hop}{}",
			fmt_clock(ep.start, time),
			fmt_dur(ep.last_lost - ep.start),
			ep.stats.sent,
			ep.stats.lost,
			fmt_pct(ep.stats.loss_percent()),
			fmt_pct(ep.peak.max(ep.stats.loss_percent())),
			med_base(ep.stats.percentile(0.5), ep.base),
			ended_by_field(ended_by)
		);
		self.emit(time, "LOSS_END", fields);
	}

	fn evaluate_latency(&mut self, time: i64) {
		let (Some(med), Some(base)) = (self.dest.med, self.dest.baseline()) else { return };
		let added = med as i64 - base as i64;
		let enters = |i: usize| added >= LATENCY_LEVELS_MS[i] && added * 2 >= base as i64;
		let stays = |i: usize| added * 2 >= LATENCY_LEVELS_MS[i] && added * 4 >= base as i64;
		let mut level = self.latency_level;
		if let Some(l) = (level + 1..=LATENCY_LEVELS_MS.len()).rev().find(|&l| enters(l - 1)) {
			level = l;
		} else if level > 0 && !stays(level - 1) {
			level = (1..level).rev().find(|&l| stays(l - 1)).unwrap_or(0);
		}
		self.latency_level = level;

		if level > 0 {
			if self.latency_ep.is_none() {
				let start = self.dest.first_reply_at_least(base as i64 + LATENCY_LEVELS_MS[0]).unwrap_or(time);
				// The episode is found a few seconds in: its statistics begin with the results since it started.
				let mut stats = Tally::default();
				for &(_, r) in self.dest.recent.iter().filter(|&&(t, _)| t >= start) {
					stats.add(Some(r));
				}
				let (lost, _) = self.dest.loss_since(start);
				stats.sent += lost;
				stats.lost += lost;
				self.latency_ep = Some(LatencyEpisode {
					start,
					last_high: time,
					base,
					stats,
					tail: Tally::default(),
					logged_level: 0,
					peak_med: med,
					from_hop: String::new(),
				});
			}
			let ep = self.latency_ep.as_mut().unwrap();
			let tail = std::mem::take(&mut ep.tail);
			ep.stats.merge(tail);
			ep.last_high = time;
			ep.peak_med = ep.peak_med.max(med);
			if level > ep.logged_level {
				let hop = self.first_affected_hop(added > 0, |h| h.added().map(|a| a * 2 >= added));
				let (lost, sent, _) = self.dest.window(LOSS_LEVELS[0].pings, LOSS_LEVELS[0].min_ms);
				let fields = format!(
					"level=+{}ms med={med}ms base={base}ms loss={}{hop}",
					LATENCY_LEVELS_MS[level - 1],
					fmt_pct(percent(lost, sent))
				);
				let ep = self.latency_ep.as_mut().unwrap();
				ep.logged_level = level;
				ep.from_hop = hop;
				self.emit(time, "LATENCY", fields);
			}
		} else if self.latency_ep.as_ref().is_some_and(|ep| time - ep.last_high >= LATENCY_END_QUIET_MS) {
			self.end_latency(time, None);
		}
	}

	fn end_latency(&mut self, time: i64, ended_by: Option<&str>) {
		let Some(ep) = self.latency_ep.take() else { return };
		self.latency_level = 0;
		let med = ep.stats.percentile(0.5).map(|m| format!(" med={m}ms")).unwrap_or_default();
		let max = if ep.stats.max > 0 { format!(" max={}ms", ep.stats.max) } else { String::new() };
		let fields = format!(
			"start={} duration={}{med} base={}ms peak={}ms{max} loss={}{}{}",
			fmt_clock(ep.start, time),
			fmt_dur(ep.last_high - ep.start),
			ep.base,
			ep.peak_med,
			fmt_pct(ep.stats.loss_percent()),
			ep.from_hop,
			ended_by_field(ended_by)
		);
		self.emit(time, "LATENCY_END", fields);
	}

	/// In a traced route, where a problem the destination shows starts: the first hop from which every hop that answers,
	/// up to the destination, `shows` it too (None: no data, skipped).  Hops that never answer are skipped.  Returns
	/// " from_hop=N hop_addr=A", or "" if not traced or not `locatable`.
	fn first_affected_hop(&self, locatable: bool, shows: impl Fn(&Series) -> Option<bool>) -> String {
		if !self.trace || self.dest_ttl == 0 || !locatable {
			return String::new();
		}
		let mut first = (self.dest_ttl, self.dest.last_addr);
		for (&ttl, hop) in self.hops.range(1..self.dest_ttl).rev() {
			if !hop.replied {
				continue;
			}
			match shows(hop) {
				None => continue,
				Some(true) => first = (ttl, hop.last_addr),
				Some(false) => break,
			}
		}
		match first.1 {
			Some(a) => format!(" from_hop={} hop_addr={a}", first.0),
			None => format!(" from_hop={}", first.0),
		}
	}

	fn hour_boundary(&mut self, boundary: i64) {
		self.flush_route_change(boundary);
		if let Some(run) = &self.run {
			if run.outage {
				self.hour.outage_ms += boundary - run.start.max(self.period_start);
			}
		}
		self.emit_stats(boundary);
		self.hour = HourStats::default();
		self.period_start = boundary;
		self.next_boundary = local::next_hour_unix_ms(boundary);
		self.route_lines = 0;
		if self.trace && !self.last_path.is_empty() {
			self.log_path(boundary);
		}
		for s in self.hops.values_mut().chain(std::iter::once(&mut self.dest)) {
			s.hour_addrs.clear();
		}
	}

	/// The STATS line for the hour (or part of an hour) ending at `time`.
	fn emit_stats(&mut self, time: i64) {
		let t = &self.hour.tally;
		if t.sent == 0 {
			return;
		}
		let mut fields = format!(
			"period={} sent={} lost={} loss={}",
			fmt_dur(time - self.period_start),
			t.sent,
			t.lost,
			fmt_pct(t.loss_percent())
		);
		if let (Some(p1), Some(med), Some(p99)) = (t.percentile(0.01), t.percentile(0.5), t.percentile(0.99)) {
			fields.push_str(&format!(" p1={p1}ms med={med}ms p99={p99}ms max={}ms", t.max));
		}
		if self.hour.outage_ms > 0 {
			fields.push_str(&format!(" outage={}", fmt_dur(self.hour.outage_ms)));
		}
		if self.hour.route_changes > 0 {
			fields.push_str(&format!(" route_changes={}", self.hour.route_changes));
		}
		self.emit(time, "STATS", fields);
	}

	/// Logs the route (the addresses each hop answered from this hour) if it differs from the one logged last.
	fn log_path(&mut self, time: i64) {
		if !self.trace || self.dest_ttl == 0 {
			return;
		}
		let mut path = String::new();
		for ttl in 1..=self.dest_ttl {
			let series = if ttl == self.dest_ttl { Some(&self.dest) } else { self.hops.get(&ttl) };
			let addrs: Vec<String> = series.map(|s| s.hour_addrs.iter().map(|a| a.to_string()).collect()).unwrap_or_default();
			path.push_str(&format!(" {ttl}={}", if addrs.is_empty() { "*".to_string() } else { addrs.join("|") }));
		}
		if path != self.last_path {
			self.emit(time, "PATH", format!("hops={}{path}", self.dest_ttl));
			self.last_path = path;
		}
	}
}

/// True if a hop with `lost` of `sent` pings lost shows the loss the destination has (`dest_pct`): after discounting
/// the share it normally leaves unanswered (`rate_limit_pct`, a router declining to answer), at least half as much
/// loss, or not significantly less (within two standard deviations of the count expected, as few pings are lost).
fn shows_loss(lost: u32, sent: u32, rate_limit_pct: f64, dest_pct: f64) -> bool {
	let excess = lost as f64 - rate_limit_pct / 100.0 * sent as f64;
	let expected = dest_pct / 100.0 * sent as f64;
	excess >= expected * 0.5 || excess >= expected - 2.0 * expected.sqrt()
}

/// " med=..ms base=..ms" for a median latency, if there is one.
fn med_base(med: Option<u16>, base: Option<u16>) -> String {
	match (med, base) {
		(Some(m), Some(b)) => format!(" med={m}ms base={b}ms"),
		(Some(m), None) => format!(" med={m}ms"),
		_ => String::new(),
	}
}

fn ended_by_field(ended_by: Option<&str>) -> String {
	ended_by.map(|r| format!(" ended_by={r}")).unwrap_or_default()
}

/// "2026-12-06 14:03:05", local time.
pub fn fmt_datetime(unix_ms: i64) -> String {
	let t = local::from_unix_ms(unix_ms);
	format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
}

/// A time within a line: "14:03:05" if on the line's date, else "2026-12-05T23:58:01".
fn fmt_clock(unix_ms: i64, line_time: i64) -> String {
	let t = local::from_unix_ms(unix_ms);
	let l = local::from_unix_ms(line_time);
	if (t.year, t.month, t.day) == (l.year, l.month, l.day) {
		format!("{:02}:{:02}:{:02}", t.hour, t.minute, t.second)
	} else {
		format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}", t.year, t.month, t.day, t.hour, t.minute, t.second)
	}
}

/// A duration: "45s", "12m05s", "3h07m", "2d04h".
fn fmt_dur(ms: i64) -> String {
	let s = (ms.max(0) + 500) / 1000;
	if s < 60 {
		format!("{s}s")
	} else if s < 3600 {
		format!("{}m{:02}s", s / 60, s % 60)
	} else if s < 86_400 {
		format!("{}h{:02}m", s / 3600, s % 3600 / 60)
	} else {
		format!("{}d{:02}h", s / 86_400, s % 86_400 / 3600)
	}
}

/// A percentage with as many digits as matter: "0%", "0.03%", "1.5%", "14%", "100%".
fn fmt_pct(p: f64) -> String {
	if p <= 0.0 {
		"0%".into()
	} else if p >= 100.0 {
		"100%".into()
	} else if p < 0.1 {
		format!("{p:.2}%")
	} else if p < 10.0 {
		format!("{p:.1}%")
	} else if p > 99.0 {
		format!("{:.1}%", (p * 10.0).floor() / 10.0)
	} else {
		format!("{p:.0}%")
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	const T0: i64 = 1_796_126_400_000; // 2026-12-01 12:00 UTC, a whole hour in every zone with a whole-hour offset

	/// Feeds one destination sample every `interval_ms` from `from` for `count` pings, with `f(i)` giving the result.
	fn feed(a: &mut HostAnalyzer, from: i64, interval_ms: i64, count: usize, f: impl Fn(usize) -> Option<u16>) -> i64 {
		for i in 0..count {
			let time = from + i as i64 * interval_ms;
			a.push([Item::Sample { time, ttl: 0, dest: true, dest_ttl: 0, rtt: f(i), addr: None }]);
		}
		from + count as i64 * interval_ms
	}

	fn kinds(lines: &[Line]) -> Vec<&'static str> {
		lines.iter().map(|l| l.kind).collect()
	}

	fn field<'a>(line: &'a Line, key: &str) -> &'a str {
		line.fields.split(' ').find_map(|kv| kv.strip_prefix(key).and_then(|v| v.strip_prefix('='))).unwrap_or("")
	}

	fn new_analyzer() -> HostAnalyzer {
		HostAnalyzer::new("example.com", false, None, T0)
	}

	#[test]
	fn healthy_hour_gives_only_stats() {
		let mut a = new_analyzer();
		// 3600 pings at 1 per second; 20 ms, with a 1% tail at 60 ms.
		let end = feed(&mut a, T0, 1000, 3600, |i| Some(if i % 100 == 0 { 60 } else { 20 }));
		let lines = a.advance(end + 5000);
		assert_eq!(kinds(&lines), ["STATS"]);
		let s = &lines[0];
		assert_eq!(s.time, T0 + 3_600_000);
		assert_eq!(field(s, "period"), "1h00m");
		assert_eq!(field(s, "sent"), "3600");
		assert_eq!(field(s, "loss"), "0%");
		assert_eq!(field(s, "p1"), "20ms");
		assert_eq!(field(s, "med"), "20ms");
		assert_eq!(field(s, "p99"), "20ms");
		assert_eq!(field(s, "max"), "60ms");
	}

	#[test]
	fn isolated_losses_are_not_events() {
		let mut a = new_analyzer();
		// One lost ping every 5 minutes (0.33%): only counted in STATS.
		let end = feed(&mut a, T0, 1000, 3000, |i| if i % 300 == 150 { None } else { Some(20) });
		let lines = a.advance(end);
		assert!(lines.is_empty(), "{lines:?}");
		let lines = a.finish(end, "stop");
		assert_eq!(kinds(&lines), ["STATS"]);
		assert_eq!(field(&lines[0], "lost"), "10");
	}

	#[test]
	fn outage_gives_two_lines() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 1000, 600, |_| Some(20));
		let t = feed(&mut a, t, 1000, 40, |_| None);
		let t = feed(&mut a, t, 1000, 1200, |_| Some(20));
		let lines = a.advance(t);
		assert_eq!(kinds(&lines), ["OUTAGE", "OUTAGE_END"], "{lines:?}");
		assert_eq!(lines[0].time, T0 + 605_000);
		assert_eq!(field(&lines[1], "duration"), "40s");
		assert_eq!(field(&lines[1], "lost"), "40");
	}

	#[test]
	fn link_loss_episode_with_normal_latency() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 1000, 600, |_| Some(20));
		// Five minutes of about 19% loss (every 7th ping, and one more in 20), latency unchanged.
		let t = feed(&mut a, t, 1000, 300, |i| if i % 7 == 3 || i % 20 == 11 { None } else { Some(21) });
		let t = feed(&mut a, t, 1000, 1200, |_| Some(20));
		let lines = a.advance(t);
		// 5 pings lost within 50 is both levels at once: one line, for the higher.
		assert_eq!(kinds(&lines), ["LOSS", "LOSS_END"], "{lines:?}");
		assert_eq!(field(&lines[0], "level"), "10%");
		let end = &lines[1];
		assert_eq!(field(end, "base"), "20ms");
		assert_eq!(field(end, "med"), "21ms");
		let loss: f64 = field(end, "loss").trim_end_matches('%').parse().unwrap();
		assert!((12.0..=20.0).contains(&loss), "{end:?}");
	}

	/// LOSS_END's statistics include the pings of the minute or so before the episode was recognized.
	#[test]
	fn loss_end_counts_the_whole_episode() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 1000, 600, |_| Some(20));
		// 3.3% loss for 5 minutes (only 1% is reached, after a minute); latency 21 ms for 200 s, then 35 ms.
		let t = feed(&mut a, t, 1000, 300, |i| if i % 30 == 5 { None } else if i < 200 { Some(21) } else { Some(35) });
		let t = feed(&mut a, t, 1000, 1200, |_| Some(20));
		let lines: Vec<Line> = a.advance(t).into_iter().filter(|l| l.kind != "STATS").collect();
		assert_eq!(kinds(&lines), ["LOSS", "LOSS_END"], "{lines:?}");
		let end = &lines[1];
		assert_eq!(field(end, "lost"), "10", "{end:?}");
		assert_eq!(field(end, "sent"), "271", "{end:?}");
		assert_eq!(field(end, "med"), "21ms", "{end:?}");
	}

	#[test]
	fn hysteresis_prevents_flapping() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 1000, 600, |_| Some(20));
		// An hour of loss wavering around 10%: 8% and 12% alternating each minute.
		let t = feed(&mut a, t, 1000, 3600, |i| {
			let pct = if (i / 60) % 2 == 0 { 12 } else { 8 };
			if (i * 37 % 100) < pct { None } else { Some(20) }
		});
		let t = feed(&mut a, t, 1000, 1200, |_| Some(20));
		let lines: Vec<Line> = a.advance(t).into_iter().filter(|l| l.kind != "STATS").collect();
		assert_eq!(kinds(&lines), ["LOSS", "LOSS_END"], "{lines:?}");
		assert_eq!(field(&lines[0], "level"), "10%");
	}

	#[test]
	fn bufferbloat_episode() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 500, 1200, |_| Some(15));
		// Two minutes of a saturated link: latency rises to about 400 ms, a little loss.
		let t = feed(&mut a, t, 500, 240, |i| if i == 100 { None } else { Some(380 + (i % 40) as u16) });
		let t = feed(&mut a, t, 500, 1200, |_| Some(15));
		let lines = a.advance(t);
		assert_eq!(kinds(&lines), ["LATENCY", "LATENCY_END"], "{lines:?}");
		assert_eq!(field(&lines[0], "level"), "+200ms");
		assert_eq!(field(&lines[0], "base"), "15ms");
		let end = &lines[1];
		let dur = field(end, "duration");
		assert!(dur.starts_with("1m5") || dur.starts_with("2m0"), "{end:?}");
		assert!(field(end, "peak").trim_end_matches("ms").parse::<u32>().unwrap() >= 380, "{end:?}");
		assert!(field(end, "med").trim_end_matches("ms").parse::<u32>().unwrap() >= 380, "{end:?}");
		assert!(field(end, "max").trim_end_matches("ms").parse::<u32>().unwrap() >= 415, "{end:?}");
	}

	#[test]
	fn repeated_bursts_merge_into_one_episode() {
		let mut a = new_analyzer();
		let mut t = feed(&mut a, T0, 1000, 600, |_| Some(15));
		for _ in 0..10 {
			t = feed(&mut a, t, 1000, 30, |_| Some(300));
			t = feed(&mut a, t, 1000, 60, |_| Some(15));
		}
		t = feed(&mut a, t, 1000, 600, |_| Some(15));
		let lines: Vec<Line> = a.advance(t).into_iter().filter(|l| l.kind != "STATS").collect();
		assert_eq!(kinds(&lines), ["LATENCY", "LATENCY_END"], "{lines:?}");
	}

	#[test]
	fn trace_route_locates_the_lossy_hop() {
		let mut a = HostAnalyzer::new("example.com", true, None, T0);
		let ip = |n: u8| Some(IpAddr::from([10, 0, 0, n]));
		let push_cycle = |a: &mut HostAnalyzer, time: i64, lossy: bool, i: usize| {
			// Hop 1 is clean, hop 2 drops replies (rate limiting) but passes traffic, the loss starts at hop 3.
			let lost_from_3 = lossy && i % 5 == 0;
			for ttl in 1..=5u8 {
				let lost = match ttl {
					1 => false,
					2 => i % 2 == 0,
					_ => lost_from_3,
				};
				a.push([Item::Sample {
					time: time + ttl as i64,
					ttl,
					dest: ttl == 5,
					dest_ttl: 5,
					rtt: (!lost).then_some(10 + ttl as u16),
					addr: if lost { None } else { ip(ttl) },
				}]);
			}
		};
		let mut t = T0;
		for i in 0..1800 {
			push_cycle(&mut a, t, (600..900).contains(&i), i);
			t += 1000;
		}
		let lines = a.advance(t);
		let loss: Vec<&Line> = lines.iter().filter(|l| l.kind.starts_with("LOSS")).collect();
		assert!(!loss.is_empty(), "{lines:?}");
		for l in loss {
			assert_eq!(field(l, "from_hop"), "3", "{l:?}");
			assert_eq!(field(l, "hop_addr"), "10.0.0.3");
		}
		let path = lines.iter().find(|l| l.kind == "PATH").expect("PATH");
		assert_eq!(path.fields, "hops=5 1=10.0.0.1 2=10.0.0.2 3=10.0.0.3 4=10.0.0.4 5=10.0.0.5");
	}

	#[test]
	fn startup_is_judged_over_full_windows() {
		let mut a = new_analyzer();
		// Monitoring starts during a 2-second blackout (4 pings per second): 8 of the first 40 pings, which is not 30% of
		// the 10-second window, nor 10% of the 20-second one, but over 1% of the first minute.
		let t = feed(&mut a, T0, 250, 8, |_| None);
		let t = feed(&mut a, t, 250, 2000, |_| Some(20));
		let lines = a.advance(t);
		assert_eq!(kinds(&lines), ["LOSS", "LOSS_END"], "{lines:?}");
		assert_eq!(field(&lines[0], "level"), "1%");
		assert_eq!(field(&lines[0], "lost"), "8/241");
	}

	#[test]
	fn route_change_is_one_line() {
		let mut a = HostAnalyzer::new("example.com", true, None, T0);
		let mut t = T0;
		let cycle = |a: &mut HostAnalyzer, t: i64, b: bool| {
			let hops = if b { 5 } else { 4 };
			for ttl in 1..=hops {
				let n = if b && ttl >= 3 { 100 + ttl } else { ttl };
				a.push([Item::Sample { time: t, ttl, dest: ttl == hops, dest_ttl: hops, rtt: Some(10 * ttl as u16), addr: Some(IpAddr::from([10, 0, 0, n])) }]);
			}
		};
		for _ in 0..120 {
			cycle(&mut a, t, false);
			t += 1000;
		}
		a.push([
			Item::HopCount { time: t, hops: 5, previous: 4 },
			Item::HopChanged { time: t, ttl: 3, addr: Some(IpAddr::from([10, 0, 0, 103])) },
			Item::HopChanged { time: t + 1000, ttl: 4, addr: Some(IpAddr::from([10, 0, 0, 104])) },
		]);
		for _ in 0..120 {
			cycle(&mut a, t, true);
			t += 1000;
		}
		let lines: Vec<Line> = a.advance(t).into_iter().filter(|l| l.kind == "ROUTE" || l.kind.starts_with("LATENCY")).collect();
		assert_eq!(kinds(&lines), ["ROUTE"], "{lines:?}");
		assert_eq!(lines[0].fields, "hops=5 was=4 3=10.0.0.103 4=10.0.0.104");
	}

	#[test]
	fn finish_closes_an_ongoing_outage() {
		let mut a = new_analyzer();
		let t = feed(&mut a, T0, 1000, 120, |_| Some(20));
		let t = feed(&mut a, t, 1000, 30, |_| None);
		let lines = a.finish(t, "stop");
		assert_eq!(kinds(&lines), ["OUTAGE", "OUTAGE_END", "STATS"], "{lines:?}");
		assert_eq!(field(&lines[1], "ended_by"), "stop");
		assert_eq!(field(&lines[2], "outage"), "29s");
	}

	#[test]
	fn hop_loss_comparison_allows_for_chance() {
		// The destination lost 9 of 82 (11%).  A hop with 4 of 82 lost may have the same loss by chance; one with none
		// does not, and neither does a router that leaves half its pings unanswered as usual.
		assert!(shows_loss(4, 82, 0.0, 11.0));
		assert!(!shows_loss(0, 82, 0.0, 11.0));
		assert!(!shows_loss(41, 82, 50.0, 11.0));
		assert!(shows_loss(50, 82, 50.0, 11.0));
		// With many pings lost, half as much is the rule.
		assert!(shows_loss(300, 1000, 0.0, 50.0));
		assert!(!shows_loss(200, 1000, 0.0, 50.0));
	}

	#[test]
	fn formats() {
		assert_eq!(fmt_dur(45_000), "45s");
		assert_eq!(fmt_dur(725_000), "12m05s");
		assert_eq!(fmt_dur(11_220_000), "3h07m");
		assert_eq!(fmt_dur(187_200_000), "2d04h");
		assert_eq!(fmt_pct(0.0), "0%");
		assert_eq!(fmt_pct(0.0278), "0.03%");
		assert_eq!(fmt_pct(1.5), "1.5%");
		assert_eq!(fmt_pct(14.2), "14%");
		assert_eq!(fmt_pct(99.97), "99.9%");
		assert_eq!(fmt_pct(100.0), "100%");
	}
}
