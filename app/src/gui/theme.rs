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

/// The system's interface font as the first choice (Segoe UI on Windows; DejaVu Sans, Noto Sans or Cantarell on
/// Linux), egui's built-in fonts after it, and fonts found on the system for any other character (eframe's
/// `system_fonts` feature).
pub fn install_fonts(ctx: &egui::Context) {
	let mut fonts = FontDefinitions::default();
	let candidates: &[&str] = if cfg!(windows) {
		&["C:\\Windows\\Fonts\\segoeui.ttf"]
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
	if let Some(bytes) = candidates.iter().find_map(|p| std::fs::read(p).ok()) {
		// Segoe UI's ascent makes room for accents above the capitals, so text centered on its line box sits visibly
		// low (in buttons, beside icons and dots): lift it by that much.
		let tweak = egui::FontTweak { y_offset_factor: -CAP_DROP, ..Default::default() };
		fonts.font_data.insert("system-ui".into(), Arc::new(FontData::from_owned(bytes).tweak(tweak)));
		if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
			list.insert(0, "system-ui".into());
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
	/// The Live button while showing the latest data (`.live-btn.on`).
	LiveOn,
	/// The Live button while scrolled back (`.live-btn:not(.on)`).
	LiveOff,
	/// The Live button's flash while scrolled back (`.live-btn.flash`).
	Flash,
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
	dot: Color32,
}

fn look(tone: Tone) -> Look {
	let l = |fill: u32, hover_fill: u32, border: u32, text: u32| Look {
		fill: rgb(fill),
		hover_fill: rgb(hover_fill),
		border: rgb(border),
		text: rgb(text),
		hover_text: rgb(text),
		dot: rgb(text),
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
		Tone::LiveOn => Look { dot: rgb(0xe8f3ff), ..l(0x2a2a38, 0x383850, 0x4a7cc4, 0xcfe4ff) },
		Tone::LiveOff => Look { dot: rgb(0xffc36b), ..l(0x2a2a38, 0x383850, 0xa86410, 0xffd9a0) },
		Tone::Flash => Look { dot: Color32::WHITE, ..l(0xd07a10, 0xd07a10, 0xffc36b, 0xffffff) },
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
	/// The Live button's dot.
	Dot,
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
}

impl Btn {
	pub fn new(text: impl Into<String>) -> Btn {
		Btn { text: text.into(), icon: None, tone: Tone::Tool, size: 13.0, height: None, pad: 8.0, min_width: 0.0, badge: None, name: None }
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
			Some(Icon::Dot) => 8.0,
			Some(_) => (self.size * 0.72).round(),
		};
		let gap = if self.icon.is_some() && galley.is_some() { if self.icon == Some(Icon::Dot) { 6.0 } else { 5.0 } } else { 0.0 };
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
		let mut fill = if hovered { look.hover_fill } else { look.fill };
		if pressed && fill.a() > 0 {
			fill = fill.gamma_multiply(1.15);
		}
		let text_color = if hovered { look.hover_text } else { look.text };
		p.rect(rect, 3.0, fill, egui::Stroke::new(1.0, look.border), egui::StrokeKind::Inside);
		let mut x = rect.center().x - content_w / 2.0;
		let cy = rect.center().y;
		if let Some(icon) = self.icon {
			let c = egui::pos2(x + icon_w / 2.0, cy);
			paint_icon(p, icon, c, icon_w, if icon == Icon::Dot { look.dot } else { text_color });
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
		Icon::Plus => {
			let r = s * 0.8;
			p.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], Stroke::new(1.3, color));
			p.line_segment([pos2(c.x, c.y - r), pos2(c.x, c.y + r)], Stroke::new(1.3, color));
		}
		Icon::Minus => {
			let r = s * 0.8;
			p.line_segment([pos2(c.x - r, c.y), pos2(c.x + r, c.y)], Stroke::new(1.3, color));
		}
		Icon::Cross => {
			let r = s * 0.62;
			p.line_segment([pos2(c.x - r, c.y - r), pos2(c.x + r, c.y + r)], Stroke::new(1.3, color));
			p.line_segment([pos2(c.x - r, c.y + r), pos2(c.x + r, c.y - r)], Stroke::new(1.3, color));
		}
		Icon::Dot => {
			if color == rgb(0xe8f3ff) {
				// `.live-btn.on .live-dot`'s glow.
				p.circle_filled(c, 5.5, Color32::from_rgba_unmultiplied(0x9c, 0xca, 0xff, 50));
			}
			p.circle_filled(c, 4.0, color);
		}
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
	let font = FontId::proportional(13.0);
	let galley = ui.painter().layout_no_wrap(text.to_string(), font.clone(), rgb(0xe0e0e0));
	let w = (10.0 + 22.0 + 6.0 + galley.size().x + 14.0).max(ui.available_width()).max(210.0);
	let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), if enabled { egui::Sense::click() } else { egui::Sense::hover() });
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
		p.galley(egui::pos2(rect.left() + 38.0, rect.center().y - galley.size().y / 2.0), galley, rgb(0xe0e0e0).gamma_multiply(fade));
	}
	resp
}
