//! Paints the bars of a graph from its column buffer (a port of the browser interface's BarsBackend.js).
//!
//! The graph reduces the visible data to one record per (row, device column) in a "column buffer" (four u16 per record,
//! one texture row per graph row), kept as a ring indexed by absolute column modulo the view width.  All vertical
//! positions are precomputed integers, relative to the top of the graph row:
//!   R = top of the average bar (the bar fills [R, plotBottom))
//!   G = top of the min..max range shading (fills [G, R))
//!   B = bottom of the partial-loss curtain (fills [plotTop, B))
//!   A = packed state (see STATE_* below)
//!
//! - [`GlBars`] uploads the buffer to an integer texture and lets a fragment shader choose every pixel: repainting the
//!   whole graph costs the CPU almost nothing, and scrolling is just another ring offset.  It runs inside egui's own
//!   OpenGL painting (an egui "paint callback"), so the bars are drawn in the same pass as everything else.
//! - [`paint_cpu`] produces the same pixels into an image, where OpenGL 3 is not available.

use eframe::egui::Color32;
use eframe::glow::{self, HasContext};
use std::collections::HashMap;
use std::sync::Arc;

pub const KIND_EMPTY: u16 = 0;
pub const KIND_DATA: u16 = 1;
pub const KIND_OUTSIDE: u16 = 2;
pub const KIND_LOST: u16 = 3;
pub const STATE_KIND_MASK: u16 = 3;
/// 4 bits: address palette index + 1 (0 = no address).
pub const STATE_STRIP_SHIFT: u16 = 2;
/// The strip drawn dimmed (a multi-address column, odd absolute column).
pub const STATE_DIM: u16 = 64;
/// 2 bits: 0 none, 1 hop address change, 2 destination change.
pub const STATE_MARKER_SHIFT: u16 = 7;
/// 2 bits: 0 good, 1 bad, 2 worse (bar color).
pub const STATE_LEVEL_SHIFT: u16 = 9;

pub const fn rgb(r: u8, g: u8, b: u8) -> Color32 {
	Color32::from_rgb(r, g, b)
}

pub fn mix(a: Color32, b: Color32, f: f32) -> Color32 {
	let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f) as u8;
	Color32::from_rgb(m(a.r(), b.r()), m(a.g(), b.g()), m(a.b(), b.b()))
}

pub mod c {
	use super::rgb;
	use eframe::egui::Color32;
	pub const BG: Color32 = rgb(0, 0, 0);
	pub const BG_BAD: Color32 = rgb(0x23, 0x23, 0x00);
	pub const BG_WORSE: Color32 = rgb(0x28, 0x00, 0x00);
	pub const GOOD: Color32 = rgb(64, 150, 64);
	pub const BAD: Color32 = rgb(150, 150, 0);
	pub const WORSE: Color32 = rgb(240, 230, 0);
	pub const LOST: Color32 = rgb(255, 0, 0);
	pub const LOST_PARTIAL: Color32 = rgb(235, 20, 20);
	pub const PENDING: Color32 = rgb(26, 26, 32);
	pub const COLLAPSED: Color32 = rgb(12, 12, 15);
	pub const OUTSIDE: Color32 = rgb(12, 12, 20);
	/// Diagonal lines over OUTSIDE, so that times when a host was not monitored differ from pings awaiting a reply.
	pub const OUTSIDE_HATCH: Color32 = rgb(30, 30, 46);
	pub const SEPARATOR: Color32 = rgb(48, 48, 58);
	pub const MARKER: Color32 = rgb(0, 200, 255);
	pub const DEST_MARKER: Color32 = rgb(230, 0, 230);
	/// A change of host made by editing the configuration (a solid line, where other markers are dashed).
	pub const HOST_MARKER: Color32 = rgb(255, 140, 255);
}

const RANGE_DIM: f32 = 0.42;
pub const BAR_COLORS: [Color32; 3] = [c::GOOD, c::BAD, c::WORSE];

/// Colors for the address strip; index = order in which the address first appeared at that hop.
pub const ADDRESS_PALETTE: [Color32; 8] =
	[rgb(0, 175, 175), rgb(255, 150, 0), rgb(175, 115, 255), rgb(255, 85, 160), rgb(150, 215, 0), rgb(80, 160, 255), rgb(230, 200, 60), rgb(190, 190, 190)];

fn range_colors() -> [Color32; 3] {
	BAR_COLORS.map(|b| mix(c::BG, b, RANGE_DIM))
}

fn palette_dim() -> [Color32; 8] {
	ADDRESS_PALETTE.map(|p| mix(p, c::BG, 0.6))
}

/// Parameters shared by all rows of a layer.
///
/// `hatch_p` / `hatch_w` are the period and line width of the hatching of columns outside a session; `hatch_off` is the
/// left column's absolute number modulo `hatch_p`, so that the hatching moves with the data.  View columns x < void_l or
/// x > void_r lie before the oldest or after the newest data: they are left transparent, so that the starfield shows.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameParams {
	pub w: i32,
	pub h: i32,
	pub lc_mod: i32,
	pub dash: i32,
	pub void_l: i32,
	pub void_r: i32,
	pub hatch_p: i32,
	pub hatch_w: i32,
	pub hatch_off: i32,
}

/// One row as painted.  `y_worse` / `y_bad`: rows (relative to the row top) where the threshold zones end.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RowParams {
	pub tex_row: i32,
	pub y0: i32,
	pub h: i32,
	pub plot_h: i32,
	pub strip: i32,
	pub collapsed: bool,
	pub y_worse: i32,
	pub y_bad: i32,
	pub pend_x0: i32,
	pub pend_x1: i32,
}

/// A layer's column buffer as handed to the painter: `version` changes with its contents; `ranges` are the texture
/// columns changed since `prev_version` (anything else means: upload all of it).
#[derive(Clone)]
pub struct Columns {
	pub data: Arc<Vec<u16>>,
	pub w: i32,
	pub rows: i32,
	pub version: u64,
	pub prev_version: u64,
	pub ranges: Vec<(i32, i32)>,
}

/// One layer to paint: its columns, params, and where it is on screen: screen column x shows layer column
/// floor((x + 0.5 - tx) / k).  `alpha`: its opacity.
#[derive(Clone)]
pub struct Layer {
	pub id: u64,
	pub cols: Columns,
	pub fp: FrameParams,
	pub rows: Vec<RowParams>,
	pub tx: f32,
	pub k: f32,
	pub alpha: f32,
}

// ------------------------------------------------------------------------------------------------------------ OpenGL

fn gl_color(c: Color32) -> String {
	format!("vec4({:.6}, {:.6}, {:.6}, 1.0)", c.r() as f32 / 255.0, c.g() as f32 / 255.0, c.b() as f32 / 255.0)
}

fn gl_array(name: &str, colors: &[Color32]) -> String {
	let items: Vec<String> = colors.iter().map(|c| gl_color(*c)).collect();
	format!("const vec4 {name}[{n}] = vec4[{n}]({});", items.join(", "), n = colors.len())
}

const VERTEX_SHADER: &str = r#"
uniform vec4 uRect;   // x0, y0, x1, y1 in device pixels of the graph, origin top-left
uniform vec2 uSize;   // the graph's width and height in device pixels
void main()
{
	float x = (gl_VertexID & 1) == 0 ? uRect.x : uRect.z;
	float y = (gl_VertexID >> 1) == 0 ? uRect.y : uRect.w;
	gl_Position = vec4(x / uSize.x * 2.0 - 1.0, 1.0 - y / uSize.y * 2.0, 0.0, 1.0);
}"#;

fn fragment_shader() -> String {
	format!(
		r#"
uniform usampler2D uCols;
uniform int uW, uH, uLcMod, uDash, uVoidL, uVoidR, uHatchP, uHatchW, uHatchOff;
uniform int uTexRow, uY0, uPlotH, uStrip, uCollapsed, uYWorse, uYBad, uPendX0, uPendX1;
uniform ivec2 uOrigin;  // the graph's left edge and top edge (counted from the bottom of the window), in window pixels
uniform float uTx, uK, uAlpha;
out vec4 o;
{palette}
{palette_dim}
{bar}
{range}
vec4 pick()
{{
	int sx = int(gl_FragCoord.x) - uOrigin.x;
	int x = int(floor((float(sx) + 0.5 - uTx) / uK));
	if (x < uVoidL || x > uVoidR || x < 0 || x >= uW) return vec4(0.0);
	int gy = uOrigin.y - 1 - int(gl_FragCoord.y);  // device row from the top of the graph
	int y = gy - uY0;  // relative to the top of this graph row
	if (y >= uPlotH) return {separator};
	if (uCollapsed != 0) return {collapsed};
	int tx = uLcMod + x;
	if (tx >= uW) tx -= uW;
	ivec4 d = ivec4(texelFetch(uCols, ivec2(tx, uTexRow), 0));
	int st = d.a;
	int kind = st & 3;
	if (y < uStrip)
	{{
		int pi = (st >> 2) & 15;
		if (kind == 0 || kind == 2 || pi == 0) return {bg};
		return (st & 64) != 0 ? PALETTE_DIM[(pi - 1) & 7] : PALETTE[(pi - 1) & 7];
	}}
	int marker = (st >> 7) & 3;
	if (marker == 3) return {host_marker};
	if (marker != 0 && ((y - uStrip) / uDash) % 2 == 0) return marker == 1 ? {marker_c} : {dest_marker};
	if (kind == 2) return (x + uHatchOff + gy) % uHatchP < uHatchW ? {hatch} : {outside};
	if (kind == 3) return {lost};
	vec4 zone = y < uYWorse ? {bg_worse} : y < uYBad ? {bg_bad} : {bg};
	if (kind == 0) return (x >= uPendX0 && x <= uPendX1) ? {pending} : zone;
	int level = (st >> 9) & 3;
	if (y < d.b) return {lost_partial};
	if (y >= d.r) return BAR[level];
	if (y >= d.g) return RANGE[level];
	return zone;
}}
void main()
{{
	vec4 c = pick();
	o = vec4(c.rgb * c.a * uAlpha, c.a * uAlpha);
}}"#,
		palette = gl_array("PALETTE", &ADDRESS_PALETTE),
		palette_dim = gl_array("PALETTE_DIM", &palette_dim()),
		bar = gl_array("BAR", &BAR_COLORS),
		range = gl_array("RANGE", &range_colors()),
		separator = gl_color(c::SEPARATOR),
		collapsed = gl_color(c::COLLAPSED),
		bg = gl_color(c::BG),
		marker_c = gl_color(c::MARKER),
		dest_marker = gl_color(c::DEST_MARKER),
		host_marker = gl_color(c::HOST_MARKER),
		hatch = gl_color(c::OUTSIDE_HATCH),
		outside = gl_color(c::OUTSIDE),
		lost = gl_color(c::LOST),
		bg_worse = gl_color(c::BG_WORSE),
		bg_bad = gl_color(c::BG_BAD),
		pending = gl_color(c::PENDING),
		lost_partial = gl_color(c::LOST_PARTIAL),
	)
}

const UNIFORMS: &[&str] = &[
	"uCols", "uW", "uH", "uLcMod", "uDash", "uVoidL", "uVoidR", "uHatchP", "uHatchW", "uHatchOff", "uTexRow", "uY0", "uPlotH", "uStrip", "uCollapsed",
	"uYWorse", "uYBad", "uPendX0", "uPendX1", "uOrigin", "uTx", "uK", "uAlpha", "uRect", "uSize",
];

struct Texture {
	tex: glow::Texture,
	w: i32,
	rows: i32,
	version: u64,
	/// When it was last used; textures of graphs that are gone are deleted.
	used: std::time::Instant,
}

/// The OpenGL program and the column textures of every graph layer.  Lives on the painting thread (inside the paint
/// callbacks), shared through a mutex.
pub struct GlBars {
	program: glow::Program,
	vao: glow::VertexArray,
	uniforms: HashMap<&'static str, glow::UniformLocation>,
	textures: HashMap<u64, Texture>,
}

impl GlBars {
	/// Compiles the program; an error if this OpenGL cannot run it (then the CPU painter is used).
	pub fn new(gl: &glow::Context) -> Result<GlBars, String> {
		let v = gl.version();
		let header = if v.is_embedded {
			if v.major < 3 {
				return Err(format!("OpenGL ES {}.{} (3.0 is needed)", v.major, v.minor));
			}
			"#version 300 es\nprecision highp float;\nprecision highp int;\nprecision highp usampler2D;\n"
		} else if (v.major, v.minor) >= (3, 3) {
			"#version 330 core\n"
		} else if v.major >= 3 {
			"#version 130\n"
		} else {
			return Err(format!("OpenGL {}.{} (3.0 is needed)", v.major, v.minor));
		};
		// SAFETY: plain OpenGL calls on the context egui paints with, on its thread.
		unsafe {
			let program = gl.create_program()?;
			let mut shaders = Vec::new();
			for (kind, src) in [(glow::VERTEX_SHADER, VERTEX_SHADER.to_string()), (glow::FRAGMENT_SHADER, fragment_shader())] {
				let s = gl.create_shader(kind)?;
				gl.shader_source(s, &format!("{header}{src}"));
				gl.compile_shader(s);
				if !gl.get_shader_compile_status(s) {
					let log = gl.get_shader_info_log(s);
					gl.delete_shader(s);
					gl.delete_program(program);
					return Err(format!("shader: {log}"));
				}
				gl.attach_shader(program, s);
				shaders.push(s);
			}
			gl.link_program(program);
			for s in shaders {
				gl.detach_shader(program, s);
				gl.delete_shader(s);
			}
			if !gl.get_program_link_status(program) {
				let log = gl.get_program_info_log(program);
				gl.delete_program(program);
				return Err(format!("program: {log}"));
			}
			let mut uniforms = HashMap::new();
			for name in UNIFORMS {
				if let Some(l) = gl.get_uniform_location(program, name) {
					uniforms.insert(*name, l);
				}
			}
			let vao = gl.create_vertex_array()?;
			Ok(GlBars { program, vao, uniforms, textures: HashMap::new() })
		}
	}

	/// Deletes the textures of layers not painted for a while (their graphs are gone).
	fn collect(&mut self, gl: &glow::Context) {
		self.textures.retain(|_, t| {
			let keep = t.used.elapsed() < std::time::Duration::from_secs(10);
			if !keep {
				// SAFETY: a texture this object created.
				unsafe { gl.delete_texture(t.tex) };
			}
			keep
		});
	}

	fn upload(&mut self, gl: &glow::Context, layer: &Layer) -> Option<glow::Texture> {
		let cols = &layer.cols;
		let (w, rows) = (cols.w, cols.rows);
		if w <= 0 || rows <= 0 || cols.data.len() < (w * rows * 4) as usize {
			return None;
		}
		let now = std::time::Instant::now();
		// SAFETY: OpenGL calls with buffers of the sizes given.
		unsafe {
			let fresh = match self.textures.get(&layer.id) {
				Some(t) if t.w == w && t.rows == rows => false,
				_ => {
					if let Some(old) = self.textures.remove(&layer.id) {
						gl.delete_texture(old.tex);
					}
					let tex = gl.create_texture().ok()?;
					gl.bind_texture(glow::TEXTURE_2D, Some(tex));
					gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::NEAREST as i32);
					gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::NEAREST as i32);
					gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
					gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
					gl.tex_image_2d(glow::TEXTURE_2D, 0, glow::RGBA16UI as i32, w, rows, 0, glow::RGBA_INTEGER, glow::UNSIGNED_SHORT, glow::PixelUnpackData::Slice(None));
					self.textures.insert(layer.id, Texture { tex, w, rows, version: u64::MAX, used: now });
					true
				}
			};
			let t = self.textures.get_mut(&layer.id)?;
			t.used = now;
			gl.bind_texture(glow::TEXTURE_2D, Some(t.tex));
			if t.version != cols.version {
				let bytes: &[u8] = std::slice::from_raw_parts(cols.data.as_ptr() as *const u8, (w * rows * 8) as usize);
				gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 2);
				if !fresh && t.version == cols.prev_version {
					// Only the columns that changed.
					gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, w);
					for &(x0, x1) in &cols.ranges {
						let (x0, x1) = (x0.clamp(0, w), x1.clamp(0, w));
						if x1 <= x0 {
							continue;
						}
						gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, x0);
						gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, x0, 0, x1 - x0, rows, glow::RGBA_INTEGER, glow::UNSIGNED_SHORT, glow::PixelUnpackData::Slice(Some(bytes)));
					}
					gl.pixel_store_i32(glow::UNPACK_SKIP_PIXELS, 0);
					gl.pixel_store_i32(glow::UNPACK_ROW_LENGTH, 0);
				} else {
					gl.tex_sub_image_2d(glow::TEXTURE_2D, 0, 0, 0, w, rows, glow::RGBA_INTEGER, glow::UNSIGNED_SHORT, glow::PixelUnpackData::Slice(Some(bytes)));
				}
				gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 4);
				t.version = cols.version;
			}
			Some(t.tex)
		}
	}

	/// Paints layers (in order) into the graph's viewport, which egui has set to `info`'s.
	pub fn paint(&mut self, gl: &glow::Context, info: &eframe::egui::PaintCallbackInfo, layers: &[Layer]) {
		let vp = info.viewport_in_pixels();
		self.collect(gl);
		// SAFETY: OpenGL calls on egui's context, which restores its own state after the callback.
		unsafe {
			gl.use_program(Some(self.program));
			gl.bind_vertex_array(Some(self.vao));
			gl.enable(glow::BLEND);
			gl.blend_equation(glow::FUNC_ADD);
			gl.blend_func(glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
			gl.active_texture(glow::TEXTURE0);
			for layer in layers {
				let Some(_tex) = self.upload(gl, layer) else { continue };
				let fp = &layer.fp;
				let u = |n: &str| self.uniforms.get(n);
				let i = |n: &str, v: i32| gl.uniform_1_i32(u(n), v);
				i("uCols", 0);
				i("uW", fp.w);
				i("uH", fp.h);
				i("uLcMod", fp.lc_mod);
				i("uDash", fp.dash.max(1));
				i("uVoidL", fp.void_l);
				i("uVoidR", fp.void_r);
				i("uHatchP", fp.hatch_p.max(1));
				i("uHatchW", fp.hatch_w);
				i("uHatchOff", fp.hatch_off);
				gl.uniform_2_i32(u("uOrigin"), vp.left_px, vp.from_bottom_px + vp.height_px);
				gl.uniform_1_f32(u("uTx"), layer.tx);
				gl.uniform_1_f32(u("uK"), layer.k);
				gl.uniform_1_f32(u("uAlpha"), layer.alpha);
				gl.uniform_2_f32(u("uSize"), vp.width_px as f32, vp.height_px as f32);
				for r in &layer.rows {
					if r.h <= 0 {
						continue;
					}
					i("uTexRow", r.tex_row);
					i("uY0", r.y0);
					i("uPlotH", r.plot_h);
					i("uStrip", r.strip);
					i("uCollapsed", r.collapsed as i32);
					i("uYWorse", r.y_worse);
					i("uYBad", r.y_bad);
					i("uPendX0", r.pend_x0);
					i("uPendX1", r.pend_x1);
					gl.uniform_4_f32(u("uRect"), 0.0, r.y0 as f32, vp.width_px as f32, (r.y0 + r.h) as f32);
					gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
				}
			}
			gl.bind_vertex_array(None);
			gl.bind_texture(glow::TEXTURE_2D, None);
			gl.use_program(None);
		}
	}
}

// --------------------------------------------------------------------------------------------------------------- CPU

/// Paints a layer into `px` (the graph's pixels, `fp.w` x `fp.h`, row by row), the same way the shader does.  Pixels left
/// transparent show what is behind (the starfield).
pub fn paint_cpu(layer: &Layer, px: &mut [Color32]) {
	let fp = &layer.fp;
	let (w, h) = (fp.w, fp.h);
	let buf = &layer.cols.data;
	let range = range_colors();
	let pdim = palette_dim();
	for r in &layer.rows {
		for gy in r.y0.max(0)..(r.y0 + r.h).min(h) {
			let y = gy - r.y0;
			let line = (gy * w) as usize;
			for sx in 0..w {
				let x = ((sx as f32 + 0.5 - layer.tx) / layer.k).floor() as i32;
				let c = pick(fp, r, buf, x, y, gy, &range, &pdim);
				let o = &mut px[line + sx as usize];
				if c.a() == 0 {
					continue;
				}
				*o = if layer.alpha >= 1.0 { c } else { mix(*o, c, layer.alpha) };
			}
		}
	}
}

#[allow(clippy::too_many_arguments)]
fn pick(fp: &FrameParams, r: &RowParams, buf: &[u16], x: i32, y: i32, gy: i32, range: &[Color32; 3], pdim: &[Color32; 8]) -> Color32 {
	if x < fp.void_l || x > fp.void_r || x < 0 || x >= fp.w {
		return Color32::TRANSPARENT;
	}
	if y >= r.plot_h {
		return c::SEPARATOR;
	}
	if r.collapsed {
		return c::COLLAPSED;
	}
	let mut tx = fp.lc_mod + x;
	if tx >= fp.w {
		tx -= fp.w;
	}
	let o = ((r.tex_row * fp.w + tx) * 4) as usize;
	let (bar_top, range_top, curtain, st) = (buf[o] as i32, buf[o + 1] as i32, buf[o + 2] as i32, buf[o + 3]);
	let kind = st & STATE_KIND_MASK;
	if y < r.strip {
		let pi = ((st >> STATE_STRIP_SHIFT) & 15) as usize;
		if kind == KIND_EMPTY || kind == KIND_OUTSIDE || pi == 0 {
			return c::BG;
		}
		return if st & STATE_DIM != 0 { pdim[(pi - 1) & 7] } else { ADDRESS_PALETTE[(pi - 1) & 7] };
	}
	let marker = (st >> STATE_MARKER_SHIFT) & 3;
	if marker == 3 {
		return c::HOST_MARKER;
	}
	if marker != 0 && ((y - r.strip) / fp.dash.max(1)) % 2 == 0 {
		return if marker == 1 { c::MARKER } else { c::DEST_MARKER };
	}
	if kind == KIND_OUTSIDE {
		return if (x + fp.hatch_off + gy) % fp.hatch_p.max(1) < fp.hatch_w { c::OUTSIDE_HATCH } else { c::OUTSIDE };
	}
	if kind == KIND_LOST {
		return c::LOST;
	}
	let zone = if y < r.y_worse {
		c::BG_WORSE
	} else if y < r.y_bad {
		c::BG_BAD
	} else {
		c::BG
	};
	if kind == KIND_EMPTY {
		return if x >= r.pend_x0 && x <= r.pend_x1 { c::PENDING } else { zone };
	}
	let level = (((st >> STATE_LEVEL_SHIFT) & 3) as usize).min(2);
	if y < curtain {
		c::LOST_PARTIAL
	} else if y >= bar_top {
		BAR_COLORS[level]
	} else if y >= range_top {
		range[level]
	} else {
		zone
	}
}
