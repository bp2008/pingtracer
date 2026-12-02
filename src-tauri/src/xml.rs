//! A small element tree for the XML files that the .NET build writes with XmlSerializer (settings.cfg and hosts.cfg), so
//! that both builds can use the same data folder.  Parsing uses the quick-xml crate; writing produces the same layout as
//! XmlSerializer (UTF-8 declaration, two-space indentation, CRLF line ends).
//!
//! Only elements and text are kept.  Attributes are dropped except `xsi:nil`, which XmlSerializer writes for null values
//! in some places (and which simply reads as "no value" here).

use quick_xml::events::Event;
use quick_xml::reader::Reader;

#[derive(Clone, Debug, Default)]
pub struct Element {
	pub name: String,
	pub text: String,
	pub children: Vec<Element>,
	/// True if the element had xsi:nil="true".
	pub nil: bool,
}

impl Element {
	pub fn new(name: &str) -> Element {
		Element { name: name.to_string(), ..Default::default() }
	}

	pub fn with_text(name: &str, text: impl Into<String>) -> Element {
		Element { name: name.to_string(), text: text.into(), ..Default::default() }
	}

	pub fn child(&self, name: &str) -> Option<&Element> {
		self.children.iter().find(|c| c.name == name)
	}

	pub fn children_named<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Element> + 'a {
		self.children.iter().filter(move |c| c.name == name)
	}

	/// The text of a child element, or None if it is missing or nil.
	pub fn child_text(&self, name: &str) -> Option<&str> {
		self.child(name).filter(|c| !c.nil).map(|c| c.text.as_str())
	}

	pub fn get_string(&self, name: &str) -> Option<String> {
		self.child_text(name).map(str::to_string)
	}

	pub fn get_bool(&self, name: &str, default: bool) -> bool {
		match self.child_text(name).map(str::trim) {
			Some("true") | Some("1") => true,
			Some("false") | Some("0") => false,
			_ => default,
		}
	}

	pub fn get_i32(&self, name: &str, default: i32) -> i32 {
		self.child_text(name).and_then(|t| t.trim().parse().ok()).unwrap_or(default)
	}

	pub fn get_opt_i32(&self, name: &str) -> Option<i32> {
		self.child_text(name).and_then(|t| t.trim().parse().ok())
	}

	pub fn get_i64(&self, name: &str, default: i64) -> i64 {
		self.child_text(name).and_then(|t| t.trim().parse().ok()).unwrap_or(default)
	}

	/// Reads `<name><string>a</string><string>b</string></name>`, XmlSerializer's form of a list of strings.
	pub fn get_string_list(&self, name: &str) -> Vec<String> {
		self.child(name).map(|c| c.children_named("string").map(|s| s.text.clone()).collect()).unwrap_or_default()
	}

	/// Replaces the child element of the same name (keeping its position), or appends it.
	pub fn set_child(&mut self, e: Element) {
		if let Some(existing) = self.children.iter_mut().find(|c| c.name == e.name) {
			*existing = e;
		} else {
			self.children.push(e);
		}
	}

	pub fn set(&mut self, name: &str, value: impl ToString) {
		self.set_child(Element::with_text(name, value.to_string()));
	}

	/// Sets a string that may be null: XmlSerializer omits null strings.
	pub fn set_opt_string(&mut self, name: &str, value: &Option<String>) {
		match value {
			Some(v) => self.set(name, v),
			None => self.children.retain(|c| c.name != name),
		}
	}

	pub fn set_string_list(&mut self, name: &str, values: &[String]) {
		let mut e = Element::new(name);
		e.children = values.iter().map(|v| Element::with_text("string", v.clone())).collect();
		self.set_child(e);
	}

	/// Parses a document, returning its root element.
	pub fn parse(xml: &str) -> Result<Element, String> {
		let mut reader = Reader::from_str(xml);
		let mut stack: Vec<Element> = Vec::new();
		loop {
			match reader.read_event() {
				Ok(Event::Start(s)) => stack.push(start_element(&s)),
				Ok(Event::Empty(s)) => {
					let e = start_element(&s);
					match stack.last_mut() {
						Some(parent) => parent.children.push(e),
						None => return Ok(e),
					}
				}
				Ok(Event::End(_)) => {
					let e = stack.pop().ok_or("Unexpected end tag.")?;
					match stack.last_mut() {
						Some(parent) => parent.children.push(e),
						None => return Ok(e),
					}
				}
				Ok(Event::Text(t)) => {
					if let Some(e) = stack.last_mut() {
						// Entity references arrive as separate GeneralRef events, so the text itself has none.
						e.text.push_str(&t.xml10_content());
					}
				}
				Ok(Event::GeneralRef(r)) => {
					// An entity or character reference between text, e.g. &amp;
					if let Some(e) = stack.last_mut() {
						let s = format!("&{};", &*r);
						e.text.push_str(&quick_xml::escape::unescape(&s).map_err(|e| e.to_string())?);
					}
				}
				Ok(Event::CData(t)) => {
					if let Some(e) = stack.last_mut() {
						e.text.push_str(&t);
					}
				}
				Ok(Event::Eof) => return Err("The document has no root element.".into()),
				Ok(_) => {}
				Err(e) => return Err(format!("Invalid XML at position {}: {}", reader.error_position(), e)),
			}
		}
	}

	/// Writes a document in XmlSerializer's layout, with this element as the root.
	pub fn to_document(&self) -> String {
		let mut out = String::from("<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n");
		out.push('<');
		out.push_str(&self.name);
		out.push_str(" xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" xmlns:xsd=\"http://www.w3.org/2001/XMLSchema\">");
		for c in &self.children {
			c.write(&mut out, 1);
		}
		out.push_str("\r\n</");
		out.push_str(&self.name);
		out.push('>');
		out
	}

	fn write(&self, out: &mut String, depth: usize) {
		out.push_str("\r\n");
		for _ in 0..depth {
			out.push_str("  ");
		}
		out.push('<');
		out.push_str(&self.name);
		if self.nil {
			out.push_str(" xsi:nil=\"true\" />");
			return;
		}
		if self.children.is_empty() {
			if self.text.is_empty() {
				out.push_str(" />");
			} else {
				out.push('>');
				out.push_str(&quick_xml::escape::escape(self.text.as_str()));
				out.push_str("</");
				out.push_str(&self.name);
				out.push('>');
			}
			return;
		}
		out.push('>');
		for c in &self.children {
			c.write(out, depth + 1);
		}
		out.push_str("\r\n");
		for _ in 0..depth {
			out.push_str("  ");
		}
		out.push_str("</");
		out.push_str(&self.name);
		out.push('>');
	}
}

fn start_element(s: &quick_xml::events::BytesStart) -> Element {
	let name = s.local_name().as_ref().to_string();
	let nil = s.attributes().flatten().any(|a| a.key.local_name().as_ref() == "nil" && a.value.as_ref() == "true");
	Element { name, nil, ..Default::default() }
}

/// Reads and parses an XML file.  Returns Ok(None) if it does not exist.
pub fn load_file(path: &std::path::Path) -> Result<Option<Element>, String> {
	match std::fs::read(path) {
		Ok(bytes) => {
			// Skip a UTF-8 byte order mark.
			let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(&bytes);
			let text = String::from_utf8_lossy(bytes);
			Element::parse(&text).map(Some)
		}
		Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
		Err(e) => Err(e.to_string()),
	}
}

/// Writes an XML document to a file, creating its directory.  Retries briefly, as the .NET build does, in case another
/// process is reading the file.
pub fn save_file(path: &std::path::Path, root: &Element) -> std::io::Result<()> {
	if let Some(dir) = path.parent() {
		std::fs::create_dir_all(dir)?;
	}
	let doc = root.to_document();
	let mut last = None;
	for _ in 0..5 {
		match std::fs::write(path, doc.as_bytes()) {
			Ok(()) => return Ok(()),
			Err(e) => {
				last = Some(e);
				std::thread::sleep(std::time::Duration::from_millis(1));
			}
		}
	}
	Err(last.unwrap())
}
