# Ping Tracer

Ping Tracer continuously pings each network host between your computer and a given destination, helping identify the source of connectivity problems.  The latency over time is shown on graphs, and each instance of packet loss is marked in red.

<img width="732" height="490" alt="image" src="https://github.com/user-attachments/assets/20b113da-c1c6-45e2-854a-f51284398560" />

A common use for such a tool is to monitor your connection to a multiplayer game server so you know who to blame when you experience lag.  For example, if you experience a terrible moment of lag and you see that every node beyond your router is showing elevated latency or packet loss, then the lag was on your end.  Typically, a poorly performing node will affect your connection to every node after it.

Some routers implement [ICMP rate limiting](https://docs.paloaltonetworks.com/pan-os/10-0/pan-os-admin/networking/session-settings-and-timeouts/icmp/icmpv6-rate-limiting.html) in a way that penalizes rapid pinging, so a hop may show packet loss that is not representative of actual network performance.  Loss that continues through to the destination is the loss that matters.

## This branch: PingTracer 3 on Tauri

The `tauri` branch is a port of PingTracer 3 (the `master` branch, C# on .NET 10) to [Tauri](https://tauri.app/) 2: a Rust backend with the same Vue user interface, shown in the operating system's webview (WebView2 on Windows).  The program is a single executable with no runtime to install.

It shares its data folder format with the .NET build (`settings.cfg`, `hosts.cfg`, `.ptrc` graph data, `Logs/`, and the lock files).

PingTracer 3 keeps its data in a `pt3` folder inside the data folder of PingTracer 1.x and 2.x (`%APPDATA%\PingTracer\pt3`), so that the older versions, which save `settings.cfg` and `hosts.cfg` in their own format and take no lock, can still be used beside it.  On the first run, PingTracer 3 copies the older versions' `settings.cfg` and `hosts.cfg` (leaving them as they were) and converts the copies: host history becomes configurations, and ping rates become intervals.  Graph data that development builds of PingTracer 3 saved in the older folder (`data`) is moved.

Not ported yet: https for the web interface, installing the background service on Linux (a systemd unit), and pinging on macOS (pings there are reported as lost until it is written).

### Web interface and background service

PingTracer also serves its user interface to browsers, at `http://localhost:8010/` by default.  The **Web & service** button in PingTracer's window shows the address and sets the port and the network access: only this computer by default, or all network interfaces, or particular network adapters.  The web interface has no password, so only allow access from networks you trust.  Only PingTracer's own window can change these settings, never a browser.

The same button installs PingTracer as a **Windows service**, which monitors from the moment the computer starts, whether or not anyone is signed in, and restarts by itself if it fails.  While a PingTracer window is monitoring, the service waits, and it takes over when that window closes; windows opened while the service monitors are its clients and work as before.  The service runs the executable from where it was when installed, with the data folder of the person who installed it.  Installing, uninstalling and moving the service need administrator rights (a UAC prompt); that person may start and stop it without one, for example to replace `PingTracer.exe` with a new version.  A window started from a different copy of PingTracer than the one the service runs offers to move the service to that copy.

The service is the same executable started with `--service`.  Run that way from a terminal (on any platform), PingTracer runs without a window until Ctrl+C, and windows for the same data folder connect to it.

### Several windows, and opening them at sign-in

Any number of PingTracer windows (and the service) can run at once with the same data folder.  The first one holds the data folder's lock (`PingTracer.lock`) and monitors: it pings, saves the data and runs the web interface.  The others show its graphs through a named pipe (a Unix socket on Linux).  When the one that monitors closes or crashes, one of the others takes the lock within a moment and monitors in its place; configurations that were running keep running.

Each window can show its own configurations in its own panes, at its own place on the screen, and can show only the graphs (the ⛶ button or the G key; point at the top edge of the window to move it or bring the controls back).  The **Startup** button shows the command line that opens a window like the current one, and adds it to the Startup folder (`~/.config/autostart` on Linux) so it opens when you sign in.  For a layout of several windows, add a shortcut from each.  It also lists the startup shortcuts that open PingTracer, including those made for PingTracer 2, to try, update, point at this copy, or remove.

### Pinging on Linux

PingTracer needs no root.  It sends pings with the unprivileged "ping sockets" Linux offers to the groups in the kernel setting `net.ipv4.ping_group_range`, which most distributions open to everyone.  Ubuntu 24.04 and the distributions based on it (such as Linux Mint 22) leave it closed, and then PingTracer uses raw ICMP sockets instead, which need the `CAP_NET_RAW` capability.  If neither works, every ping is reported as lost and the log says why.  Either fix works:

- Give PingTracer the capability, as `ping` itself has it (again after replacing the file): `sudo setcap cap_net_raw=ep ./PingTracer`
- Or allow ping sockets for every user: `sudo sysctl -w net.ipv4.ping_group_range="0 2147483647"`, and to keep it after a restart, put `net.ipv4.ping_group_range = 0 2147483647` in a file in `/etc/sysctl.d/`.

## Building

Windows x64: run `build_win_release.cmd`.  It needs [Rust](https://rustup.rs) (with the Visual Studio C++ build tools its installer asks for) and [Node.js](https://nodejs.org), and produces `Releases\windows-x64\PingTracer.exe`.

For testing, `build_win_debug.cmd` makes an unoptimized build in `Releases\windows-x64-debug\PingTracer.exe`.  It rebuilds in seconds instead of most of a minute, and it opens a console window that shows the log.

Linux: run `build_linux_release.sh`.  It needs Rust, Node.js and Tauri's build packages (the script lists the Debian and Ubuntu ones), and produces `Releases/linux-x86_64/PingTracer`.  That needs WebKitGTK 4.1 and glibc 2.34 or newer to run, as on Ubuntu 22.04, Debian 12 and later; build releases on Ubuntu 22.04 so they run on as many distributions as possible.

Each platform needs its own executable, built on that platform.  macOS has no build script yet.

### Working on the user interface

Run `npm run dev` in `ui/` (the Vite development server, which reloads as you edit), then `cargo run` in `src-tauri/`.  A build without the `tauri/custom-protocol` feature, as `cargo run` makes, loads the user interface from the development server instead of embedding it.

## Command line arguments

- `--data "folder"`: use this data folder instead of the usual one.  Without it, PingTracer uses `%APPDATA%\PingTracer\pt3`, or in portable mode the current directory's `pt3` folder: when the current directory has one, or holds an older version's `settings.cfg`.
- `-h "name"` (or `--host`): show a configuration, found by display name or host.  Each `-h` is a pane.  If none matches, a configuration with that name as its host is created.
- `-4` or `-6`, `-t1` or `-t0`: after `-h`, prefer a configuration that uses IPv4 / IPv6, and that traces the route / does not (and create it so).
- `--panes "layout"`: arrange the `-h` panes.  `col(1,2,3)` stacks panes 1 to 3 (the `-h` arguments in order), `row(...)` puts them side by side, and they nest: `row(1:70,col(2,3):30)`, where the numbers after colons are shares of the space.  Pane 0 is an empty pane; `col` or `row` alone means every pane in order.  Without it, the panes are stacked.
- `-l x,y,w,h` (or `--location`): the window's position and size on the screen, in pixels (the visible window, without the invisible resizing borders).  Width and height are optional.
- `-s` (or `--start`): start monitoring the configurations shown.
- `-m` (or `--graphs-only`): show only the graphs: no title bar, menus or toolbars.

  These are PingTracer 2's arguments, so its shortcuts work unchanged; `-h` may now be repeated and `--panes` is new.  For example: `PingTracer.exe -h "www.google.com ipv4" -4 -t1 -h "www.google.com ipv6" -6 -t1 -h switches -t0 --panes col(1:35,2:35,3:30) -l 7180,-1080,500,1050 -s -m`.  Arguments that cannot be read are reported when PingTracer starts.
- `--port N`: serve the web interface on this port without saving it (0 picks a free port, which is saved).  The environment variable `PINGTRACER_WEB_PORT` does the same, so that a second copy with its own data folder can run beside the usual one.
- `--service`: run without a window (see above).
- `--install-service`, `--uninstall-service`, `--start-service`, `--stop-service`, `--migrate-service`: install or control the Windows service with `--data`'s folder, then exit.  These need administrator rights; the window runs them elevated.

For work on the user interface, the environment variable `PINGTRACER_WWW` (such as `ui\dist`) makes the web server serve the files from that folder instead of those embedded in the executable.  For testing startup shortcuts, `PINGTRACER_STARTUP_FOLDER` makes the Startup dialog use that folder instead of the real Startup folder.

## Repository layout

| Path | What it is |
|---|---|
| `src-tauri/` | The Rust backend: a Tauri application (`Cargo.toml`, `tauri.conf.json`, `src/`) |
| `ui/` | The Vue user interface (Vite) |
| `docs/` | Design notes from PingTracer 3's development |
| `build_win_release.cmd` | Builds the Windows x64 executable |
| `build_win_debug.cmd` | Builds an unoptimized Windows executable for testing |
| `build_linux_release.sh` | Builds the Linux executable, on Linux |

In `src-tauri/src/`:

| File | What it does |
|---|---|
| `main.rs` | Startup and the ways to run (window, service, service commands), the instance lock and taking over from the PingTracer that monitored, the window, and the IPC commands the user interface calls |
| `window_args.rs`, `window_frame.rs` | A window's arguments (`-h`, `--panes`, `-l`, `-s`, `-m`): reading and writing them, and placing the window |
| `startup.rs` | Startup shortcuts (the Startup folder on Windows, autostart entries on Linux) |
| `web_server.rs` | The embedded web server: the user interface's files, its WebSocket, and where it listens |
| `service.rs` | The Windows service: running as one, and installing, controlling and moving it |
| `local_link.rs` | The named pipe (Unix socket elsewhere) through which a window is the client of the PingTracer that monitors |
| `net_interfaces.rs` | Network adapters and their addresses, for the web interface's network access |
| `hub.rs` | Runs configurations and serves the user interface: channels, session feeds, every client action |
| `client.rs`, `frames.rs` | Each client's send queue, and the binary frames of ping data |
| `ping_session.rs` | One run of a configuration |
| `route_monitor.rs` | Ping cycles and route tracking for one host |
| `ping/windows.rs` | ICMP with IcmpSendEcho2 / Icmp6SendEcho2 (real round trip times for "TTL expired" replies) |
| `ping/simulated.rs` | The simulated network used for `sim:` hosts |
| `storage/` | Sessions, hop series, the `.ptrc` file format, retention |
| `settings.rs`, `configs.rs`, `xml.rs` | The XML settings and configuration files |
| `logger.rs`, `clock.rs`, `dns.rs` | Monthly log files, time, host name resolution |

## Branches

- `tauri`: this port.
- `master`: PingTracer 3 in C# (.NET 10), an experimental redesign that may change without notice.
- `net462`: PingTracer 2.x, which must keep targeting .NET Framework 4.6.2 for older Windows installations.  Contributions based on 2.x go there.
