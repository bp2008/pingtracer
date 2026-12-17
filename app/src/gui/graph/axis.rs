//! The time axis's ticks and labels: a step aligned to the local calendar (seconds up to half days, then days, months
//! and years), chosen so that its labels have room at the zoom level, plus every year boundary in view.

use crate::clock::local;
use crate::gui::format;

const DAY: f64 = 86_400_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
	/// Milliseconds from each local midnight (each divides a day).
	Fixed(i64),
	/// Days of the month 1, 1 + n, 1 + 2n, ... (none closer than n days to the next month's 1st).
	Days(u32),
	/// Months 1, 1 + n, ... of each year.
	Months(u32),
	/// Years divisible by n.
	Years(u32),
}

pub const STEPS: [Step; 31] = [
	Step::Fixed(1000),
	Step::Fixed(2000),
	Step::Fixed(5000),
	Step::Fixed(10_000),
	Step::Fixed(15_000),
	Step::Fixed(30_000),
	Step::Fixed(60_000),
	Step::Fixed(120_000),
	Step::Fixed(300_000),
	Step::Fixed(600_000),
	Step::Fixed(900_000),
	Step::Fixed(1_800_000),
	Step::Fixed(3_600_000),
	Step::Fixed(7_200_000),
	Step::Fixed(10_800_000),
	Step::Fixed(21_600_000),
	Step::Fixed(43_200_000),
	Step::Days(1),
	Step::Days(2),
	Step::Days(7),
	Step::Months(1),
	Step::Months(2),
	Step::Months(3),
	Step::Months(6),
	Step::Years(1),
	Step::Years(2),
	Step::Years(5),
	Step::Years(10),
	Step::Years(20),
	Step::Years(50),
	Step::Years(100),
];

impl Step {
	/// The shortest time between two ticks.
	fn min_ms(self) -> f64 {
		match self {
			Step::Fixed(ms) => ms as f64,
			Step::Days(n) => n as f64 * DAY,
			Step::Months(n) => n as f64 * 28.0 * DAY,
			Step::Years(n) => n as f64 * 365.0 * DAY,
		}
	}

	/// The room its labels need, in points: clock times ("12:00:00 PM", and "Mon, Dec 15" at midnight) need the most,
	/// month names ("Sep") and years the least.
	fn room(self) -> f64 {
		match self {
			Step::Fixed(_) => 110.0,
			Step::Days(_) => 70.0,
			Step::Months(_) | Step::Years(_) => 48.0,
		}
	}
}

/// What a label shows, which also decides its look and which label gives way when two would overlap.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
	Time,
	Date,
	/// A year boundary that is not on the step (with steps of several years).
	OffStepYear,
	Year,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Tick {
	pub t: f64,
	pub label: String,
	pub kind: Kind,
}

/// The step for `ms_per_px` (per device pixel): the finest whose labels have room.
pub fn pick_step(ms_per_px: f64, ppp: f64) -> Step {
	STEPS.iter().copied().find(|s| s.min_ms() / ms_per_px >= s.room() * ppp).unwrap_or(STEPS[STEPS.len() - 1])
}

fn days_in_month(y: i32, m: u32) -> u32 {
	match m {
		1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
		4 | 6 | 9 | 11 => 30,
		_ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
		_ => 28,
	}
}

fn year_tick(y: i32, t: f64, kind: Kind) -> Tick {
	Tick { t, label: y.to_string(), kind }
}

/// The ticks in [start, end] (Unix ms) for `step`, in time order, with every local year boundary among them.
pub fn ticks(start: f64, end: f64, step: Step) -> Vec<Tick> {
	let mut out = Vec::new();
	if !(end >= start) || !start.is_finite() || !end.is_finite() {
		return out;
	}
	let (s, e) = (start.ceil() as i64, end.floor() as i64);
	let first = local::from_unix_ms(s);
	let in_view = |t: i64| t >= s && t <= e;
	match step {
		Step::Fixed(ms) => {
			let mut day = local::day_start_unix_ms(s);
			while day <= e {
				let next = local::next_midnight_unix_ms(day);
				let times: Vec<i64> = if ms >= 3_600_000 {
					// By the clock, so that a day with a daylight saving change still has its ticks at 6:00, 12:00...
					let d = local::from_unix_ms(day);
					let mut v: Vec<i64> = (0..24).step_by((ms / 3_600_000) as usize).map(|h| local::hour_unix_ms(d.year, d.month, d.day, h)).collect();
					v[0] = day;
					v.dedup();
					v
				} else {
					let first = day + (s - day).max(0).div_euclid(ms) * ms;
					(0..).map(|k| first + k * ms).take_while(|t| *t < next && *t <= e).collect()
				};
				for t in times.into_iter().filter(|t| *t >= s && *t <= e && *t < next) {
					let tf = t as f64;
					let lt = local::from_unix_ms(t);
					out.push(if t == day && lt.month == 1 && lt.day == 1 {
						year_tick(lt.year, tf, Kind::Year)
					} else if t == day {
						Tick { t: tf, label: format::weekday_month_day(tf), kind: Kind::Date }
					} else {
						let label = if ms >= 60_000 { format::clock_minutes(tf) } else { format::clock(tf, false) };
						Tick { t: tf, label, kind: Kind::Time }
					});
				}
				day = next;
			}
		}
		Step::Days(n) => {
			let (mut y, mut m) = (first.year, first.month);
			while local::midnight_unix_ms(y, m, 1) <= e {
				let dim = days_in_month(y, m);
				for d in (1..=dim).step_by(n as usize).filter(|d| d - 1 + n <= dim) {
					let t = local::midnight_unix_ms(y, m, d);
					if in_view(t) {
						let tf = t as f64;
						out.push(if m == 1 && d == 1 { year_tick(y, tf, Kind::Year) } else { Tick { t: tf, label: format::month_day(tf), kind: Kind::Date } });
					}
				}
				(y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
			}
		}
		Step::Months(n) => {
			let mut y = first.year;
			while local::midnight_unix_ms(y, 1, 1) <= e {
				for m in (1..=12).step_by(n as usize) {
					let t = local::midnight_unix_ms(y, m, 1);
					if in_view(t) {
						out.push(if m == 1 { year_tick(y, t as f64, Kind::Year) } else { Tick { t: t as f64, label: format::month_name(m), kind: Kind::Date } });
					}
				}
				y += 1;
			}
		}
		Step::Years(n) => {
			let mut y = first.year;
			loop {
				let t = local::midnight_unix_ms(y, 1, 1);
				if t > e {
					break;
				}
				if in_view(t) {
					out.push(year_tick(y, t as f64, if y.rem_euclid(n as i32) == 0 { Kind::Year } else { Kind::OffStepYear }));
				}
				y += 1;
			}
		}
	}
	out
}

/// Which labels to draw, given each one's left edge and width (in the same units, in time order): labels never
/// overlap, and where two would, the one of the higher kind stays (years first), else the earlier one.
pub fn place(lefts: &[f32], widths: &[f32], kinds: &[Kind], gap: f32) -> Vec<bool> {
	let mut order: Vec<usize> = (0..lefts.len()).collect();
	order.sort_by(|a, b| kinds[*b].cmp(&kinds[*a]).then(a.cmp(b)));
	let mut taken: Vec<(f32, f32)> = Vec::new();
	let mut keep = vec![false; lefts.len()];
	for i in order {
		let (l, r) = (lefts[i] - gap, lefts[i] + widths[i] + gap);
		if taken.iter().all(|(a, b)| r <= *a || l >= *b) {
			taken.push((l, r));
			keep[i] = true;
		}
	}
	keep
}

#[cfg(test)]
mod tests {
	use super::*;

	fn at(y: i32, m: u32, d: u32) -> f64 {
		local::midnight_unix_ms(y, m, d) as f64
	}

	#[test]
	fn steps_have_room_at_every_zoom_level() {
		for ms in super::super::render::ZOOM_LEVELS {
			for ppp in [1.0, 1.5, 2.0] {
				let step = pick_step(ms as f64, ppp);
				assert!(step.min_ms() / ms as f64 >= step.room() * ppp, "{ms} {ppp} {step:?}");
			}
		}
		// The widest zoom level (a week per device pixel) labels every year, or every other one on a high-DPI screen.
		assert_eq!(pick_step(604_800_000.0, 1.0), Step::Years(1));
		assert_eq!(pick_step(604_800_000.0, 2.0), Step::Years(2));
		assert!(matches!(pick_step(4.0 * 3_600_000.0, 1.0), Step::Months(1)));
	}

	#[test]
	fn every_year_boundary_is_a_tick_at_every_step() {
		let (s, e) = (at(1999, 11, 3) + 5.0, at(2031, 2, 3));
		for step in STEPS.iter().copied().filter(|s| s.min_ms() >= DAY) {
			let years: Vec<String> = ticks(s, e, step).into_iter().filter(|t| t.kind >= Kind::OffStepYear).map(|t| t.label).collect();
			assert_eq!(years, (2000..=2031).map(|y| y.to_string()).collect::<Vec<_>>(), "{step:?}");
		}
		// Seconds apart, around a new year.
		let ny = at(2027, 1, 1);
		let t = ticks(ny - 20_000.0, ny + 20_000.0, Step::Fixed(10_000));
		assert_eq!(t.len(), 5);
		assert_eq!(t[2], Tick { t: ny, label: "2027".into(), kind: Kind::Year });
		assert_eq!(t[1].kind, Kind::Time);
	}

	#[test]
	fn calendar_steps() {
		let t = ticks(at(2026, 1, 15), at(2026, 3, 2), Step::Days(7));
		let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
		assert_eq!(labels, ["Jan 15", "Jan 22", "Feb 1", "Feb 8", "Feb 15", "Feb 22", "Mar 1"]);
		// Every other day, but never the 31st (a day from the 1st) or Feb 29 in a leap year.
		let t = ticks(at(2026, 2, 26), at(2026, 3, 4), Step::Days(2));
		let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
		assert_eq!(labels, ["Feb 27", "Mar 1", "Mar 3"]);
		let t = ticks(at(2028, 2, 26), at(2028, 4, 2), Step::Days(2));
		assert!(!t.iter().any(|t| t.label == "Feb 29" || t.label == "Mar 31"));
		let t = ticks(at(2025, 11, 1), at(2026, 5, 1) - 1.0, Step::Months(2));
		let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
		assert_eq!(labels, ["Nov", "2026", "Mar"]);
		let t = ticks(at(2026, 3, 7) + 1.0, at(2026, 3, 9) + 1.0, Step::Fixed(43_200_000));
		let labels: Vec<&str> = t.iter().map(|t| t.label.as_str()).collect();
		assert_eq!(labels, ["12:00 PM", "Sun, Mar 8", "12:00 PM", "Mon, Mar 9"], "including a day of 23 hours in North America");
	}

	#[test]
	fn placement_prefers_years() {
		let keep = place(&[0.0, 10.0, 30.0, 60.0], &[25.0, 25.0, 25.0, 25.0], &[Kind::Time, Kind::Year, Kind::Date, Kind::Date], 2.0);
		assert_eq!(keep, [false, true, false, true]);
	}
}
