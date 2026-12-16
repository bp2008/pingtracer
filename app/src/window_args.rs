//! A window's command line arguments: which configurations it shows, how its panes are arranged, where it is, and
//! whether it starts monitoring and shows only the graphs.  Read when PingTracer starts, and written by the Startup dialog
//! (for shortcuts that open windows when the computer starts).
//!
//! PingTracer 2's arguments work unchanged (`-h`, `-4`, `-6`, `-t0`, `-t1`, `-l`, `-s`, `-m`), and `-h` may now be given
//! more than once: each one is a pane.  `--panes` arranges them:
//!
//! - `col(1,2,3)`: panes 1, 2 and 3 (the `-h` arguments in order) one above the other; `row(...)` side by side.
//! - `col(1:40,2:30,3:30)`: with shares of the space (any positive numbers; they are scaled to add up).
//! - Nested: `row(1,col(2,3))`.  Pane `0` is an empty pane.
//! - `col` or `row` alone: every pane, in order, in equal shares.
//!
//! Without `--panes`, several `-h` panes are one above the other.

use serde_json::{Value, json};

/// A configuration to show (`-h`), found by display name or host, or created if there is none.
#[derive(Clone, Debug, PartialEq)]
pub struct HostArg {
	pub name: String,
	/// `-4` (true) or `-6` (false): the configuration must prefer IPv4 / IPv6.
	pub prefer_ipv4: Option<bool>,
	/// `-t1` (true) or `-t0` (false): the configuration must trace the route / not.
	pub trace_route: Option<bool>,
}

/// How panes are arranged.
#[derive(Clone, Debug, PartialEq)]
pub enum Layout {
	/// A pane showing the `-h` argument with this number (from 1), or an empty pane (0).
	Pane(usize),
	/// Panes side by side (`row`) or one above the other, each with its share of the space.
	Split { row: bool, children: Vec<(Layout, f64)> },
}

/// A rectangle on the screen in physical pixels: the part of the window that can be seen (without the invisible borders
/// Windows adds for resizing).  A width or height of 0 keeps the window's size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
	pub x: i32,
	pub y: i32,
	pub w: i32,
	pub h: i32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowOptions {
	pub hosts: Vec<HostArg>,
	pub layout: Option<Layout>,
	pub location: Option<Rect>,
	/// `-s`: start the configurations shown.
	pub start: bool,
	/// `-m`: only the graphs (no title bar, menus or toolbars).
	pub graphs_only: bool,
}

/// Reads window arguments one at a time (see [`WindowArgsParser::take`]), then [`WindowArgsParser::finish`].
#[derive(Default)]
pub struct WindowArgsParser {
	options: WindowOptions,
	/// `-4`/`-6` and `-t0`/`-t1` given before any `-h`: they apply to the first one (as in PingTracer 2, where their order
	/// did not matter).
	early_prefer_ipv4: Option<bool>,
	early_trace_route: Option<bool>,
	panes: Option<String>,
	pub errors: Vec<String>,
}

impl WindowArgsParser {
	/// Handles one argument: `name` is lowercase without its leading `-`, `--` or `/`; a value is taken from `rest`.
	/// Returns false if it is not a window argument.
	pub fn take(&mut self, name: &str, rest: &mut dyn Iterator<Item = String>) -> bool {
		let o = &mut self.options;
		match name {
			"h" | "host" => match rest.next() {
				Some(v) => {
					let first = o.hosts.is_empty();
					o.hosts.push(HostArg {
						name: v,
						prefer_ipv4: if first { self.early_prefer_ipv4 } else { None },
						trace_route: if first { self.early_trace_route } else { None },
					});
				}
				None => self.errors.push("-h needs the name or host of a configuration.".into()),
			},
			"4" | "6" => {
				let v = Some(name == "4");
				match o.hosts.last_mut() {
					Some(h) => h.prefer_ipv4 = v,
					None => self.early_prefer_ipv4 = v,
				}
			}
			"t0" | "t1" => {
				let v = Some(name == "t1");
				match o.hosts.last_mut() {
					Some(h) => h.trace_route = v,
					None => self.early_trace_route = v,
				}
			}
			"l" | "location" => match rest.next().map(|v| parse_rect(&v)) {
				Some(Ok(r)) => o.location = Some(r),
				Some(Err(e)) => self.errors.push(e),
				None => self.errors.push("-l needs a position: x,y or x,y,width,height.".into()),
			},
			"s" | "start" => o.start = true,
			"m" | "graphs-only" => o.graphs_only = true,
			"panes" => match rest.next() {
				Some(v) => self.panes = Some(v),
				None => self.errors.push("--panes needs a layout, such as col(1,2,3).".into()),
			},
			_ => return false,
		}
		true
	}

	pub fn finish(mut self) -> (WindowOptions, Vec<String>) {
		if let Some(p) = self.panes.take() {
			match parse_layout(&p, self.options.hosts.len()) {
				Ok(l) => self.options.layout = Some(l),
				Err(e) => self.errors.push(format!("--panes {p}: {e}")),
			}
		}
		(self.options, self.errors)
	}
}

/// `x,y` or `x,y,w,h` (PingTracer 2 also accepted spaces or periods between the numbers, and `x,y,w`).
pub fn parse_rect(s: &str) -> Result<Rect, String> {
	let parts: Result<Vec<i32>, _> = s.split([',', ' ', '.']).filter(|p| !p.is_empty()).map(|p| p.trim().parse::<i32>()).collect();
	match parts.as_deref() {
		Ok([x, y]) => Ok(Rect { x: *x, y: *y, w: 0, h: 0 }),
		Ok([x, y, w]) => Ok(Rect { x: *x, y: *y, w: (*w).max(0), h: 0 }),
		Ok([x, y, w, h, ..]) => Ok(Rect { x: *x, y: *y, w: (*w).max(0), h: (*h).max(0) }),
		_ => Err(format!("Unable to read the window position \"{s}\": expected x,y or x,y,width,height.")),
	}
}

// ----- Layouts -----

struct LayoutReader<'a> {
	s: &'a [u8],
	i: usize,
	hosts: usize,
}

impl LayoutReader<'_> {
	fn skip_spaces(&mut self) {
		while self.i < self.s.len() && self.s[self.i].is_ascii_whitespace() {
			self.i += 1;
		}
	}

	fn peek(&mut self) -> Option<u8> {
		self.skip_spaces();
		self.s.get(self.i).copied()
	}

	fn expect(&mut self, c: u8) -> Result<(), String> {
		if self.peek() == Some(c) {
			self.i += 1;
			Ok(())
		} else {
			Err(format!("expected '{}' at character {}", c as char, self.i + 1))
		}
	}

	fn word(&mut self, f: impl Fn(u8) -> bool) -> &str {
		self.skip_spaces();
		let start = self.i;
		while self.i < self.s.len() && f(self.s[self.i]) {
			self.i += 1;
		}
		std::str::from_utf8(&self.s[start..self.i]).unwrap_or("")
	}

	fn node(&mut self, depth: usize) -> Result<Layout, String> {
		if depth > 12 {
			return Err("the layout is nested too deeply".into());
		}
		match self.peek() {
			Some(c) if c.is_ascii_digit() => {
				let at = self.i + 1;
				let n: usize = self.word(|c| c.is_ascii_digit()).parse().map_err(|_| format!("bad pane number at character {at}"))?;
				if n > self.hosts {
					return Err(format!("there is no pane {n}: {} configuration{} given with -h", self.hosts, if self.hosts == 1 { " is" } else { "s are" }));
				}
				Ok(Layout::Pane(n))
			}
			Some(c) if c.is_ascii_alphabetic() => {
				let at = self.i + 1;
				let row = match self.word(|c| c.is_ascii_alphabetic()).to_ascii_lowercase().as_str() {
					"row" => true,
					"col" | "column" => false,
					w => return Err(format!("unknown word \"{w}\" at character {at} (expected row or col)")),
				};
				self.expect(b'(')?;
				let mut children = Vec::new();
				loop {
					let child = self.node(depth + 1)?;
					let mut weight = 1.0;
					if self.peek() == Some(b':') {
						self.i += 1;
						let at = self.i + 1;
						weight = self.word(|c| c.is_ascii_digit() || c == b'.').parse::<f64>().ok().filter(|w| *w > 0.0 && w.is_finite()).ok_or(format!("bad share at character {at}"))?;
					}
					children.push((child, weight));
					match self.peek() {
						Some(b',') => self.i += 1,
						Some(b')') => {
							self.i += 1;
							break;
						}
						_ => return Err(format!("expected ',' or ')' at character {}", self.i + 1)),
					}
				}
				Ok(if children.len() == 1 { children.pop().unwrap().0 } else { Layout::Split { row, children } })
			}
			_ => Err(format!("expected a pane number, row(...) or col(...) at character {}", self.i + 1)),
		}
	}
}

/// Reads a `--panes` layout for `hosts` panes (see the module's documentation).
pub fn parse_layout(s: &str, hosts: usize) -> Result<Layout, String> {
	let t = s.trim().to_ascii_lowercase();
	if t == "row" || t == "col" || t == "column" {
		return Ok(match hosts {
			0 => Layout::Pane(0),
			1 => Layout::Pane(1),
			n => Layout::Split { row: t == "row", children: (1..=n).map(|i| (Layout::Pane(i), 1.0)).collect() },
		});
	}
	let mut r = LayoutReader { s: t.as_bytes(), i: 0, hosts };
	let node = r.node(0)?;
	if r.peek().is_some() {
		return Err(format!("unexpected text at character {}", r.i + 1));
	}
	Ok(node)
}

/// Shares as short numbers: percentages to a tenth, or nothing when they are equal.
fn shares(children: &[(Layout, f64)]) -> Option<Vec<String>> {
	let total: f64 = children.iter().map(|c| c.1).sum();
	let pct: Vec<f64> = children.iter().map(|c| (c.1 / total * 1000.0).round() / 10.0).collect();
	if pct.iter().all(|p| (p - pct[0]).abs() < 0.05) {
		return None;
	}
	Some(pct.iter().map(|p| if p.fract() == 0.0 { format!("{p:.0}") } else { format!("{p:.1}") }).collect())
}

fn format_node(l: &Layout, out: &mut String) {
	match l {
		Layout::Pane(n) => out.push_str(&n.to_string()),
		Layout::Split { row, children } => {
			out.push_str(if *row { "row(" } else { "col(" });
			let sh = shares(children);
			for (i, (c, _)) in children.iter().enumerate() {
				if i > 0 {
					out.push(',');
				}
				format_node(c, out);
				if let Some(sh) = &sh {
					out.push(':');
					out.push_str(&sh[i]);
				}
			}
			out.push(')');
		}
	}
}

/// Writes a layout for `--panes`, as `row` or `col` alone when that says the same.
pub fn format_layout(l: &Layout, hosts: usize) -> String {
	if let Layout::Split { row, children } = l {
		let in_order = children.len() == hosts && children.iter().enumerate().all(|(i, (c, _))| *c == Layout::Pane(i + 1));
		if in_order && shares(children).is_none() {
			return if *row { "row" } else { "col" }.into();
		}
	}
	let mut s = String::new();
	format_node(l, &mut s);
	s
}

/// The layout for the user interface: `{ "pane": n }` or `{ "dir": "row" | "column", "sizes": [fractions], "children": [...] }`.
pub fn layout_to_json(l: &Layout) -> Value {
	match l {
		Layout::Pane(n) => json!({ "pane": n }),
		Layout::Split { row, children } => {
			let total: f64 = children.iter().map(|c| c.1).sum();
			json!({
				"dir": if *row { "row" } else { "column" },
				"sizes": children.iter().map(|c| c.1 / total).collect::<Vec<_>>(),
				"children": children.iter().map(|c| layout_to_json(&c.0)).collect::<Vec<_>>(),
			})
		}
	}
}

pub fn layout_from_json(v: &Value, hosts: usize, depth: usize) -> Option<Layout> {
	if depth > 12 {
		return None;
	}
	if let Some(n) = v.get("pane") {
		return Some(Layout::Pane(n.as_u64().map(|n| n as usize).filter(|n| *n <= hosts).unwrap_or(0)));
	}
	let children = v.get("children")?.as_array()?;
	let sizes = v.get("sizes").and_then(Value::as_array);
	let mut list = Vec::new();
	for (i, c) in children.iter().enumerate() {
		let w = sizes.and_then(|s| s.get(i)).and_then(Value::as_f64).filter(|w| *w > 0.0 && w.is_finite()).unwrap_or(1.0);
		list.push((layout_from_json(c, hosts, depth + 1)?, w));
	}
	match list.len() {
		0 => None,
		1 => list.pop().map(|c| c.0),
		_ => Some(Layout::Split { row: v.get("dir").and_then(Value::as_str) == Some("row"), children: list }),
	}
}

impl WindowOptions {
	/// The arguments that open a window like this one.
	pub fn to_args(&self) -> Vec<String> {
		let mut a = Vec::new();
		for h in &self.hosts {
			a.push("-h".into());
			a.push(h.name.clone());
			match h.prefer_ipv4 {
				Some(true) => a.push("-4".into()),
				Some(false) => a.push("-6".into()),
				None => {}
			}
			match h.trace_route {
				Some(true) => a.push("-t1".into()),
				Some(false) => a.push("-t0".into()),
				None => {}
			}
		}
		if let Some(l) = &self.layout {
			// One pane, or several one above the other, need no --panes.
			let default = self.hosts.len() <= 1 && *l == Layout::Pane(self.hosts.len())
				|| self.hosts.len() > 1 && format_layout(l, self.hosts.len()) == "col";
			if !default {
				a.push("--panes".into());
				a.push(format_layout(l, self.hosts.len()));
			}
		}
		if let Some(r) = self.location {
			a.push("-l".into());
			a.push(format!("{},{},{},{}", r.x, r.y, r.w, r.h));
		}
		if self.start {
			a.push("-s".into());
		}
		if self.graphs_only {
			a.push("-m".into());
		}
		a
	}

	/// For the user interface: the configurations to show and how.
	pub fn to_json(&self) -> Value {
		let layout = self.layout.clone().or_else(|| match self.hosts.len() {
			0 => None,
			1 => Some(Layout::Pane(1)),
			n => Some(Layout::Split { row: false, children: (1..=n).map(|i| (Layout::Pane(i), 1.0)).collect() }),
		});
		json!({
			"hosts": self.hosts.iter().map(|h| json!({ "name": h.name, "preferIPv4": h.prefer_ipv4, "doTraceRoute": h.trace_route })).collect::<Vec<_>>(),
			"layout": layout.as_ref().map(layout_to_json),
			"start": self.start,
			"graphsOnly": self.graphs_only,
		})
	}
}

/// Quotes an argument for a command line: the Windows C runtime's rules on Windows; elsewhere those of a desktop entry's
/// `Exec` key, which a POSIX shell reads the same way.
pub fn quote(arg: &str) -> String {
	#[cfg(windows)]
	{
		crate::service::quote_arg(arg)
	}
	#[cfg(not(windows))]
	{
		const RESERVED: &[char] = &[' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(', ')', '`', '='];
		if !arg.is_empty() && !arg.contains(RESERVED) {
			return arg.to_string();
		}
		let mut s = String::from("\"");
		for c in arg.chars() {
			if matches!(c, '"' | '`' | '$' | '\\') {
				s.push('\\');
			}
			s.push(c);
		}
		s.push('"');
		s
	}
}

pub fn join(args: &[String]) -> String {
	args.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

/// Splits a command line into arguments: the inverse of [`join`] (the C runtime's rules on Windows, a desktop entry's
/// elsewhere).
#[cfg_attr(windows, allow(dead_code))]
pub fn split(line: &str) -> Vec<String> {
	let mut out = Vec::new();
	let mut cur = String::new();
	let mut has = false;
	let mut quoted = false;
	let chars: Vec<char> = line.chars().collect();
	let mut i = 0;
	while i < chars.len() {
		let c = chars[i];
		if cfg!(windows) && c == '\\' {
			let mut n = 0;
			while i < chars.len() && chars[i] == '\\' {
				n += 1;
				i += 1;
			}
			if i < chars.len() && chars[i] == '"' {
				cur.extend(std::iter::repeat_n('\\', n / 2));
				if n % 2 == 1 {
					cur.push('"');
					i += 1;
				}
			} else {
				cur.extend(std::iter::repeat_n('\\', n));
			}
			has = true;
			continue;
		}
		if !cfg!(windows) && c == '\\' && quoted && i + 1 < chars.len() {
			cur.push(chars[i + 1]);
			i += 2;
			continue;
		}
		if c == '"' {
			quoted = !quoted;
			has = true;
		} else if (c == ' ' || c == '\t') && !quoted {
			if has {
				out.push(std::mem::take(&mut cur));
				has = false;
			}
		} else {
			cur.push(c);
			has = true;
		}
		i += 1;
	}
	if has {
		out.push(cur);
	}
	out
}

#[cfg(test)]
mod tests {
	use super::*;

	fn parse(args: &[&str]) -> (WindowOptions, Vec<String>) {
		let mut p = WindowArgsParser::default();
		let mut it = args.iter().map(|s| s.to_string());
		while let Some(a) = it.next() {
			let name = a.to_ascii_lowercase().trim_start_matches(['-', '/']).to_string();
			assert!(p.take(&name, &mut it), "{a} not taken");
		}
		p.finish()
	}

	#[test]
	fn reads_pingtracer_2_shortcuts() {
		let (o, e) = parse(&["-h", "www.google.com ipv4", "-4", "-l", "7180,-720,500,360", "-s", "-m", "-t1"]);
		assert!(e.is_empty());
		assert_eq!(o.hosts, vec![HostArg { name: "www.google.com ipv4".into(), prefer_ipv4: Some(true), trace_route: Some(true) }]);
		assert_eq!(o.location, Some(Rect { x: 7180, y: -720, w: 500, h: 360 }));
		assert!(o.start && o.graphs_only);
		// Flags before -h apply to the first host.
		let (o, _) = parse(&["-6", "-t0", "-h", "a", "-h", "b", "-4"]);
		assert_eq!(o.hosts[0].prefer_ipv4, Some(false));
		assert_eq!(o.hosts[0].trace_route, Some(false));
		assert_eq!(o.hosts[1].prefer_ipv4, Some(true));
		assert_eq!(o.hosts[1].trace_route, None);
		assert_eq!(parse_rect("10 20").unwrap(), Rect { x: 10, y: 20, w: 0, h: 0 });
		assert!(parse_rect("10").is_err());
	}

	#[test]
	fn reads_and_writes_layouts() {
		let l = parse_layout("row(1:2, col(2,3):1)", 3).unwrap();
		assert_eq!(
			l,
			Layout::Split {
				row: true,
				children: vec![(Layout::Pane(1), 2.0), (Layout::Split { row: false, children: vec![(Layout::Pane(2), 1.0), (Layout::Pane(3), 1.0)] }, 1.0)]
			}
		);
		assert_eq!(format_layout(&l, 3), "row(1:66.7,col(2,3):33.3)");
		assert_eq!(parse_layout(&format_layout(&l, 3), 3).map(|x| format_layout(&x, 3)).unwrap(), "row(1:66.7,col(2,3):33.3)");
		assert_eq!(format_layout(&parse_layout("COL", 3).unwrap(), 3), "col");
		assert_eq!(format_layout(&parse_layout("col(1:360,2:360,3:330)", 3).unwrap(), 3), "col(1:34.3,2:34.3,3:31.4)");
		assert_eq!(parse_layout("col(1)", 1).unwrap(), Layout::Pane(1));
		assert!(parse_layout("col(1,4)", 3).is_err());
		assert!(parse_layout("col(1,2", 3).is_err());
		assert!(parse_layout("grid(1,2)", 3).is_err());
		assert!(parse_layout("col(1:0,2)", 3).is_err());
		let j = layout_to_json(&l);
		assert_eq!(format_layout(&layout_from_json(&j, 3, 0).unwrap(), 3), "row(1:66.7,col(2,3):33.3)");
	}

	#[test]
	fn writes_arguments_that_read_back() {
		let (o, e) = parse(&["-h", "a b", "-6", "-t1", "-h", "c\"d", "--panes", "row(1,2:3)", "-l", "1,2,3,4", "-m"]);
		assert!(e.is_empty());
		let line = join(&o.to_args());
		let back = split(&line);
		let (o2, _) = parse(&back.iter().map(String::as_str).collect::<Vec<_>>());
		// The shares come back as percentages: the same layout.
		assert_eq!(o.hosts, o2.hosts);
		assert_eq!(o.to_args(), o2.to_args());
		assert_eq!(line, r#"-h "a b" -6 -t1 -h "c\"d" --panes row(1:25,2:75) -l 1,2,3,4 -m"#);
		// Stacked panes need no --panes.
		let (o, _) = parse(&["-h", "a", "-h", "b", "--panes", "col(1,2)"]);
		assert!(!o.to_args().contains(&"--panes".to_string()));
	}
}
