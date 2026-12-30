//! Spreads the ping cycles of the monitored hosts over time, so that hosts with the same interval do not all send at the
//! same moment.
//!
//! Every host traced sends one ping to its first hop (normally the user's own router) each cycle, and many routers limit
//! how fast they send "TTL expired" replies, some even dropping a second request that arrives right after the first.
//! Hosts started together (as IP addresses need no name lookup, they start within microseconds of each other) would
//! otherwise keep sending at the same instant forever, and one of them would see loss at the first hops that the other
//! does not (issue 83).  Windows makes this worse: a timer there wakes on the system's ~15.6 ms tick, so hosts whose
//! cycles are due within the same tick send together.
//!
//! Each host's cycle still sends all of its pings at once, so a brief problem shows on every hop at the same moment.  Only
//! whole cycles of different hosts are moved apart: each host that starts (or resumes, or changes its interval) places its
//! cycles as far as it can from those of the hosts already running, and running hosts never move.  The cycle after the one
//! it sends on starting is due one interval later, moved by at most [`MAX_SHIFT`] (and half an interval) either way, so
//! that nobody sees a long interval stretched by seconds.  With short intervals that is enough to spread the first several
//! hosts a full Windows tick or more apart without high-resolution timers; hosts with long intervals share a 400 ms
//! window.  Hosts whose intervals have a small common divisor (999 ms and 1000 ms) drift past each other whatever their
//! phase, and are not moved for each other.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::time::{Duration, Instant};

/// The most a host's cycle is moved from one interval after the previous one, earlier or later.
pub const MAX_SHIFT: Duration = Duration::from_millis(200);

/// Cycles this far apart (over three Windows timer ticks) do not get in each other's way: a host is moved no farther from
/// the others than this, and is not moved at all if its cycles are already this far from theirs.
const FAR_ENOUGH: Duration = Duration::from_millis(50);

/// The send phases of the hosts being pinged in this process.
pub static SEND_PHASES: PhaseRegistry = PhaseRegistry::new();

/// Held by the tests that use [`SEND_PHASES`]: one of them checks how many monitors are in it.
#[cfg(test)]
pub static ONE_TEST_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct Entry {
	id: u64,
	/// A time this host's cycle is (or was) due; its cycles are due every `interval` from here.
	anchor: Instant,
	interval: Duration,
}

pub struct PhaseRegistry {
	entries: Mutex<Vec<Entry>>,
	next_id: AtomicU64,
}

/// A host's place in the registry, held while its cycles follow the schedule it was given.  Dropping it releases the
/// place, so a stopped or paused host no longer keeps others away from its phase.
pub struct SendPhase {
	registry: &'static PhaseRegistry,
	id: u64,
}

impl Drop for SendPhase {
	fn drop(&mut self) {
		self.registry.entries.lock().unwrap().retain(|e| e.id != self.id);
	}
}

impl PhaseRegistry {
	pub const fn new() -> PhaseRegistry {
		PhaseRegistry { entries: Mutex::new(Vec::new()), next_id: AtomicU64::new(1) }
	}

	/// Chooses when a host's next cycle is due, after one it sends now (or just sent), and keeps that phase for it until
	/// the returned [`SendPhase`] is dropped.  The host must then send its cycles every `interval` from the returned time,
	/// skipping whole intervals if it falls behind, so that its phase stays where it was placed.
	///
	/// The next cycle is due one interval from now, moved by at most [`MAX_SHIFT`] and by at most half an interval (so the
	/// host does not send two cycles in quick succession).  With no other host running, it is exactly one interval from
	/// now, as without the registry.
	pub fn claim(&'static self, now: Instant, interval: Duration) -> (SendPhase, Instant) {
		let interval = interval.max(Duration::from_millis(1));
		let mut entries = self.entries.lock().unwrap();
		let next = place(&entries, now, interval);
		let id = self.next_id.fetch_add(1, Ordering::Relaxed);
		entries.push(Entry { id, anchor: next, interval });
		(SendPhase { registry: self, id }, next)
	}

	#[cfg(test)]
	pub fn len(&self) -> usize {
		self.entries.lock().unwrap().len()
	}
}

/// The next due time for a host with this interval: the time within the allowed window that is farthest (up to
/// [`FAR_ENOUGH`]) from every cycle the other hosts will send at the same time as one of this host's, and of those the one
/// nearest a whole interval away.
fn place(others: &[Entry], now: Instant, interval: Duration) -> Instant {
	let period = interval.as_nanos() as i128;
	if others.is_empty() {
		return now + interval;
	}
	let shift = (MAX_SHIFT.as_nanos() as i128).min(period / 2);
	let (lo, hi) = (period - shift, period + shift);
	// The times, from now, that the cycles of this host can meet the other hosts' cycles.  This host sends at t, t + P,
	// t + 2P...  and another host at a, a + J, a + 2J...; they meet (now or later) when t - a is a multiple of the greatest
	// common divisor of P and J.  So the other host's cycles are treated as recurring every gcd(P, J): every cycle of a
	// host with the same interval, or a shorter one that divides it; every second cycle of one twice as long.
	let mut points: Vec<i128> = Vec::new();
	for e in others {
		let every = gcd(period, e.interval.as_nanos().max(1) as i128);
		let phase = signed_nanos(e.anchor, now).rem_euclid(every);
		let mut t = lo - every + (phase - (lo - every)).rem_euclid(every);
		while t <= hi + every {
			points.push(t);
			t += every;
		}
	}
	points.sort_unstable();
	let distance = |t: i128| {
		let i = points.partition_point(|&p| p < t);
		let after = points.get(i).map_or(i128::MAX, |&p| p - t);
		let before = if i > 0 { t - points[i - 1] } else { i128::MAX };
		after.min(before)
	};
	// The best times are among: a whole interval away, the window's ends, the middles between neighbouring points, and
	// the times just far enough from a point.
	let enough = FAR_ENOUGH.as_nanos() as i128;
	let middles = points.windows(2).map(|w| (w[0] + w[1]) / 2);
	let clear = points.iter().flat_map(|&p| [p - enough, p + enough]);
	let candidates = [period, lo, hi].into_iter().chain(middles).chain(clear).filter(|&t| t >= lo && t <= hi);
	let best = candidates
		.map(|t| (distance(t).min(enough), -(t - period).abs(), -t))
		.max()
		.map_or(period, |(_, _, t)| -t);
	now + Duration::from_nanos(best as u64)
}

fn gcd(mut a: i128, mut b: i128) -> i128 {
	while b != 0 {
		(a, b) = (b, a % b);
	}
	a
}

/// `t - now` in nanoseconds, negative when `t` is earlier.
fn signed_nanos(t: Instant, now: Instant) -> i128 {
	if t >= now { (t - now).as_nanos() as i128 } else { -((now - t).as_nanos() as i128) }
}

/// The due time of the cycle after the one due at `due`, keeping the phase: if the computer stalled (or slept) past
/// whole intervals, those cycles are skipped rather than sent late in a burst.
pub fn following(due: Instant, interval: Duration, now: Instant) -> Instant {
	let interval = interval.max(Duration::from_millis(1));
	let next = due + interval;
	if next > now {
		return next;
	}
	let behind = (now - next).as_nanos() / interval.as_nanos();
	next + Duration::from_nanos(((behind + 1) * interval.as_nanos()) as u64)
}

#[cfg(test)]
mod tests {
	use super::*;

	const MS: Duration = Duration::from_millis(1);

	fn registry() -> &'static PhaseRegistry {
		Box::leak(Box::new(PhaseRegistry::new()))
	}

	/// Where `t` falls within the interval, measured from `origin`, in milliseconds.
	fn phase_ms(t: Instant, origin: Instant, interval: Duration) -> u128 {
		(t - origin).as_millis() % interval.as_millis()
	}

	#[test]
	fn alone_keeps_the_old_schedule() {
		let r = registry();
		let now = Instant::now();
		let (_p, next) = r.claim(now, 100 * MS);
		assert_eq!(next, now + 100 * MS);
	}

	#[test]
	fn two_hosts_started_together_are_half_an_interval_apart() {
		let r = registry();
		let now = Instant::now();
		let (_a, a) = r.claim(now, 100 * MS);
		let (_b, b) = r.claim(now, 100 * MS);
		assert_eq!(a, now + 100 * MS);
		// Half an interval from now: both sent a cycle when they started, and b is due halfway between a's.
		assert_eq!(b, now + 50 * MS);
	}

	#[test]
	fn each_new_host_takes_the_middle_of_the_largest_gap() {
		let r = registry();
		let now = Instant::now();
		let interval = 100 * MS;
		let guards: Vec<_> = (0..4).map(|_| r.claim(now, interval)).collect();
		let phases: Vec<u128> = guards.iter().map(|(_, t)| phase_ms(*t, now, interval)).collect();
		// 0, then opposite it, then the two remaining quarter points (of equal choices, the earliest).
		assert_eq!(phases, vec![0, 50, 75, 25]);
		assert_eq!(r.len(), 4);
		drop(guards);
		assert_eq!(r.len(), 0);
	}

	#[test]
	fn hosts_started_manually_at_any_time_are_spread() {
		let r = registry();
		let start = Instant::now();
		let interval = 100 * MS;
		let (_a, _) = r.claim(start, interval);
		// The second host is started 1.23 s later, by hand: its cycles still fall opposite the first's.
		let later = start + 1230 * MS;
		let (_b, b) = r.claim(later, interval);
		assert_eq!(phase_ms(b, start, interval), 50);
		assert!(b >= later + 50 * MS && b < later + 150 * MS);
	}

	#[test]
	fn the_next_cycle_is_between_half_and_one_and_a_half_intervals_away() {
		let r = registry();
		let start = Instant::now();
		let interval = 100 * MS;
		let (_a, _) = r.claim(start, interval);
		for delay in 0..200 {
			let now = start + delay * MS;
			let (_b, b) = r.claim(now, interval);
			assert!(b >= now + 50 * MS && b < now + 150 * MS, "started at +{delay} ms: next cycle in {:?}", b - now);
		}
	}

	#[test]
	fn a_released_phase_is_taken_again() {
		let r = registry();
		let now = Instant::now();
		let interval = 100 * MS;
		let (a, _) = r.claim(now, interval);
		let (_b, _) = r.claim(now, interval);
		let (c, c_next) = r.claim(now, interval);
		assert_eq!(phase_ms(c_next, now, interval), 75);
		assert_eq!(r.len(), 3);
		drop(c);
		assert_eq!(r.len(), 2);
		// c's place is free again (0 and 50 are taken), and of the two equal choices the earlier is taken.
		let (_d, d) = r.claim(now, interval);
		assert_eq!(phase_ms(d, now, interval), 75);
		drop(a);
		assert_eq!(r.len(), 2);
	}

	#[test]
	fn stale_anchors_are_carried_forward() {
		// A host claimed long ago keeps its phase; the anchor it registered is far in the past now.
		let r = registry();
		let start = Instant::now();
		let interval = 100 * MS;
		let (_a, a) = r.claim(start, interval);
		let much_later = start + 3_600_037 * MS;
		let (_b, b) = r.claim(much_later, interval);
		assert_eq!(phase_ms(b, a, interval), 50);
	}

	#[test]
	fn a_longer_interval_avoids_every_cycle_of_a_shorter_one() {
		let r = registry();
		let now = Instant::now();
		let (_a, _) = r.claim(now, 100 * MS);
		// a sends at offsets 0 and 100 within 200 ms, so b goes at 50 (or 150), never on one of a's cycles.
		let (_b, b) = r.claim(now, 200 * MS);
		assert_eq!(phase_ms(b, now, 100 * MS), 50);
		// c, every 300 ms, meets a 100 ms host's cycles on multiples of 100 ms and b's too (gcd(200, 300) = 100), so it goes
		// between a (0) and b (50) within every 100 ms, and never meets either.
		let (_c, c) = r.claim(now, 300 * MS);
		assert_eq!(phase_ms(c, now, 100 * MS), 75);
		assert!(c >= now + 100 * MS && c <= now + 500 * MS);
	}

	#[test]
	fn a_shorter_interval_avoids_the_next_cycle_of_a_longer_one() {
		let r = registry();
		let now = Instant::now();
		let (_a, a) = r.claim(now, 1000 * MS);
		// a's next cycle is due 1000 ms from now, which is at offset 0 within 100 ms, so b goes at 50.
		let (_b, b) = r.claim(now, 100 * MS);
		assert_eq!(a, now + 1000 * MS);
		assert_eq!(b, now + 50 * MS);
	}

	#[test]
	fn a_long_interval_moves_its_cycle_at_most_200_ms() {
		let r = registry();
		let now = Instant::now();
		let interval = 10_000 * MS;
		let (_a, a) = r.claim(now, interval);
		assert_eq!(a, now + interval);
		// Started together: far enough from a (50 ms), and of the two such times the earlier.
		let (_b, b) = r.claim(now, interval);
		assert_eq!(b, now + 9_950 * MS);
		// Started 4 s later, by hand: a's cycle is due in 6 s, so b's can be exactly an interval away.
		let later = now + 4_000 * MS;
		let (_c, c) = r.claim(later, interval);
		assert_eq!(c, later + interval);
	}

	#[test]
	fn hosts_with_long_intervals_share_a_400_ms_window() {
		let r = registry();
		let now = Instant::now();
		let interval = 10_000 * MS;
		let guards: Vec<_> = (0..10).map(|_| r.claim(now, interval)).collect();
		let mut due: Vec<Duration> = guards.iter().map(|(_, t)| *t - now).collect();
		assert!(due.iter().all(|d| *d >= 9_800 * MS && *d <= 10_200 * MS), "{due:?}");
		due.sort_unstable();
		// Nine are placed 50 ms apart, from the middle of the window out to its ends; the tenth halves one of those gaps.
		assert!(due.windows(2).all(|w| w[1] - w[0] >= 25 * MS), "{due:?}");
	}

	#[test]
	fn a_short_interval_next_to_a_very_long_one() {
		let r = registry();
		let now = Instant::now();
		let (_a, _) = r.claim(now, 50 * MS);
		// a sends every 50 ms, so b, every 10 minutes, goes between two of a's cycles, 25 ms from either, near 10 minutes.
		let (_b, b) = r.claim(now, 600_000 * MS);
		assert_eq!(phase_ms(b, now, 50 * MS), 25);
		assert!(b >= now + 599_800 * MS && b <= now + 600_200 * MS);
	}

	#[test]
	fn intervals_with_a_small_common_divisor_are_not_moved_for_each_other() {
		let r = registry();
		let now = Instant::now();
		let (_a, _) = r.claim(now, 999 * MS);
		// They drift past each other by 1 ms per cycle whatever the phase, so nothing is gained by moving b far.
		let (_b, b) = r.claim(now, 1000 * MS);
		let shift = if b > now + 1000 * MS { b - (now + 1000 * MS) } else { (now + 1000 * MS) - b };
		assert!(shift <= MS, "moved by {shift:?}");
	}

	#[test]
	fn sixty_hosts_get_distinct_evenly_spread_phases() {
		let r = registry();
		let now = Instant::now();
		let interval = 100 * MS;
		let guards: Vec<_> = (0..60).map(|_| r.claim(now, interval)).collect();
		let mut phases: Vec<u128> = guards.iter().map(|(_, t)| (*t - now).as_micros() % interval.as_micros()).collect();
		phases.sort_unstable();
		let gaps: Vec<u128> = phases.windows(2).map(|w| w[1] - w[0]).chain([phases[0] + 100_000 - phases[59]]).collect();
		// 64 slots of 1.5625 ms, 4 of them unused: no gap is under one slot.
		assert!(gaps.iter().all(|&g| g >= 1562), "gaps {gaps:?}");
	}

	#[test]
	fn following_keeps_the_phase_after_a_stall() {
		let start = Instant::now();
		let interval = 100 * MS;
		assert_eq!(following(start, interval, start + 30 * MS), start + 100 * MS);
		// Woken late within the interval: the schedule does not slip.
		assert_eq!(following(start, interval, start + 99 * MS), start + 100 * MS);
		// Exactly on the next due time: that one is now past, so the one after.
		assert_eq!(following(start, interval, start + 100 * MS), start + 200 * MS);
		// Slept for 10.05 s: the missed cycles are skipped and the phase is kept.
		assert_eq!(following(start, interval, start + 10_050 * MS), start + 10_100 * MS);
	}
}
