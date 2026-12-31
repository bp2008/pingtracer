//! What the native program and the browser interface (web/main.rs, compiled to WebAssembly) both need to know.  The browser
//! interface has none of the monitoring engine's modules, so what its code shares with them is here.

use std::time::Duration;

/// The types of the binary frames sent to the user interface: see frames.rs.
pub const LIVE_BATCH: u8 = 0x11;
pub const QUERY_RESULT: u8 = 0x12;

/// The folder of the configurations' event logs, in the data folder.
pub const EVENT_LOGS_FOLDER: &str = "Event Logs";

/// How far a ping may be moved from its regular time: see send_phase.rs.
pub const MAX_SHIFT: Duration = Duration::from_millis(200);

/// A window's position and size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowParams {
	pub x: i32,
	pub y: i32,
	pub w: i32,
	pub h: i32,
}

/// What the window showed when the PingTracer that monitored closed, for the next window opened without arguments.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowState {
	/// The page: `overview`, `panes` or `config` (one configuration's graph, opened from the overview).
	pub view: String,
	/// The configuration of the `config` page.
	pub guid: Option<String>,
	/// The layout of panes (see gui/layout.rs).
	pub layout: Option<String>,
	/// Only the graphs, without the title bar, menus and toolbars.
	pub graphs_only: bool,
	pub maximized: bool,
}

impl WindowState {
	/// From the page's JSON: { view, guid, layout, graphsOnly, maximized }.
	pub fn from_json(v: &serde_json::Value) -> WindowState {
		let s = |k: &str| v.get(k).and_then(serde_json::Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
		let b = |k: &str| v.get(k).and_then(serde_json::Value::as_bool).unwrap_or(false);
		WindowState { view: s("view").unwrap_or_default(), guid: s("guid"), layout: s("layout"), graphs_only: b("graphsOnly"), maximized: b("maximized") }
	}

	pub fn to_json(&self) -> serde_json::Value {
		serde_json::json!({
			"view": self.view,
			"guid": self.guid,
			"layout": self.layout,
			"graphsOnly": self.graphs_only,
			"maximized": self.maximized,
		})
	}
}
