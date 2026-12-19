//! Artificial long-term data: decades of a configuration's saved data, made fast from a statistical model of real hops, for
//! trying out loading, memory, zooming and the summary resolutions.  Run with
//! `cargo test --release storage::artificial::generate -- --ignored --nocapture`, with `PT_PROFILE` set to a data folder of
//! version 5 data to take the hops from, and `PT_OUT` to the data folder to write (its `data` subfolder).

use super::codec::*;
use super::records::{MAX_RTT, RTT_LOST, RouteEventKind};
use super::session::SessionMode;
use super::stats::{NO_ADDR, Stats};
use super::store::{ConfigStore, M1_FRAME_MS, Tier, utc_day};
use crate::clock::local;
use std::collections::BTreeMap;
use std::net::IpAddr;
use std::path::Path;
use std::time::Instant;

const MIN: i64 = 60_000;
const HOUR: i64 = 3_600_000;
const DAY: i64 = 86_400_000;
const YEAR: i64 = 31_557_600_000;

/// What a hop (a host's TTL) looked like in real data.
#[derive(Clone, Debug)]
pub struct HopProfile {
	pub ttl: u8,
	pub n: u64,
	/// Fraction of pings lost, over the hours it answered at all.
	pub loss: f64,
	/// Fraction of hours with every ping lost.
	pub dead: f64,
	/// Medians of the hours' minimum and average round trip times.
	pub min_ms: f64,
	pub avg_ms: f64,
	/// 90th percentile of the hours' maximum.
	pub max_ms: f64,
	/// Addresses that answered most in an hour, most frequent first: (address, reverse DNS name, hours).
	pub addrs: Vec<(IpAddr, String, u32)>,
}

#[derive(Clone, Debug)]
pub struct HostProfile {
	pub desc: HostDesc,
	pub hops: Vec<HopProfile>,
}

fn median(v: &mut [f64], q: f64) -> f64 {
	if v.is_empty() {
		return 0.0;
	}
	v.sort_by(|a, b| a.partial_cmp(b).unwrap());
	v[((v.len() - 1) as f64 * q) as usize]
}

/// Profiles a configuration's hosts from its saved hourly data.
pub fn profile(dir: &Path, guid: &str) -> Vec<HostProfile> {
	let store = ConfigStore::open(dir, guid, guid);
	let runs = store.runs();
	let (Some(first), Some(last)) = (runs.first(), runs.last()) else { return Vec::new() };
	let c0 = first.0.div_euclid(HOUR);
	let cols = (last.1.div_euclid(HOUR) - c0 + 1) as usize;
	let mut out = Vec::new();
	for c in store.catalog() {
		let q = store.query(c.desc.slot, c0, HOUR, cols, i64::MAX);
		let mut hops = Vec::new();
		for (ttl, cols) in &q.hops {
			let (mut n, mut lost, mut alive_n, mut alive_lost, mut dead, mut hours) = (0u64, 0u64, 0u64, 0u64, 0u32, 0u32);
			let (mut mins, mut avgs, mut maxs) = (Vec::new(), Vec::new(), Vec::new());
			let mut addrs: BTreeMap<u32, u32> = BTreeMap::new();
			for s in cols.iter().filter(|s| s.n > 0) {
				hours += 1;
				n += s.n as u64;
				lost += s.lost as u64;
				if s.replies() == 0 {
					dead += 1;
					continue;
				}
				alive_n += s.n as u64;
				alive_lost += s.lost as u64;
				mins.push(s.min as f64);
				avgs.push(s.sum as f64 / s.replies() as f64);
				maxs.push(s.max as f64);
				*addrs.entry(s.addr).or_default() += 1;
			}
			if hours == 0 {
				continue;
			}
			let _ = lost;
			let mut addrs: Vec<(IpAddr, String, u32)> =
				addrs.into_iter().filter_map(|(a, h)| q.addrs.get(a as usize).map(|e| (e.ip, e.host.clone(), h))).collect();
			addrs.sort_by(|a, b| b.2.cmp(&a.2));
			hops.push(HopProfile {
				ttl: *ttl,
				n,
				loss: if alive_n == 0 { 1.0 } else { alive_lost as f64 / alive_n as f64 },
				dead: dead as f64 / hours as f64,
				min_ms: median(&mut mins, 0.5),
				avg_ms: median(&mut avgs, 0.5),
				max_ms: median(&mut maxs, 0.9),
				addrs,
			});
		}
		out.push(HostProfile { desc: c.desc.clone(), hops });
	}
	out
}

#[test]
#[ignore]
fn print_profiles() {
	let Ok(src) = std::env::var("PT_PROFILE") else { return };
	for e in std::fs::read_dir(&src).unwrap().flatten().filter(|e| e.path().is_dir()) {
		let guid = e.file_name().to_string_lossy().into_owned();
		let p = profile(&e.path(), &guid);
		if p.is_empty() {
			continue;
		}
		println!("{guid}");
		for h in &p {
			println!("  {} {:?} interval {} timeout {} dest {} targets {:?}", h.desc.key, h.desc.mode, h.desc.interval_ms, h.desc.timeout_ms, h.desc.dest_ttl, h.desc.targets);
			for o in &h.hops {
				println!(
					"    ttl {:2} n {:9} loss {:5.1}% dead {:5.1}% min {:6.1} avg {:6.1} max90 {:6.1} addrs {}",
					o.ttl,
					o.n,
					o.loss * 100.0,
					o.dead * 100.0,
					o.min_ms,
					o.avg_ms,
					o.max_ms,
					o.addrs.iter().take(3).map(|a| format!("{}({})", a.0, a.2)).collect::<Vec<_>>().join(" ")
				);
			}
		}
	}
}

// ----- The model -----

struct Rng(u64);

impl Rng {
	fn u64(&mut self) -> u64 {
		self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
		let mut z = self.0;
		z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
		z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
		z ^ (z >> 31)
	}
	fn f(&mut self) -> f64 {
		(self.u64() >> 11) as f64 / (1u64 << 53) as f64
	}
	fn range(&mut self, a: f64, b: f64) -> f64 {
		a + (b - a) * self.f()
	}
	fn chance(&mut self, p: f64) -> bool {
		self.f() < p
	}
	fn exp(&mut self, mean: f64) -> f64 {
		-mean * (1.0 - self.f()).ln()
	}
	fn log_range(&mut self, a: f64, b: f64) -> f64 {
		(a.ln() + (b.ln() - a.ln()) * self.f()).exp()
	}
	fn normal(&mut self) -> f64 {
		let u = self.f().max(1e-12);
		(-2.0 * u.ln()).sqrt() * (std::f64::consts::TAU * self.f()).cos()
	}
}

/// A period of something (an outage, bufferbloat, an alternate route), with a value (severity, route number).
#[derive(Clone, Copy, Debug)]
struct Ev {
	s: i64,
	e: i64,
	v: f32,
}

/// Periods in time order, not overlapping: the gaps between them have a mean of `mean_gap` now, shorter in the past by
/// `issues`.
fn periods(rng: &mut Rng, start: i64, end: i64, mean_gap: f64, issues: impl Fn(i64) -> f64, mut make: impl FnMut(&mut Rng, i64) -> (i64, f32)) -> Vec<Ev> {
	let mut v = Vec::new();
	let mut t = start + rng.exp(mean_gap / issues(start)) as i64;
	while t < end {
		let (d, val) = make(rng, t);
		v.push(Ev { s: t, e: (t + d.max(1)).min(end), v: val });
		t += d.max(1) + rng.exp(mean_gap / issues(t)) as i64;
	}
	v
}

/// The period at `t`, moving the cursor forward (calls must not go back in time).
fn at(ev: &[Ev], i: &mut usize, t: i64) -> Option<Ev> {
	while *i < ev.len() && ev[*i].e <= t {
		*i += 1;
	}
	(*i < ev.len() && ev[*i].s <= t).then(|| ev[*i])
}

/// How much of [a, b) the periods cover, with their values: (ms, sum of ms × value, largest value).
fn overlap(ev: &[Ev], i: &mut usize, a: i64, b: i64) -> (i64, f64, f32) {
	while *i < ev.len() && ev[*i].e <= a {
		*i += 1;
	}
	let (mut ms, mut w, mut mx) = (0i64, 0.0, 0f32);
	let mut j = *i;
	while j < ev.len() && ev[j].s < b {
		let o = ev[j].e.min(b) - ev[j].s.max(a);
		if o > 0 {
			ms += o;
			w += o as f64 * ev[j].v as f64;
			mx = mx.max(ev[j].v);
		}
		j += 1;
	}
	(ms, w, mx)
}

/// Things that happen to every configuration: the computer's restarts, and the internet connection's bufferbloat and
/// outages.
struct Shared {
	end: i64,
	/// Restarts for updates (no data).
	gaps: Vec<Ev>,
	/// Bufferbloat: extra milliseconds of delay at the peak.
	bloat: Vec<Ev>,
	outages: Vec<Ev>,
	/// IPv6 outages (on top of the others).
	outages_v6: Vec<Ev>,
	/// Local time of day: the start of some local day.
	local_day: i64,
}

impl Shared {
	fn age(&self, t: i64) -> f64 {
		((self.end - t) as f64 / YEAR as f64).max(0.0)
	}
	/// How much more often things went wrong back then.
	fn issues(&self, t: i64) -> f64 {
		1.0 + 0.12 * self.age(t)
	}
	/// How much slower the internet was back then.
	fn slower(&self, t: i64, remote: bool) -> f64 {
		1.0 + if remote { 0.05 } else { 0.015 } * self.age(t)
	}
	/// Evening congestion (as a fraction of the delay).
	fn evening(&self, t: i64) -> f64 {
		let h = (t - self.local_day).rem_euclid(DAY) as f64 / HOUR as f64;
		if (18.0..24.0).contains(&h) { 0.12 * (std::f64::consts::PI * (h - 18.0) / 6.0).sin() } else { 0.0 }
	}
}

/// One graph line: a host's TTL.
struct Series {
	host: usize,
	ttl: u8,
	/// Beyond the local network (affected by the connection's bufferbloat and outages).
	remote: bool,
	v6: bool,
	/// Moves with the route (its delay and addresses).
	routed: bool,
	base: f64,
	jitter: f64,
	loss: f64,
	spike_peak: f64,
	spike_rate: f64,
	/// Address (index into Config::addrs) by route and era.
	addr: [[u32; ERAS]; ROUTES],
	/// When it did not answer at all (months, sometimes).
	dead: Vec<Ev>,
}

const ROUTES: usize = 3;
const ERAS: usize = 7;
const ERA_MS: i64 = 4 * YEAR;

struct Config {
	guid: String,
	hosts: Vec<HostDesc>,
	series: Vec<Series>,
	interval: i64,
	/// Alternate routes (value: route 1 or 2).
	routes: Vec<Ev>,
	route_delay: [f64; ROUTES],
	route_jitter: [f64; ROUTES],
	addrs: Vec<(IpAddr, String)>,
}

fn renumber(ip: IpAddr, era: usize) -> IpAddr {
	if era == 0 {
		return ip;
	}
	match ip {
		IpAddr::V4(a) => {
			let mut o = a.octets();
			o[1] = o[1].wrapping_add(era as u8 * 37);
			IpAddr::V4(o.into())
		}
		IpAddr::V6(a) => {
			let mut s = a.segments();
			s[2] ^= era as u16 * 0x1111;
			IpAddr::V6(s.into())
		}
	}
}

fn build_config(rng: &mut Rng, sh: &Shared, start: i64, guid: &str, profile: &[HostProfile]) -> Config {
	let mut addrs: Vec<(IpAddr, String)> = Vec::new();
	let mut addr_id = |ip: IpAddr, name: &str| -> u32 {
		match addrs.iter().position(|a| a.0 == ip) {
			Some(i) => i as u32,
			None => {
				addrs.push((ip, name.to_string()));
				(addrs.len() - 1) as u32
			}
		}
	};
	let mut series = Vec::new();
	let mut hosts = Vec::new();
	for (hi, hp) in profile.iter().enumerate() {
		hosts.push(hp.desc.clone());
		let trace = hp.desc.mode == SessionMode::TraceRoute;
		let most = hp.hops.iter().map(|h| h.n).max().unwrap_or(0);
		for h in hp.hops.iter().filter(|h| h.n * 20 >= most && (!trace || hp.desc.dest_ttl == 0 || h.ttl <= hp.desc.dest_ttl)) {
			let remote = trace && h.ttl >= 2;
			let routed = trace && h.ttl >= 3;
			let mut table = [[NO_ADDR; ERAS]; ROUTES];
			let fallback = hp.desc.targets.last().copied();
			for (r, row) in table.iter_mut().enumerate() {
				let (ip, name) = match h.addrs.get(r).or(h.addrs.first()) {
					Some(a) => (a.0, a.1.clone()),
					None => match fallback {
						Some(ip) => (ip, String::new()),
						None => continue,
					},
				};
				for (era, cell) in row.iter_mut().enumerate() {
					// The provider's routers were renumbered every few years; the ends of the path were not.
					let isp = routed && h.ttl < hp.desc.dest_ttl.max(2);
					let ip = if isp { renumber(ip, era) } else { ip };
					*cell = addr_id(ip, if era == 0 || !isp { &name } else { "" });
				}
			}
			// Long silences: often where the real host was dead a lot, rarely elsewhere.
			let dead = if h.dead > 0.02 {
				let mean_len = 45.0 * DAY as f64;
				periods(rng, start, sh.end, mean_len * (1.0 - h.dead) / h.dead, |_| 1.0, |r, _| ((r.log_range(2.0, 120.0) * DAY as f64) as i64, 0.0))
			} else if trace && h.ttl > 2 && h.ttl < hp.desc.dest_ttl {
				periods(rng, start, sh.end, 5.0 * YEAR as f64, |_| 1.0, |r, _| ((r.log_range(1.0, 180.0) * DAY as f64) as i64, 0.0))
			} else {
				Vec::new()
			};
			let base = h.min_ms.max(if remote { 2.0 } else { 0.2 });
			series.push(Series {
				host: hi,
				ttl: h.ttl,
				remote,
				v6: hp.desc.targets.last().is_some_and(|t| t.is_ipv6()),
				routed,
				base,
				jitter: (h.avg_ms - h.min_ms).max(0.15),
				loss: h.loss.clamp(0.0, 1.0),
				spike_peak: (h.max_ms - h.avg_ms).max(5.0),
				// About one spike every 20 minutes.
				spike_rate: h.n.max(1) as f64 / h.n.max(1) as f64 / 2400.0,
				addr: table,
				dead,
			});
		}
	}
	let trace = profile.iter().any(|h| h.desc.mode == SessionMode::TraceRoute);
	let routes = if trace {
		periods(rng, start, sh.end, 12.0 * DAY as f64, |t| sh.issues(t), |r, _| ((r.log_range(0.2, 60.0 * 24.0) * HOUR as f64) as i64, if r.chance(0.6) { 1.0 } else { 2.0 }))
	} else {
		Vec::new()
	};
	let interval = profile.first().map_or(1000, |h| h.desc.interval_ms.max(100) as i64);
	Config {
		guid: guid.to_string(),
		hosts,
		series,
		interval,
		routes,
		route_delay: [0.0, rng.range(3.0, 12.0), rng.range(-4.0, 25.0)],
		route_jitter: [1.0, rng.range(1.2, 2.0), rng.range(0.6, 1.0)],
		addrs,
	}
}

/// Cursors of one series into the period lists, in the order dead, outages, outages_v6, bloat, routes.
#[derive(Default, Clone)]
struct Cursors([usize; 5]);

impl Config {
	fn era(&self, sh: &Shared, t: i64) -> usize {
		(((sh.end - t) / ERA_MS) as usize).min(ERAS - 1)
	}

	/// One series' statistics over [a, b), made from the model without making the pings.
	fn bucket(&self, sh: &Shared, s: &Series, c: &mut Cursors, rng: &mut Rng, a: i64, b: i64) -> (Stats, u32) {
		let dur = (b - a) as f64;
		let n = (dur / self.interval as f64 + rng.f()).floor() as u32;
		if n == 0 {
			return (Stats::default(), NO_ADDR);
		}
		let mut down = overlap(&s.dead, &mut c.0[0], a, b).0;
		let (mut bloat_ms, mut bloat_w, mut bloat_max) = (0, 0.0, 0f32);
		if s.remote {
			down += overlap(&sh.outages, &mut c.0[1], a, b).0;
			if s.v6 {
				down += overlap(&sh.outages_v6, &mut c.0[2], a, b).0;
			}
			(bloat_ms, bloat_w, bloat_max) = overlap(&sh.bloat, &mut c.0[3], a, b);
		}
		let down = (down as f64 / dur).min(1.0);
		let fb = bloat_ms as f64 / dur;
		let severity = if bloat_ms > 0 { bloat_w / bloat_ms as f64 } else { 0.0 };
		// The route: the alternate one if it was used for most of the time.
		let (mut route, mut route_share, mut delay) = (0usize, 1.0, 0.0);
		if s.routed {
			let (ms, w, _) = overlap(&self.routes, &mut c.0[4], a, b);
			let alt = ms as f64 / dur;
			let r = if ms > 0 { (w / ms as f64).round() as usize } else { 0 };
			delay = alt * self.route_delay[r];
			(route, route_share) = if alt > 0.5 { (r, alt) } else { (0, 1.0 - alt) };
		}
		let alive_n = (n as f64 * (1.0 - down)).round() as u32;
		let p = (s.loss * sh.issues(a).sqrt().min(1.5) + fb * (severity / 3000.0)).min(1.0);
		let m = alive_n as f64 * p;
		let lost_alive = (m + rng.normal() * (m * (1.0 - p)).sqrt()).round().clamp(0.0, alive_n as f64) as u32;
		let replies = alive_n - lost_alive;
		let mut st = Stats { n, lost: n - replies, ..Default::default() };
		if replies == 0 {
			return (st, NO_ADDR);
		}
		let mid = a + (b - a) / 2;
		let slower = sh.slower(mid, s.remote);
		let base = ((s.base + delay) * slower * (1.0 + if s.remote { sh.evening(mid) } else { 0.0 })).max(0.0);
		let jitter = s.jitter * self.route_jitter[route] * slower;
		let spikes = s.spike_rate * replies as f64;
		let mut min = base;
		if fb > 0.98 {
			min += severity * 0.3;
		}
		let mean = base + jitter + s.spike_rate * s.spike_peak * 0.65 + fb * severity * 0.6;
		let mut max = base + jitter * (replies as f64).ln().max(1.0);
		if rng.chance(1.0 - (-spikes).exp()) {
			max += rng.range(0.4, 1.0) * s.spike_peak;
		}
		if bloat_max > 0.0 {
			max = max.max(base + bloat_max as f64 * rng.range(0.8, 1.2));
		}
		let clamp = |v: f64| v.round().clamp(0.0, MAX_RTT as f64) as u16;
		st.min = clamp(min);
		st.max = clamp(max).max(st.min);
		st.sum = ((mean.max(min) * replies as f64).round() as u64).clamp(st.min as u64 * replies as u64, st.max as u64 * replies as u64);
		st.votes = ((2.0 * route_share - 1.0).max(0.0) * replies as f64).round().max(1.0) as u32;
		(st, s.addr[route][self.era(sh, mid)])
	}

	/// One series' pings sent in [a, b): (time, rtt, address index or NO_ADDR).
	fn pings(&self, sh: &Shared, s: &Series, c: &mut Cursors, rng: &mut Rng, a: i64, b: i64, out: &mut Vec<(i64, u16, u32)>) {
		out.clear();
		let mid = a + (b - a) / 2;
		let slower = sh.slower(mid, s.remote);
		let evening = 1.0 + if s.remote { sh.evening(mid) } else { 0.0 };
		let era = self.era(sh, mid);
		let p_base = s.loss * sh.issues(a).sqrt().min(1.5);
		let mut t = (a + self.interval - 1).div_euclid(self.interval) * self.interval;
		while t < b {
			let sent = t + (rng.u64() % 4) as i64;
			t += self.interval;
			let mut down = at(&s.dead, &mut c.0[0], sent).is_some();
			let mut bloat = 0.0;
			if s.remote {
				down |= at(&sh.outages, &mut c.0[1], sent).is_some();
				if s.v6 {
					down |= at(&sh.outages_v6, &mut c.0[2], sent).is_some();
				}
				if let Some(e) = at(&sh.bloat, &mut c.0[3], sent) {
					bloat = e.v as f64 * rng.range(0.4, 1.0);
				}
			}
			let route = if s.routed { at(&self.routes, &mut c.0[4], sent).map_or(0, |e| e.v as usize) } else { 0 };
			if down || rng.chance((p_base + bloat / 3000.0).min(1.0)) {
				out.push((sent, RTT_LOST, NO_ADDR));
				continue;
			}
			let mut rtt = (s.base + self.route_delay[route]).max(0.0) * slower * evening + rng.exp(s.jitter * self.route_jitter[route] * slower) + bloat;
			if rng.chance(s.spike_rate) {
				rtt += rng.range(0.3, 1.0) * s.spike_peak;
			}
			out.push((sent, (rtt.round() as u16).min(MAX_RTT), s.addr[route][era]));
		}
	}
}

/// Ids of a frame's address table for a configuration's addresses.
struct FrameAddrs {
	table: AddrTable,
	ids: Vec<u32>,
}

impl FrameAddrs {
	fn new(n: usize) -> FrameAddrs {
		FrameAddrs { table: AddrTable::default(), ids: vec![NO_ADDR; n] }
	}
	fn id(&mut self, cfg: &Config, a: u32) -> u32 {
		if a == NO_ADDR {
			return NO_ADDR;
		}
		let i = &mut self.ids[a as usize];
		if *i == NO_ADDR {
			let (ip, name) = &cfg.addrs[a as usize];
			*i = self.table.id(*ip, Some(name));
		}
		*i
	}
}

/// Pieces of [a, b) that are covered (not in a gap).
fn covered(gaps: &[Ev], a: i64, b: i64) -> Vec<(i64, i64)> {
	let mut out = Vec::new();
	let mut t = a;
	let i = gaps.partition_point(|g| g.e <= a);
	for g in &gaps[i..] {
		if g.s >= b {
			break;
		}
		if g.s > t {
			out.push((t, g.s));
		}
		t = t.max(g.e);
	}
	if t < b {
		out.push((t, b));
	}
	out
}

/// Writes a configuration's data from `start` to the end.
fn write_config(cfg: &Config, sh: &Shared, start: i64, store: &ConfigStore, seed: u64) -> String {
	let mut rng = Rng(seed);
	let mut cursors = vec![Cursors::default(); cfg.series.len()];
	let m1_start = utc_day(sh.end - 31 * DAY).0;
	let m15_start = utc_day(sh.end - 366 * DAY).0;
	let raw_start = (sh.end - 30 * DAY).div_euclid(MIN) * MIN;
	let t0 = Instant::now();
	let (mut h1_frames, mut m15_frames) = (0, 0);
	// Hourly and quarter-hourly summaries of the days before the last month, made from the model a day at a time.
	let mut cursors15 = cursors.clone();
	let mut day = utc_day(start).0;
	while day < m1_start {
		let (from, to) = (day.max(start), day + DAY);
		for (a, b) in covered(&sh.gaps, from, to) {
			for (tier, curs) in [(Tier::H1, &mut cursors), (Tier::M15, &mut cursors15)] {
				if tier == Tier::M15 && a < m15_start {
					continue;
				}
				let bm = tier.bucket_ms();
				let mut fa = FrameAddrs::new(cfg.addrs.len());
				let mut batch = SummaryBatch { bucket_ms: bm, hosts: cfg.hosts.clone(), addrs: Vec::new(), series: Vec::new() };
				for (si, s) in cfg.series.iter().enumerate() {
					let mut buckets = Vec::new();
					let mut i = a.div_euclid(bm);
					while i * bm < b {
						let (bs, be) = ((i * bm).max(a), ((i + 1) * bm).min(b));
						let (mut st, addr) = cfg.bucket(sh, s, &mut curs[si], &mut rng, bs, be);
						if st.n > 0 {
							st.addr = fa.id(cfg, addr);
							if st.addr == NO_ADDR {
								st.votes = 0;
							}
							buckets.push((i, st));
						}
						i += 1;
					}
					if !buckets.is_empty() {
						batch.series.push(SummarySeries { host: s.host, ttl: s.ttl, buckets });
					}
				}
				batch.addrs = fa.table.entries;
				store.write_rolled_up(tier, a, b, &batch).unwrap();
				if tier == Tier::H1 { h1_frames += 1 } else { m15_frames += 1 }
			}
		}
		day += DAY;
	}
	let t_summaries = t0.elapsed();
	// The last month: pings, saved at full resolution for 30 days, and 1-minute summaries every 15 minutes.
	let t0 = Instant::now();
	let mut pings: Vec<Vec<(i64, u16, u32)>> = vec![Vec::new(); cfg.series.len()];
	let mut last_addr = vec![NO_ADDR; cfg.series.len()];
	let (mut n_pings, mut raw_frames) = (0u64, 0);
	let mut w = m1_start;
	while w < sh.end {
		let w_end = (w + M1_FRAME_MS).min(sh.end);
		for (a, b) in covered(&sh.gaps, w, w_end) {
			for (si, s) in cfg.series.iter().enumerate() {
				cfg.pings(sh, s, &mut cursors[si], &mut rng, a, b, &mut pings[si]);
				n_pings += pings[si].len() as u64;
			}
			// 1-minute summaries, and the route events.
			let mut fa = FrameAddrs::new(cfg.addrs.len());
			let mut batch = SummaryBatch { bucket_ms: MIN, hosts: cfg.hosts.clone(), addrs: Vec::new(), series: Vec::new() };
			let mut events = Vec::new();
			for (si, s) in cfg.series.iter().enumerate() {
				let mut buckets: Vec<(i64, Stats)> = Vec::new();
				for &(t, rtt, addr) in &pings[si] {
					let id = fa.id(cfg, addr);
					let i = t.div_euclid(MIN);
					if buckets.last().is_none_or(|b| b.0 != i) {
						buckets.push((i, Stats::default()));
					}
					buckets.last_mut().unwrap().1.add(rtt, id);
					if addr != NO_ADDR && addr != last_addr[si] {
						if last_addr[si] != NO_ADDR {
							events.push((s.host, t, s.ttl, addr));
						}
						last_addr[si] = addr;
					}
				}
				if !buckets.is_empty() {
					batch.series.push(SummarySeries { host: s.host, ttl: s.ttl, buckets });
				}
			}
			if !events.is_empty() {
				let mut ea = FrameAddrs::new(cfg.addrs.len());
				let events = events
					.into_iter()
					.map(|(host, time, ttl, addr)| EventRec { host, time, kind: RouteEventKind::HopAddress, ttl, value: ea.id(cfg, addr), initial: false })
					.collect();
				store.append_events(a, b, &EventBatch { hosts: cfg.hosts.clone(), addrs: ea.table.entries, events }).unwrap();
			}
			batch.addrs = fa.table.entries;
			store.append_summary(Tier::M1, a, b, &batch).unwrap();
			// Full resolution, a frame a minute as the writer flushes.
			let mut f = a.max(raw_start);
			while f < b {
				let f_end = ((f.div_euclid(MIN) + 1) * MIN).min(b);
				let mut fa = FrameAddrs::new(cfg.addrs.len());
				let mut raw = RawBatch { hosts: cfg.hosts.clone(), ..Default::default() };
				for (si, s) in cfg.series.iter().enumerate() {
					let v = &pings[si];
					let (lo, hi) = (v.partition_point(|p| p.0 < f), v.partition_point(|p| p.0 < f_end));
					if lo < hi {
						let pings = v[lo..hi].iter().map(|&(time, rtt, addr)| RawPing { time, rtt, addr: fa.id(cfg, addr) }).collect();
						raw.series.push(RawSeries { host: s.host, ttl: s.ttl, pings });
					}
				}
				raw.addrs = fa.table.entries;
				store.append_raw(f, f_end, &raw).unwrap();
				raw_frames += 1;
				f = f_end;
			}
		}
		w = w_end;
	}
	let t_pings = t0.elapsed();
	let t0 = Instant::now();
	store.append_catalog(sh.end, &cfg.hosts.iter().map(|h| (h.clone(), sh.end - 1)).collect::<Vec<_>>()).unwrap();
	let rolled = store.rollup(sh.end).unwrap();
	store.close_files(true, sh.end);
	format!(
		"{}: {} series; {h1_frames} hourly and {m15_frames} quarter-hour frames in {:.1} s; {n_pings} pings ({raw_frames} full-resolution frames) in {:.1} s; {rolled} frames rolled up in {:.1} s",
		cfg.guid,
		cfg.series.len(),
		t_summaries.as_secs_f64(),
		t_pings.as_secs_f64(),
		t0.elapsed().as_secs_f64()
	)
}

/// Writes 25 years of artificial data for each configuration of `PT_PROFILE` that has data (or those listed in `PT_GUIDS`,
/// comma-separated) to `PT_OUT\data\by-guid`.  The configurations' directories there must not exist yet.
#[test]
#[ignore]
fn generate() {
	let (Ok(src), Ok(out)) = (std::env::var("PT_PROFILE"), std::env::var("PT_OUT")) else { return };
	let years: f64 = std::env::var("PT_YEARS").ok().and_then(|y| y.parse().ok()).unwrap_or(25.0);
	let only: Vec<String> = std::env::var("PT_GUIDS").map(|g| g.split(',').map(|s| s.trim().to_string()).collect()).unwrap_or_default();
	let started = Instant::now();
	let end = crate::clock::now_unix_ms();
	let start = end - (years * YEAR as f64) as i64;
	let mut rng = Rng(0x5eed_1234_abcd);
	let shared = {
		let mut gaps = Vec::new();
		let mut d = local::day_start_unix_ms(start);
		while d < end {
			// A restart for updates one day in seven, in the small hours.
			if rng.chance(1.0 / 7.0) {
				let s = d + 3 * HOUR + (rng.f() * 2.0 * HOUR as f64) as i64;
				gaps.push(Ev { s, e: s + rng.range(60_000.0, 180_000.0) as i64, v: 0.0 });
			}
			d = local::next_midnight_unix_ms(d);
		}
		gaps.retain(|g| g.s >= start && g.e < end);
		let mut sh = Shared { end, gaps, bloat: Vec::new(), outages: Vec::new(), outages_v6: Vec::new(), local_day: local::day_start_unix_ms(end) };
		let age = |t: i64| ((end - t) as f64 / YEAR as f64).max(0.0);
		let issues = move |t: i64| 1.0 + 0.12 * age(t);
		sh.bloat = periods(&mut rng, start, end, 4.0 * DAY as f64, issues, |r, t| {
			((r.log_range(1.0, 4.0 * 3600.0) * 1000.0) as i64, (r.log_range(30.0, 500.0) * (1.0 + 0.04 * age(t))) as f32)
		});
		sh.outages = periods(&mut rng, start, end, 30.0 * DAY as f64, issues, |r, _| ((r.log_range(5.0, 3.0 * 3600.0) * 1000.0) as i64, 0.0));
		sh.outages_v6 = periods(&mut rng, start, end, 45.0 * DAY as f64, issues, |r, _| ((r.log_range(60.0, 6.0 * 3600.0) * 1000.0) as i64, 0.0));
		println!(
			"{} restarts, {} bufferbloat periods, {} outages, {} IPv6 outages over {years} years",
			sh.gaps.len(),
			sh.bloat.len(),
			sh.outages.len(),
			sh.outages_v6.len()
		);
		sh
	};
	let mut configs = Vec::new();
	for e in std::fs::read_dir(&src).unwrap().flatten().filter(|e| e.path().is_dir()) {
		let guid = e.file_name().to_string_lossy().into_owned();
		if !only.is_empty() && !only.contains(&guid) {
			continue;
		}
		let p = profile(&e.path(), &guid);
		if p.is_empty() {
			continue;
		}
		let dir = super::config_data::config_dir(&Path::new(&out).join("data"), &guid);
		assert!(!dir.exists(), "{} exists already", dir.display());
		configs.push((build_config(&mut rng, &shared, start, &guid, &p), dir));
	}
	std::thread::scope(|scope| {
		let handles: Vec<_> = configs
			.iter()
			.enumerate()
			.map(|(i, (cfg, dir))| {
				let shared = &shared;
				scope.spawn(move || {
					let store = ConfigStore::open(dir, &cfg.guid, &cfg.guid);
					write_config(cfg, shared, start, &store, 1000 + i as u64)
				})
			})
			.collect();
		for h in handles {
			println!("{}", h.join().unwrap());
		}
	});
	for (cfg, dir) in &configs {
		let (mut size, mut files) = (0u64, 0);
		for e in std::fs::read_dir(dir).unwrap().flatten() {
			size += e.metadata().unwrap().len();
			files += 1;
		}
		println!("{}: {files} files, {:.1} MB", cfg.guid, size as f64 / 1e6);
	}
	println!("Done in {:.1} s", started.elapsed().as_secs_f64());
}

/// Times opening each configuration of `PT_OUT\data\by-guid` and graph queries over it.
#[test]
#[ignore]
fn measure() {
	let Ok(out) = std::env::var("PT_OUT") else { return };
	for e in std::fs::read_dir(Path::new(&out).join("data").join(super::config_data::BY_GUID_FOLDER)).unwrap().flatten().filter(|e| e.path().is_dir()) {
		let guid = e.file_name().to_string_lossy().into_owned();
		let t = Instant::now();
		let store = ConfigStore::open(&e.path(), &guid, &guid);
		let open = t.elapsed();
		let catalog = store.catalog();
		let t = Instant::now();
		let runs = store.runs();
		let runs_t = t.elapsed();
		let end = runs.last().map_or(0, |r| r.1);
		println!("{guid}: opened in {} ms; {} runs found in {} ms; {} hosts", open.as_millis(), runs.len(), runs_t.as_millis(), catalog.len());
		let host = &catalog[0].desc;
		let cols = 1300usize;
		for (label, ms, back) in [
			("1 s columns, last 20 min", 1000, 0),
			("1 min columns, last day", MIN, 0),
			("15 min columns, last 2 weeks", 15 * MIN, 0),
			("4 h columns, last 7 months", 4 * HOUR, 0),
			("4 h columns, 20 years ago", 4 * HOUR, 20 * YEAR),
			("1 day columns, last 3.5 years", DAY, 0),
			("1 week columns, all 25 years", 7 * DAY, 0),
		] {
			let last_col = (end - back).div_euclid(ms);
			let mut times = Vec::new();
			let mut pings = 0u64;
			for _ in 0..2 {
				let t = Instant::now();
				let q = store.query(host.slot, last_col - cols as i64 + 1, ms, cols, i64::MAX);
				times.push(t.elapsed().as_secs_f64() * 1000.0);
				pings = q.hops.values().flatten().map(|s| s.n as u64).sum();
			}
			println!("  {label}: {:.1} ms, then {:.1} ms ({pings} pings)", times[0], times[1]);
		}
	}
}
