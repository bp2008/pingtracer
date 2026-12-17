# TODO

Features planned for later. Each entry says what is wanted and what is known so far about how to build it.

## Native window polish (egui)

Found by the user in the first egui build (December 2026). Fixed since: the dark title bar, button alignment, buttons
and menus drawn like the web interface's (symbols as shapes, never from the emoji font), the hand pointer on
clickable things, hover contrast, the selection color, and dialogs (sized to their content, scrolling beyond 88% of the
window, with an always-visible close button), and the dialogs' fields (labels, help text, inputs, checkboxes, the
configuration editor's Hosts / program choice and program list). The second round (December 2026) is done too: a
"Main Menu" in the header and a ☰ menu on every pane's toolbar (so nothing is lost in a narrow window), Overview and
Panes as icons in narrow windows, the Go live button removed (the LIVE strip does that), an even plus sign, the
hovered value's label kept inside the graph, the hand pointer on the LIVE strip, the title bar dark from the start, and
stacked panes that zoom and scroll together (a setting). Then: menus only as wide as their items, the title bar dark
before the window first shows (winit creates it in the system's theme), the Overview's own menu (time scale, reorder,
new configuration; also at the bottom of the page), and the status dot opening the main menu. Then: Web interface &
service and Startup options in the main menu, stacked panes sharing the selected time, the stacking setting kept by
each computer's windows (an older server dropped it), a question before closing a dialog with unsaved changes, the
configuration list in a narrow pane's bar shrinking first, and the mouse's back and forward buttons. Still open:

- **The LIVE strip's color bars** sometimes render gray where green was expected. Gray means a hop's replies are
  overdue (none for 2.5 ping intervals although it was answering). The native code matches the web interface's line
  for line (the live result handling, `recentHealth`, the overdue rule, the clock offset and the colors). On the
  simulated network, 60 samples over 30 seconds showed one gray lamp, on a hop with 27% loss after two lost pings in
  a row, which the web interface shows too. Needs a case where the two differ: note the configuration and the hop
  when it happens again, and compare with a browser on the same data at the same time.
- The selection color and the configuration context menu have not been checked on screen yet.
- **The web interface has none of the second round** (its toolbars move items into a menu only when they do not fit,
  it has no "Main Menu", its stacked panes do not zoom, scroll and select together, and the mouse's back and forward
  buttons do nothing in it). Left as it is for 3.0.0-a2: the browser interface is to be ported to egui later.
- **A short pane's "Press Start" card** spills over the pane's own toolbar (seen with three panes stacked in a window
  700 pixels tall): it should shrink, or drop its line of text, to fit.
- **The web interface's waterfalls** still give a program's every host a row for the whole time shown, empty or not
  (Waterfall.js); the window's show only the hosts with pings in the last minute.  Its host list already animates.
- **Not yet tried by hand** (background testing cannot reach them): the mouse's back and forward buttons, the questions
  before closing a dialog with unsaved changes, and a time scale chosen from the Overview menu.
- **Popup menus and screen readers**: the accessibility rectangles of a popup menu's items are about 16 pixels off
  their drawn place, so assistive technology (and background clicks in testing) cannot reach them. egui keeps one popup
  open at a time, so a menu cannot hold a list box (the Overview menu lists its time scales inline instead). Probably egui's
  popup positioning on its first frame; check with Accessibility Insights or Narrator.
- Zooming and scrolling stacked panes together is covered by unit tests (grouping, which pane leads, the copied view);
  the user should confirm it in use, with the mouse wheel and dragging, on their own three stacked configurations.
- Go through every screen side by side with the web interface for other differences in spacing, colors, fonts and
  states (disabled, hovered, pressed, focused).

## Late replies: orange until a later timeout

To do once the app is more stable. PingTracer 2.x got this in [pull request 77](https://github.com/bp2008/pingtracer/pull/77)
(a "Late replies" setting under Ping Timeout); PingTracer 3 does not have it yet.

A ping that misses its timeout is drawn red as lost, so a late packet cannot be told from a lost one. Instead:

- At the ping timeout, draw the ping **orange** (and count it as a failure, as now), but keep waiting for its reply.
- Only when a much later timeout expires with no reply does it turn **red**, lost for good.
- If the reply does arrive, it stays orange and keeps its real round trip time (for the hover text, export and
  statistics).
- Late replies are outliers (often several seconds), so on the graphs they are **height-limited like red lost pings**:
  drawn at the same capped height rather than on the response-time scale. The scale is therefore not linear all the
  way up; a multi-second reply must not stretch the scale and flatten every other difference in response time.

Starting points (December 2026):

- `PingOutcomeKind` (`app/src/ping/mod.rs`) has only `Lost`, `EchoReply` and `TtlExpired`. Each `Pinger` (Windows'
  IcmpSendEcho2, Linux ping sockets, the simulated network) is given one `timeout_ms` and resolves once; it would need
  the longer wait passed to the OS and the result reported at the shorter timeout and again when the reply or the
  longer timeout comes. The 2.x pull request decided "reply or timeout first" with one compare-exchange so a ping is
  never recorded twice.
- The record format (`app/src/storage/records.rs`), the graph renderer (`app/src/gui/graph/render.rs`, which already
  hangs partial loss from the top of a column), the event log analyzer, the legend in `app/src/gui/dialogs.rs`, and
  the web interface all need a late state. Orange is already the LIVE strip's paused flash, so check the two can be
  told apart.
- Decide the later timeout: a setting per configuration like 2.x's, or a fixed multiple of the ping timeout (2.x caps
  the total at 30000 ms).
- Saving (`docs/storage.md`, "Saving"): the writer saves a ping once it is older than the longest pending timeout plus 2
  seconds, so the session's `longest_pending_timeout_ms` must return the later timeout. Saving a late state needs a new
  payload format of full-resolution frames (a new format byte; older readers then use the summaries for that time), and
  the summaries' statistics would need to say how many pings were late.

## Read-only web access for other computers

Add a setting to the **Web & service** dialog that gives non-local connections a read-only view of PingTracer.
Browsers on other computers could see everything (live graphs, history, the waterfall overview), but could not change
anything that affects the server, such as:

- starting or stopping configurations
- creating, editing, deleting or reordering configurations
- changing the app's settings

Starting points (December 2026):

- Each `ClientConnection` (`app/src/client.rs`) already has a `local` flag. It is true only for PingTracer's own
  window, and `hub.rs` uses it to keep `setWebServer`, `listNetInterfaces` and `setAppWindow` away from browsers. The
  read-only mode needs a second distinction: a browser on this computer (loopback peer) versus one on another
  computer. `web_server.rs` knows the peer address in `handle_connection`.
- Enforce it on the server, by rejecting every message that changes state from read-only clients in the hub's message
  dispatch. Hiding the buttons is not enough, though the UI should also hide or disable them. The hub already
  reports `local` to the client when it connects, so it could report a `readOnly` flag the same way.
- Decide which actions only affect the viewer and stay allowed: subscribing to channels, opening saved session
  files from History, zoom and pane layout (kept in the browser's `localStorage`).
