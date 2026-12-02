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

	#[cfg(not(windows))]
	mod imp {
		//! Without the operating system's time zone database this falls back to UTC.  (Linux and macOS support will use
		//! libc's localtime_r/mktime.)
		use super::LocalTime;

		pub fn from_unix_ms(unix_ms: i64) -> LocalTime {
			let secs = unix_ms.div_euclid(1000);
			let days = secs.div_euclid(86400);
			let rem = secs.rem_euclid(86400) as u32;
			let (y, m, d) = civil_from_days(days);
			LocalTime { year: y, month: m, day: d, hour: rem / 3600, minute: rem / 60 % 60, second: rem % 60 }
		}

		pub fn to_unix_ms(year: i32, month: u32, day: u32, hour: u32, minute: u32, second: u32) -> i64 {
			let days = days_from_civil(year, month, day);
			(days * 86400 + (hour * 3600 + minute * 60 + second) as i64) * 1000
		}

		// Howard Hinnant's algorithms for the proleptic Gregorian calendar.
		fn civil_from_days(z: i64) -> (i32, u32, u32) {
			let z = z + 719_468;
			let era = z.div_euclid(146_097);
			let doe = z.rem_euclid(146_097);
			let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
			let y = yoe + era * 400;
			let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
			let mp = (5 * doy + 2) / 153;
			let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
			let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
			((if m <= 2 { y + 1 } else { y }) as i32, m, d)
		}

		fn days_from_civil(y: i32, m: u32, d: u32) -> i64 {
			let y = if m <= 2 { y as i64 - 1 } else { y as i64 };
			let era = y.div_euclid(400);
			let yoe = y.rem_euclid(400);
			let mp = if m > 2 { m - 3 } else { m + 9 } as i64;
			let doy = (153 * mp + 2) / 5 + d as i64 - 1;
			let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
			era * 146_097 + doe - 719_468
		}
	}
}
