# Developing PingTracer

This file is for people working on PingTracer's code.  If you just want to use PingTracer, see [README.md](README.md).

## Branches

- `master`: PingTracer 3, with a native window drawn by [egui](https://github.com/emilk/egui) (see [docs/native-ui.md](docs/native-ui.md)).  New work goes here.
- `tauri`: PingTracer 3 up to 3.0.0-a1, whose window was the web interface in a [Tauri](https://tauri.app/) 2 webview.  Kept for reference; no longer developed.
- `net462`: PingTracer 2.x, which must keep targeting .NET Framework 4.6.2 for older Windows installations.  Contributions based on 2.x go there.

## PingTracer 3

PingTracer 3 is a Rust program whose user interface (`app/src/gui/`) is drawn with egui and OpenGL.  The same code runs in two places: in the program's own window, and, compiled to WebAssembly (`app/src/web/`) and drawn with WebGL, in the browsers its web server serves.  Both are clients of the same hub and use the same messages.  (Up to 3.0.0-a6, browsers got a separate interface written with Vue, in `ui/`.)  The program is a single executable with no runtime to install.

PingTracer 3 began as a C# (.NET 10) program, which is in `master`'s history.  A Tauri port replaced it and kept its data folder format (`settings.cfg`, `hosts.cfg`, `.ptrc` graph data, `Logs/`, and the lock files), and after 3.0.0-a1 the native egui window replaced Tauri's webview (the `tauri` branch keeps that version).

Not ported yet: https for the web interface, installing the background service on Linux (a systemd unit), and pinging on macOS (pings there are reported as lost until it is written).

### Data folder

On Windows, PingTracer 3 keeps its data in `%ProgramData%\PingTracer`, which everyone on the computer shares and may change, since its settings are for the whole computer.  Elsewhere it is `PingTracer/pt3` in the platform's configuration directory.  Up to 3.0.0-dev6 it was `%APPDATA%\PingTracer\pt3` on Windows; `data_move.rs` moves that, when a window starts or the installer updates the service.  It stays in use while another PingTracer uses it.

PingTracer 1.x and 2.x can still be used beside it: they keep their files in `%APPDATA%\PingTracer`.  On the first run, PingTracer 3 copies the older versions' `settings.cfg` and `hosts.cfg` (leaving them as they were) and converts the copies: host history becomes configurations, and ping rates become intervals.  Graph data that development builds of PingTracer 3 saved in the older folder (`data`) is moved.

The portable version is the same executable with "portable" in its file name, such as `PingTracer-Portable.exe`.  Its data folder is the `pt3` folder beside the executable, however it is started, and it imports from PingTracer 1.x and 2.x if their `settings.cfg` is beside the executable.  Without that word in the name, nothing beside the executable or in the current directory matters.  (Up to 3.0.0-dev6, the current directory decided: a `pt3` folder or an older version's `settings.cfg` there.  To keep using such a folder, put the portable executable next to its `pt3` folder.)  `--data "folder"` overrides both.

### Web interface and background service

PingTracer also serves its user interface to browsers, at `http://localhost:8010/` by default.  **Web interface & service** in PingTracer's main menu shows the address and sets the port and the network access: only this computer by default, or all network interfaces, or particular network adapters.  The web interface has no password, so the dialog warns to only allow access from networks you trust.  Only PingTracer's own window can change these settings, never a browser.

The same dialog installs PingTracer as a **Windows service**, which monitors from the moment the computer starts, whether or not anyone is signed in, and restarts by itself if it fails.  While a PingTracer window is monitoring, the service waits, and it takes over when that window closes; windows opened while the service monitors are its clients and work as before.  The service runs the executable from where it was when installed, with the data folder of the window that installed it.  It runs as its own account, `NT SERVICE\PingTracer`, which has few rights (up to 3.0.0-dev6 it was LocalSystem); installing gives that account access to the data folder and the executable, and puts it in the Performance Log Users group, which seeing a program's UDP traffic needs.  Windows makes it a small profile folder in `C:\Windows\ServiceProfiles`, which it keeps open until the computer restarts, so uninstalling usually leaves that.  The portable version cannot be installed as a service.  Installing, uninstalling and moving the service need administrator rights (a UAC prompt); that person may start and stop it without one, for example to replace `PingTracer.exe` with a new version.  When the service runs a different copy of PingTracer than the window's, the dialog offers to move the service to the window's copy.

The service is the same executable started with `--service`.  Run that way from a terminal (on any platform), PingTracer runs without a window until Ctrl+C, and windows for the same data folder connect to it.

### Several windows, and opening them at sign-in

Any number of PingTracer windows (and the service) can run at once with the same data folder.  The first one holds the data folder's lock (`PingTracer.lock`) and monitors: it pings, saves the data and runs the web interface.  The others show its graphs through a named pipe (a Unix socket on Linux).  When the one that monitors closes or crashes, one of the others takes the lock within a moment and monitors in its place; configurations that were running keep running.

Each window can show its own configurations in its own panes, at its own place on the screen, and can show only the graphs (the ⛶ button or the G key; point at the top edge of the window to move it or bring the controls back, or press G or Esc).  When the window of the PingTracer that monitors closes, it saves its position and what it shows (the overview, the panes and their layout, or one graph, and graphs only), and the next window opened without arguments shows the same; the background service saves those of the window that closes.  **Startup options** in the main menu shows the command line that opens a window like the current one, and adds it to the Startup folder (`~/.config/autostart` on Linux) so it opens when you sign in.  For a layout of several windows, add a shortcut from each.  It also lists the startup shortcuts that open PingTracer, including those made for PingTracer 2, to try, update, point at this copy, or remove.

### Pinging on Linux

PingTracer needs no root.  It sends pings with the unprivileged "ping sockets" Linux offers to the groups in the kernel setting `net.ipv4.ping_group_range`, which most distributions open to everyone.  Ubuntu 24.04 and the distributions based on it (such as Linux Mint 22) leave it closed, and then PingTracer uses raw ICMP sockets instead, which need the `CAP_NET_RAW` capability.  If neither works, every ping is reported as lost and the log says why.  Either fix works:

- Give PingTracer the capability, as `ping` itself has it (again after replacing the file): `sudo setcap cap_net_raw=ep ./PingTracer`
- Or allow ping sockets for every user: `sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"`, and to keep it after a restart, put `net.ipv4.ping_group_range = 0 2147483647` in a file in `/etc/sysctl.d/`.

### Simulated hosts

Host names that begin with `sim:` (such as `sim:demo`) are pinged on a simulated network (`app/src/ping/simulated.rs`) instead of the real one: a route with a silent hop, a load-balanced hop, a rate-limited hop, a periodic route change, and periodic loss bursts, latency spikes and brief outages.  Use it to work on the user interface without depending on real network conditions.

## Building

Windows x64: run `build_win_release.cmd`.  It needs [Rust](https://rustup.rs) (with the Visual Studio C++ build tools its installer asks for), and produces `Releases\windows-x64\PingTracer.exe` and its zip (see Releases below).

For testing, `build_win_debug.cmd` makes an unoptimized build in `Releases\windows-x64-debug\PingTracer.exe`.  It rebuilds in seconds (about half a minute when the user interface changed, which is compiled twice) instead of minutes, and it opens a console window that shows the log.

Linux: run `build_linux_release.sh`.  It needs Rust and a few development packages (the script lists the Debian and Ubuntu ones), and produces `Releases/linux-x86_64/PingTracer` and its zip.  It links only the C library; when it opens its window it loads OpenGL (Mesa or the graphics driver), X11 or Wayland, and `libxkbcommon` (with `libxkbcommon-x11` on X11), which desktop distributions have (a minimal Xfce install lacked `libxkbcommon-x11-0`).  It needs glibc 2.34 or newer, as on Ubuntu 22.04, Debian 12 and later; build releases on Ubuntu 22.04 so they run on as many distributions as possible.  On a machine with 4 GB of memory, set `CARGO_BUILD_JOBS=3` or the compiler can run out of memory.

The build scripts first build the browser interface with `app/web-build`, a small program of its own that compiles it to WebAssembly (the scripts add Rust's `wasm32-unknown-unknown` target if it is missing), makes the JavaScript that loads it and compresses the files into `app/web-dist`.  `app/build.rs` embeds them in the executable.  Building with `cargo build` alone uses whatever is in `app/web-dist`; without it, browsers get a message instead.

Each platform needs its own executable, built on that platform.  macOS has no build script yet.

### Releases

The version is in `app/Cargo.toml` (only there), and may have a pre-release part, such as `3.0.0-a1`.  It shows in the window title and the log.

Besides the executable, each release build script zips it as `Releases/<version>/PingTracer-<version>-<platform>.zip`, so that a release's folder collects every platform's zip, ready to upload to the GitHub release.  The Windows zip is the portable version, with the program named `PingTracer-Portable.exe`.  The platforms are named `windows-x64-portable` and `linux-x64-desktop` (or `linux-arm64-desktop`); a build for macOS would be `macos-arm64`, and one without a window for servers `linux-x64-headless`.  Releases are tagged with the bare version (`3.0.0-a1`, no `v`) and titled `PingTracer <version>`.

### The Windows installer

`installer/PingTracer.iss` is compiled by `build_win_release.cmd` if Inno Setup 6.3 or newer is installed (`winget install JRSoftware.InnoSetup`), to `Releases/<version>/PingTracer-<version>-windows-x64-setup.exe`.  It installs in Program Files and has one page, which shows the installed version and the new one.

What an update needs is in `update.rs`, run by the installer: `--prepare-update` closes the windows and stops the service, `--finish-update` updates the service and starts it if it ran, and `--reopen-windows` opens the windows again.  Each window writes its position, size, view and layout to `%ProgramData%\PingTracer\update` as it closes, for the one opened in its place.  These commands affect every PingTracer window that uses the usual data folder, so try them in Windows Sandbox, not beside a PingTracer you use.

### Working on the user interface

The window: `cargo run -- --data <a scratch folder> --port 8061 -h sim:demo -s` in `app/` builds and opens it with a simulated host (or `build_win_debug.cmd`).  `cargo test` runs the tests.

The browser interface is the same code, so most work is easiest to try in the window.  To see it in a browser, run a PingTracer with `PINGTRACER_WWW` set to the full path of `app\web-dist\www`, and after each change run `cargo run -p web-build --profile tool -- --quick` in `app/` and reload the page; PingTracer itself need not be rebuilt.  In code that both run, use `web_time::Instant` instead of the standard library's (which panics in a browser), no threads and no files; `gui::IN_BROWSER` tells them apart.  `?fps` in the address (`http://localhost:8061/?fps`) does what `PINGTRACER_FPS` does, in the browser's console.

Environment variables for development:

- `PINGTRACER_WWW` (`app\web-dist\www`) makes the web server serve the files from that folder instead of those embedded in the executable.
- `PINGTRACER_STARTUP_FOLDER` makes the Startup options dialog use that folder instead of the real Startup folder, for testing startup shortcuts.
- `PINGTRACER_WEB_PORT` does the same as `--port`, so that a second copy with its own data folder can run beside the usual one.
- `PINGTRACER_FPS` makes the window log how many frames it draws a second, and how long its own code takes for each, every 10 seconds.

## Repository layout

| Path | What it is |
|---|---|
| `app/` | The program (`Cargo.toml`, `build.rs`, `src/`) |
| `app/web-build/` | Builds the browser interface into `app/web-dist/` |
| `docs/` | Design notes from PingTracer 3's development |
| `build_win_release.cmd` | Builds the Windows x64 executable |
| `build_win_debug.cmd` | Builds an unoptimized Windows executable for testing |
| `build_linux_release.sh` | Builds the Linux executable, on Linux |

In `app/src/`:

| File | What it does |
|---|---|
| `main.rs`, `host.rs`, `rt.rs` | Startup and the ways to run (window, service, service commands); the instance lock and taking over from the PingTracer that monitored; what the window asks of the program (connecting to the hub, the service, startup shortcuts); the background runtime |
| `gui/` | The window (egui): see the comment at the top of `gui/mod.rs` for its files |
| `web/` | The browser interface's own part: its `main.rs`, `host.rs` (the WebSocket) and `logger.rs` in place of the program's, and the page. `shared.rs` has what both need |
| `window_args.rs`, `window_frame.rs` | A window's arguments (`-h`, `--panes`, `-l`, `-s`, `-m`): reading and writing them, and placing the window |
| `startup.rs` | Startup shortcuts (the Startup folder on Windows, autostart entries on Linux) |
| `web_server.rs` | The embedded web server: the user interface's files, its WebSocket, and where it listens |
| `service.rs` | The Windows service: running as one, and installing, controlling and moving it |
| `data_move.rs`, `legacy.rs` | Moving the data folder of earlier versions of PingTracer 3, and importing from 1.x and 2.x |
| `update.rs` | What the installer and the uninstaller run: closing and reopening windows and the service, and removing everything |
| `local_link.rs` | The named pipe (Unix socket elsewhere) through which a window is the client of the PingTracer that monitors |
| `net_interfaces.rs` | Network adapters and their addresses, for the web interface's network access |
| `hub.rs` | Runs configurations and serves the user interface: channels, session feeds, every client action |
| `client.rs`, `frames.rs` | Each client's send queue, and the binary frames of ping data |
| `ping_session.rs` | One run of a configuration |
| `route_monitor.rs` | Ping cycles and route tracking for one host |
| `send_phase.rs` | Spreads the cycles of the hosts being pinged over time, so they do not all reach the first routers at once |
| `event_log/` | Each configuration's event log (`Event Logs/` in the data folder): outages, loss and latency episodes, route changes, hourly statistics. Its `README.txt` documents the format and is written next to the logs |
| `log_budget.rs` | Keeps the monthly log files and the event logs together under the "Log size limit" setting: the largest logs lose their oldest lines |
| `ping/windows.rs` | ICMP with IcmpSendEcho2 / Icmp6SendEcho2 (real round trip times for "TTL expired" replies) |
| `ping/linux.rs` | ICMP with unprivileged ping sockets, or raw sockets (see [Pinging on Linux](#pinging-on-linux)) |
| `ping/simulated.rs` | The simulated network used for `sim:` hosts |
| `storage/` | Sessions, hop series, the `.ptrc` file format, retention |
| `settings.rs`, `configs.rs`, `xml.rs` | The XML settings and configuration files |
| `logger.rs`, `clock.rs`, `dns.rs` | Monthly log files, time, host name resolution |
