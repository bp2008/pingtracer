//! The layout of panes: a tree of panes, each showing one configuration (or a saved session), split side by side or one
//! above the other with draggable borders.  The same JSON as the browser interface's stores/layout.js, so a layout saved
//! by either is shown by the other:
//!
//! ```text
//! { "type": "pane", "id": "...", "guid": "...", "file": null }
//! { "type": "split", "id": "...", "dir": "row" | "column", "sizes": [fractions adding up to 1], "children": [nodes] }
//! ```

use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_id() -> u64 {
	NEXT_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dir {
	/// Side by side.
	Row,
	/// One above the other.
	Column,
}

#[derive(Clone, Debug)]
pub struct Pane {
	pub id: u64,
	pub guid: Option<String>,
	pub file: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Node {
	Pane(Pane),
	Split { id: u64, dir: Dir, sizes: Vec<f32>, children: Vec<Node> },
}

impl Node {
	pub fn pane(guid: Option<String>) -> Node {
		Node::Pane(Pane { id: new_id(), guid, file: None })
	}

	pub fn id(&self) -> u64 {
		match self {
			Node::Pane(p) => p.id,
			Node::Split { id, .. } => *id,
		}
	}

	/// Reads a layout as the browser interface saves it, repairing what it can; None if it is unusable.
	pub fn from_json(v: &Value) -> Option<Node> {
		Self::sanitize(v, 0)
	}

	fn sanitize(v: &Value, depth: usize) -> Option<Node> {
		if depth > 12 {
			return None;
		}
		let o = v.as_object()?;
		match o.get("type").and_then(Value::as_str)? {
			"pane" => Some(Node::Pane(Pane {
				id: new_id(),
				guid: o.get("guid").and_then(Value::as_str).map(str::to_string),
				file: o.get("file").and_then(Value::as_str).map(str::to_string),
			})),
			"split" => {
				let raw = o.get("children")?.as_array()?;
				let children: Vec<Node> = raw.iter().filter_map(|c| Self::sanitize(c, depth + 1)).collect();
				if children.is_empty() {
					return None;
				}
				if children.len() == 1 {
					return children.into_iter().next();
				}
				let mut sizes: Vec<f32> = o.get("sizes").and_then(Value::as_array).map(|a| a.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect()).unwrap_or_default();
				if sizes.len() != raw.len() || children.len() != raw.len() || sizes.iter().any(|s| !(*s > 0.0)) {
					sizes = vec![1.0; children.len()];
				}
				let total: f32 = sizes.iter().sum();
				let dir = if o.get("dir").and_then(Value::as_str) == Some("column") { Dir::Column } else { Dir::Row };
				Some(Node::Split { id: new_id(), dir, sizes: sizes.iter().map(|s| s / total).collect(), children })
			}
			_ => None,
		}
	}

	pub fn to_json(&self) -> Value {
		match self {
			Node::Pane(p) => json!({ "type": "pane", "id": format!("n{}", p.id), "guid": p.guid, "file": p.file }),
			Node::Split { id, dir, sizes, children } => json!({
				"type": "split",
				"id": format!("n{id}"),
				"dir": if *dir == Dir::Row { "row" } else { "column" },
				"sizes": sizes,
				"children": children.iter().map(Node::to_json).collect::<Vec<_>>(),
			}),
		}
	}

	/// A layout as a window's command line gives it: `{ pane: n }` or `{ dir, sizes, children }`, where pane n shows
	/// `guids[n - 1]`.
	pub fn from_options(v: &Value, guids: &[Option<String>]) -> Node {
		fn convert(v: &Value, guids: &[Option<String>]) -> Value {
			match v.get("children").and_then(Value::as_array) {
				Some(children) => json!({
					"type": "split",
					"dir": v.get("dir").cloned().unwrap_or(json!("row")),
					"sizes": v.get("sizes").cloned().unwrap_or(Value::Null),
					"children": children.iter().map(|c| convert(c, guids)).collect::<Vec<_>>(),
				}),
				None => {
					let n = v.get("pane").and_then(Value::as_u64).unwrap_or(0) as usize;
					let guid = if n > 0 { guids.get(n - 1).cloned().flatten() } else { None };
					json!({ "type": "pane", "guid": guid, "file": null })
				}
			}
		}
		Node::from_json(&convert(v, guids)).unwrap_or_else(|| Node::pane(None))
	}

	/// The layout for a command line: (layout, guids), see [`Node::from_options`].
	pub fn describe(&self) -> (Value, Vec<String>) {
		fn convert(n: &Node, guids: &mut Vec<String>) -> Value {
			match n {
				Node::Pane(p) => match &p.guid {
					None => json!({ "pane": 0 }),
					Some(g) => {
						guids.push(g.clone());
						json!({ "pane": guids.len() })
					}
				},
				Node::Split { dir, sizes, children, .. } => json!({
					"dir": if *dir == Dir::Row { "row" } else { "column" },
					"sizes": sizes,
					"children": children.iter().map(|c| convert(c, guids)).collect::<Vec<_>>(),
				}),
			}
		}
		let mut guids = Vec::new();
		let v = convert(self, &mut guids);
		(v, guids)
	}

	pub fn panes(&self) -> Vec<&Pane> {
		let mut out = Vec::new();
		fn walk<'a>(n: &'a Node, out: &mut Vec<&'a Pane>) {
			match n {
				Node::Pane(p) => out.push(p),
				Node::Split { children, .. } => children.iter().for_each(|c| walk(c, out)),
			}
		}
		walk(self, &mut out);
		out
	}

	pub fn pane_mut(&mut self, id: u64) -> Option<&mut Pane> {
		match self {
			Node::Pane(p) => (p.id == id).then_some(p),
			Node::Split { children, .. } => children.iter_mut().find_map(|c| c.pane_mut(id)),
		}
	}

	#[cfg(test)]
	pub fn pane_count(&self) -> usize {
		self.panes().len()
	}

	/// Splits a pane in two: Row puts the new pane to its right, Column below it.  Returns the new pane's id.
	pub fn split(&mut self, pane_id: u64, dir: Dir, guid: Option<String>) -> Option<u64> {
		let new = Node::pane(guid);
		let new_id = new.id();
		if self.id() == pane_id {
			let old = std::mem::replace(self, Node::pane(None));
			*self = Node::Split { id: self::new_id(), dir, sizes: vec![0.5, 0.5], children: vec![old, new] };
			return Some(new_id);
		}
		self.split_inner(pane_id, dir, new).then_some(new_id)
	}

	fn split_inner(&mut self, pane_id: u64, dir: Dir, new: Node) -> bool {
		let Node::Split { dir: my_dir, sizes, children, .. } = self else { return false };
		if let Some(i) = children.iter().position(|c| c.id() == pane_id && matches!(c, Node::Pane(_))) {
			if *my_dir == dir {
				// Share the pane's space with the new one.
				let half = sizes[i] / 2.0;
				sizes[i] = half;
				sizes.insert(i + 1, half);
				children.insert(i + 1, new);
			} else {
				let old = std::mem::replace(&mut children[i], Node::pane(None));
				children[i] = Node::Split { id: new_id(), dir, sizes: vec![0.5, 0.5], children: vec![old, new] };
			}
			return true;
		}
		let mut new = Some(new);
		for c in children.iter_mut() {
			if let Node::Split { .. } = c {
				let n = new.take().unwrap();
				if c.split_inner(pane_id, dir, n.clone()) {
					return true;
				}
				new = Some(n);
			}
		}
		false
	}

	/// Removes a pane; its space goes to its neighbors.  The last pane cannot be closed.
	pub fn close(&mut self, pane_id: u64) {
		if let Node::Split { .. } = self {
			self.close_inner(pane_id);
			self.normalize();
		}
	}

	fn close_inner(&mut self, pane_id: u64) -> bool {
		let Node::Split { sizes, children, .. } = self else { return false };
		if let Some(i) = children.iter().position(|c| c.id() == pane_id) {
			let share = sizes.remove(i);
			children.remove(i);
			let rest: f32 = sizes.iter().sum();
			for s in sizes.iter_mut() {
				*s += share * *s / rest.max(1e-6);
			}
			return true;
		}
		children.iter_mut().any(|c| c.close_inner(pane_id))
	}

	/// Replaces splits of one child by that child, and merges a split into its parent of the same direction.
	fn normalize(&mut self) {
		if let Node::Split { children, .. } = self {
			for c in children.iter_mut() {
				c.normalize();
			}
		}
		let replace = match self {
			Node::Split { children, .. } if children.len() == 1 => Some(children.remove(0)),
			_ => None,
		};
		if let Some(only) = replace {
			*self = only;
			return;
		}
		if let Node::Split { dir, sizes, children, .. } = self {
			let mut i = 0;
			while i < children.len() {
				let merge = matches!(&children[i], Node::Split { dir: d, .. } if d == dir);
				if merge {
					let Node::Split { sizes: inner_sizes, children: inner, .. } = children.remove(i) else { unreachable!() };
					let s = sizes.remove(i);
					let n = inner.len();
					for (k, (c, x)) in inner.into_iter().zip(inner_sizes).enumerate() {
						children.insert(i + k, c);
						sizes.insert(i + k, x * s);
					}
					i += n;
				} else {
					i += 1;
				}
			}
		}
	}

	/// Clears the configuration of panes showing one that no longer exists.
	pub fn forget_missing(&mut self, known: &dyn Fn(&str) -> bool) {
		match self {
			Node::Pane(p) => {
				if p.guid.as_deref().is_some_and(|g| !known(g)) {
					p.guid = None;
				}
			}
			Node::Split { children, .. } => children.iter_mut().for_each(|c| c.forget_missing(known)),
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn split_and_close() {
		let mut root = Node::pane(Some("a".into()));
		let first = root.id();
		let b = root.split(first, Dir::Row, Some("b".into())).unwrap();
		let c = root.split(b, Dir::Row, Some("c".into())).unwrap();
		assert_eq!(root.pane_count(), 3);
		if let Node::Split { sizes, .. } = &root {
			assert_eq!(sizes, &vec![0.5, 0.25, 0.25]);
		}
		let d = root.split(c, Dir::Column, None).unwrap();
		root.close(d);
		root.close(b);
		assert_eq!(root.pane_count(), 2);
		if let Node::Split { sizes, children, .. } = &root {
			assert_eq!(children.len(), 2);
			assert!((sizes[0] - 2.0 / 3.0).abs() < 1e-5);
		} else {
			panic!("expected a split");
		}
		root.close(c);
		assert!(matches!(root, Node::Pane(_)));
	}

	#[test]
	fn json_round_trip() {
		let v = json!({"type":"split","dir":"column","sizes":[1,3],"children":[{"type":"pane","guid":"x"},{"type":"split","dir":"row","sizes":[1],"children":[{"type":"pane","guid":null}]}]});
		let n = Node::from_json(&v).unwrap();
		let back = n.to_json();
		assert_eq!(back["dir"], "column");
		assert_eq!(back["sizes"][1], 0.75);
		assert_eq!(back["children"][1]["type"], "pane");
	}
}
