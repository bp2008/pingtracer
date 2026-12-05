# PingTracer UI roadmap: many configurations, dense displays

Design notes for whoever builds the next generations of PingTracer's web interface. They record where the user wants
the interface to go and the reasoning so far. Nothing here is a fixed specification. A first version of the waterfall
homepage was built in December 2026 (see "Built so far" under it), and a first version of process monitoring on
3 December 2026 (see "Process monitoring" below).

## Where this started (November 2026)

Until late November 2026 a PingTracer process ran one configuration at a time (the drop-down at the top left of the
web interface), so watching several hosts meant running several PingTracer processes, each on its own port. The goal
is **one PingTracer process per machine**, able to monitor any number of hosts.

The first step, built in November 2026:

- **Several configurations run at once**, each with its own `PingSession`, saved data and run lock. They keep
  running with no browser open.
- **Running state survives a restart.** The server records which configurations are running (`Settings.runningConfigurations`).
  When PingTracer starts, it starts those configurations again. Stopping a configuration from the web interface removes it
  from the list. Closing PingTracer leaves the list alone, so the same configurations resume next time.
- **One browser window shows any number of configurations.** The page can be split into a grid of panes (each pane
  can be split to the right or downward, and the borders between panes can be dragged). Each pane is a copy of the
  old single-configuration interface with its own configuration, zoom, live/paused state and history viewer. The
  layout is kept in the browser's `localStorage`.
- **One WebSocket per browser tab**, shared by all panes. Browsers allow only about six HTTP/1.1 connections per host,
  and a WebSocket holds one for its whole life, so one socket per pane would exhaust them (and stall ordinary page
  loads) with more than a few panes. Panes subscribe to *channels* over the shared socket instead (see below).

The grid is **deliberately temporary and experimental.** It reuses the existing full graph as-is and is not
polished. Expect it to be replaced by the overview homepage described below, with the full graph becoming the view
you drill into.

### Protocol: channels over one socket

- A channel is either `cfg:<configuration guid>` (that configuration's live and saved data) or `file:<path>` (a saved
  session file opened from History, relative to the data directory).
- The client sends `{ action: "subscribe", channel }` and `{ action: "unsubscribe", channel }`. The browser
  reference-counts subscriptions, so two panes showing the same configuration share one subscription and one data cache.
  After a reconnect the client subscribes again to every channel in use.
- Session metadata (`session` messages) carries its channel. Session ids are unique across the process, so column
  queries and live batches need no channel. `channelReset` tells subscribers to drop a channel's sessions (when saved
  data reloads, for example).
- Run control names the configuration (`start`, `stop`, `setPingRate` take a `guid`), and `status` messages are per
  configuration and go to every client, so every pane and the drop-down can show what is running.
- A configuration's saved data is loaded when something needs it (a subscriber or a run) and dropped from memory a
  while after it has neither.

### Known limits of the grid

- Each full graph uses one or two WebGL2 contexts. Browsers cap a page at roughly 16 live contexts and discard the
  oldest beyond that, so the renderer keeps a budget and falls back to the Canvas 2D bar renderer for panes beyond it.
  The Canvas 2D path is about five times slower per full redraw (still fast enough for a handful of panes).
- Every pane runs its own `requestAnimationFrame` loop. Fine for a few panes; an overview of dozens of
  configurations needs one shared loop and far cheaper per-view work (see the waterfall).

## Next: an overview homepage of waterfalls

The future homepage shows **all running configurations at once in a compact layout**. Each configuration is a small
**waterfall**: a grid of coarse "pixels", each colored by ping response time (green → yellow → red, using PingTracer's
existing good/bad/worse thresholds and the red of packet loss).

The user prototyped a waterfall in the old PingTracer2 project as roughly 300×50 pixels, with time running down the
Y axis the way SDR radio software shows a spectrum waterfall. **PingTracer's waterfalls should instead keep the
long-established PingTracer convention: time is the X axis, new data appears at the right and moves left as it
ages.**

- **Rows are hosts** (hops of a traced route, or the hosts of a multi-host configuration). A configuration with only
  one host shows one row, stretched to the waterfall's height.
- **Columns are time.** A "pixel" is about 2×2 CSS pixels, and a waterfall is about 300 CSS pixels wide, so roughly
  150 columns of history. The time per column is a choice to make (one ping per column for a recent view; aggregated
  columns, colored by average or worst value, for a longer one).
- **Mostly non-interactive:** a tooltip on hover (host, time, value) and a click that opens the full graph of that
  configuration, much like today's full-screen graph view, with a way back to the overview.
- Lost pings and "no reply yet" need distinct colors that read clearly at this size, and the color scale must work for
  color-blind users (consider a luminance ramp in addition to hue).

### Why it must be efficient

A long-term goal is that the user picks a **running process**, and PingTracer discovers which remote hosts that
process talks to (through OS APIs such as the TCP/UDP connection tables, or by sniffing traffic) and automatically
monitors the routes to all of them, possibly alongside other per-connection information the OS can provide. That can
mean dozens of configurations and hundreds of rows on screen, all updating live. So:

- **Server side:** send each waterfall pre-aggregated, low-resolution columns (one value per cell) rather than raw
  pings, at a rate matched to the column width. The existing time-aligned column queries (`MonitoringSession.Query`)
  are already the right shape; a lighter "summary" subscription that streams one cell per row per column interval
  would avoid sending every ping to the overview.
- **Client side:** draw waterfalls as textures. One WebGL2 canvas for the whole page (or a few), with every waterfall a
  region of it, avoids the per-page WebGL context limit and keeps the cost per frame near zero. New columns are a
  one-column texture upload; scrolling is an offset, as in the existing bar renderer's ring buffer. A 2D canvas with
  `putImageData` of a small image per waterfall is a simpler fallback.
- **One animation loop** for the whole page, redrawing only waterfalls whose data changed.
- Layout: flowing cards (CSS grid with auto-fill) sized to the waterfall, with the configuration name and a one-line
  summary (current latency, recent loss) above each.

### Process monitoring (first version, 3 December 2026, Windows only)

A configuration can monitor a program's connections instead of a list of hosts (`processName` in hosts.cfg). While it
runs, PingTracer looks every 2 seconds for processes with that executable name and the remote hosts they use, pings
each (or traces the route to each, with Trace Route) as a session of the configuration, and stops pinging a host 60
seconds after the program last used it; its graph continues if the program uses it again. At most 20 hosts are pinged
at once (the busiest). A panel under the graph lists the program's remote hosts with their traffic.

- Discovery (`src-tauri/src/process_net/`): the TCP connection table (GetExtendedTcpTable, no special rights) plus a
  real-time trace of the Microsoft-Windows-TCPIP provider, which gives UDP flows and per-host traffic like Resource
  Monitor. Tracing needs administrator rights or the Performance Log Users group (Microsoft-Windows-Kernel-Network,
  which Resource Monitor uses, needs administrator rights even then). Without it only TCP connections are found.
- Measured: byte counts match the program's own (UDP exactly; TCP received counts the FIN as one byte); the trace
  consumer used under 15.6 ms of CPU in 30 seconds with a 100 MB download running.
- Several traced routes in one graph are separated by a line; hosts no longer in use have no rows outside the time
  they were used.
- Rows of hosts that come and go grow and shrink in place, in any slot (a window resize still jumps, unless rows come
  or go at the same time). Columns where a host was not monitored (before, after or between its runs) are hatched
  faintly, unlike the solid gray of pings awaiting a reply; the tooltip says "Not monitored at this time".
- The list: a lamp per host like the LIVE strip's; the host whose graph the mouse is over moves to the top and is
  highlighted; a host under the mouse frames its graph rows and shows its traffic over the last minute (collected in
  the browser from the 2-second updates); the order stays put while the mouse is over the list; rows slide when they
  come, go or move.

### Built so far (December 2026, first iteration)

- **Pages, by the address's hash:** `#/` is the overview (the homepage), `#/config/<guid>` one configuration's full
  graph (a standalone `PingPane`, without the split buttons; the header's "‹ Overview" link or the browser's Back
  returns), and `#/panes` the grid of panes, kept as it was.
- **Cards** (`WaterfallCard.vue`, `OverviewPage.vue`): every running configuration, in a CSS grid of cards at least
  300 px wide; the name, a dot colored by recent health, the destination's recent round trip time (the slowest
  destination, with several) and the loss over the columns in view. Configurations that are not running are listed
  below as a compact line each with a Start button; they show no waterfall, because subscribing to them would make the
  server load their saved data.
- **One time scale for every waterfall,** chosen on the overview (1 s to 1 h per column, 5 s by default, kept in
  `localStorage`), so a column is the same moment in every card. Cells are 2 CSS px wide rounded to whole device
  pixels; the cards in a row of the grid are equally wide, so they show the same span.
- **Rows:** a direct host is one row; a traced route shows every hop that has ever answered, plus the destination
  (twice as tall as a hop). An unreached destination is the first hop beyond the last one that answers, as in the full
  graph. A waterfall is 48 CSS px tall unless its rows need more (each row is at least one cell tall). Several hosts
  in one configuration are separated by a line.
- **Colors** (`Waterfall.js`): average latency on a ramp dark green → the full graph's green (half the "bad"
  threshold) → olive ("bad") → yellow ("worse") → orange (the upper limit, or 1.5 × "worse"); lost pings red, partial
  loss blended toward red (35 % for the first lost ping, more with more loss); a hop with no replies while the
  destination answers gray; no results dark gray; not monitoring near-black. A result fills forward into empty
  columns up to one ping interval, or up to the spacing of the row's last two results (at most 30 s), so slow pings and
  the route tracer's sparse probes of an unreached destination still make a solid row.
- **Data:** no new protocol. A card subscribes to its configuration's channel and reads the DataStore's column cache
  at the overview's time scale (with `ensure(..., prefetch = false)`), so opening a card's full graph reuses the
  subscription and the cache.
- **Drawing:** one 2D canvas per card at exact device size, painted with one `putImageData`; one scheduler for the
  page redraws only the cards whose channel changed, in one animation frame, plus every card once per column
  boundary. No animation loop runs between columns. Measured at 125 % scaling with 45 running configurations
  (45,000 cells, 1.1 million device pixels): a redraw of every card takes 1.25 ms (gathering cells 0.33 ms, expanding
  them to pixels 0.59 ms, `putImageData` 0.15 ms, the rest 0.17 ms). Diagnostics: `__waterfalls.perf`,
  `__waterfalls.benchmark()`.

### Second iteration (December 2026)

- **Stepped time scales** ("1 s → 1 min", "1 s → 1 h", "5 s → 15 min", "1 min → 1 h"), offered beside the linear ones
  as a prototype of the "older data denser" idea. A stepped scale is a list of column durations, each a whole multiple
  of the one before; the columns are split evenly between them, the finest at the right (`planColumns` in
  `Waterfall.js`). Each level reads its own zoom level of the DataStore's cache. Where two levels meet, the coarser
  level's newest column is usually still filling up: it is built from the finer level's columns, so the levels cover
  time with no gap or overlap (checked at thousands of instants for every scale), and each level steps left only when
  one of its own columns completes. A redraw of 46 cards with the 7-level scale takes about 1.1 ms, as with a linear
  one. The DataStore now keeps up to 12 zoom levels per session (was 6).
- **Context menu** on every configuration of the overview (right-click, the keyboard's menu key, or a long press on a
  touchscreen): open graph, start or stop, edit, reorder. Its header names the configuration's hosts, since a
  touchscreen has no tooltip. `menuGesture.js` handles the long press (iOS Safari has no `contextmenu` event for it;
  Android has, and both are handled once) and keeps the finger's release from also opening the graph.
- **Configuration summary tooltip** on each name: every host, one per line, then the mode, ping rate and thresholds.
- **Reorder:** a "Reorder" button replaces the overview with one list of every configuration, each with a drag handle
  (only the handle takes over touches, so the list still scrolls; arrow keys, Home and End move the focused handle's
  row). The list auto-scrolls near its edges; haptic feedback on grab, on passing a slot, and on drop
  (`haptics.js`: the Vibration API, or an `<input switch>` toggle on iOS Safari 18+). The order is saved on the server
  (`Settings.configurationOrder`, action `setConfigurationOrder`) and applies to every list of configurations,
  including the graph pages' drop-down. Configurations not in the saved order (new ones) follow it alphabetically.

Possible next steps: a "summary" subscription so the overview does not receive every ping (it matters at high ping
rates or with hundreds of configurations); shifting each canvas by a column instead of repainting it at column
boundaries; one WebGL canvas for the whole page if hundreds of cards are on screen; showing stopped configurations'
recent data.

### Open questions

- How much history should a waterfall cover? (For now: a global choice of time scale, linear or stepped; the span
  follows the card width.)
- Stepped scales: should the levels get equal widths (as now) or should the newest get more? Should the boundaries
  between levels be marked (a tick above the waterfall, or a time axis on the page)?
- Should a cell show a column's average (as now) or its worst value? An average hides a single slow ping in a coarse
  column.
- Is red for loss distinct enough from orange for very high latency, including for color-blind users?
- Should waterfalls of traced routes show every hop, or only the destination plus hops that are misbehaving?
- How should automatically discovered destinations (from process monitoring) be grouped: one waterfall per process
  with a row per remote host, or one waterfall per remote host?
- Where does the grid of full graphs go once the overview exists: kept as a "compare" view, or removed?
