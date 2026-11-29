# PingTracer UI roadmap: many configurations, dense displays

Design notes for whoever builds the next generations of PingTracer's web interface. They record where the user wants
the interface to go and the reasoning so far. Nothing here is a fixed specification; the sections on the waterfall
homepage and process discovery describe ideas that have not been built.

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

### Open questions

- How much history should a waterfall cover, and should the user be able to change it globally?
- Should waterfalls of traced routes show every hop, or only the destination plus hops that are misbehaving?
- How should automatically discovered destinations (from process monitoring) be grouped: one waterfall per process
  with a row per remote host, or one waterfall per remote host?
- Where does the grid of full graphs go once the overview exists: kept as a "compare" view, or removed?
