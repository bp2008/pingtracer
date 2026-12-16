//! What the window remembers between runs that the browser interface keeps in its localStorage: the zoom level and the
//! layout of panes.  A small JSON file in the data folder, written a moment after a change (and when the window closes).

use serde_json::{Map, Value, json};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const FILE_NAME: &str = "window-prefs.json";
const SAVE_DELAY: Duration = Duration::from_millis(1000);

pub struct Prefs {
	path: PathBuf,
	values: Map<String, Value>,
	/// When the changes not yet written are due to be.
	due: Option<Instant>,
}

impl Prefs {
	pub fn load(folder: &std::path::Path) -> Prefs {
		let path = folder.join(FILE_NAME);
		let values = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).and_then(|v| v.as_object().cloned()).unwrap_or_default();
		Prefs { path, values, due: None }
	}

	pub fn get(&self, key: &str) -> Option<&Value> {
		self.values.get(key)
	}

	pub fn set(&mut self, key: &str, value: Value) {
		if self.values.get(key) == Some(&value) {
			return;
		}
		self.values.insert(key.to_string(), value);
		if self.due.is_none() {
			self.due = Some(Instant::now() + SAVE_DELAY);
		}
	}

	pub fn ms_per_col(&self) -> Option<i64> {
		self.get("msPerCol").and_then(Value::as_i64)
	}

	pub fn set_ms_per_col(&mut self, ms: i64) {
		self.set("msPerCol", json!(ms));
	}

	/// Writes the changes once they are due; returns how long until they are, to ask for a frame then.
	pub fn tick(&mut self) -> Option<Duration> {
		let due = self.due?;
		let now = Instant::now();
		if now < due {
			return Some(due - now);
		}
		self.flush();
		None
	}

	pub fn flush(&mut self) {
		if self.due.take().is_none() {
			return;
		}
		let text = serde_json::to_vec_pretty(&Value::Object(self.values.clone())).unwrap_or_default();
		let tmp = self.path.with_extension("json.tmp");
		if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &self.path)) {
			crate::logger::debug("saving the window's preferences", e);
		}
	}
}
