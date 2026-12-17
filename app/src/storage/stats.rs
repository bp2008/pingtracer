//! Statistics of a set of pings: what a summary bucket stores, and what graph columns are made of.
//!
//! Merging two sets' statistics gives exactly the statistics of their union for every field but the address, which is the
//! Boyer-Moore majority candidate: with `votes` carried along, merging finds the address that answered most of the pings
//! whenever one answered more than half of them.  `votes < replies()` exactly when more than one address answered.

use super::records::{MAX_RTT, RTT_LOST};

/// No address (no reply, or none known).
pub const NO_ADDR: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stats {
	/// Completed pings: replies plus losses.
	pub n: u32,
	pub lost: u32,
	/// Smallest and largest round trip time of the replies (meaningless when there are none).
	pub min: u16,
	pub max: u16,
	/// Sum of the replies' round trip times.
	pub sum: u64,
	/// The majority candidate among the replying addresses, or [`NO_ADDR`].
	pub addr: u32,
	/// The candidate's remaining votes.
	pub votes: u32,
}

impl Default for Stats {
	fn default() -> Stats {
		Stats { n: 0, lost: 0, min: u16::MAX, max: 0, sum: 0, addr: NO_ADDR, votes: 0 }
	}
}

impl Stats {
	pub fn replies(&self) -> u32 {
		self.n - self.lost
	}

	/// True if more than one address replied.
	pub fn multi(&self) -> bool {
		self.votes < self.replies()
	}

	pub fn is_empty(&self) -> bool {
		self.n == 0
	}

	/// Adds one completed ping (`rtt` is [`RTT_LOST`] for a lost one).
	pub fn add(&mut self, rtt: u16, addr: u32) {
		self.n += 1;
		if rtt == RTT_LOST || rtt > MAX_RTT {
			self.lost += 1;
			return;
		}
		self.sum += rtt as u64;
		self.min = self.min.min(rtt);
		self.max = self.max.max(rtt);
		self.vote(addr, 1);
	}

	/// Adds another set's statistics.
	pub fn merge(&mut self, o: &Stats) {
		self.n += o.n;
		self.lost += o.lost;
		if o.replies() == 0 {
			return;
		}
		self.sum += o.sum;
		self.min = self.min.min(o.min);
		self.max = self.max.max(o.max);
		// Whether more than one address replied carries over by itself: the other set's replies count, and its votes
		// count only toward its own candidate.
		self.vote(o.addr, o.votes);
	}

	fn vote(&mut self, addr: u32, votes: u32) {
		if self.addr == addr {
			self.votes += votes;
		} else if self.votes >= votes {
			self.votes -= votes;
			if self.votes == 0 && self.addr == NO_ADDR {
				self.addr = addr;
			}
		} else {
			self.votes = votes - self.votes;
			self.addr = addr;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	fn of(pings: &[(u16, u32)]) -> Stats {
		let mut s = Stats::default();
		for &(r, a) in pings {
			s.add(r, a);
		}
		s
	}

	/// A small deterministic random number generator for tests.
	pub struct Lcg(pub u64);
	impl Lcg {
		pub fn next(&mut self) -> u64 {
			self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
			self.0 >> 33
		}
	}

	#[test]
	fn merging_matches_adding_one_by_one() {
		let mut rng = Lcg(7);
		for _ in 0..2000 {
			let len = (rng.next() % 40) as usize;
			let pings: Vec<(u16, u32)> = (0..len)
				.map(|_| {
					let lost = rng.next() % 5 == 0;
					(if lost { RTT_LOST } else { (rng.next() % 300) as u16 }, (rng.next() % 3) as u32)
				})
				.collect();
			let whole = of(&pings);
			// Split into up to four parts, merged in order.
			let mut cuts: Vec<usize> = (0..3).map(|_| (rng.next() as usize) % (len + 1)).collect();
			cuts.sort();
			let mut merged = Stats::default();
			let mut prev = 0;
			for c in cuts.into_iter().chain([len]) {
				merged.merge(&of(&pings[prev..c]));
				prev = c;
			}
			assert_eq!((merged.n, merged.lost, merged.sum), (whole.n, whole.lost, whole.sum));
			if whole.replies() > 0 {
				assert_eq!((merged.min, merged.max), (whole.min, whole.max));
			}
			let distinct: std::collections::HashSet<u32> = pings.iter().filter(|p| p.0 != RTT_LOST).map(|p| p.1).collect();
			assert_eq!(merged.multi(), distinct.len() > 1, "{pings:?}");
			assert_eq!(whole.multi(), distinct.len() > 1);
			// A strict majority is always found.
			for &a in &distinct {
				let count = pings.iter().filter(|p| p.0 != RTT_LOST && p.1 == a).count() as u32;
				if count * 2 > whole.replies() {
					assert_eq!(merged.addr, a);
					assert_eq!(whole.addr, a);
				}
			}
		}
	}

	#[test]
	fn flapping_between_two_addresses_is_multi() {
		let pings: Vec<(u16, u32)> = (0..120).map(|i| (10, (i % 2) as u32)).collect();
		let s = of(&pings);
		assert!(s.multi());
		assert_eq!(s.replies(), 120);
	}

	#[test]
	fn all_lost_has_no_address() {
		let s = of(&[(RTT_LOST, 0), (RTT_LOST, 0)]);
		assert_eq!((s.n, s.lost, s.addr, s.multi()), (2, 2, NO_ADDR, false));
	}
}
