//! Colors, fonts and widget style: dark, like the browser interface.

use eframe::egui::{self, vec2, Color32, FontData, FontDefinitions, FontFamily, FontId, Rect, TextStyle};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0e, 0x0e, 0x14);
pub const BAR_BG: Color32 = Color32::from_rgb(0x16, 0x16, 0x20);
pub const HEADER_BG: Color32 = Color32::from_rgb(0x11, 0x11, 0x18);
pub const BORDER: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x3a);
pub const ACCENT: Color32 = Color32::from_rgb(0x5a, 0x9c, 0xff);
pub const ACCENT_DARK: Color32 = Color32::from_rgb(0x2a, 0x62, 0xb8);
pub const TEXT: Color32 = Color32::from_rgb(0xdc, 0xdc, 0xe4);
pub const DIM: Color32 = Color32::from_gray(150);
/// Help text under a field (`.dlg .field .help`).
pub const HELP: Color32 = rgb(0x7c7c8c);
/// A field's label (`.dlg .field label`).
pub const LABEL: Color32 = rgb(0xa8a8b8);
pub const ERROR: Color32 = Color32::from_rgb(0xff, 0x80, 0x80);
pub const OK: Color32 = Color32::from_rgb(0x6c, 0xd0, 0x6c);
pub const WARN: Color32 = Color32::from_rgb(0xe8, 0xc0, 0x50);

/// The first of these font files that can be read.  Names without a folder are in Windows' fonts folder.
fn read_font(candidates: &[&str]) -> Option<Vec<u8>> {
	#[cfg(windows)]
	let folder = crate::known_folder::fonts().unwrap_or_else(|_| r"C:\Windows\Fonts".into());
	#[cfg(not(windows))]
	let folder = std::path::PathBuf::new();
	candidates.iter().find_map(|p| std::fs::read(folder.join(p)).ok())
}

/// The system's interface font as the first choice (Segoe UI on Windows; DejaVu Sans, Noto Sans or Cantarell on
/// Linux), egui's built-in fonts after it, and fonts found on the system for any other character (eframe's
/// `system_fonts` feature).
pub fn install_fonts(ctx: &egui::Context) {
	let mut fonts = FontDefinitions::default();
	let candidates: &[&str] = if cfg!(windows) {
		&["segoeui.ttf"]
	} else {
		&[
			"/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
			"/usr/share/fonts/TTF/DejaVuSans.ttf",
			"/usr/share/fonts/dejavu-sans-fonts/DejaVuSans.ttf",
			"/usr/share/fonts/truetype/noto/NotoSans-Regular.ttf",
			"/usr/share/fonts/noto/NotoSans-Regular.ttf",
			"/usr/share/fonts/google-noto/NotoSans-Regular.ttf",
		]
	};
	if let Some(bytes) = read_font(candidates) {
		// Segoe UI's ascent makes room for accents above the capitals, so text centered on its line box sits visibly
		// low (in buttons, beside icons and dots): lift it by that much.
		let tweak = egui::FontTweak { y_offset_factor: -CAP_DROP, ..Default::default() };
		fonts.font_data.insert("system-ui".into(), Arc::new(FontData::from_owned(bytes).tweak(tweak)));
		if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
			list.insert(0, "system-ui".into());
		}
	}
	// The log's font, as the browser interface's (`Consolas, monospace`): narrower and shorter than egui's own.
	let mono: &[&str] = if cfg!(windows) {
		&["consola.ttf"]
	} else {
		&[
			"/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
			"/usr/share/fonts/TTF/DejaVuSansMono.ttf",
			"/usr/share/fonts/dejavu-sans-mono-fonts/DejaVuSansMono.ttf",
		]
	};
	if let Some(bytes) = read_font(mono) {
		fonts.font_data.insert("system-mono".into(), Arc::new(FontData::from_owned(bytes)));
		if let Some(list) = fonts.families.get_mut(&FontFamily::Monospace) {
			list.insert(0, "system-mono".into());
		}
	}
	ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
	install_fonts(ctx);
	// Always dark, whatever the system's setting. Following the system would switch egui to its light style on a
	// light Windows, and the window's title bar with it: egui sends the theme to the window (sync_window_theme), which
	// on Windows sets DWMWA_USE_IMMERSIVE_DARK_MODE.
	ctx.set_theme(egui::ThemePreference::Dark);
	ctx.options_mut(|o| o.sync_window_theme = true);
	ctx.set_visuals(egui::Visuals::dark());
	ctx.all_styles_mut(|style| {
		style.text_styles = [
			(TextStyle::Small, FontId::proportional(11.0)),
			(TextStyle::Body, FontId::proportional(13.0)),
			(TextStyle::Button, FontId::proportional(13.0)),
			(TextStyle::Heading, FontId::proportional(17.0)),
			(TextStyle::Monospace, FontId::monospace(12.0)),
		]
		.into();
		let v = &mut style.visuals;
		v.panel_fill = BG;
		// Popups and menus, like the browser interface's (`.cfg-menu`, `.dlg`).
		v.window_fill = rgb(0x1b1b26);
		v.window_stroke = egui::Stroke::new(1.0, rgb(0x3a3a4c));
		v.menu_corner_radius = 5.into();
		v.extreme_bg_color = Color32::from_rgb(0x0a, 0x0a, 0x10);
		v.override_text_color = None;
		v.widgets.noninteractive.fg_stroke.color = TEXT;
		// egui's own widgets (text fields, combo boxes, number fields, sliders) look like the browser interface's form
		// fields (`.dlg input`, `.dlg select`): a dark fill and a 1-pixel border that stays put on hover (egui's default
		// grows the widget and brightens the border). The buttons are drawn by [`Btn`].
		for (w, fill, border) in [
			(&mut v.widgets.inactive, rgb(0x252533), rgb(0x44445a)),
			(&mut v.widgets.hovered, rgb(0x2c2c40), rgb(0x5a5a74)),
			(&mut v.widgets.active, rgb(0x2c2c40), rgb(0x3a6eb4)),
			(&mut v.widgets.open, rgb(0x252533), rgb(0x3a6eb4)),
		] {
			w.weak_bg_fill = fill;
			w.bg_fill = fill;
			w.bg_stroke = egui::Stroke::new(1.0, border);
			w.corner_radius = 3.into();
			w.expansion = 0.0;
			w.fg_stroke.color = rgb(0xe6e6e6);
		}
		v.text_edit_bg_color = Some(rgb(0x252533));
		v.slider_trailing_fill = true;
		v.widgets.hovered.fg_stroke.color = Color32::WHITE;
		// Strong text (headings) is drawn in the pressed widget's text color.
		v.widgets.active.fg_stroke.color = Color32::WHITE;
		// The hand pointer over everything clickable, as in the browser.
		v.interact_cursor = Some(egui::CursorIcon::PointingHand);
		// Selected text: a solid blue behind white text (egui draws selected text in selection.stroke's color).
		v.selection.bg_fill = rgb(0x2f5fa8);
		v.selection.stroke = egui::Stroke::new(1.0, Color32::WHITE);
		v.hyperlink_color = ACCENT;
		// Fields 26 pixels tall, as in the browser (13-pixel text, 5 pixels of padding above and below, the border).
		style.spacing.button_padding = egui::vec2(8.0, 5.0);
		style.spacing.interact_size.y = 26.0;
		// Fast, short animations: panels and popups should feel immediate.
		style.animation_time = 0.12;
	});
}

const fn rgb(v: u32) -> Color32 {
	Color32::from_rgb((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

/// A button's colors, from the browser interface's style sheets (the CSS class each copies is named).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
	/// A pane toolbar's `.btn`.
	Tool,
	/// The header's `.hbtn`, and the overview's `.btn`.
	Header,
	/// A dialog's `.dlg .btn`.
	Dialog,
	/// A dialog's main action (`.dlg .btn.primary`).
	Primary,
	/// The toolbar's Start (`.start`).
	Start,
	/// The toolbar's Stop (`.stop`).
	Stop,
	/// A green call to action: the overview's New configuration and Done, the pane's placeholder button.
	Accept,
	/// The overview's Start on a stopped configuration (`.btn.start`): a quiet button with green text.
	StartText,
	/// The header's Overview and Panes (`.nav a`, `.nav a.on`).
	Tab(bool),
	/// No frame, the text brightens on hover: a dialog's close button (`.dlg-close`).
	Bare,
}

struct Look {
	fill: Color32,
	hover_fill: Color32,
	border: Color32,
	text: Color32,
	hover_text: Color32,
}

fn look(tone: Tone) -> Look {
	let l = |fill: u32, hover_fill: u32, border: u32, text: u32| Look {
		fill: rgb(fill),
		hover_fill: rgb(hover_fill),
		border: rgb(border),
		text: rgb(text),
		hover_text: rgb(text),
	};
	match tone {
		Tone::Tool => l(0x2a2a38, 0x383850, 0x44445a, 0xe0e0e0),
		Tone::Header => l(0x22222e, 0x33334a, 0x3c3c50, 0xd8d8e0),
		Tone::Dialog => l(0x2c2c3c, 0x3a3a52, 0x4a4a60, 0xe0e0e0),
		Tone::Primary => l(0x285a96, 0x336bb0, 0x3a6eb4, 0xf0f4ff),
		Tone::Start => l(0x24481c, 0x2f5e25, 0x3a7030, 0xe0e0e0),
		Tone::Stop => l(0x5e1d1d, 0x742626, 0x8a2e2e, 0xe0e0e0),
		Tone::Accept => l(0x24481c, 0x2e5a24, 0x3a7030, 0xe8ffe8),
		Tone::StartText => l(0x22222e, 0x33334a, 0x3c3c50, 0x9fe89f),
		Tone::Tab(true) => Look { border: Color32::TRANSPARENT, ..l(0x26304a, 0x26304a, 0, 0xe6ecff) },
		Tone::Tab(false) => Look { fill: Color32::TRANSPARENT, border: Color32::TRANSPARENT, hover_text: rgb(0xdcdce8), ..l(0, 0x22222e, 0, 0x9a9eb4) },
		Tone::Bare => Look { fill: Color32::TRANSPARENT, hover_fill: Color32::TRANSPARENT, border: Color32::TRANSPARENT, hover_text: Color32::WHITE, ..l(0, 0, 0, 0xaaaaaa) },
	}
}

/// A symbol drawn as a shape, so that it looks the same everywhere: the system's emoji font never supplies it, and
/// it sits exactly in the middle of the button.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Icon {
	/// ▶
	Play,
	/// ■
	Square,
	/// +
	Plus,
	/// −
	Minus,
	/// ✕
	Cross,
	/// ☰, a menu.
	Menu,
	/// The overview (four tiles).
	Grid,
	/// The panes (a frame split in two).
	Panes,
	/// Four corners: show only the graphs.
	Expand,
	/// Two sheets, one over the other: copy.
	Copy,
}

/// A button styled like the browser interface's: a 1-pixel border, a fill that lightens on hover, the hand pointer,
/// and its content centered (symbols are drawn as shapes, text is centered on its capitals rather than its line box).
pub struct Btn {
	text: String,
	icon: Option<Icon>,
	tone: Tone,
	size: f32,
	height: Option<f32>,
	pad: f32,
	min_width: f32,
	badge: Option<String>,
	name: Option<String>,
	/// Its menu is open (`.menu-btn.open`).
	open: bool,
}

impl Btn {
	pub fn new(text: impl Into<String>) -> Btn {
		Btn { text: text.into(), icon: None, tone: Tone::Tool, size: 13.0, height: None, pad: 8.0, min_width: 0.0, badge: None, name: None, open: false }
	}
	/// A symbol alone: a square-ish button.
	pub fn icon(icon: Icon) -> Btn {
		Btn { min_width: 26.0, pad: 6.0, ..Btn::new("").with_icon(icon) }
	}
	pub fn with_icon(mut self, icon: Icon) -> Btn {
		self.icon = Some(icon);
		self
	}
	pub fn tone(mut self, tone: Tone) -> Btn {
		self.tone = tone;
		self
	}
	pub fn size(mut self, size: f32) -> Btn {
		self.size = size;
		self
	}
	pub fn height(mut self, height: f32) -> Btn {
		self.height = Some(height);
		self
	}
	/// Space left and right of the content.
	pub fn pad(mut self, pad: f32) -> Btn {
		self.pad = pad;
		self
	}
	pub fn min_width(mut self, w: f32) -> Btn {
		self.min_width = w;
		self
	}
	/// The name screen readers announce, for a button that shows only a symbol.
	pub fn named(mut self, name: impl Into<String>) -> Btn {
		self.name = Some(name.into());
		self
	}
	/// A small red count after the text (`.badge`).
	pub fn open(mut self, open: bool) -> Btn {
		self.open = open;
		self
	}
	pub fn badge(mut self, text: impl Into<String>) -> Btn {
		self.badge = Some(text.into());
		self
	}
}

/// How far Segoe UI's capitals sit below the middle of its line box, as a fraction of the font size (the fonts lift
/// it by this much).
const CAP_DROP: f32 = 0.09;

impl egui::Widget for Btn {
	fn ui(self, ui: &mut egui::Ui) -> egui::Response {
		let look = look(self.tone);
		let font = FontId::proportional(self.size);
		let galley = (!self.text.is_empty()).then(|| ui.painter().layout_no_wrap(self.text.clone(), font.clone(), Color32::PLACEHOLDER));
		let badge = self.badge.as_ref().map(|b| ui.painter().layout_no_wrap(b.clone(), FontId::proportional(10.0), Color32::WHITE));
		let icon_w = match self.icon {
			None => 0.0,
			Some(_) => (self.size * 0.72).round(),
		};
		let gap = if self.icon.is_some() && galley.is_some() { 5.0 } else { 0.0 };
		let text_w = galley.as_ref().map_or(0.0, |g| g.size().x);
		let badge_w = badge.as_ref().map_or(0.0, |g| g.size().x + 10.0 + 5.0);
		let content_w = icon_w + gap + text_w + badge_w;
		let h = self.height.unwrap_or(ui.spacing().interact_size.y);
		let size = vec2((content_w + 2.0 * self.pad).max(self.min_width).max(h), h);
		let (rect, resp) = ui.allocate_exact_size(size, egui::Sense::click());
		let label = self.name.clone().unwrap_or_else(|| self.text.clone());
		resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &label));
		let hovered = resp.hovered() && ui.is_enabled();
		if hovered {
			ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
		}
		if !ui.is_rect_visible(rect) {
			return resp;
		}
		let p = ui.painter();
		let pressed = hovered && resp.is_pointer_button_down_on();
		let mut fill = if hovered || self.open { look.hover_fill } else { look.fill };
		if pressed && fill.a() > 0 {
			fill = fill.gamma_multiply(1.15);
		}
		let text_color = if hovered { look.hover_text } else { look.text };
		let border = if self.open { rgb(0x5a5a78) } else { look.border };
		p.rect(rect, 3.0, fill, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
		let mut x = rect.center().x - content_w / 2.0;
		let cy = rect.center().y;
		if let Some(icon) = self.icon {
			let c = egui::pos2(x + icon_w / 2.0, cy);
			paint_icon(p, icon, c, icon_w, text_color);
			x += icon_w + gap;
		}
		if let Some(g) = galley {
			let y = cy - g.size().y / 2.0;
			p.galley(egui::emath::GuiRounding::round_to_pixels(egui::pos2(x, y), ui.pixels_per_point()), g, text_color);
			x += text_w;
		}
		if let Some(b) = badge {
			let r = Rect::from_min_size(egui::pos2(x + 5.0, cy - 7.0), vec2(b.size().x + 10.0, 14.0));
			p.rect_filled(r, 7.0, rgb(0xb03030));
			p.galley(egui::pos2(r.center().x - b.size().x / 2.0, cy - b.size().y / 2.0), b, Color32::WHITE);
		}
		resp
	}
}

pub fn paint_icon(p: &egui::Painter, icon: Icon, c: egui::Pos2, w: f32, color: Color32) {
	use egui::{pos2, Shape, Stroke};
	let s = w / 2.0;
	match icon {
		Icon::Play => {
			let (hw, hh) = (s * 0.8, s * 0.85);
			p.add(Shape::convex_polygon(vec![pos2(c.x - hw * 0.8, c.y - hh), pos2(c.x + hw * 1.0, c.y), pos2(c.x - hw * 0.8, c.y + hh)], color, Stroke::NONE));
		}
		Icon::Square => {
			p.rect_filled(Rect::from_center_size(c, vec2(s * 1.35, s * 1.35)), 1.0, color);
		}
		Icon::Plus => crisp_cross(p, c, s * 0.8, true, color),
		Icon::Minus => crisp_cross(p, c, s * 0.8, false, color),
		Icon::Menu => {
			// ☰: three bars on whole device pixels.
			let ppp = p.pixels_per_point();
			let t = (1.5 * ppp).round().max(1.0);
			let l = (2.0 * s * 0.85 * ppp).round();
			let gap = (3.5 * ppp).round();
			let left = (c.x * ppp - l / 2.0).round();
			let mid = (c.y * ppp - t / 2.0).round();
			for k in [-1.0, 0.0, 1.0] {
				let top = mid + k * (gap + t);
				p.rect_filled(Rect::from_min_max(pos2(left, top) / ppp, pos2(left + l, top + t) / ppp), 0.0, color);
			}
		}
		Icon::Expand => {
			let (h, k) = (s * 0.75, s * 0.5);
			let stroke = Stroke::new(1.2, color);
			for (sx, sy) in [(-1.0, -1.0), (1.0, -1.0), (1.0, 1.0), (-1.0, 1.0)] {
				let corner = c + vec2(sx * h, sy * h);
				p.line_segment([corner, corner - vec2(sx * k, 0.0)], stroke);
				p.line_segment([corner, corner - vec2(0.0, sy * k)], stroke);
			}
		}
		Icon::Grid => {
			// The overview: four tiles.
			let ppp = p.pixels_per_point();
			let a = (4.0 * ppp).round();
			let g = (2.0 * ppp).round().max(1.0);
			let left = (c.x * ppp - (2.0 * a + g) / 2.0).round();
			let top = (c.y * ppp - (2.0 * a + g) / 2.0).round();
			for (i, j) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
				let min = pos2(left + i * (a + g), top + j * (a + g));
				p.rect_filled(Rect::from_min_size(min / ppp, vec2(a, a) / ppp), 0.0, color);
			}
		}
		Icon::Copy => {
			// Copy: a sheet in front of another, offset up and to the right; strips on whole device pixels, and only the
			// back sheet's edges the front one leaves uncovered (no fill, so it suits any background).
			let ppp = p.pixels_per_point();
			let a = (8.0 * ppp).round();
			let off = (3.0 * ppp).round();
			let t = (1.2 * ppp).round().max(1.0);
			let left = (c.x * ppp - (a + off) / 2.0).round();
			let top = (c.y * ppp - (a + off) / 2.0).round();
			let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(left + x0, top + y0) / ppp, pos2(left + x1, top + y1) / ppp);
			let (f, b) = (off, a + off);
			for rect in [
				// The back sheet: its left edge above the front one, its top, its right, its bottom right of the front one.
				r(off, 0.0, off + t, f),
				r(off, 0.0, b, t),
				r(b - t, 0.0, b, a),
				r(a, a - t, b, a),
				// The front sheet.
				r(0.0, f, a, f + t),
				r(0.0, b - t, a, b),
				r(0.0, f, t, b),
				r(a - t, f, a, b),
			] {
				p.rect_filled(rect, 0.0, color);
			}
		}
		Icon::Panes => {
			// Panes: a frame split in two, one above the other.
			let ppp = p.pixels_per_point();
			let w = (10.0 * ppp).round();
			let h = (10.0 * ppp).round();
			let t = (1.2 * ppp).round().max(1.0);
			let left = (c.x * ppp - w / 2.0).round();
			let top = (c.y * ppp - h / 2.0).round();
			let r = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(left + x0, top + y0) / ppp, pos2(left + x1, top + y1) / ppp);
			let mid = ((h - t) / 2.0).round();
			for rect in [r(0.0, 0.0, w, t), r(0.0, h - t, w, h), r(0.0, t, t, h - t), r(w - t, t, w, h - t), r(t, mid, w - t, mid + t)] {
				p.rect_filled(rect, 0.0, color);
			}
		}
		Icon::Cross => {
			let r = s * 0.62;
			p.line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], Stroke::new(1.3, color));
			p.line_segment([pos2(c.x - r, c.y + r), pos2(c.x + r, c.y - r)], Stroke::new(1.3, color));
		}
	}
}

/// A plus (or a minus) of bars on whole device pixels, its arms all the same length: lines at fractional positions
/// are smoothed unevenly, so some arms looked shorter than others.
fn crisp_cross(p: &egui::Painter, c: egui::Pos2, r: f32, vertical: bool, color: Color32) {
	use egui::pos2;
	let ppp = p.pixels_per_point();
	let t = (1.3 * ppp).round().max(1.0);
	let mut l = (2.0 * r * ppp).round();
	if (l - t) % 2.0 != 0.0 {
		l += 1.0;
	}
	let left = (c.x * ppp - l / 2.0).round();
	let top = (c.y * ppp - t / 2.0).round();
	let px = |x0: f32, y0: f32, x1: f32, y1: f32| Rect::from_min_max(pos2(x0, y0) / ppp, pos2(x1, y1) / ppp);
	p.rect_filled(px(left, top, left + l, top + t), 0.0, color);
	if vertical {
		// Above and below the horizontal bar (not over it, so that a translucent color is even).
		let arm = (l - t) / 2.0;
		let vx = left + arm;
		p.rect_filled(px(vx, top - arm, vx + t, top), 0.0, color);
		p.rect_filled(px(vx, top + t, vx + t, top + t + arm), 0.0, color);
	}
}

/// The hand pointer while `resp` is hovered and enabled, for clickable things that are not egui buttons (cards, rows,
/// combo boxes, checkboxes): only egui's Button applies `interact_cursor` itself.
pub fn hand(resp: egui::Response) -> egui::Response {
	if resp.enabled() && resp.hovered() {
		resp.ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
	}
	resp
}

/// A checkbox like the browser's (`.dlg .check`): a box that turns blue with a white check, the text beside it, and the
/// pointing hand over both.
pub fn check(ui: &mut egui::Ui, checked: &mut bool, text: &str) -> egui::Response {
	const BOX: f32 = 14.0;
	let enabled = ui.is_enabled();
	let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(13.0), rgb(0xe0e0e0));
	let size = vec2(BOX + if text.is_empty() { 0.0 } else { 6.0 + galley.size().x }, 22.0f32.max(galley.size().y));
	let (rect, mut resp) = ui.allocate_exact_size(size, egui::Sense::click());
	if resp.clicked() {
		*checked = !*checked;
		resp.mark_changed();
	}
	resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::CheckBox, enabled, *checked, text));
	let resp = if enabled { hand(resp) } else { resp };
	if ui.is_rect_visible(rect) {
		let p = ui.painter();
		let fade = if enabled { 1.0 } else { 0.45 };
		let hot = enabled && (resp.hovered() || resp.has_focus());
		let b = Rect::from_center_size(egui::pos2(rect.left() + BOX / 2.0, rect.center().y), vec2(BOX, BOX));
		if *checked {
			p.rect_filled(b, 3.0, rgb(if hot { 0x4a80cc } else { 0x3a6eb4 }).gamma_multiply(fade));
			let c = b.center();
			let tick = vec![c + vec2(-3.5, 0.2), c + vec2(-1.0, 2.8), c + vec2(3.8, -2.6)];
			p.add(egui::Shape::line(tick, egui::Stroke::new(1.8, Color32::WHITE.gamma_multiply(fade))));
		} else {
			p.rect(b, 3.0, rgb(0x252533), egui::Stroke::new(1.0, rgb(if hot { 0x9a9ab0 } else { 0x6a6a80 }).gamma_multiply(fade)), egui::StrokeKind::Inside);
		}
		if !text.is_empty() {
			let pos = egui::pos2(b.right() + 6.0, rect.center().y - galley.size().y / 2.0);
			p.galley(pos, galley, rgb(0xe0e0e0).gamma_multiply(fade));
		}
	}
	resp
}

/// A field's label (`.dlg .field label`).
pub fn field_label(ui: &mut egui::Ui, text: &str) {
	ui.label(egui::RichText::new(text).size(12.0).color(LABEL));
}

/// Help text under or beside a field (`.dlg .field .help`), wrapped to the room there is.
pub fn help(ui: &mut egui::Ui, text: &str) -> egui::Response {
	ui.add(egui::Label::new(egui::RichText::new(text).size(11.0).color(HELP)).wrap())
}

/// A field (`.dlg .field`): its label, what `add` puts below it, then help if there is any, and the room before the
/// next field.
pub fn field<R>(ui: &mut egui::Ui, label: &str, help_text: Option<&str>, add: impl FnOnce(&mut egui::Ui) -> R) -> R {
	ui.scope(|ui| {
		ui.spacing_mut().item_spacing.y = 4.0;
		field_label(ui, label);
		let r = add(ui);
		if let Some(t) = help_text {
			ui.add_space(-1.0);
			help(ui, t);
		}
		ui.add_space(8.0);
		r
	})
	.inner
}

/// A heading for a group of fields, with a line under it (the configuration editor's `h4`).
pub fn section(ui: &mut egui::Ui, text: &str) {
	ui.add_space(4.0);
	let r = ui.label(egui::RichText::new(text).size(13.0).color(rgb(0xaaaaaa)));
	let y = r.rect.bottom() + 3.0;
	ui.painter().hline(ui.max_rect().x_range(), y, egui::Stroke::new(1.0, rgb(0x333333)));
	ui.add_space(8.0);
}

/// Buttons side by side of which one is chosen (`.segmented`).  True when the choice changed.
pub fn segmented(ui: &mut egui::Ui, chosen: &mut usize, options: &[&str]) -> bool {
	let font = FontId::proportional(13.0);
	let galleys: Vec<_> = options.iter().map(|o| ui.painter().layout_no_wrap(o.to_string(), font.clone(), Color32::WHITE)).collect();
	let w: f32 = galleys.iter().map(|g| g.size().x + 28.0).sum::<f32>() + (options.len() as f32 - 1.0);
	let (rect, _) = ui.allocate_exact_size(vec2(w, 26.0), egui::Sense::hover());
	let mut changed = false;
	let mut x = rect.left();
	let border = rgb(0x444444);
	for (i, g) in galleys.into_iter().enumerate() {
		let seg = Rect::from_min_size(egui::pos2(x, rect.top()), vec2(g.size().x + 28.0, rect.height()));
		let resp = ui.interact(seg, ui.scope_id().with(("segmented", i)), egui::Sense::click());
		resp.widget_info(|| egui::WidgetInfo::selected(egui::Role::RadioButton, ui.is_enabled(), *chosen == i, options[i]));
		let resp = hand(resp);
		if resp.clicked() && *chosen != i {
			*chosen = i;
			changed = true;
		}
		let on = *chosen == i;
		let corner = egui::CornerRadius {
			nw: if i == 0 { 4 } else { 0 },
			sw: if i == 0 { 4 } else { 0 },
			ne: if i + 1 == options.len() { 4 } else { 0 },
			se: if i + 1 == options.len() { 4 } else { 0 },
		};
		let fill = if on { rgb(0x2a5a9a) } else if resp.hovered() { rgb(0x34344a) } else { rgb(0x2a2a3a) };
		ui.painter().rect_filled(seg, corner, fill);
		let color = if on { Color32::WHITE } else { rgb(0xb8b8c8) };
		ui.painter().galley(seg.center() - g.size() / 2.0, g, color);
		x = seg.right();
		if i + 1 < options.len() {
			ui.painter().vline(x + 0.5, rect.y_range(), egui::Stroke::new(1.0, border));
			x += 1.0;
		}
	}
	ui.painter().rect_stroke(rect, 4.0, egui::Stroke::new(1.0, border), egui::StrokeKind::Inside);
	changed
}

/// A combo box with the pointing hand over its button.
pub fn combo<R>(ui: &mut egui::Ui, combo: egui::ComboBox, menu: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<Option<R>> {
	let r = combo.show_ui(ui, menu);
	hand(r.response.clone());
	r
}

/// What a menu item shows before its text: one of the shapes, in a color, or a symbol.
pub enum MenuIcon<'a> {
	Shape(Icon, Color32),
	Glyph(&'a str),
}

/// A menu item like the browser interface's (`.m-item`): the whole row highlights, with the icon in a column of its own.
pub fn menu_item(ui: &mut egui::Ui, enabled: bool, icon: MenuIcon, text: &str) -> egui::Response {
	menu_entry(ui, enabled, icon, text, None, None)
}

/// A menu item with, on its right, a count (`badge`, red like the button's) and a keyboard shortcut (`key`, dim).
pub fn menu_entry(ui: &mut egui::Ui, enabled: bool, icon: MenuIcon, text: &str, badge: Option<String>, key: Option<&str>) -> egui::Response {
	menu_row(ui, enabled, icon, text, badge, key, 30.0)
}

/// One of a menu's choices (a shorter row), with a check beside the chosen one.
pub fn menu_choice(ui: &mut egui::Ui, chosen: bool, text: &str) -> egui::Response {
	let r = menu_row(ui, true, MenuIcon::Glyph(if chosen { "✓" } else { "" }), text, None, None, 24.0);
	r.widget_info(|| egui::WidgetInfo::selected(egui::Role::MenuItemRadio, true, chosen, text));
	r
}

fn menu_row(ui: &mut egui::Ui, enabled: bool, icon: MenuIcon, text: &str, badge: Option<String>, key: Option<&str>, h: f32) -> egui::Response {
	let font = FontId::proportional(13.0);
	let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), rgb(0xe0e0e0));
	let badge = badge.map(|b| ui.painter().layout_no_wrap(b, FontId::proportional(10.0), Color32::WHITE));
	let key = key.map(|k| ui.painter().layout_no_wrap(k.to_string(), FontId::proportional(12.0), rgb(0x7c7c8c)));
	let extra = badge.as_ref().map_or(0.0, |b| b.size().x + 10.0 + 8.0) + key.as_ref().map_or(0.0, |k| k.size().x + 18.0);
	let w = (10.0 + 22.0 + 6.0 + galley.size().x + extra + 14.0).max(ui.available_width()).max(220.0f32.min(ui.available_width()));
	let (rect, resp) = ui.allocate_exact_size(vec2(w, h), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
	resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::MenuItem, enabled, text));
	let resp = if enabled { hand(resp) } else { resp };
	if ui.is_rect_visible(rect) {
		let p = ui.painter();
		if enabled && resp.hovered() {
			p.rect_filled(rect, 0.0, rgb(0x2c2c40));
		}
		let fade = if enabled { 1.0 } else { 0.45 };
		let ico = egui::pos2(rect.left() + 10.0 + 11.0, rect.center().y);
		match icon {
			MenuIcon::Shape(i, c) => paint_icon(p, i, ico, 10.0, c.gamma_multiply(fade)),
			MenuIcon::Glyph(g) => {
				p.text(ico, egui::Align2::CENTER_CENTER, g, font.clone(), rgb(0xb8bcd8).gamma_multiply(fade));
			}
		}
		let x = rect.left() + 38.0;
		let tw = galley.size().x;
		p.galley(egui::pos2(x, rect.center().y - galley.size().y / 2.0), galley, rgb(0xe0e0e0).gamma_multiply(fade));
		if let Some(b) = badge {
			let r = Rect::from_min_size(egui::pos2(x + tw + 8.0, rect.center().y - 7.0), vec2(b.size().x + 10.0, 14.0));
			p.rect_filled(r, 7.0, rgb(0xb03030));
			p.galley(egui::pos2(r.center().x - b.size().x / 2.0, rect.center().y - b.size().y / 2.0), b, Color32::WHITE);
		}
		if let Some(k) = key {
			p.galley(egui::pos2(rect.right() - 14.0 - k.size().x, rect.center().y - k.size().y / 2.0), k, Color32::PLACEHOLDER);
		}
	}
	resp
}

/// `.m-sep`: a line between groups of menu items.
pub fn menu_separator(ui: &mut egui::Ui) {
	let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 9.0), egui::Sense::hover());
	ui.painter().hline(r.x_range(), r.center().y, egui::Stroke::new(1.0, rgb(0x2e2e3e)));
}

/// Makes a menu as wide as its widest item (at least 220 pixels, like `.tb-menu` and `.cfg-menu`, and never wider than
/// the window).  Items fill the menu's width: on the menu's first frame that is all the room there is, so they start at
/// the minimum there and the menu takes the widest one's width; from then on its width is the menu's own.
pub fn menu_width(ui: &mut egui::Ui) {
	let window = (ui.ctx().content_rect().width() - 8.0).max(100.0);
	let avail = ui.available_width();
	ui.set_max_width(if avail > 400.0 { 220.0f32.min(window) } else { avail.min(window) });
}

/// The popup of `menu_button(id, …)`, to open it from elsewhere (`egui::Popup::toggle_id`).
pub fn menu_popup_id(id: egui::Id) -> egui::Id {
	id.with("menu")
}

/// A button that opens a menu below it, right-aligned with it.  The menu stays open while it is clicked in (its items
/// close it with `ui.close()`) and closes on a click elsewhere or Escape.
pub fn menu_button(ui: &mut egui::Ui, id: egui::Id, btn: Btn, contents: impl FnOnce(&mut egui::Ui)) -> egui::Response {
	let popup_id = menu_popup_id(id);
	let open = egui::Popup::is_id_open(ui.ctx(), popup_id);
	// No tooltip: what the button does is plain, and a tooltip would cover the menu's first items.
	let resp = ui.add(btn.open(open));
	egui::Popup::menu(&resp)
		.id(popup_id)
		.align(egui::RectAlign::BOTTOM_END)
		.align_alternatives(&[egui::RectAlign::TOP_END, egui::RectAlign::BOTTOM_START])
		.gap(2.0)
		.close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
		.show(|ui| {
			menu_width(ui);
			ui.spacing_mut().item_spacing.y = 0.0;
			contents(ui);
		});
	resp
}
