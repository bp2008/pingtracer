//! Text for times, spans, sizes and rates (a port of the Vue interface's format.js and pingRate.js).  Times are
//! shown in the local time zone, with clock.rs's conversions (the standard library has none).

use crate::clock::local;

const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
const WEEKDAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

fn trim(v: f64) -> String {
	if v >= 10.0 || v.fract() == 0.0 {
		format!("{}", v.round())
	} else {
		let s = format!("{v:.1}");
		s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
	}
}

/// A duration, compactly: "250 ms", "1.5 s", "12 min", "3.2 h", "4 days", "2.5 years".
pub fn span(ms: f64) -> String {
	if ms < 1000.0 {
		return format!("{} ms", ms.round());
	}
	let s = ms / 1000.0;
	if s < 60.0 {
		return format!("{} s", trim(s));
	}
	let m = s / 60.0;
	if m < 60.0 {
		return format!("{} min", trim(m));
	}
	let h = m / 60.0;
	if h < 48.0 {
		return format!("{} h", trim(h));
	}
	let d = h / 24.0;
	if d < 365.0 {
		return format!("{} days", trim(d));
	}
	format!("{} years", trim(d / 365.2425))
}

/// "Mar" for 3.
pub fn month_name(month: u32) -> String {
	MONTHS[(month as usize).clamp(1, 12) - 1].to_string()
}

pub fn local_time(ms: f64) -> local::LocalTime {
	local::from_unix_ms(ms.floor() as i64)
}

/// "3:04:05 PM", with milliseconds if asked.
pub fn clock(ms: f64, with_ms: bool) -> String {
	let t = local_time(ms);
	let h12 = if t.hour % 12 == 0 { 12 } else { t.hour % 12 };
	let ampm = if t.hour < 12 { "AM" } else { "PM" };
	if with_ms {
		let millis = (ms.floor() as i64).rem_euclid(1000);
		format!("{h12}:{:02}:{:02}.{millis:03} {ampm}", t.minute, t.second)
	} else {
		format!("{h12}:{:02}:{:02} {ampm}", t.minute, t.second)
	}
}

/// "3:04 PM".
pub fn clock_minutes(ms: f64) -> String {
	let t = local_time(ms);
	let h12 = if t.hour % 12 == 0 { 12 } else { t.hour % 12 };
	format!("{h12}:{:02} {}", t.minute, if t.hour < 12 { "AM" } else { "PM" })
}

/// "Dec 15".
pub fn month_day(ms: f64) -> String {
	let t = local_time(ms);
	format!("{} {}", MONTHS[(t.month as usize).clamp(1, 12) - 1], t.day)
}

/// The day of the week of a date (0 = Sunday).
pub fn weekday(year: i32, month: u32, day: u32) -> usize {
	// Days since 1970-01-01 (a Thursday), by the civil-from-days algorithm in reverse.
	let (y, m) = if month <= 2 { (year - 1, month + 9) } else { (year, month - 3) };
	let era = y.div_euclid(400);
	let yoe = y - era * 400;
	let doy = (153 * m as i32 + 2) / 5 + day as i32 - 1;
	let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
	let days = era as i64 * 146097 + doe as i64 - 719468;
	((days + 4).rem_euclid(7)) as usize
}

/// "Mon, Dec 15".
pub fn weekday_month_day(ms: f64) -> String {
	let t = local_time(ms);
	format!("{}, {}", WEEKDAYS[weekday(t.year, t.month, t.day)], month_day(ms))
}

/// "2026-12-15".
pub fn date_iso(ms: f64) -> String {
	let t = local_time(ms);
	format!("{}-{}-{}", t.year, t.month, t.day)
}

fn same_day(a: f64, b: f64) -> bool {
	let (x, y) = (local_time(a), local_time(b));
	x.year == y.year && x.month == y.month && x.day == y.day
}

/// The date of `ms` as needed beside a clock time, seen at `now`: nothing for today, "Dec 15" for another day this
/// year, "Dec 15, 2003" for another year.
pub fn day_label(ms: f64, now: f64) -> String {
	if same_day(ms, now) {
		String::new()
	} else if local_time(ms).year == local_time(now).year {
		month_day(ms)
	} else {
		format!("{}, {}", month_day(ms), local_time(ms).year)
	}
}

/// The time range covered by one graph column.
pub fn column_range(start: f64, end: f64, ms_per_col: f64, now: f64) -> String {
	let date = day_label(start, now);
	let date = if date.is_empty() { date } else { format!("{date}, ") };
	if ms_per_col < 1000.0 {
		format!("{date}{}", clock(start, true))
	} else if ms_per_col == 1000.0 {
		format!("{date}{}", clock(start, false))
	} else if same_day(start, end - 1.0) {
		format!("{date}{} – {}  ({})", clock(start, false), clock(end, false), span(end - start))
	} else {
		// Columns of a day or more (or across midnight): both ends dated.
		let end_date = match day_label(end, now) {
			d if d.is_empty() => String::new(),
			d => format!("{d}, "),
		};
		format!("{date}{} – {end_date}{}  ({})", clock_minutes(start), clock_minutes(end), span(end - start))
	}
}

/// "Dec 15, 2026 3:04 PM".
pub fn date_time(ms: f64) -> String {
	let t = local_time(ms);
	format!("{}, {} {}", month_day(ms), t.year, clock_minutes(ms))
}

pub fn bytes(n: f64) -> String {
	if n < 1024.0 {
		format!("{n} B")
	} else if n < 1024.0 * 1024.0 {
		format!("{:.1} KB", n / 1024.0)
	} else if n < 1024.0 * 1024.0 * 1024.0 {
		format!("{:.1} MB", n / 1024.0 / 1024.0)
	} else {
		format!("{:.2} GB", n / 1024.0 / 1024.0 / 1024.0)
	}
}

const DAY: i64 = 86400;

/// A data retention period in seconds: "6 hours", "1 week", "2.5 days".
pub fn retention(sec: i64) -> String {
	match sec {
		3600 => "1 hour".into(),
		DAY => "1 day".into(),
		x if x == 7 * DAY => "1 week".into(),
		x if x == 365 * DAY => "1 year".into(),
		_ if sec >= DAY => format!("{} days", trim_fixed(sec as f64 / DAY as f64)),
		_ => format!("{} hours", trim_fixed(sec as f64 / 3600.0)),
	}
}

fn trim_fixed(v: f64) -> String {
	let s = format!("{v:.1}");
	s.strip_suffix(".0").map(str::to_string).unwrap_or(s)
}

/// The choices for "Keep graph data for", in seconds, ascending (with `current` if it is not one of them).
pub fn retention_choices(current: i64) -> Vec<i64> {
	let mut v = vec![3600, 6 * 3600, DAY, 3 * DAY, 7 * DAY, 30 * DAY, 90 * DAY, 365 * DAY];
	if current > 0 && !v.contains(&current) {
		v.push(current);
	}
	v.sort();
	v
}

/// A data rate in bytes per second: "850 B/s", "12.4 KB/s".
pub fn rate(bps: f64) -> String {
	let v = bps.max(0.0);
	if v < 1000.0 {
		format!("{} B/s", v.round())
	} else if v < 1e6 {
		format!("{} KB/s", trim(v / 1000.0))
	} else if v < 1e9 {
		format!("{} MB/s", trim(v / 1e6))
	} else {
		format!("{} GB/s", trim(v / 1e9))
	}
}

/// A percentage of loss: "0%", "<0.1%", "2.5%", "40%".
pub fn pct(p: f64) -> String {
	if p == 0.0 {
		"0%".into()
	} else if p < 0.1 {
		"<0.1%".into()
	} else if p < 10.0 {
		format!("{p:.1}%")
	} else {
		format!("{}%", p.round())
	}
}

// ----- Ping rates -----
// A configuration's ping rate is `pingIntervalMs`: milliseconds between pings.  The editor sets it with a rate slider, or
// as a number of milliseconds.  The slider's positions, left to right: 10 down to 2 seconds per ping, then 1 to 10 pings
// per second (position n > 0 sends n pings per second; n <= 0, one ping every 2 - n seconds).

pub const SLIDER_MIN: i32 = -8;
pub const SLIDER_MAX: i32 = 10;
pub const MIN_INTERVAL_MS: i64 = 100;
pub const MAX_INTERVAL_MS: i64 = 86_400_000;

pub fn slider_to_interval_ms(pos: i32) -> i64 {
	if pos > 0 { MIN_INTERVAL_MS.max(1000 / pos as i64) } else { (2 - pos) as i64 * 1000 }
}

pub fn slider_label(pos: i32) -> String {
	if pos > 0 {
		format!("{pos} ping{}/sec", if pos == 1 { "" } else { "s" })
	} else {
		format!("{} sec/ping", 2 - pos)
	}
}

/// The slider position nearest to an interval (1 ping per second for none).
pub fn interval_ms_to_slider(ms: i64) -> i32 {
	if ms <= 0 {
		return 1;
	}
	let mut best = 1;
	let mut best_dist = f64::INFINITY;
	for pos in (SLIDER_MIN..=SLIDER_MAX).rev() {
		let dist = (slider_to_interval_ms(pos) as f64 / ms as f64).ln().abs();
		if dist < best_dist {
			best = pos;
			best_dist = dist;
		}
	}
	best
}

pub fn is_slider_interval(ms: i64) -> bool {
	slider_to_interval_ms(interval_ms_to_slider(ms)) == ms
}

/// An interval as a rate: "4 pings/sec", "1 ping/sec", "2.5 sec/ping", "paused".
pub fn describe_interval_ms(ms: i64) -> String {
	if ms <= 0 {
		return "paused".into();
	}
	if ms < 1000 {
		return format!("{} pings/sec", trim_fixed(1000.0 / ms as f64));
	}
	if ms == 1000 {
		return "1 ping/sec".into();
	}
	let units = [(86_400_000, "day"), (3_600_000, "hr"), (60_000, "min"), (1000, "sec")];
	let (size, unit) = units.iter().find(|(size, _)| ms >= *size).copied().unwrap_or((1000, "sec"));
	let v = ms as f64 / size as f64;
	let s = format!("{v:.2}");
	let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
	format!("{s} {unit}/ping")
}

/// A file or folder in a folder of the server, whose system may be another than this one (a browser's).
pub fn path_in(folder: &str, name: &str) -> String {
	let separator = if folder.contains('\\') { '\\' } else { '/' };
	format!("{}{separator}{name}", folder.trim_end_matches(separator))
}

/// Whether a path of the server is a folder, or in it.
pub fn is_path_in(path: &str, folder: &str) -> bool {
	let folder = folder.trim_end_matches(['/', '\\']);
	path.strip_prefix(folder).is_some_and(|rest| rest.is_empty() || rest.starts_with(['/', '\\']))
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn spans() {
		assert_eq!(span(250.0), "250 ms");
		assert_eq!(span(1500.0), "1.5 s");
		assert_eq!(span(12.0 * 60_000.0), "12 min");
		assert_eq!(span(96.0 * 3_600_000.0), "4 days");
		assert_eq!(span(913.0 * 86_400_000.0), "2.5 years");
	}

	#[test]
	fn column_ranges() {
		let now = local::midnight_unix_ms(2026, 12, 17) as f64 + 3_600_000.0;
		let t = local::hour_unix_ms(2003, 3, 8, 16) as f64;
		assert_eq!(column_range(t, t + 60_000.0, 60_000.0, now), "Mar 8, 2003, 4:00:00 PM – 4:01:00 PM  (1 min)");
		let t = local::hour_unix_ms(2026, 3, 8, 16) as f64;
		assert_eq!(column_range(t, t + 7.0 * 86_400_000.0, 7.0 * 86_400_000.0, now), "Mar 8, 4:00 PM – Mar 15, 4:00 PM  (7 days)");
		assert_eq!(column_range(now, now + 1000.0, 1000.0, now), "1:00:00 AM");
	}

	#[test]
	fn weekdays() {
		assert_eq!(weekday(1970, 1, 1), 4);
		assert_eq!(weekday(2026, 12, 15), 2);
	}

	#[test]
	fn rates() {
		// Left to right, each rate once: 10 down to 2 seconds per ping, then 1 to 10 pings per second.
		let labels: Vec<String> = (SLIDER_MIN..=SLIDER_MAX).map(slider_label).collect();
		assert_eq!(labels.first().unwrap(), "10 sec/ping");
		assert_eq!(labels[7..10], ["3 sec/ping", "2 sec/ping", "1 ping/sec"]);
		assert_eq!(labels.last().unwrap(), "10 pings/sec");
		let ms: Vec<i64> = (SLIDER_MIN..=SLIDER_MAX).map(slider_to_interval_ms).collect();
		assert!(ms.windows(2).all(|w| w[0] > w[1]), "{ms:?}");
		for pos in SLIDER_MIN..=SLIDER_MAX {
			assert_eq!(interval_ms_to_slider(slider_to_interval_ms(pos)), pos);
		}
		assert_eq!(interval_ms_to_slider(1000), 1);
		assert_eq!(interval_ms_to_slider(250), 4);
		assert_eq!(interval_ms_to_slider(5000), -3);
		assert_eq!(interval_ms_to_slider(0), 1);
		assert!(!is_slider_interval(0));
		assert_eq!(describe_interval_ms(2500), "2.5 sec/ping");
		assert_eq!(describe_interval_ms(250), "4 pings/sec");
	}

	#[test]
	fn paths_of_the_server() {
		assert_eq!(path_in(r"C:\ProgramData\PingTracer", "Event Logs"), r"C:\ProgramData\PingTracer\Event Logs");
		assert_eq!(path_in("/var/lib/pingtracer/", "Event Logs"), "/var/lib/pingtracer/Event Logs");
		assert!(is_path_in(r"C:\Data\data", r"C:\Data") && is_path_in("/a/b", "/a/") && is_path_in("/a", "/a"));
		assert!(!is_path_in(r"C:\Data2\data", r"C:\Data") && !is_path_in("/b", "/a"));
	}
}
