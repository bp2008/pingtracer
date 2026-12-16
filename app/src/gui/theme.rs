//! Colors, fonts and widget style: dark, like the browser interface.

use eframe::egui::{self, Color32, FontData, FontDefinitions, FontFamily, FontId, TextStyle};
use std::sync::Arc;

pub const BG: Color32 = Color32::from_rgb(0x0e, 0x0e, 0x14);
pub const BAR_BG: Color32 = Color32::from_rgb(0x16, 0x16, 0x20);
pub const HEADER_BG: Color32 = Color32::from_rgb(0x11, 0x11, 0x18);
pub const BORDER: Color32 = Color32::from_rgb(0x2c, 0x2c, 0x3a);
pub const BUTTON: Color32 = Color32::from_rgb(0x26, 0x26, 0x34);
pub const ACCENT: Color32 = Color32::from_rgb(0x5a, 0x9c, 0xff);
pub const ACCENT_DARK: Color32 = Color32::from_rgb(0x2a, 0x62, 0xb8);
pub const START: Color32 = Color32::from_rgb(0x2e, 0x7d, 0x32);
pub const STOP: Color32 = Color32::from_rgb(0xa0, 0x30, 0x30);
pub const TEXT: Color32 = Color32::from_rgb(0xdc, 0xdc, 0xe4);
pub const DIM: Color32 = Color32::from_gray(150);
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
		fonts.font_data.insert("system-ui".into(), Arc::new(FontData::from_owned(bytes)));
		if let Some(list) = fonts.families.get_mut(&FontFamily::Proportional) {
			list.insert(0, "system-ui".into());
		}
	}
	ctx.set_fonts(fonts);
}

pub fn apply(ctx: &egui::Context) {
	install_fonts(ctx);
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
		v.window_fill = Color32::from_rgb(0x1a, 0x1a, 0x24);
		v.window_stroke = egui::Stroke::new(1.0, BORDER);
		v.extreme_bg_color = Color32::from_rgb(0x0a, 0x0a, 0x10);
		v.override_text_color = None;
		v.widgets.noninteractive.fg_stroke.color = TEXT;
		v.widgets.inactive.weak_bg_fill = BUTTON;
		v.widgets.inactive.bg_fill = BUTTON;
		v.widgets.inactive.fg_stroke.color = TEXT;
		v.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x34, 0x34, 0x48);
		v.widgets.active.weak_bg_fill = Color32::from_rgb(0x40, 0x40, 0x58);
		// Strong text (headings) is drawn in the pressed widget's text color.
		v.widgets.active.fg_stroke.color = Color32::WHITE;
		v.selection.bg_fill = ACCENT_DARK;
		v.hyperlink_color = ACCENT;
		style.spacing.button_padding = egui::vec2(8.0, 3.0);
		style.spacing.interact_size.y = 22.0;
		// Fast, short animations: panels and popups should feel immediate.
		style.animation_time = 0.12;
	});
}
