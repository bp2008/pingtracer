# The native window (egui)

Since 3.0.0-a2, PingTracer's window is drawn by [egui](https://github.com/emilk/egui) through OpenGL instead of
being a web page in Tauri's webview. Everything else is unchanged: the hub, the ping sessions, storage, the web server
(which gives browsers the same interface, compiled to WebAssembly: see "In a browser"), the local link between PingTracer instances, and the
Windows service.

## Why egui, and not GPUI

GPUI was the suggestion. Before porting anything, I built the same small test window in each candidate and measured
them on this PC (Windows 11, release builds):

| | Executable | Working set | CPU, idle window | Threads | Runs in a browser |
|---|---|---|---|---|---|
| Tauri (3.0.0-a1) | 6.5 MB | 230–300 MB (7 processes) | — | 200+ | yes (it is a web page) |
| GPUI | 7.5 MB | — | 2.7% of a core | 32–42 | experimental |
| egui, wgpu renderer | — | 265 MB | — | — | yes (WebGL/WebGPU) |
| **egui, OpenGL renderer** | **4.8 MB** | **84 MB** | **0.6% of a core** | **~16** | **yes (WebGL)** |

GPUI is Zed's framework: fast, but its API changes with Zed's needs, its documentation is thin, it has no stable
release, and its web target is experimental. Even idle it used more CPU than egui. egui is mature (version 0.38,
widely used), has a stable API with good documentation, draws nothing when nothing changes, and compiles to
WebAssembly, so the same window code also runs in a browser (see "In a browser"). Its OpenGL renderer ("glow")
uses far less memory than its wgpu renderer, so the branch uses glow.

egui is "immediate mode": every frame, the code describes the whole window again from the current state. That makes
the interface code short and hard to get out of sync with the data (no widget state to update), which helps
maintenance. A frame is drawn only when something happens: input, data from the hub, an animation, or a timer the code
asked for.

## Measurements of the port

Release builds, one traced configuration (`-h sim:demo -s`, 13 hops at one ping a second), the graph showing, fresh
data folder, measured 45 s after start, CPU averaged over the next 60 s. The window was in the background. Ranges are
over three runs of each.

**Windows 11** (this PC, GPU drivers):

| | Executable | Window shown after | Processes | Working set | Private | Threads | CPU (one core = 100%) |
|---|---|---|---|---|---|---|---|
| Tauri (3.0.0-a1) | 6.5 MB | 182–253 ms | 7 | 403–417 MB | 297–317 MB | 211–239 | 14.8–16.9% |
| egui | 9.3 MB | 53–194 ms | 1 | 91 MB | 101–102 MB | 18–19 | 0.4–1.0% |

Measured once at 152 MB working set (all other runs 91–93 MB); I could not reproduce that. Over 2.5 minutes the
working set stayed at 91–94 MB. Closing the window takes 100–130 ms. Before the repaint changes described below, the
egui build used 1.1–2.3% of a core.

**Linux** (Ubuntu 24.04 VM, Xfce on X11, no GPU: everything is drawn in software, which makes every frame expensive):

| | Executable | Processes | Resident memory | Threads | CPU |
|---|---|---|---|---|---|
| Tauri (3.0.0-a1) | 7.0 MB | 3 | 651 MB (302 MB anonymous) | 69 | 230% |
| egui | 14.0 MB | 1 | 129 MB (43 MB anonymous) | 21 | 16% |

Frames drawn while a live graph scrolls: 5 a second (measured with `PINGTRACER_FPS`). Earlier, a pulsing LIVE dot
asked for 10 repaints a second and each reply from a hop for its own; the dot is now steady and live replies share one
repaint at most every 150 ms. On Linux that took CPU from 44% to 16%.

The executable is larger than Tauri's (Tauri uses the system's webview; egui brings its own renderer, fonts and text
layout), but within the 20 MB limit. The Linux one is larger than the Windows one. Measured by building without each
optional part:

| Linux build | Executable |
|---|---|
| As released (accessibility, Wayland and X11, system fonts) | 14.0 MB |
| Without accessibility (AccessKit, which talks to screen readers over D-Bus) | 11.8 MB |
| Without Wayland (X11 programs still run under Wayland) | 13.7 MB |
| Without the system's fonts (egui's own font only) | 13.5 MB |

Accessibility is most of the difference. I kept all three: screen reader support is worth 2.2 MB, and the build stays
under the 20 MB limit.

The Linux executable needs no graphics libraries to start: it loads them when it opens its window, so `--service`
runs on a machine without a display (tested with no display: it monitored and served the web interface).

## How it is put together

- `app/src/main.rs`, `host.rs`: start-up, the instance lock, and the backend on its own Tokio runtime (`rt.rs`). The
  window connects to the hub like any client: directly when this PingTracer monitors, or through the local link
  (named pipe) when another one does, and it reconnects and takes over as before.
- `app/src/gui/`: the window. `conn.rs` receives the hub's JSON and binary messages; `model.rs` and `data.rs` hold what
  they say. `graph/` is the graph: the
  bars are drawn into textures by a small OpenGL shader (`graph/bars.rs`), with a CPU fallback. The other files are
  listed at the top of `gui/mod.rs`.
- The window remembers its own preferences (zoom, the overview's time scale, the layout of panes) in
  `window-prefs.json` in the data folder, as the browser keeps them in its local storage.

Comments explain the Rust where it is not obvious (ownership, `Arc<Mutex<…>>`, why something runs on another thread).

For testing, two environment variables:

- `PINGTRACER_FPS=1` logs the frames drawn per second, and the time spent in the interface code, every 10 seconds.
- `PINGTRACER_SCREENSHOT=<path>.bmp` makes the window save a picture of itself there every 3 seconds. It works while
  the window is behind others, where capturing the screen (or `PrintWindow`) shows nothing of the OpenGL drawing.

## Status

Working and tested by hand in the window (on Windows; the graphs also on Linux):

- Graphs: zoom levels and the scaling methods, zoom and layout animations, panning and pull-to-live, fill-forward,
  markers, the live strip, the axis, tooltips, the focus marker, saved sessions (History).
- The graph's context menu (right-click, `graph/menu.rs`, issue 88): copy the address, the host name (or the reverse
  DNS name), or a summary of the spot clicked as plain text (what the tooltip says, plus the configuration, the route's
  destination, the hop, and the row's statistics in view); and "Monitor … on its own", which opens a new configuration
  for that host with the graph's settings. A hop of a traced route is then pinged directly by its address; a
  program's host keeps the program's traceroute setting; saving starts it in a new pane below.
- Dialogs can be dragged by their header and stay inside the window: dragged towards the right or bottom edge they
  shrink, and their body scrolls. A double-click on the header puts one back in the middle.
- Graph slots (3.0.0-a5, `docs/storage.md`): rows that continue when a configuration's host, list or traceroute
  setting is changed while it runs, the line marking each change (solid for an edit of the configuration), and a
  program's hosts taking over freed slots.
- Zoom goes out to a week per column, so years of saved history fit on one screen.  The time axis (`graph/axis.rs`) steps by the local calendar: clock times, then days, months and years.
  Every year boundary in view is marked, with its year in bold orange where there is room. Tooltips give the year
  of times outside the current year.
- Panes: split, close, resize by dragging, the layout saved and restored when the window opens again; one-graph view;
  graphs only (G). The pane toolbar drops the status, the counts and then the zoom buttons as a pane narrows.
- The overview: waterfalls for every running configuration on one time scale (all the single and stepped scales),
  summaries, cell tooltips, a menu per configuration (right-click), reordering, the configurations not running.
- The configuration editor (hosts or a program, the ping rate slider with live preview, display options), settings
  (first the data folder: its path, saving session data and event logging with a button each, the storage used),
  the event log, help, the web interface and service dialog (address, port, network access, service install and
  control), and the startup dialog (command line, adding and changing shortcuts).
- Command line arguments `-h`, `--panes`, `-l`, `-s` and `--data`; the window's position and size restored.
- Two windows on one data folder: the second shows the first one's graphs through the local link, and takes over
  monitoring the moment the first closes (the graphs carry on in it).

- The list of a monitored program's hosts below its graph (`flows.rs`), with a test program that opened and closed
  connections to public DNS servers.

Ported but not tested:

- The background service with this window: installing, starting and stopping it need administrator rights (a UAC
  prompt), so I did not try them. The dialog showed the existing service's state correctly. The service itself is the
  unchanged backend.
- `-m` (maximized) and a window restored maximized.

Not done yet:

- Keyboard focus and screen reader labels have had no testing (egui supports AccessKit, which is enabled).
- macOS has never been built.
- Fonts: on Windows the window uses Segoe UI; on Linux DejaVu or Noto if installed, else egui's own font. A few
  symbols depend on the system's fonts.

## In a browser

Up to 3.0.0-a6, browsers got a separate interface written with Vue (`ui/` in the tags up to that version; comments in
`gui/` that name `.js` and `.vue` files mean its files). Now they get the window's own code, compiled to WebAssembly and
drawn on a canvas with WebGL, so there is one interface to maintain, and the build no longer needs Node.js.

- `app/src/web/main.rs` is a second program of the `app` package. It includes the same `gui/` files, with its own
  `host.rs` (a WebSocket to `/ws`) and `logger.rs` (the console) in place of the program's.
- `gui/window.rs` has what only the program's window does: its place on the screen, the web interface and service dialog,
  and the startup options. `gui/window_web.rs` takes its place in a browser: the page's address says what it shows
  (`#/`, `#/panes`, `#/config/<guid>`), so back, forward, bookmarks and links work, and its title names the
  configuration. Buttons that open files or folders of the server are not shown.
- `app/web-build` builds it, with `wasm-bindgen` as a library, so nothing but Rust has to be installed.
- The files are embedded compressed with Brotli and sent as they are to browsers that take it. Browsers say so only over
  HTTPS and for `localhost`; over the network they get gzip, made when asked. File names contain a hash, so a browser
  downloads each build once.
- A page left open while PingTracer is updated loads itself again, once, when it reconnects to the new version.
- Preferences are in the browser's `localStorage`. The program and the page both write only what they changed, so
  several windows or tabs do not undo each other's changes.
- Touch: a tap is a click, holding a finger down opens the context menu, two fingers zoom.
- Over plain HTTP, browsers do not give a page the clipboard, so Copy uses the older way that they still allow there.

What was lost with the Vue interface: a canvas has no text that a browser's screen reader, page search or translation
can use. (The program's own window does support screen readers.) The page also needs WebGL and WebAssembly, which every
current browser has.

Sizes (3.0.0-dev7, release builds): the page is 5.2 MB of WebAssembly, a 1.4 MB download with Brotli or 1.9 MB with
gzip. The Windows executable went from 10.0 to 11.3 MB; the Linux one is 15.5 MB. (Here 1 MB is 1024 × 1024 bytes.)

Tested in Chromium (the browser in the Claude app), with a mouse and with simulated touches: graphs, waterfalls, panes,
menus, dialogs, typing, back and forward, reconnecting, and reloading after an update. Not tested: a real phone (its
on-screen keyboard above all), Firefox and Safari, and how smoothly it draws in a visible tab. The test browser was
covered by other windows, and browsers draw covered pages only about once a second; the interface code took about half a
millisecond for each frame.

## Next steps

1. Test keyboard use and a screen reader in the window, now that accessibility costs 2.2 MB on Linux (above).
