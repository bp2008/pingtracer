# TODO

Features planned for later. Each entry says what is wanted and what is known so far about how to build it.

## Read-only web access for other computers

Add a setting to the **Web & service** dialog that gives non-local connections a read-only view of PingTracer.
Browsers on other computers could see everything (live graphs, history, the waterfall overview), but could not change
anything that affects the server, such as:

- starting or stopping configurations
- creating, editing, deleting or reordering configurations
- changing the app's settings

Starting points (December 2026):

- Each `ClientConnection` (`src-tauri/src/client.rs`) already has a `local` flag. It is true only for PingTracer's own
  window, and `hub.rs` uses it to keep `setWebServer`, `listNetInterfaces` and `setAppWindow` away from browsers. The
  read-only mode needs a second distinction: a browser on this computer (loopback peer) versus one on another
  computer. `web_server.rs` knows the peer address in `handle_connection`.
- Enforce it on the server, by rejecting every message that changes state from read-only clients in the hub's message
  dispatch. Hiding the buttons is not enough, though the UI should also hide or disable them. The hub already
  reports `local` to the client when it connects, so it could report a `readOnly` flag the same way.
- Decide which actions only affect the viewer and stay allowed: subscribing to channels, opening saved session
  files from History, zoom and pane layout (kept in the browser's `localStorage`).
