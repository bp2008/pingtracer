//! A process-wide monotonic clock in Unix epoch milliseconds.
//!
//! The clock is anchored to the wall clock once, at first use, and then advanced by a monotonic timer ([`Instant`]), so it
//! never jumps backwards when the system clock is adjusted.  Every timestamp the monitoring engine records and every "now"
//! sent to the user interface comes from this clock, which keeps recorded data and the live edge of the graph consistent.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

// `OnceLock` is Rust's thread-safe "initialize on first use" cell (like a static readonly field with a lazy initializer).
static ANCHOR: OnceLock<(i64, Instant)> = OnceLock::new();

fn anchor() -> &'static (i64, Instant) {
	ANCHOR.get_or_init(|| (wall_clock_unix_ms(), Instant::now()))
}

/// The current time in Unix epoch milliseconds (monotonic).
pub fn now_unix_ms() -> i64 {
	let (unix, instant) = anchor();
	unix + instant.elapsed().as_millis() as i64
}

/// The system's wall clock in Unix epoch milliseconds (may jump).
pub fn wall_clock_unix_ms() -> i64 {
	match SystemTime::now().duration_since(UNIX_EPOCH) {
		Ok(d) => d.as_millis() as i64,
		Err(_) => 0,
	}
}

/// Local calendar times, for file names, log lines and day boundaries.
pub mod local {
	/// A broken-down local time.
	#[derive(Clone, Copy, Debug)]
	pub struct LocalTime {
		pub year: i32,
		pub month: u32,
		pub day: u32,
		pub hour: u32,
		pub minute: u32,
		pub second: u32,
	}

	/// Converts Unix milliseconds to local time, using the operating system's time zone rules (including daylight saving
	/// time as it applied on that date).
	pub fn from_unix_ms(unix_ms: i64) -> LocalTime {
		imp::from_unix_ms(unix_ms)
	}

	/// The Unix milliseconds of the first instant of the local calendar day containing `unix_ms`.
	pub fn day_start_unix_ms(unix_ms: i64) -> i64 {
		let t = from_unix_ms(unix_ms);
		imp::to_unix_ms(t.year, t.month, t.day, 0, 0, 0)
	}

	/// The Unix milliseconds of the first instant of the local calendar day after the one containing `unix_ms`.
	pub fn next_midnight_unix_ms(unix_ms: i64) -> i64 {
		let t = from_unix_ms(unix_ms);
		let (y, m, d) = next_day(t.year, t.month, t.day);
		imp::to_unix_ms(y, m, d, 0, 0, 0)
	}

	/// The Unix milliseconds of the first instant of a local calendar day.
	pub fn midnight_unix_ms(year: i32, month: u32, day: u32) -> i64 {
		imp::to_unix_ms(year, month, day, 0, 0, 0)
	}

	/// The Unix milliseconds of a local clock hour (hh:00:00) of a day.
	pub fn hour_unix_ms(year: i32, month: u32, day: u32, hour: u32) -> i64 {
		imp::to_unix_ms(year, month, day, hour, 0, 0)
	}

	/// The local time zone's offset from UTC at `unix_ms`, in minutes (e.g. -420 for UTC-07:00).
	pub fn utc_offset_minutes(unix_ms: i64) -> i32 {
		let t = from_unix_ms(unix_ms);
		let local_as_utc_s = days_from_civil(t.year, t.month, t.day) * 86_400 + (t.hour * 3600 + t.minute * 60 + t.second) as i64;
		((local_as_utc_s - unix_ms.div_euclid(1000)) as f64 / 60.0).round() as i32
	}

	/// The Unix milliseconds of the next start of a local clock hour (hh:00:00) after `unix_ms`.
	pub fn next_hour_unix_ms(unix_ms: i64) -> i64 {
		let offset = utc_offset_minutes(unix_ms) as i64 * 60_000;
		((unix_ms + offset).div_euclid(3_600_000) + 1) * 3_600_000 - offset
	}

	/// Days from 1970-01-01 to the given date of the proleptic Gregorian calendar.
	fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
		let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
		let era = y.div_euclid(400);
		let yoe = y - era * 400;
		let m = m as i64;
		let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d as i64 - 1;
		let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
		era * 146_097 + doe - 719_468
	}

	fn days_in_month(y: i32, m: u32) -> u32 {
		match m {
			1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
			4 | 6 | 9 | 11 => 30,
			_ if (y % 4 == 0 && y % 100 != 0) || y % 400 == 0 => 29,
			_ => 28,
		}
	}

	fn next_day(y: i32, m: u32, d: u32) -> (i32, u32, u32) {
		if d < days_in_month(y, m) {
			(y, m, d + 1)
		} else if m < 12 {
			(y, m + 1, 1)
		} else {
			(y + 1, 1, 1)
		}
	}

	#[cfg(windows)]
	mod imp {
		use super::LocalTime;
		use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
		use windows_sys::Win32::System::Time::{
			FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTimeEx, TzSpecificLocalTimeToSystemTimeEx,
		};

		/// 100-nanosecond intervals between 1601-01-01 (the FILETIME epoch) and 1970-01-01.
		const EPOCH_DIFF: i64 = 116_444_736_000_000_000;

		fn to_filetime(unix_ms: i64) -> FILETIME {
			let v = (unix_ms * 10_000 + EPOCH_DIFF) as u64;
			FILETIME { dwLowDateTime: v as u32, dwHighDateTime: (v >> 32) as u32 }
		}

		fn from_filetime(ft: &FILETIME) -> i64 {
			let v = ((ft.dwHighDateTime as u64) << 32 | ft.dwLowDateTime as u64) as i64;
			(v - EPOCH_DIFF) / 10_000
		}

		pub fn from_unix_ms(unix_ms: i64) -> LocalTime {
			// `unsafe` marks calls into C functions, which Rust cannot check; the arguments here are plain structs on the stack.
			unsafe {
				let ft = to_filetime(unix_ms.max(0));
				let mut utc: SYSTEMTIME = std::mem::zeroed();
				let mut local: SYSTEMTIME = std::mem::zeroed();
				FileTimeToSystemTime(&ft, &mut utc);
				// A null time zone means the current one, with the daylight saving rules for the given year.
				if SystemTimeToTzSpecificLocalTimeEx(std::ptr::null(), &utc, &mut local) == 0 {
					local = utc;
				}
				LocalTime {
					year: local.wYear as i32,
					month: local.wMonth as u32,
					day: local.wDay as u32,
					hour: local.wHour as u32,
					minute: local.wMinute as u32,
					second: local.wSecond as u32,
				}
			}
		}

		pub fn to_unix_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
			unsafe {
				let local = SYSTEMTIME {
					wYear: year as u16,
					wMonth: month as u16,
					wDayOfWeek: 0,
					wDay: day as u16,
					wHour: hour as u16,
					wMinute: minute as u16,
					wSecond: second as u16,
					wMilliseconds: 0,
				};
				let mut utc: SYSTEMTIME = std::mem::zeroed();
				if TzSpecificLocalTimeToSystemTimeEx(std::ptr::null(), &local, &mut utc) == 0 {
					utc = local;
				}
				let mut ft: FILETIME = std::mem::zeroed();
				SystemTimeToFileTime(&utc, &mut ft);
				from_filetime(&ft)
			}
		}
	}

	#[cfg(target_arch = "wasm32")]
	mod imp {
		//! JavaScript's Date: the browser's time zone.
		use super::LocalTime;
		use js_sys::Date;

		pub fn from_unix_ms(unix_ms: i64) -> LocalTime {
			let d = Date::new(&(unix_ms as f64).into());
			LocalTime { year: d.get_full_year() as i32, month: d.get_month() + 1, day: d.get_date(), hour: d.get_hours(), minute: d.get_minutes(), second: d.get_seconds() }
		}

		pub fn to_unix_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
			Date::new_with_year_month_day_hr_min_sec(year as u32, month as i32 - 1, day as i32, hour as i32, minute as i32, second as i32).get_time() as i64
		}
	}

	#[cfg(unix)]
	mod imp {
		//! The C library's localtime_r and mktime, which follow the system time zone (/etc/localtime, or the TZ
		//! environment variable) with its daylight saving rules for each date.
		use super::LocalTime;

		pub fn from_unix_ms(unix_ms: i64) -> LocalTime {
			let t = unix_ms.div_euclid(1000) as libc::time_t;
			// SAFETY: localtime_r writes one tm (plain data, valid when zeroed) and returns null on failure.
			unsafe {
				let mut tm: libc::tm = std::mem::zeroed();
				if libc::localtime_r(&t, &mut tm).is_null() {
					libc::gmtime_r(&t, &mut tm);
				}
				LocalTime {
					year: tm.tm_year + 1900,
					month: (tm.tm_mon + 1) as u32,
					day: tm.tm_mday as u32,
					hour: tm.tm_hour as u32,
					minute: tm.tm_min as u32,
					second: tm.tm_sec as u32,
				}
			}
		}

		pub fn to_unix_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
			// SAFETY: mktime reads and normalizes one tm (plain data, valid when zeroed).
			unsafe {
				let mut tm: libc::tm = std::mem::zeroed();
				tm.tm_year = year - 1900;
				tm.tm_mon = month as i32 - 1;
				tm.tm_mday = day as i32;
				tm.tm_hour = hour as i32;
				tm.tm_min = minute as i32;
				tm.tm_sec = second as i32;
				tm.tm_isdst = -1; // let the time zone rules say whether daylight saving time applies
				libc::mktime(&mut tm) as i64 * 1000
			}
		}
	}
}

#[cfg(all(test, unix))]
mod tests {
	use super::local::*;

	/// Local times and day boundaries in a zone with daylight saving time, including the 23- and 25-hour days.
	#[test]
	fn denver_time_zone() {
		// SAFETY: this test is the only one that uses the time zone; tzset makes the C library read TZ again.
		unsafe {
			std::env::set_var("TZ", "America/Denver");
		}
		unsafe extern "C" {
			fn tzset();
		}
		unsafe { tzset() };
		let t = from_unix_ms(1_782_907_200_000); // 2026-07-01 12:00 UTC
		assert_eq!((t.year, t.month, t.day, t.hour, t.minute), (2026, 7, 1, 6, 0)); // MDT, UTC-6
		let t = from_unix_ms(1_796_126_400_000); // 2026-12-01 12:00 UTC
		assert_eq!((t.year, t.month, t.day, t.hour), (2026, 12, 1, 5)); // MST, UTC-7
		// 2026-03-08 (daylight saving time starts): midnight is 07:00 UTC, and the next midnight 23 hours later.
		assert_eq!(day_start_unix_ms(1_772_996_400_000), 1_772_953_200_000);
		assert_eq!(next_midnight_unix_ms(1_772_996_400_000), 1_773_036_000_000);
		// 2026-11-01 (it ends): a 25-hour day.
		assert_eq!(next_midnight_unix_ms(1_793_512_800_000) - 1_793_512_800_000, 25 * 3_600_000);
		assert_eq!(next_midnight_unix_ms(1_793_512_800_000), 1_793_602_800_000);
	}
}
