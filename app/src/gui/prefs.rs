//! What the window remembers between runs, such as the zoom level and the layout of panes: in a small JSON file in the data
//! folder, or in a browser's localStorage.  Written a moment after a change (and when the window closes).

use serde_json::{Map, Value, json};
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;
use web_time::Instant;

const SAVE_DELAY: Duration = Duration::from_millis(1000);

#[cfg(not(target_arch = "wasm32"))]
mod store {
	use std::path::{Path, PathBuf};

	pub struct Store(PathBuf);

	impl Store {
		pub fn new(folder: &Path) -> Store {
			Store(folder.join("window-prefs.json"))
		}

		pub fn read(&self) -> Option<String> {
			std::fs::read_to_string(&self.0).ok()
		}

		pub fn write(&self, text: &str) {
			let tmp = self.0.with_extension("json.tmp");
			if let Err(e) = std::fs::write(&tmp, text).and_then(|_| std::fs::rename(&tmp, &self.0)) {
				crate::logger::debug("saving the window's preferences", e);
			}
		}
	}
}

#[cfg(target_arch = "wasm32")]
mod store {
	use std::path::Path;

	/// localStorage.  Browsers can refuse it (private windows, blocked cookies): then nothing is remembered.
	pub struct Store;

	const KEY: &str = "pingtracer.window";

	impl Store {
		pub fn new(_folder: &Path) -> Store {
			Store
		}

		fn storage() -> Option<web_sys::Storage> {
			web_sys::window()?.local_storage().ok()?
		}

		pub fn read(&self) -> Option<String> {
			let storage = Self::storage()?;
			let item = |key: &str| storage.get_item(key).ok().flatten();
			// Until 3.0.0-a6 the page kept only its layout, in the same form, under this name.
			item(KEY).or_else(|| Some(format!(r#"{{"layout":{}}}"#, item("pingtracer.layout")?)))
		}

		pub fn write(&self, text: &str) {
			if let Some(s) = Self::storage() {
				let _ = s.set_item(KEY, text);
			}
		}
	}
}

pub struct Prefs {
	store: store::Store,
	values: Map<String, Value>,
	/// The values changed since they were last written.
	changed: BTreeSet<String>,
	/// When the changes not yet written are due to be.
	due: Option<Instant>,
}

impl Prefs {
	pub fn load(folder: &Path) -> Prefs {
		let store = store::Store::new(folder);
		Prefs { values: Self::read(&store), store, changed: BTreeSet::new(), due: None }
	}

	fn read(store: &store::Store) -> Map<String, Value> {
		match store.read().and_then(|t| serde_json::from_str(&t).ok()) {
			Some(Value::Object(m)) => m,
			_ => Map::new(),
		}
	}

	pub fn get(&self, key: &str) -> Option<&Value> {
		self.values.get(key)
	}

	pub fn set(&mut self, key: &str, value: Value) {
		if self.values.get(key) == Some(&value) {
			return;
		}
		self.values.insert(key.to_string(), value);
		self.changed.insert(key.to_string());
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
		// Other windows (or tabs) save theirs in the same place: only what this one changed is replaced.
		let mut all = Self::read(&self.store);
		for k in std::mem::take(&mut self.changed) {
			if let Some(v) = self.values.get(&k) {
				all.insert(k, v.clone());
			}
		}
		self.store.write(&serde_json::to_string_pretty(&Value::Object(all)).unwrap_or_default());
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn windows_keep_each_others_changes() {
		let folder = std::env::temp_dir().join(format!("pingtracer-prefs-{}", std::process::id()));
		std::fs::create_dir_all(&folder).unwrap();
		let (mut a, mut b) = (Prefs::load(&folder), Prefs::load(&folder));
		a.set("view", "panes".into());
		b.set_ms_per_col(500);
		a.flush();
		b.flush();
		let c = Prefs::load(&folder);
		assert_eq!((c.get("view"), c.ms_per_col()), (Some(&json!("panes")), Some(500)));
		std::fs::remove_dir_all(&folder).unwrap();
	}
}
