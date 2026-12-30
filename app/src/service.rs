//! The background service: PingTracer running without a window, from when the computer starts until it shuts down,
//! whether or not anyone is signed in.  A Windows service on Windows; elsewhere (not yet installable) the same mode runs
//! with `--service` in a terminal or under systemd.
//!
//! The service runs this executable with `--service --data "<data folder>"`, the same command line the .NET build's service
//! uses.  A window started for that data folder then connects to the service (see local_link.rs) instead of monitoring by
//! itself.
//!
//! It runs as its own virtual account, [`ACCOUNT`]: Windows manages it (it has no password), and it may do little more
//! than an ordinary user, so a flaw in PingTracer, or someone who changes its files or settings, does not get control of
//! the computer.  (Up to 3.0.0-dev6 it ran as LocalSystem, which may do anything.)  Installing gives the account what it
//! needs: access to the data folder and the executable, and membership of the Performance Log Users group, to see which
//! remote hosts a program communicates with (see process_net/).
//!
//! Installing, uninstalling and moving the service to another executable need administrator rights: the window runs a
//! copy of PingTracer elevated (a UAC prompt) with one of the [`COMMANDS`].  The person who installs it may start and stop
//! it without that prompt (they are given those rights on the service), so that they can stop it to replace the
//! executable.
//!
//! If the service process ends without being asked to stop (a crash), Windows starts it again after a few seconds.

use crate::logger;

pub const SERVICE_NAME: &str = "PingTracer";
/// The account the service runs as: the virtual account that Windows has for every service.
#[cfg_attr(not(windows), allow(dead_code))]
pub const ACCOUNT: &str = r"NT SERVICE\PingTracer";

pub const INSTALL: &str = "--install-service";
pub const UNINSTALL: &str = "--uninstall-service";
pub const START: &str = "--start-service";
pub const STOP: &str = "--stop-service";
/// Points the service at this executable, updates its account and data folder to this version's, and restarts it.
pub const MIGRATE: &str = "--migrate-service";
/// Command line arguments that perform a service operation and exit.
pub const COMMANDS: [&str; 5] = [INSTALL, UNINSTALL, START, STOP, MIGRATE];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
	NotInstalled,
	Stopped,
	Starting,
	Running,
	Stopping,
}

impl State {
	pub fn json_name(self) -> &'static str {
		match self {
			State::NotInstalled => "notInstalled",
			State::Stopped => "stopped",
			State::Starting => "starting",
			State::Running => "running",
			State::Stopping => "stopping",
		}
	}
}

/// What is installed.
#[derive(Clone, Debug)]
pub struct ServiceInfo {
	pub state: State,
	/// The executable the service runs.
	pub exe: Option<String>,
	/// The data folder it was installed with (its `--data`).
	pub data_folder: Option<String>,
	/// True if this process may start and stop it without administrator rights.
	pub can_control: bool,
	/// True if it runs as another account than [`ACCOUNT`], as earlier versions installed it.
	pub old_account: bool,
}

impl ServiceInfo {
	fn not_installed() -> ServiceInfo {
		ServiceInfo { state: State::NotInstalled, exe: None, data_folder: None, can_control: false, old_account: false }
	}

	/// True if the service is installed for this data folder (so the data folder belongs to it).
	pub fn is_for(&self, data_folder: &std::path::Path) -> bool {
		self.state != State::NotInstalled && self.data_folder.as_deref().is_some_and(|f| same_path(f, &data_folder.to_string_lossy()))
	}
}

/// True if the background service can be installed on this platform.
pub fn is_supported() -> bool {
	cfg!(windows)
}

/// True if the two paths name the same file or folder.
pub fn same_path(a: &str, b: &str) -> bool {
	let norm = |p: &str| {
		let p = std::path::absolute(p).map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| p.to_string());
		let p = p.replace('\\', "/");
		let p = p.trim_end_matches(['/', '.']).to_string();
		if cfg!(windows) { p.to_lowercase() } else { p }
	};
	norm(a) == norm(b)
}

/// The folder path with native separators and no trailing separator (so that it can be quoted safely).
pub fn native_folder_path(folder: &std::path::Path) -> String {
	let p = std::path::absolute(folder).unwrap_or_else(|_| folder.to_path_buf());
	let mut s = p.to_string_lossy().trim_end_matches(['/', '\\']).to_string();
	if cfg!(windows) {
		s = s.replace('/', "\\");
		if s.ends_with(':') {
			// A drive root, which would otherwise end in a backslash (and escape the closing quote).
			s += "\\.";
		}
	}
	s
}

/// True if `folder` is where versions up to 3.0.0-dev6 kept a person's data: `...\AppData\Roaming\PingTracer\pt3`.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_per_user_folder(folder: &str) -> bool {
	let f = folder.replace('/', "\\").trim_end_matches('\\').to_lowercase();
	f.ends_with(r"\appdata\roaming\pingtracer\pt3") || same_path(folder, &crate::settings::per_user_folder().to_string_lossy())
}

/// Quotes a command line argument for the Windows C runtime's parsing rules.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn quote_arg(arg: &str) -> String {
	if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
		return arg.to_string();
	}
	let mut out = String::from("\"");
	let mut backslashes = 0;
	for c in arg.chars() {
		if c == '\\' {
			backslashes += 1;
			continue;
		}
		let n = if c == '"' { backslashes * 2 + 1 } else { backslashes };
		out.extend(std::iter::repeat_n('\\', n));
		backslashes = 0;
		out.push(c);
	}
	out.extend(std::iter::repeat_n('\\', backslashes * 2));
	out.push('"');
	out
}

/// Splits a service's command line into the executable and the value of `--data`.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_command_line(cmd: &str) -> (Option<String>, Option<String>) {
	let cmd = cmd.trim();
	let exe = if let Some(rest) = cmd.strip_prefix('"') {
		rest.split('"').next().map(str::to_string)
	} else {
		// Unquoted: up to ".exe" (the path may contain spaces), or the first space.
		let lower = cmd.to_ascii_lowercase();
		match lower.find(".exe") {
			Some(i) => Some(cmd[..i + 4].to_string()),
			None => cmd.split_whitespace().next().map(str::to_string),
		}
	};
	let data = cmd.find("--data").and_then(|i| {
		let rest = cmd[i + 6..].trim_start();
		if let Some(q) = rest.strip_prefix('"') { q.split('"').next() } else { rest.split_whitespace().next() }.map(str::to_string)
	});
	(exe.filter(|e| !e.is_empty()), data.filter(|d| !d.is_empty()))
}

/// The value of `--data` on a command line of PingTracer's.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn data_folder_of(command_line: &str) -> Option<String> {
	parse_command_line(command_line).1
}

pub use platform::*;

/// What runs as the service: it gets a receiver that is signalled when it is to stop.
pub type Body = Box<dyn FnOnce(std::sync::mpsc::Receiver<()>) + Send>;

#[cfg(not(windows))]
mod platform {
	use super::*;

	pub fn query() -> ServiceInfo {
		ServiceInfo::not_installed()
	}

	pub fn run_command(command: &str, _data_folder: &std::path::Path, _user_sid: Option<&str>) -> i32 {
		eprintln!("{command} is not supported on this platform yet.  Run PingTracer --service from a systemd unit instead.");
		1
	}

	/// Not a service manager here: the caller runs the body itself.
	pub fn run_dispatcher(body: Body) -> Result<(), Body> {
		Err(body)
	}
}

#[cfg(windows)]
mod platform {
	use super::*;
	use std::io;
	use std::sync::Mutex;
	use std::sync::atomic::{AtomicIsize, Ordering};
	use std::time::{Duration, Instant};
	use windows_sys::Win32::Foundation::{ERROR_SERVICE_DOES_NOT_EXIST, LocalFree};
	use windows_sys::Win32::Security::Authorization::{
		ConvertSecurityDescriptorToStringSecurityDescriptorW, ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
	};
	use windows_sys::Win32::Security::{DACL_SECURITY_INFORMATION, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
	use windows_sys::Win32::System::Services::*;
	use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

	fn wide(s: &str) -> Vec<u16> {
		s.encode_utf16().chain(std::iter::once(0)).collect()
	}

	unsafe fn from_wide(p: *const u16) -> String {
		if p.is_null() {
			return String::new();
		}
		let mut n = 0;
		// SAFETY (for the caller): a zero-terminated string.
		unsafe {
			while *p.add(n) != 0 {
				n += 1;
			}
			String::from_utf16_lossy(std::slice::from_raw_parts(p, n))
		}
	}

	/// A service manager or service handle, closed when dropped.
	struct Handle(SC_HANDLE);
	impl Drop for Handle {
		fn drop(&mut self) {
			// SAFETY: a handle from OpenSCManagerW, OpenServiceW or CreateServiceW.
			unsafe { CloseServiceHandle(self.0) };
		}
	}

	fn open_manager(access: u32) -> io::Result<Handle> {
		// SAFETY: null names mean this computer's active database.
		let h = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), access) };
		if h.is_null() { Err(io::Error::last_os_error()) } else { Ok(Handle(h)) }
	}

	/// Opens the service; Ok(None) if it is not installed.
	fn open_service(manager: &Handle, access: u32) -> io::Result<Option<Handle>> {
		let name = wide(SERVICE_NAME);
		// SAFETY: a valid manager handle and a zero-terminated name.
		let h = unsafe { OpenServiceW(manager.0, name.as_ptr(), access) };
		if !h.is_null() {
			return Ok(Some(Handle(h)));
		}
		let e = io::Error::last_os_error();
		if e.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) { Ok(None) } else { Err(e) }
	}

	fn status_of(service: &Handle) -> io::Result<SERVICE_STATUS_PROCESS> {
		// SAFETY: plain data, zeroed.
		let mut st: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
		let mut needed = 0u32;
		// SAFETY: the buffer is the size of the structure.
		let ok = unsafe {
			QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, &mut st as *mut _ as *mut u8, size_of::<SERVICE_STATUS_PROCESS>() as u32, &mut needed)
		};
		if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(st) }
	}

	fn state_from(current: u32) -> State {
		match current {
			SERVICE_RUNNING => State::Running,
			SERVICE_START_PENDING | SERVICE_CONTINUE_PENDING => State::Starting,
			SERVICE_STOP_PENDING | SERVICE_PAUSE_PENDING => State::Stopping,
			_ => State::Stopped,
		}
	}

	/// The service's command line and account.
	fn config(service: &Handle) -> io::Result<(String, String)> {
		let mut needed = 0u32;
		// SAFETY: asks for the size first.
		unsafe { QueryServiceConfigW(service.0, std::ptr::null_mut(), 0, &mut needed) };
		let mut buf = vec![0u64; (needed as usize).div_ceil(8).max(1)];
		// SAFETY: the buffer has the size the first call asked for.
		let ok = unsafe { QueryServiceConfigW(service.0, buf.as_mut_ptr() as *mut QUERY_SERVICE_CONFIGW, needed, &mut needed) };
		if ok == 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: the function filled in the structure at the start of the buffer.
		let c = unsafe { &*(buf.as_ptr() as *const QUERY_SERVICE_CONFIGW) };
		Ok(unsafe { (from_wide(c.lpBinaryPathName), from_wide(c.lpServiceStartName)) })
	}

	/// The state of the service, the executable it runs and the data folder it was installed with.  Cheap enough to call
	/// every second.
	pub fn query() -> ServiceInfo {
		let result = (|| -> io::Result<ServiceInfo> {
			let manager = open_manager(SC_MANAGER_CONNECT)?;
			let Some(service) = open_service(&manager, SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG)? else {
				return Ok(ServiceInfo::not_installed());
			};
			let state = state_from(status_of(&service)?.dwCurrentState);
			let (command_line, account) = config(&service)?;
			let (exe, data_folder) = parse_command_line(&command_line);
			let can_control = open_service(&manager, SERVICE_START | SERVICE_STOP).ok().flatten().is_some();
			Ok(ServiceInfo { state, exe, data_folder, can_control, old_account: !account.eq_ignore_ascii_case(ACCOUNT) })
		})();
		result.unwrap_or_else(|e| {
			logger::debug("Unable to get the state of the background service", e);
			ServiceInfo::not_installed()
		})
	}

	// ----- Starting and stopping -----

	/// Starts the service and waits until it runs.
	fn start(manager: &Handle) -> io::Result<()> {
		let service = open_service(manager, SERVICE_START | SERVICE_QUERY_STATUS)?.ok_or_else(not_installed)?;
		if status_of(&service)?.dwCurrentState == SERVICE_STOPPED {
			// SAFETY: no arguments.
			if unsafe { StartServiceW(service.0, 0, std::ptr::null()) } == 0 {
				return Err(io::Error::last_os_error());
			}
		}
		wait_for(&service, SERVICE_RUNNING, Duration::from_secs(60))
	}

	/// Stops the service and waits until it has stopped.
	fn stop(manager: &Handle) -> io::Result<()> {
		// (Its process ends a moment after the service has stopped.)
		let Some(service) = open_service(manager, SERVICE_STOP | SERVICE_QUERY_STATUS)? else { return Ok(()) };
		let st = status_of(&service)?;
		if st.dwCurrentState == SERVICE_STOPPED {
			return Ok(());
		}
		if st.dwCurrentState != SERVICE_STOP_PENDING {
			// SAFETY: plain data, zeroed.
			let mut s: SERVICE_STATUS = unsafe { std::mem::zeroed() };
			// SAFETY: a valid handle with SERVICE_STOP access.
			if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut s) } == 0 {
				return Err(io::Error::last_os_error());
			}
		}
		wait_for(&service, SERVICE_STOPPED, Duration::from_secs(60))
	}

	fn wait_for(service: &Handle, state: u32, timeout: Duration) -> io::Result<()> {
		let deadline = Instant::now() + timeout;
		loop {
			let st = status_of(service)?;
			if st.dwCurrentState == state {
				return Ok(());
			}
			if state == SERVICE_RUNNING && st.dwCurrentState == SERVICE_STOPPED {
				return Err(io::Error::other(format!("The service stopped while starting (exit code {}).", st.dwWin32ExitCode)));
			}
			if Instant::now() >= deadline {
				return Err(io::Error::new(io::ErrorKind::TimedOut, "The service did not respond in time."));
			}
			std::thread::sleep(Duration::from_millis(200));
		}
	}

	fn not_installed() -> io::Error {
		io::Error::new(io::ErrorKind::NotFound, "The PingTracer service is not installed.")
	}

	/// Starts or stops the service without administrator rights, if this user may (see the module's description).
	/// Ok(false) if they may not.
	pub fn control_directly(start_it: bool) -> io::Result<bool> {
		let manager = open_manager(SC_MANAGER_CONNECT)?;
		let access = if start_it { SERVICE_START } else { SERVICE_STOP };
		if open_service(&manager, access).ok().flatten().is_none() {
			return Ok(false);
		}
		if start_it { start(&manager)? } else { stop(&manager)? }
		Ok(true)
	}

	// ----- Commands (run elevated) -----

	/// Performs a service command given on the command line and returns the process exit code.  Errors are shown in a
	/// message box (this process was started by the window, which waits for it).
	pub fn run_command(command: &str, data_folder: &std::path::Path, user_sid: Option<&str>) -> i32 {
		let result = (|| -> io::Result<()> {
			match command {
				INSTALL => install(data_folder, user_sid),
				UNINSTALL => uninstall(),
				START => start(&open_manager(SC_MANAGER_CONNECT)?),
				STOP => stop(&open_manager(SC_MANAGER_CONNECT)?),
				MIGRATE => update(user_sid, true, false),
				_ => Err(io::Error::other(format!("Unknown command {command}"))),
			}
		})();
		match result {
			Ok(()) => {
				logger::info(format!("Background service: {command} done."));
				0
			}
			Err(e) => {
				let message = format!("{e}");
				logger::info(format!("Background service: {command} failed: {message}"));
				crate::show_error(&message);
				1
			}
		}
	}

	fn command_line(exe: &str, data_folder: &str) -> String {
		format!("{} --service --data {}", quote_arg(exe), quote_arg(data_folder))
	}

	fn this_exe() -> io::Result<String> {
		Ok(std::env::current_exe()?.to_string_lossy().into_owned())
	}

	fn install(data_folder: &std::path::Path, user_sid: Option<&str>) -> io::Result<()> {
		if crate::settings::is_portable(std::path::Path::new(&this_exe()?)) {
			return Err(io::Error::other("The portable version of PingTracer cannot be a service, as the service would stop working when its folder is moved.  Install PingTracer with its installer instead."));
		}
		let manager = open_manager(SC_MANAGER_CREATE_SERVICE | SC_MANAGER_CONNECT)?;
		if open_service(&manager, SERVICE_QUERY_STATUS)?.is_some() {
			return Err(io::Error::other("The PingTracer service is already installed."));
		}
		let folder = native_folder_path(data_folder);
		let bin = wide(&command_line(&this_exe()?, &folder));
		let name = wide(SERVICE_NAME);
		let account = wide(ACCOUNT);
		// SAFETY: zero-terminated strings.
		let h = unsafe {
			CreateServiceW(
				manager.0,
				name.as_ptr(),
				name.as_ptr(),
				SERVICE_ALL_ACCESS,
				SERVICE_WIN32_OWN_PROCESS,
				SERVICE_AUTO_START,
				SERVICE_ERROR_NORMAL,
				bin.as_ptr(),
				std::ptr::null(),
				std::ptr::null_mut(),
				std::ptr::null(),
				account.as_ptr(),
				std::ptr::null(),
			)
		};
		if h.is_null() {
			return Err(io::Error::last_os_error());
		}
		let service = Handle(h);
		configure(&service, user_sid)?;
		prepare_account(&folder)?;
		logger::info(format!("Installed the PingTracer service for the data folder {folder}."));
		start(&manager)
	}

	/// The description, restarting after a crash, time to save at shutdown, and start/stop rights for the installer.
	fn configure(service: &Handle, user_sid: Option<&str>) -> io::Result<()> {
		let mut description = wide("Monitors network latency and packet loss.  Open PingTracer, or its web interface, to see the graphs.");
		let mut d = SERVICE_DESCRIPTIONW { lpDescription: description.as_mut_ptr() };
		change_config2(service, SERVICE_CONFIG_DESCRIPTION, &mut d as *mut _ as *mut core::ffi::c_void)?;

		// Restart after a crash: after 2 seconds, then 10, then 30 for every later crash.  The count resets after a day
		// without one.
		let mut actions = [
			SC_ACTION { Type: SC_ACTION_RESTART, Delay: 2_000 },
			SC_ACTION { Type: SC_ACTION_RESTART, Delay: 10_000 },
			SC_ACTION { Type: SC_ACTION_RESTART, Delay: 30_000 },
		];
		let mut fa = SERVICE_FAILURE_ACTIONSW {
			dwResetPeriod: 86_400,
			lpRebootMsg: std::ptr::null_mut(),
			lpCommand: std::ptr::null_mut(),
			cActions: actions.len() as u32,
			lpsaActions: actions.as_mut_ptr(),
		};
		change_config2(service, SERVICE_CONFIG_FAILURE_ACTIONS, &mut fa as *mut _ as *mut core::ffi::c_void)?;
		// Also when the service stops itself with an error, not only when its process ends unexpectedly.
		let mut flag = SERVICE_FAILURE_ACTIONS_FLAG { fFailureActionsOnNonCrashFailures: 1 };
		change_config2(service, SERVICE_CONFIG_FAILURE_ACTIONS_FLAG, &mut flag as *mut _ as *mut core::ffi::c_void)?;
		// Notified before shutdown (rather than at it), with up to 30 seconds to save all graph data.
		let mut pre = SERVICE_PRESHUTDOWN_INFO { dwPreshutdownTimeout: 30_000 };
		change_config2(service, SERVICE_CONFIG_PRESHUTDOWN_INFO, &mut pre as *mut _ as *mut core::ffi::c_void)?;

		if let Some(sid) = user_sid.filter(|s| s.starts_with("S-") && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')) {
			if let Err(e) = grant_start_stop(service, sid) {
				// Not fatal: starting and stopping will ask for administrator rights instead.
				logger::debug("Unable to let the installing user start and stop the service", e);
			}
		}
		Ok(())
	}

	fn change_config2(service: &Handle, level: u32, info: *mut core::ffi::c_void) -> io::Result<()> {
		// SAFETY: `info` points to the structure that `level` calls for.
		if unsafe { ChangeServiceConfig2W(service.0, level, info) } == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
	}

	/// Lets a user query, start and stop the service (rights a standard user does not have).
	fn grant_start_stop(service: &Handle, sid: &str) -> io::Result<()> {
		let mut needed = 0u32;
		// SAFETY: asks for the size first.
		unsafe { QueryServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, std::ptr::null_mut(), 0, &mut needed) };
		let mut sd = vec![0u64; (needed as usize).div_ceil(8).max(1)];
		// SAFETY: the buffer has the size the first call asked for.
		if unsafe { QueryServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, sd.as_mut_ptr() as *mut _, needed, &mut needed) } == 0 {
			return Err(io::Error::last_os_error());
		}
		let mut text: *mut u16 = std::ptr::null_mut();
		// SAFETY: a valid descriptor; the function allocates the string.
		if unsafe { ConvertSecurityDescriptorToStringSecurityDescriptorW(sd.as_ptr() as *mut _, SDDL_REVISION_1, DACL_SECURITY_INFORMATION, &mut text, std::ptr::null_mut()) } == 0
		{
			return Err(io::Error::last_os_error());
		}
		// SAFETY: allocated just above.
		let sddl = unsafe { from_wide(text) };
		unsafe { LocalFree(text as *mut _) };
		if sddl.contains(sid) {
			return Ok(());
		}
		// Query configuration and status, start, stop, interrogate, user-defined controls and read permissions.
		let new_sddl = wide(&format!("{sddl}(A;;CCLCSWRPWPLOCRRC;;;{sid})"));
		let mut new_sd: *mut core::ffi::c_void = std::ptr::null_mut();
		// SAFETY: a zero-terminated string; the function allocates the descriptor.
		if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(new_sddl.as_ptr(), SDDL_REVISION_1, &mut new_sd, std::ptr::null_mut()) } == 0 {
			return Err(io::Error::last_os_error());
		}
		// SAFETY: a valid descriptor, freed after.
		let ok = unsafe { SetServiceObjectSecurity(service.0, DACL_SECURITY_INFORMATION, new_sd) };
		unsafe { LocalFree(new_sd) };
		if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
	}

	/// The standard DELETE access right.
	const DELETE_ACCESS: u32 = 0x0001_0000;

	fn uninstall() -> io::Result<()> {
		let manager = open_manager(SC_MANAGER_CONNECT)?;
		let Some(service) = open_service(&manager, DELETE_ACCESS | SERVICE_STOP | SERVICE_QUERY_STATUS)? else { return Ok(()) };
		stop(&manager)?;
		// SAFETY: a valid handle with DELETE access.
		// While the service exists, its account can be looked up.
		let sid = account_sid();
		if let Ok(sid) = &sid {
			if let Err(e) = change_group(sid, false) {
				logger::debug("Unable to remove the service's account from the Performance Log Users group", e);
			}
		}
		if unsafe { DeleteService(service.0) } == 0 {
			return Err(io::Error::last_os_error());
		}
		if let Ok(sid) = sid.and_then(|s| sid_text(&s)) {
			delete_profile(&sid);
		}
		logger::info("Uninstalled the PingTracer service.");
		Ok(())
	}

	/// Uninstalls the service if it runs `exe`, for the uninstaller.  (Another copy's service is left alone.)
	pub fn uninstall_if_runs(exe: &str) -> io::Result<()> {
		if query().exe.is_some_and(|e| same_path(&e, exe)) { uninstall() } else { Ok(()) }
	}

	/// Stops the service, if it runs.  True if it did.
	pub fn stop_if_running() -> io::Result<bool> {
		if !matches!(query().state, State::Running | State::Starting) {
			return Ok(false);
		}
		stop(&open_manager(SC_MANAGER_CONNECT)?).map(|_| true)
	}

	pub fn start_installed() -> io::Result<()> {
		start(&open_manager(SC_MANAGER_CONNECT)?)
	}

	/// Makes the service run this executable, with the account and the data folder of this version, and starts it if
	/// `start_it`.  With `move_data`, a data folder at the place earlier versions used is moved, unless it is in use.  (Not
	/// while a window uses it: the window could not follow.)
	pub fn update(user_sid: Option<&str>, start_it: bool, move_data: bool) -> io::Result<()> {
		let manager = open_manager(SC_MANAGER_CONNECT)?;
		let service = open_service(&manager, SERVICE_ALL_ACCESS)?.ok_or_else(not_installed)?;
		let (old_exe, data_folder) = parse_command_line(&config(&service)?.0);
		let mut data_folder = data_folder.ok_or_else(|| io::Error::other("The service's command line has no data folder (--data)."))?;
		stop(&manager)?;
		let exe = this_exe()?;
		// Before the data moves: if Windows refuses, the service is still as it was, with its data where it expects it.
		change_program(&service, &command_line(&exe, &data_folder))?;
		let mut messages = Vec::new();
		if move_data && is_per_user_folder(&data_folder) {
			let (folder, m) = crate::data_move::choose(std::path::Path::new(&data_folder), &crate::settings::shared_folder(), || false);
			messages = m;
			data_folder = native_folder_path(&folder);
			change_program(&service, &command_line(&exe, &data_folder))?;
		}
		// The installer's commands do not log before the folder is known.
		if logger::directory().is_none() {
			logger::init(&std::path::Path::new(&data_folder).join("Logs"));
		}
		for m in messages {
			logger::info(m);
		}
		// A service installed by an older version (or the .NET build) gets this version's settings.
		configure(&service, user_sid)?;
		prepare_account(&data_folder)?;
		logger::info(format!("The PingTracer service now runs {exe} (before: {}) as {ACCOUNT}, for the data folder {data_folder}.", old_exe.unwrap_or_default()));
		if start_it { start(&manager) } else { Ok(()) }
	}

	/// Changes the service's command line, and its account to [`ACCOUNT`].
	fn change_program(service: &Handle, command_line: &str) -> io::Result<()> {
		let bin = wide(command_line);
		let account = wide(ACCOUNT);
		// SAFETY: zero-terminated strings; SERVICE_NO_CHANGE and nulls keep everything else.  (The account has no password,
		// which Windows only accepts as a null, not as an empty string.)
		let ok = unsafe {
			ChangeServiceConfigW(
				service.0,
				SERVICE_NO_CHANGE,
				SERVICE_NO_CHANGE,
				SERVICE_NO_CHANGE,
				bin.as_ptr(),
				std::ptr::null(),
				std::ptr::null_mut(),
				std::ptr::null(),
				account.as_ptr(),
				std::ptr::null(),
				std::ptr::null(),
			)
		};
		if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
	}

	// ----- The service's account -----

	/// Lets the service's account use the data folder and run this executable, and puts it in the Performance Log Users
	/// group.  The service must exist: its account does only then.
	fn prepare_account(data_folder: &str) -> io::Result<()> {
		let sid = account_sid()?;
		let text = sid_text(&sid)?;
		// Anyone may put a link in place of the shared folder, and so choose whose permissions change here.
		if std::fs::symlink_metadata(data_folder)?.file_type().is_symlink() {
			return Err(io::Error::other(format!("{data_folder} is a link to another folder, which the service cannot use.  To keep the graph data elsewhere, use the data directory setting.")));
		}
		// "Modify", inherited by everything in the folder.  Its parent folders need no access: Windows does not check them.
		crate::data_move::icacls(&[data_folder, "/grant", &format!("*{text}:(OI)(CI)M"), "/Q"])?;
		// A data directory that the settings put elsewhere.
		let settings = crate::xml::load_file(&std::path::Path::new(data_folder).join("settings.cfg")).ok().flatten();
		if let Some(d) = settings.and_then(|s| s.get_string("dataDirectory")).filter(|d| std::path::Path::new(d).is_dir()) {
			if let Err(e) = crate::data_move::icacls(&[&d, "/grant", &format!("*{text}:(OI)(CI)M"), "/Q"]) {
				logger::debug(&format!("Unable to let the service's account use {d}"), e);
			}
		}
		crate::data_move::icacls(&[&this_exe()?, "/grant", &format!("*{text}:RX"), "/Q"])?;
		if let Err(e) = change_group(&sid, true) {
			// Not fatal: monitoring a program then finds only its TCP connections, and says so.
			logger::debug("Unable to add the service's account to the Performance Log Users group", e);
		}
		Ok(())
	}

	/// The security identifier of [`ACCOUNT`].
	fn account_sid() -> io::Result<Vec<u8>> {
		use windows_sys::Win32::Security::LookupAccountNameW;
		let name = wide(ACCOUNT);
		let mut sid = vec![0u8; 68]; // SECURITY_MAX_SID_SIZE
		let mut domain = [0u16; 256];
		let (mut sid_len, mut domain_len, mut kind) = (sid.len() as u32, domain.len() as u32, 0);
		// SAFETY: a zero-terminated name, and buffers of the given sizes.
		let ok = unsafe { LookupAccountNameW(std::ptr::null(), name.as_ptr(), sid.as_mut_ptr() as _, &mut sid_len, domain.as_mut_ptr(), &mut domain_len, &mut kind) };
		if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(sid) }
	}

	/// A security identifier as text: "S-1-5-80-...".
	fn sid_text(sid: &[u8]) -> io::Result<String> {
		let mut text: *mut u16 = std::ptr::null_mut();
		// SAFETY: a valid SID; the function allocates the string, freed after it is copied.
		unsafe {
			if ConvertSidToStringSidW(sid.as_ptr() as _, &mut text) == 0 {
				return Err(io::Error::last_os_error());
			}
			let s = from_wide(text);
			LocalFree(text as *mut _);
			Ok(s)
		}
	}

	/// Adds the account to the Performance Log Users group, or removes it.
	fn change_group(sid: &[u8], add: bool) -> io::Result<()> {
		use windows_sys::Win32::NetworkManagement::NetManagement::{LOCALGROUP_MEMBERS_INFO_0, NetLocalGroupAddMembers, NetLocalGroupDelMembers};
		use windows_sys::Win32::Security::{CreateWellKnownSid, LookupAccountSidW, WinBuiltinPerfLoggingUsersSid};
		const ERROR_MEMBER_NOT_IN_ALIAS: u32 = 1377;
		const ERROR_MEMBER_IN_ALIAS: u32 = 1378;
		// The group's name depends on the language of Windows.
		let mut group_sid = [0u8; 68];
		let (mut name, mut domain) = ([0u16; 257], [0u16; 257]);
		let (mut len, mut name_len, mut domain_len, mut kind) = (group_sid.len() as u32, name.len() as u32, domain.len() as u32, 0);
		// SAFETY: buffers of the given sizes; a valid SID in a structure that lives until the call returns.
		let r = unsafe {
			if CreateWellKnownSid(WinBuiltinPerfLoggingUsersSid, std::ptr::null_mut(), group_sid.as_mut_ptr() as _, &mut len) == 0
				|| LookupAccountSidW(std::ptr::null(), group_sid.as_mut_ptr() as _, name.as_mut_ptr(), &mut name_len, domain.as_mut_ptr(), &mut domain_len, &mut kind) == 0
			{
				return Err(io::Error::last_os_error());
			}
			let member = LOCALGROUP_MEMBERS_INFO_0 { lgrmi0_sid: sid.as_ptr() as _ };
			let p = &member as *const _ as *const u8;
			if add { NetLocalGroupAddMembers(std::ptr::null(), name.as_ptr(), 0, p, 1) } else { NetLocalGroupDelMembers(std::ptr::null(), name.as_ptr(), 0, p, 1) }
		};
		if matches!(r, 0 | ERROR_MEMBER_IN_ALIAS | ERROR_MEMBER_NOT_IN_ALIAS) { Ok(()) } else { Err(io::Error::from_raw_os_error(r as i32)) }
	}

	/// Deletes the user profile (`C:\Windows\ServiceProfiles\PingTracer`, under 1 MB) that Windows makes for the service's
	/// account, if it can.  Once the service has run, Windows keeps the profile open until the computer restarts, and it
	/// stays.
	fn delete_profile(sid: &str) {
		use windows_sys::Win32::UI::Shell::DeleteProfileW;
		const ERROR_FILE_NOT_FOUND: i32 = 2;
		const ERROR_SHARING_VIOLATION: i32 = 32;
		let sid = wide(sid);
		// SAFETY: a zero-terminated string; null: the profile's own path, on this computer.
		if unsafe { DeleteProfileW(sid.as_ptr(), std::ptr::null(), std::ptr::null()) } == 0 {
			let e = io::Error::last_os_error();
			if !matches!(e.raw_os_error(), Some(ERROR_FILE_NOT_FOUND | ERROR_SHARING_VIOLATION)) {
				logger::debug("Unable to delete the profile of the service's account", e);
			}
		}
	}


	// ----- Elevation (in the window) -----

	pub enum Elevated {
		Succeeded,
		Failed,
		Cancelled,
	}

	/// The current user's SID as text, to give them start and stop rights when installing.
	pub fn current_user_sid() -> Option<String> {
		let mut token = std::ptr::null_mut();
		// SAFETY: the current process's pseudo handle.
		if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
			return None;
		}
		let mut buf = [0u64; 64];
		let mut needed = 0u32;
		// SAFETY: a valid token and a buffer of the given size.
		let ok = unsafe { GetTokenInformation(token, TokenUser, buf.as_mut_ptr() as *mut _, size_of_val(&buf) as u32, &mut needed) };
		unsafe { windows_sys::Win32::Foundation::CloseHandle(token) };
		if ok == 0 {
			return None;
		}
		// SAFETY: the function filled in a TOKEN_USER at the start of the buffer.
		let sid = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
		let mut text: *mut u16 = std::ptr::null_mut();
		// SAFETY: a valid SID; the function allocates the string.
		if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
			return None;
		}
		let s = unsafe { from_wide(text) };
		unsafe { LocalFree(text as *mut _) };
		Some(s)
	}

	/// Runs this executable elevated (a UAC prompt) with a service command and the data folder, and waits for it.  The
	/// elevated process shows its own message if the command fails.  `parent` is the window the prompt belongs to.
	pub fn run_elevated(command: &str, data_folder: &std::path::Path, parent: isize) -> io::Result<Elevated> {
		use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
		use windows_sys::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
		const ERROR_CANCELLED: i32 = 1223;
		let mut args = vec![command.to_string(), "--data".into(), native_folder_path(data_folder)];
		if let Some(sid) = current_user_sid() {
			args.push("--user-sid".into());
			args.push(sid);
		}
		let params = wide(&args.iter().map(|a| quote_arg(a)).collect::<Vec<_>>().join(" "));
		let file = wide(&this_exe()?);
		let verb = wide("runas");
		// SAFETY: plain data, zeroed.
		let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
		info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
		info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
		info.hwnd = parent as _;
		info.lpVerb = verb.as_ptr();
		info.lpFile = file.as_ptr();
		info.lpParameters = params.as_ptr();
		info.nShow = 0; // SW_HIDE: a debug build's console window would only flash.
		// SAFETY: the structure and its strings are valid for the call.
		if unsafe { ShellExecuteExW(&mut info) } == 0 {
			let e = io::Error::last_os_error();
			return if e.raw_os_error() == Some(ERROR_CANCELLED) { Ok(Elevated::Cancelled) } else { Err(e) };
		}
		let mut code = 1u32;
		// SAFETY: the process handle that SEE_MASK_NOCLOSEPROCESS asked for, closed after.
		unsafe {
			WaitForSingleObject(info.hProcess, INFINITE);
			GetExitCodeProcess(info.hProcess, &mut code);
			windows_sys::Win32::Foundation::CloseHandle(info.hProcess);
		}
		Ok(if code == 0 { Elevated::Succeeded } else { Elevated::Failed })
	}

	// ----- Running as the service -----

	static STATUS_HANDLE: AtomicIsize = AtomicIsize::new(0);
	static BODY: Mutex<Option<Body>> = Mutex::new(None);
	static STOP_SENDER: Mutex<Option<std::sync::mpsc::Sender<()>>> = Mutex::new(None);

	fn report(state: u32, wait_hint_ms: u32) {
		let handle = STATUS_HANDLE.load(Ordering::SeqCst);
		if handle == 0 {
			return;
		}
		let accepted = if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_PRESHUTDOWN } else { 0 };
		let st = SERVICE_STATUS {
			dwServiceType: SERVICE_WIN32_OWN_PROCESS,
			dwCurrentState: state,
			dwControlsAccepted: accepted,
			dwWin32ExitCode: 0,
			dwServiceSpecificExitCode: 0,
			dwCheckPoint: 0,
			dwWaitHint: wait_hint_ms,
		};
		// SAFETY: the handle RegisterServiceCtrlHandlerExW returned.
		unsafe { SetServiceStatus(handle as SERVICE_STATUS_HANDLE, &st) };
	}

	unsafe extern "system" fn control_handler(control: u32, _event_type: u32, _event_data: *mut core::ffi::c_void, _context: *mut core::ffi::c_void) -> u32 {
		const NO_ERROR: u32 = 0;
		const ERROR_CALL_NOT_IMPLEMENTED: u32 = 120;
		match control {
			SERVICE_CONTROL_STOP | SERVICE_CONTROL_PRESHUTDOWN | SERVICE_CONTROL_SHUTDOWN => {
				logger::info(if control == SERVICE_CONTROL_STOP { "The service was asked to stop." } else { "Windows is shutting down; stopping." });
				// Saving everything usually takes well under a second.
				report(SERVICE_STOP_PENDING, 30_000);
				if let Some(tx) = STOP_SENDER.lock().unwrap().take() {
					let _ = tx.send(());
				}
				NO_ERROR
			}
			SERVICE_CONTROL_INTERROGATE => NO_ERROR,
			_ => ERROR_CALL_NOT_IMPLEMENTED,
		}
	}

	unsafe extern "system" fn service_main(_argc: u32, _argv: *mut windows_sys::core::PWSTR) {
		let name = wide(SERVICE_NAME);
		// SAFETY: a zero-terminated name and a handler that lives as long as the process.
		let handle = unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(control_handler), std::ptr::null_mut()) };
		if handle.is_null() {
			logger::debug("RegisterServiceCtrlHandlerExW", io::Error::last_os_error());
			return;
		}
		STATUS_HANDLE.store(handle as isize, Ordering::SeqCst);
		let (tx, rx) = std::sync::mpsc::channel();
		*STOP_SENDER.lock().unwrap() = Some(tx);
		// Running at once: the body waits for the data folder in the background.
		report(SERVICE_RUNNING, 0);
		if let Some(body) = BODY.lock().unwrap().take() {
			body(rx);
		}
		report(SERVICE_STOPPED, 0);
	}

	/// Runs `body` as the Windows service, if the service manager started this process; otherwise returns it, for the
	/// caller to run some other way.  `body` gets a receiver that is signalled when the service is to stop, and returns
	/// once everything is saved.
	pub fn run_dispatcher(body: Body) -> Result<(), Body> {
		*BODY.lock().unwrap() = Some(body);
		let mut name = wide(SERVICE_NAME);
		let table = [
			SERVICE_TABLE_ENTRYW { lpServiceName: name.as_mut_ptr(), lpServiceProc: Some(service_main) },
			SERVICE_TABLE_ENTRYW { lpServiceName: std::ptr::null_mut(), lpServiceProc: None },
		];
		// SAFETY: a table ending with a null entry.  Returns when the service has stopped.
		let ok = unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) };
		if ok == 0 {
			// ERROR_FAILED_SERVICE_CONTROLLER_CONNECT: not started by the service manager.
			return Err(BODY.lock().unwrap().take().expect("the body is still there"));
		}
		Ok(())
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn parses_service_command_lines() {
		// As this build and the .NET build install it.
		let (exe, data) = parse_command_line(r#""C:\Program Files\PingTracer\PingTracer.exe" --service --data "C:\Users\me\AppData\Roaming\PingTracer""#);
		assert_eq!(exe.as_deref(), Some(r"C:\Program Files\PingTracer\PingTracer.exe"));
		assert_eq!(data.as_deref(), Some(r"C:\Users\me\AppData\Roaming\PingTracer"));
		// Unquoted, with a space in the path.
		let (exe, data) = parse_command_line(r"C:\My Tools\PingTracer.exe --service --data D:\pt");
		assert_eq!(exe.as_deref(), Some(r"C:\My Tools\PingTracer.exe"));
		assert_eq!(data.as_deref(), Some(r"D:\pt"));
		assert_eq!(parse_command_line(r"C:\x\PingTracer.exe --service").1, None);
	}

	#[cfg(windows)]
	#[test]
	fn knows_the_folders_of_earlier_versions() {
		assert!(is_per_user_folder(r"C:\Users\Me\AppData\Roaming\PingTracer\pt3"));
		assert!(!is_per_user_folder(r"C:\Users\Me\AppData\Roaming\PingTracer"));
		assert!(!is_per_user_folder(r"D:\Portable\PingTracer\pt3"));
		assert!(!is_per_user_folder(r"C:\ProgramData\PingTracer"));
	}

	#[test]
	fn quotes_arguments_for_the_c_runtime() {
		assert_eq!(quote_arg("plain"), "plain");
		assert_eq!(quote_arg(""), "\"\"");
		assert_eq!(quote_arg(r"C:\Program Files\x"), r#""C:\Program Files\x""#);
		assert_eq!(quote_arg(r"C:\a b\"), r#""C:\a b\\""#);
		assert_eq!(quote_arg(r#"say "hi""#), r#""say \"hi\"""#);
		// Round trip through the parser the service uses.
		let line = format!("{} --service --data {}", quote_arg(r"C:\a b\PingTracer.exe"), quote_arg(r"C:\Users\me\data"));
		assert_eq!(parse_command_line(&line), (Some(r"C:\a b\PingTracer.exe".into()), Some(r"C:\Users\me\data".into())));
	}

	#[cfg(windows)]
	#[test]
	fn compares_paths_like_windows() {
		assert!(same_path(r"C:\Users\Me\AppData\Roaming\PingTracer", "c:/users/me/appdata/roaming/pingtracer/"));
		assert!(!same_path(r"C:\a\b", r"C:\a\c"));
		assert_eq!(native_folder_path(std::path::Path::new("C:/")), r"C:\.");
		assert_eq!(native_folder_path(std::path::Path::new(r"C:\x\y\")), r"C:\x\y");
	}
}
