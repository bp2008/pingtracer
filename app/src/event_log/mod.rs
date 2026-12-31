//! The event log: the significant network events of a running configuration (outages, packet loss and latency episodes,
//! route changes, hourly statistics), written to a text file per configuration in the data folder's `Event Logs` folder,
//! and shown in the application's own log.  README.txt (written to that folder too) describes the format.  The files share
//! the log size limit with the application's log (see log_budget.rs).
//!
//! Session listeners only queue results.  A timer calls [`EventLog::tick`] every second, which analyzes the results whose
//! outcome is certain (sent longer ago than the ping timeout) in the order they were sent, and writes the lines.

mod analyzer;

use crate::clock::{self, local};
use crate::configs::PingConfiguration;
use crate::log_budget::{self, LogFile};
use crate::storage::records::RouteEventKind;
use crate::storage::session::{MonitoringSession, SessionEvent, SessionListener, SessionMode, SessionState};
use analyzer::{HostAnalyzer, Item, Line};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

/// The folder, in the data folder, that holds the event logs.
pub use crate::shared::EVENT_LOGS_FOLDER as FOLDER_NAME;
const README: &str = include_str!("README.txt");
/// How the first line of every event log begins; the configuration's name and "(id <guid>)" follow.
const TITLE: &str = "# PingTracer event log of the configuration ";
/// How the comment begins that follows the header of a file whose oldest lines were deleted.
const TRIMMED: &str = "# Older lines were deleted";
/// A longer header than this is not one of ours.
const MAX_HEADER_BYTES: u64 = 65536;
/// Results are analyzed this long after their ping's timeout.
const SETTLE_MS: i64 = 1500;
/// The events also shown in the application's log.
const SHOWN_KINDS: [&str; 7] = ["OUTAGE", "OUTAGE_END", "LOSS", "LOSS_END", "LATENCY", "LATENCY_END", "ROUTE"];
const EOL: &str = if cfg!(windows) { "\r\n" } else { "\n" };

/// The end of the names that earlier versions gave to full files.
const OLDER: &str = " (older)";

/// Held while writing to an event log or replacing one.
static WRITING: Mutex<()> = Mutex::new(());

pub struct EventLog {
	inner: Mutex<Inner>,
	ui_log: Arc<dyn Fn(String) + Send + Sync>,
}

struct Inner {
	file: Output,
	/// While the file is written: lines from this time on go into it.
	writing_since: Option<i64>,
	hosts: Vec<HostEntry>,
	/// Lines from outside the analyzers, held until the analyzers have caught up with their time.
	notes: Vec<Line>,
	utc_offset: Option<i32>,
	/// START was logged, and STOP not yet.
	started: bool,
}

struct HostEntry {
	session_id: u32,
	queue: Arc<Mutex<Vec<Item>>>,
	analyzer: HostAnalyzer,
}

impl EventLog {
	/// Events only go to `ui_log` until [`EventLog::set_writing`] turns on writing the configuration's file.
	pub fn new(config: &PingConfiguration, ui_log: Arc<dyn Fn(String) + Send + Sync>) -> EventLog {
		EventLog::new_in(directory(), config, ui_log)
	}

	fn new_in(dir: PathBuf, config: &PingConfiguration, ui_log: Arc<dyn Fn(String) + Send + Sync>) -> EventLog {
		let file = Output {
			dir,
			guid: config.guid.clone(),
			name: config.display_name.clone(),
			path: None,
			readme_checked: false,
			failed: false,
		};
		EventLog { inner: Mutex::new(Inner { file, writing_since: None, hosts: Vec::new(), notes: Vec::new(), utc_offset: None, started: false }), ui_log }
	}

	/// Starts or stops writing the file, at any time.  During a run, the file gets a START line (with `start_fields`: see
	/// [`EventLog::start`]) and a HOST line for each of `hosts` when writing starts, and a STOP line when it stops, so that
	/// the file never seems to tell of times it does not.
	pub fn set_writing(&self, on: bool, start_fields: &str, hosts: &[(String, IpAddr)]) {
		let now = clock::now_unix_ms();
		let mut inner = self.inner.lock().unwrap();
		if on == inner.writing_since.is_some() {
			return;
		}
		if on {
			inner.writing_since = Some(now);
			if inner.started {
				inner.notes.push(start_line(now, start_fields));
				inner.notes.extend(hosts.iter().map(|(h, ip)| Line { time: now, host: host_column(h), kind: "HOST", fields: format!("ip={ip}") }));
			}
			return;
		}
		if inner.started {
			// (The notes stay, for the application's own log.)
			let mut lines: Vec<Line> = inner.notes.clone();
			lines.push(Line { time: now, host: "-".into(), kind: "STOP", fields: String::new() });
			self.write(&mut inner, &mut lines);
		}
		inner.writing_since = None;
	}

	/// Logs a line about the whole configuration (host "-") or one host, now.
	pub fn note(&self, host: &str, kind: &'static str, fields: impl Into<String>) {
		let line = Line { time: clock::now_unix_ms(), host: host_column(host), kind, fields: fields.into() };
		self.inner.lock().unwrap().notes.push(line);
	}

	/// Logs the START line (adding the time zone and version to `fields`).
	pub fn start(&self, fields: &str) {
		let now = clock::now_unix_ms();
		let offset = local::utc_offset_minutes(now);
		{
			let mut inner = self.inner.lock().unwrap();
			inner.utc_offset = Some(offset);
			inner.started = true;
		}
		self.inner.lock().unwrap().notes.push(start_line(now, fields));
	}

	/// Starts following a session; returns the listener to attach to it.
	pub fn add_session(&self, session: &Arc<MonitoringSession>) -> Arc<dyn SessionListener> {
		let mut inner = self.inner.lock().unwrap();
		if let Some(e) = inner.hosts.iter().find(|e| e.session_id == session.id) {
			return Arc::new(Listener { queue: Arc::clone(&e.queue) });
		}
		let queue = Arc::new(Mutex::new(Vec::new()));
		// The slot's host now: a monitor starts following a slot when its host was put in it, and stops before it changes.
		let (target, key, mode) = {
			let st = session.lock();
			(st.target, st.host_key.clone(), st.mode)
		};
		let analyzer = HostAnalyzer::new(&host_column(&key), mode == SessionMode::TraceRoute, Some(target), clock::now_unix_ms());
		inner.hosts.push(HostEntry { session_id: session.id, queue: Arc::clone(&queue), analyzer });
		Arc::new(Listener { queue })
	}

	/// Stops following a session (whose monitor has stopped), closing what is open for it.
	pub fn remove_session(&self, session_id: u32, reason: &str) {
		let mut inner = self.inner.lock().unwrap();
		let Some(i) = inner.hosts.iter().position(|e| e.session_id == session_id) else { return };
		let mut e = inner.hosts.remove(i);
		let items = std::mem::take(&mut *e.queue.lock().unwrap());
		e.analyzer.push(items);
		let lines = e.analyzer.finish(clock::now_unix_ms(), reason);
		inner.notes.extend(lines);
	}

	/// Analyzes the results that are all in (sent more than `timeout_ms` ago, plus a margin) and writes the lines.
	pub fn tick(&self, timeout_ms: i64) {
		let cutoff = clock::now_unix_ms() - timeout_ms - SETTLE_MS;
		let mut inner = self.inner.lock().unwrap();
		let mut lines = Vec::new();
		for e in &mut inner.hosts {
			let items = std::mem::take(&mut *e.queue.lock().unwrap());
			e.analyzer.push(items);
			lines.extend(e.analyzer.advance(cutoff));
		}
		let offset = local::utc_offset_minutes(cutoff);
		if inner.utc_offset.is_some_and(|o| o != offset) {
			lines.push(Line { time: cutoff, host: "-".into(), kind: "TIMEZONE", fields: format!("utc_offset={}", fmt_offset(offset)) });
		}
		inner.utc_offset = Some(offset);
		let notes = std::mem::take(&mut inner.notes);
		let (due, later): (Vec<Line>, Vec<Line>) = notes.into_iter().partition(|l| l.time <= cutoff);
		inner.notes = later;
		lines.extend(due);
		self.output(&mut inner, lines);
	}

	/// Ends the log of a run (after its monitors stopped): closes everything open and writes STOP.
	pub fn finish(&self) {
		let now = clock::now_unix_ms();
		let mut inner = self.inner.lock().unwrap();
		if !std::mem::take(&mut inner.started) {
			return;
		}
		let mut lines = std::mem::take(&mut inner.notes);
		for mut e in std::mem::take(&mut inner.hosts) {
			let items = std::mem::take(&mut *e.queue.lock().unwrap());
			e.analyzer.push(items);
			lines.extend(e.analyzer.finish(now, "stop"));
		}
		lines.push(Line { time: now, host: "-".into(), kind: "STOP", fields: String::new() });
		self.output(&mut inner, lines);
	}

	/// Sorts the lines, and writes those the file is to have.
	fn write(&self, inner: &mut Inner, lines: &mut [Line]) {
		lines.sort_by_key(|l| l.time);
		let Some(since) = inner.writing_since else { return };
		let text: String = lines.iter().filter(|l| l.time >= since).map(|l| l.to_text() + EOL).collect();
		if text.is_empty() {
			return;
		}
		let file = &mut inner.file;
		match file.append(&text) {
			Ok(()) => file.failed = false,
			Err(e) => {
				if !file.failed {
					(self.ui_log)(format!("Unable to write the event log file: {e}"));
				}
				file.failed = true;
			}
		}
	}

	fn output(&self, inner: &mut Inner, mut lines: Vec<Line>) {
		if lines.is_empty() {
			return;
		}
		self.write(inner, &mut lines);
		for l in lines.iter().filter(|l| SHOWN_KINDS.contains(&l.kind)) {
			(self.ui_log)(format!("{} {} {}", l.host, l.kind, l.fields));
		}
	}
}

/// The START line of a run.
fn start_line(now: i64, fields: &str) -> Line {
	let offset = fmt_offset(local::utc_offset_minutes(now));
	Line { time: now, host: "-".into(), kind: "START", fields: format!("{fields} utc_offset={offset} version={}", env!("CARGO_PKG_VERSION")) }
}

/// The folder of the event logs.
pub fn directory() -> PathBuf {
	crate::settings::data_folder().join(FOLDER_NAME)
}

/// Keeps lines from being written while a file is replaced.
pub fn lock_files() -> MutexGuard<'static, ()> {
	WRITING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The event logs in `directory`, each with its files, oldest first.  Files that do not begin with an event log's header
/// (README.txt, or anything the user keeps there) are left out.
pub fn find_files(directory: &Path) -> Vec<Vec<LogFile>> {
	let Ok(entries) = fs::read_dir(directory) else { return Vec::new() };
	let mut files: Vec<(LogFile, String)> = entries
		.flatten()
		.filter(|e| e.path().extension().is_some_and(|x| x.eq_ignore_ascii_case("txt")))
		.filter_map(|e| {
			let m = e.metadata().ok().filter(|m| m.is_file())?;
			let id = File::open(e.path()).ok().and_then(|f| read_id(&f))?;
			Some((LogFile::new(e.path(), m.len()), id))
		})
		.collect();
	// Up to 3.0.0-dev6, a file that reached 20 MB became "<name> (older).txt".
	let mut older: Vec<(LogFile, String)> = files.extract_if(.., |(f, _)| stem(&f.path).ends_with(OLDER)).collect();
	let mut logs: Vec<Vec<LogFile>> = Vec::new();
	for (f, id) in files {
		let name = stem(&f.path) + OLDER;
		let i = older.iter().position(|(o, o_id)| *o_id == id && stem(&o.path) == name);
		logs.push(i.map(|i| older.swap_remove(i).0).into_iter().chain([f]).collect());
	}
	logs.extend(older.into_iter().map(|(f, _)| vec![f]));
	logs
}

fn stem(path: &Path) -> String {
	path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

/// The id of the configuration whose event log this is, if it is one.
fn read_id(file: &File) -> Option<String> {
	let mut line = Vec::new();
	BufReader::new(file.take(MAX_HEADER_BYTES)).read_until(b'\n', &mut line).ok()?;
	let line = String::from_utf8(line).ok()?;
	let (_, id) = line.trim_end().strip_prefix(TITLE)?.strip_suffix(')')?.rsplit_once("(id ")?;
	(!id.is_empty()).then(|| id.to_string())
}

/// The comments at the top of an event log (except the one about deleted lines), and where they end.
pub fn read_header(file: &mut File) -> io::Result<(Vec<u8>, u64)> {
	let mut reader = BufReader::new(file.take(MAX_HEADER_BYTES));
	let (mut header, mut end) = (Vec::new(), 0);
	loop {
		let mut line = Vec::new();
		reader.read_until(b'\n', &mut line)?;
		if end == 0 && !line.starts_with(TITLE.as_bytes()) {
			return Err(io::Error::other("it is not an event log"));
		}
		if !line.starts_with(b"#") || !line.ends_with(b"\n") {
			return Ok((header, end));
		}
		end += line.len() as u64;
		if !line.starts_with(TRIMMED.as_bytes()) {
			header.extend(line);
		}
	}
}

/// The comment that follows the header of a file whose oldest lines were deleted.
pub fn trim_notice(limit: u64) -> String {
	let now = analyzer::fmt_datetime(clock::now_unix_ms());
	format!("{TRIMMED} on {now} to keep all of PingTracer's logs under the log size limit ({} MB).{EOL}", limit / 1_000_000)
}

/// "-07:00"
fn fmt_offset(minutes: i32) -> String {
	let sign = if minutes < 0 { '-' } else { '+' };
	format!("{sign}{:02}:{:02}", minutes.abs() / 60, minutes.abs() % 60)
}

/// A host for the host column: no spaces (host entries never contain any, but be sure).
fn host_column(host: &str) -> String {
	let h: String = host.trim().chars().map(|c| if c.is_whitespace() { '_' } else { c }).collect();
	if h.is_empty() { "?".into() } else { h }
}

/// A value for a key=value field: in double quotes if it has spaces (and no double quotes inside).
pub fn quote(value: &str) -> String {
	let v = value.replace(['\r', '\n'], " ").replace('"', "'");
	if v.is_empty() || v.contains(char::is_whitespace) { format!("\"{v}\"") } else { v }
}

/// Queues a session's results and route changes for its analyzer.  Runs with the session locked, so it only queues.
struct Listener {
	queue: Arc<Mutex<Vec<Item>>>,
}

impl SessionListener for Listener {
	fn on_event(&self, s: &MonitoringSession, st: &SessionState, event: &SessionEvent) {
		let item = match event {
			SessionEvent::SampleCompleted { ttl, sample } => {
				let direct = st.mode == SessionMode::Direct;
				let dest_ttl = if direct { 0 } else { st.destination_ttl };
				Item::Sample {
					time: s.to_unix_ms(sample.time_ms),
					ttl: *ttl,
					dest: direct || (dest_ttl > 0 && *ttl == dest_ttl),
					dest_ttl,
					rtt: sample.is_success().then_some(sample.rtt),
					addr: st.addresses.address(sample.addr),
				}
			}
			SessionEvent::RouteEvent(e) if !e.initial => {
				let time = s.to_unix_ms(e.time_ms);
				match e.kind {
					RouteEventKind::HopAddress => Item::HopChanged { time, ttl: e.ttl, addr: st.addresses.address(e.value as u16) },
					RouteEventKind::DestinationTtl => Item::HopCount { time, hops: e.ttl, previous: e.value as u8 },
					RouteEventKind::Target => match st.addresses.address(e.value as u16) {
						Some(ip) => Item::Target { time, ip },
						None => return,
					},
					// Comes before the monitor of the new host starts following the slot (see `add_session`).
					RouteEventKind::Host | RouteEventKind::Interval => return,
				}
			}
			_ => return,
		};
		self.queue.lock().unwrap().push(item);
	}
}

/// The configuration's file.  Opened for each batch of lines (they are few), so it may be read, moved or deleted freely.
struct Output {
	dir: PathBuf,
	guid: String,
	name: String,
	path: Option<PathBuf>,
	readme_checked: bool,
	/// The last write failed (and the failure was reported).
	failed: bool,
}

impl Output {
	fn append(&mut self, text: &str) -> std::io::Result<()> {
		fs::create_dir_all(&self.dir)?;
		if !self.readme_checked {
			self.readme_checked = true;
			let readme = README.replace("\r\n", "\n").replace('\n', EOL);
			let path = self.dir.join("README.txt");
			if fs::read_to_string(&path).ok().as_deref() != Some(readme.as_str()) {
				let _ = fs::write(&path, readme);
			}
		}
		let _writing = lock_files();
		let path = match &self.path {
			Some(p) => p.clone(),
			None => {
				let p = self.choose_path();
				self.path = Some(p.clone());
				p
			}
		};
		let is_new = fs::metadata(&path).map(|m| m.len()).unwrap_or(0) == 0;
		let mut f = OpenOptions::new().create(true).append(true).open(&path)?;
		let mut out = String::new();
		if is_new {
			out.push_str(&self.header());
		}
		out.push_str(text);
		f.write_all(out.as_bytes())?;
		log_budget::grew(out.len());
		Ok(())
	}

	/// "<configuration name>.txt", unless that file is another configuration's (with the same name): then the name with
	/// the start of this configuration's id added.
	fn choose_path(&self) -> PathBuf {
		let base = safe_file_name(&self.name);
		let plain = self.dir.join(format!("{base}.txt"));
		if self.is_ours_or_absent(&plain) {
			return plain;
		}
		self.dir.join(format!("{base} ({}).txt", self.guid.chars().take(8).collect::<String>()))
	}

	fn is_ours_or_absent(&self, path: &PathBuf) -> bool {
		let Ok(mut f) = fs::File::open(path) else { return true };
		let mut start = [0u8; 512];
		let n = f.read(&mut start).unwrap_or(0);
		n == 0 || String::from_utf8_lossy(&start[..n]).contains(&self.guid)
	}

	fn header(&self) -> String {
		[
			format!("{TITLE}{} (id {})", quote(&self.name), self.guid),
			"# Significant network events, and one STATS line per host per hour.  README.txt in this folder explains them all.".into(),
			"# Lines: <date> <time> <host> <EVENT> key=value...  (local time; host - is the whole configuration)".into(),
			"# OUTAGE: no replies.  LOSS with med= near base=: link loss.  LATENCY with little loss: bufferbloat.".into(),
			"# LOSS and LATENCY together: congestion.  from_hop=: the first hop of the route that shows the problem.".into(),
		]
		.iter()
		.map(|l| format!("{l}{EOL}"))
		.collect()
	}
}

/// A configuration name made safe as a file name on every platform.
fn safe_file_name(name: &str) -> String {
	let mut s: String = name.chars().map(|c| if c.is_control() || r#"<>:"/\|?*"#.contains(c) { '_' } else { c }).collect();
	s = s.trim().trim_end_matches(['.', ' ']).chars().take(80).collect::<String>().trim().to_string();
	if s.is_empty() {
		return "Untitled".into();
	}
	let upper = s.split('.').next().unwrap_or("").to_ascii_uppercase();
	let reserved = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
		|| ((upper.starts_with("COM") || upper.starts_with("LPT")) && upper.len() == 4 && upper.as_bytes()[3].is_ascii_digit());
	if reserved {
		s.push('_');
	}
	s
}

/// Writes to an event log in `dir` like a running configuration, for log_budget.rs's tests.
#[cfg(test)]
pub fn appender(dir: &Path, name: &str, guid: &str) -> impl FnMut(&str) -> io::Result<()> + use<> {
	let mut out = Output { dir: dir.to_path_buf(), guid: guid.into(), name: name.into(), path: None, readme_checked: false, failed: false };
	move |text| out.append(text)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn file_names() {
		assert_eq!(safe_file_name("Home Internet"), "Home Internet");
		assert_eq!(safe_file_name("a/b: c?"), "a_b_ c_");
		assert_eq!(safe_file_name("  ...  "), "Untitled");
		assert_eq!(safe_file_name("con"), "con_");
		assert_eq!(safe_file_name("Game.exe."), "Game.exe");
	}

	/// Writing can be turned on and off during a run: the file tells when, and holds nothing of the time between.
	#[test]
	fn writing_can_be_switched() {
		let dir = std::env::temp_dir().join(format!("pt-event-switch-{}", std::process::id()));
		let _ = fs::remove_dir_all(&dir);
		let shown = Arc::new(Mutex::new(Vec::<String>::new()));
		let s2 = Arc::clone(&shown);
		let config = PingConfiguration { display_name: "Switched".into(), ..Default::default() };
		let log = EventLog::new_in(dir.clone(), &config, Arc::new(move |m| s2.lock().unwrap().push(m)));
		let hosts = [("a.example".to_string(), IpAddr::from([10, 0, 0, 1]))];
		let kinds = || -> Vec<String> {
			let Ok(text) = fs::read_to_string(dir.join("Switched.txt")) else { return Vec::new() };
			text.lines().filter(|l| !l.starts_with('#') && !l.is_empty()).map(|l| l.split_whitespace().skip(2).take(2).collect::<Vec<_>>().join(" ")).collect()
		};
		let pause = || std::thread::sleep(std::time::Duration::from_millis(5));
		// Off: nothing on disk, not even the folder; events are still shown in the application's log.
		log.set_writing(false, "x=1", &hosts);
		log.start("x=1");
		log.note("a.example", "OUTAGE", "n=1");
		log.tick(-10_000);
		assert!(!dir.exists());
		assert_eq!(shown.lock().unwrap().len(), 1);
		pause();
		// On, during the run.
		log.set_writing(true, "x=2", &hosts);
		log.set_writing(true, "x=2", &hosts);
		log.note("a.example", "OUTAGE", "n=2");
		pause();
		// Off again, with a line still waiting.
		log.set_writing(false, "x=2", &hosts);
		assert_eq!(kinds(), ["- START", "a.example HOST", "a.example OUTAGE", "- STOP"]);
		pause();
		log.note("a.example", "OUTAGE", "n=3");
		log.tick(-10_000);
		assert_eq!(kinds().len(), 4);
		assert_eq!(shown.lock().unwrap().len(), 3, "each shown once: {:?}", shown.lock().unwrap());
		pause();
		log.set_writing(true, "x=3", &hosts);
		log.finish();
		assert_eq!(kinds()[4..], ["- START", "a.example HOST", "- STOP"]);
		// Written from the start.
		log.set_writing(false, "", &hosts);
		log.set_writing(true, "", &hosts);
		log.start("x=4");
		log.finish();
		assert_eq!(kinds()[7..], ["- START", "- STOP"]);
		let _ = fs::remove_dir_all(&dir);
	}

	#[test]
	fn quoting() {
		assert_eq!(quote("Game.exe"), "Game.exe");
		assert_eq!(quote("My \"Game\".exe"), "\"My 'Game'.exe\"");
		assert_eq!(quote(""), "\"\"");
		assert_eq!(fmt_offset(-420), "-07:00");
		assert_eq!(fmt_offset(330), "+05:30");
	}
}
