/**
 * Renders the ping graphs onto canvases.
 *
 * Performance model
 * -----------------
 * - Every canvas's backing store is sized in exact device pixels and the canvases are snapped to the device pixel grid,
 *   so the browser composites them 1:1 without any resampling.  (Resampling a canvas whose size or position is not
 *   pixel-aligned was the main cost of the previous renderer.)
 * - One device pixel column == one time column.  Columns are aligned to absolute time (column c covers
 *   [c * msPerCol, (c + 1) * msPerCol)), so scrolling is always a whole number of pixels.
 * - The visible data is reduced to one small record per (row, column) in a column buffer, a ring indexed by absolute
 *   column modulo the view width.  Only "dirty" columns are recomputed: newly exposed columns and columns whose data
 *   changed.  Scrolling and changes of vertical scale need no recomputation at all.
 * - The bars are painted from the column buffer by a backend (see BarsBackend.js): normally a WebGL2 fragment shader,
 *   which repaints the whole graph for a negligible CPU cost, with a Canvas 2D rasterizer as fallback.
 * - Labels and statistics live on an overlay canvas that is redrawn only when their text changes, and the hover
 *   crosshair on a canvas of its own, so neither panning nor pointer movement redraws text needlessly.
 * - Nothing here touches Vue reactivity.
 */
import dataStore, { CHUNK_COLS, ADDR_NONE, FLAG_MULTI_ADDR, HOST_CONFIGURED, everTraced, hostAt, nameAt, occupantAt, slotCount } from './DataStore';
import {
	GlBars, CpuBars, C, cssOf, ADDRESS_PALETTE,
	KIND_DATA, KIND_OUTSIDE, KIND_EMPTY, KIND_LOST, STATE_STRIP_SHIFT, STATE_DIM, STATE_MARKER_SHIFT, STATE_LEVEL_SHIFT,
} from './BarsBackend';

export { ADDRESS_PALETTE };
export const ADDRESS_PALETTE_CSS = ADDRESS_PALETTE.map(cssOf);

const LAMP_LOST = cssOf(C.lost);

/**
 * How a lamp shows a hop's recent health (see SessionData.recentHealth): `lost`, the fraction of recent pings lost,
 * hangs from the top in red; below it `color`, the latency color of recent replies, or gray while replies are overdue
 * or there are none yet.
 */
export function healthLamp(health, bad, worse)
{
	if (!health || (health.n === 0 && health.replies === 0)) return { color: '#24242e', lost: 0 };
	return {
		color: health.overdue || health.avg == null ? '#4a4a58' : cssOf(health.avg >= worse ? C.worse : health.avg >= bad ? C.bad : C.good),
		lost: health.lost > 0 ? health.lost / health.n : 0,
	};
}

/** The lamp (see healthLamp) of a session's destination, or of its farthest hop while the destination is unknown. */
export function sessionLamp(sessionId, cfg, now)
{
	const s = dataStore.sessions.get(sessionId);
	if (!s) return null;
	let ttl = 1;
	if (s.meta.mode === 'trace')
	{
		ttl = s.meta.destTtl || 0;
		if (ttl === 0) for (const t of s.recent.keys()) ttl = Math.max(ttl, t);
	}
	const c = sanitizeConfig(cfg || {});
	return healthLamp(s.recentHealth(ttl, now), c.badThreshold ?? 100, c.worseThreshold ?? 200);
}

/** Milliseconds per device-pixel column for each zoom step. */
export const ZOOM_LEVELS = [
	10, 20, 50, 100, 200, 250, 500, 1000, 2000, 5000, 10000, 15000, 30000, 60000,
	120000, 300000, 600000, 900000, 1800000, 3600000, 7200000, 14400000,
];

const SCALING_CLASSIC = 0, SCALING_ZOOM = 1, SCALING_ZOOM_UNLIMITED = 2, SCALING_FIXED = 3;

const AXIS_FMT = {
	day: new Intl.DateTimeFormat([], { month: 'short', day: 'numeric' }),
	weekday: new Intl.DateTimeFormat([], { weekday: 'short', month: 'short', day: 'numeric' }),
	minute: new Intl.DateTimeFormat([], { hour: 'numeric', minute: '2-digit' }),
	second: new Intl.DateTimeFormat([], { hour: 'numeric', minute: '2-digit', second: '2-digit' }),
};

/** While the view merely follows the clock, row statistics (labels, vertical scale) are refreshed at most this often. */
const STATS_INTERVAL_MS = 250;
/** Duration of the animation that shows a zoom step (a mouse-wheel notch or a zoom button). */
const ZOOM_ANIM_MS = 200;
/**
 * Duration of the animation from one row layout to the next (row heights and positions, vertical scales, hops appearing
 * or disappearing).  The same as a zoom step, whose layout change it usually accompanies.
 */
const LAYOUT_ANIM_MS = 200;
/**
 * Duration of a slide of the view to a new position (going live, Home, the end of a stopped run), for a slide of one
 * screen width or more; shorter slides are a little quicker.
 */
const SLIDE_MS = 260;
/** Slides longer than this many screen widths jump instead: the view on the way would show mostly data not yet loaded. */
const SLIDE_MAX_SCREENS = 3;
/** In a zoom animation, the finer image on top fades out over this last part of the animation. */
const ZOOM_FADE_FROM = 0.6;
const FONT_MAIN = '12px "Segoe UI", system-ui, sans-serif';
const FONT_SMALL = '10.5px "Segoe UI", system-ui, sans-serif';
/**
 * CSS pixels of a row (below its address strip) that its label needs at full size (FONT_MAIN): the text without the
 * padding of its background, which is allowed to spill over when the label shrinks (see _drawOverlay).
 */
const LABEL_ROOM = 15;
/** CSS pixels a collapsed row needs to show its label at full size (FONT_SMALL). */
const COLLAPSED_LABEL_ROOM = 13;
/** Text that would be smaller than this many device pixels is left out: it could not be read. */
const MIN_TEXT_DEV_PX = 5;
/** The line between the rows of two traced routes shown together. */
const SESSION_BOUNDARY_COLOR = '#5d6f96';

/** The label font at a scale `s` (at most 1) of its full size. */
function labelFont(s, small)
{
	if (s >= 1) return small ? FONT_SMALL : FONT_MAIN;
	return `${+((small ? 10.5 : 12) * s).toFixed(3)}px "Segoe UI", system-ui, sans-serif`;
}

/**
 * The starfield shown where the view extends before the oldest or after the newest data.  Generated from a fixed seed,
 * so that it is the same every time and for everyone, in a tile of CSS pixels that repeats beyond its size.
 */
const STAR_SEED = 0x5EED5EED;
const STAR_TILE = 1024;
const STARS = (() =>
{
	let a = STAR_SEED;
	// mulberry32
	const rnd = () =>
	{
		a = (a + 0x6D2B79F5) | 0;
		let t = Math.imul(a ^ (a >>> 15), 1 | a);
		t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
		return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
	};
	const stars = [];
	for (let i = 0; i < 700; i++)
	{
		const x = rnd() * STAR_TILE, y = rnd() * STAR_TILE, m = rnd(), hue = rnd(), k = rnd();
		const size = m > 0.97 ? 2 : m > 0.82 ? 1 : 0;
		const alpha = size === 2 ? 0.8 + k * 0.2 : size === 1 ? 0.45 + k * 0.3 : 0.18 + k * 0.32;
		const rgbStr = hue < 0.6 ? '235,240,255' : hue < 0.9 ? '170,200,255' : '255,225,190';
		stars.push({ x, y, size, color: `rgba(${rgbStr},${alpha.toFixed(2)})`, glow: `rgba(${rgbStr},${(alpha * 0.35).toFixed(2)})` });
	}
	return stars;
})();

const textWidths = new Map();

/**
 * Sets a context's font, remembering it in `ctx.fontName`: reading `ctx.font` back is slow (the browser serializes it).
 * Resizing a canvas resets its context state, so the renderer clears `fontName` then.
 */
function setFont(ctx, font)
{
	if (ctx.fontName !== font)
	{
		ctx.font = font;
		ctx.fontName = font;
	}
}

/** Width of `text` in the font last set with setFont.  Cached: the same labels and figures are measured again and again. */
function textWidth(ctx, text)
{
	const key = ctx.fontName + '\u0000' + text;
	let w = textWidths.get(key);
	if (w === undefined)
	{
		if (textWidths.size >= 4096) textWidths.clear();
		w = ctx.measureText(text).width;
		textWidths.set(key, w);
	}
	return w;
}

/** Increments a diagnostic counter in renderer.perf. */
function perfCount(r, name) { r.perf[name] = (r.perf[name] || 0) + 1; }

/** True if msPerCol is usable as a zoom level (any whole number of milliseconds within the zoom range). */
export function isValidZoom(ms)
{
	return Number.isInteger(ms) && ms >= ZOOM_LEVELS[0] && ms <= ZOOM_LEVELS[ZOOM_LEVELS.length - 1];
}

/** The smallest tidy zoom level (two significant digits) of at least `want` ms per column. */
function fitZoom(want)
{
	if (!(want > ZOOM_LEVELS[0])) return ZOOM_LEVELS[0];
	const p = Math.pow(10, Math.floor(Math.log10(want)) - 1);
	return Math.min(ZOOM_LEVELS[ZOOM_LEVELS.length - 1], Math.max(ZOOM_LEVELS[0], Math.ceil(want / p - 1e-9) * p));
}

const NICE_STEPS = [1, 1.5, 2, 2.5, 3, 4, 5, 6, 8, 10];
function niceCeil(v)
{
	if (!(v > 0)) return 1;
	const p = Math.pow(10, Math.floor(Math.log10(v)));
	for (const s of NICE_STEPS) if (s * p >= v - 1e-9) return s * p;
	return 10 * p;
}
function niceFloor(v)
{
	if (!(v > 0)) return 0;
	const p = Math.pow(10, Math.floor(Math.log10(v)));
	for (let i = NICE_STEPS.length - 1; i >= 0; i--) if (NICE_STEPS[i] * p <= v + 1e-9) return NICE_STEPS[i] * p;
	return 0;
}

const AXIS_INTERVALS = [
	1000, 2000, 5000, 10000, 15000, 30000, 60000, 120000, 300000, 600000, 900000, 1800000,
	3600000, 7200000, 10800000, 21600000, 43200000, 86400000, 2 * 86400000, 7 * 86400000, 14 * 86400000, 28 * 86400000,
];

/**
 * Browsers keep only about 16 WebGL contexts per page and silently discard the oldest beyond that.  Each graph uses one
 * or two (see _layer2), so graphs beyond this budget draw their bars with the Canvas 2D backend instead.
 */
const MAX_GL_CONTEXTS = 12;
let glContexts = 0;

export class GraphRenderer
{
	/**
	 * @param {HTMLElement} root Container element. Its size determines the graph size.
	 * @param {object} opts { channel: string, getConfig(): object, serverNow(): number, onViewChanged(): void }
	 *   channel: the sessions to draw (see DataStore.getSessions); fixed for the renderer's life.
	 */
	constructor(root, opts)
	{
		this.root = root;
		this.opts = opts;
		this.channel = opts.channel || '';
		this.layer = document.createElement('div');
		this.layer.style.cssText = 'position:absolute;left:0;top:0;';
		root.appendChild(this.layer);
		this.stars = this._canvas();
		this.ctxStars = this.stars.getContext('2d', { alpha: false });
		this.bars = this._canvas();
		this.overlay = this._canvas();
		this.hoverCanvas = this._canvas();
		this.axis = this._canvas();
		this.backend = this._createBackend(opts.backend);
		this.ctxOverlay = this.overlay.getContext('2d');
		this.ctxHover = this.hoverCanvas.getContext('2d');
		this.ctxAxis = this.axis.getContext('2d', { alpha: false });

		this.dpr = 1;
		this.W = 0;
		this.H = 0;
		this.axisH = 0;
		this.msPerCol = 500;
		this.live = true;
		/** The zoom step being animated (see setZoom), or null. */
		this.zoomAnim = null;
		/** Duration of zoom animations; a property so that it can be slowed down from the console to inspect them. */
		this.zoomAnimMs = ZOOM_ANIM_MS;
		/** Duration of row layout animations (0 = change at once); see _setLayoutTarget. */
		this.layoutAnimMs = LAYOUT_ANIM_MS;
		/** The slide of the view being animated (see _slideTo), or null. */
		this.slide = null;
		/** Duration of slides (0 = jump at once). */
		this.slideMs = SLIDE_MS;
		/** The second bar layer that shows another zoom level during a zoom animation (see _applyZoomAnim), created when first needed. */
		this.layer2 = null;
		/** The time (ms) of the focus marker, which zooming keeps in place while the view is paused; null when there is none. */
		this.focusMs = null;
		/** Whether every column in view was loaded at the last frame. */
		this.viewLoaded = true;
		/** Whether rows are separated by a line of device pixels (not when they are very thin: see _computeRows). */
		this.separators = true;
		/** Row key → the statistics text of a row whose label is drawn smaller than usual or left out (see _drawOverlay). */
		this.shrunkStats = new Map();
		/** The sessions whose columns in view were all loaded at the last frame. */
		this.loadedSessions = new Set();
		/** Whether a displayed session was monitoring at the last metadata change (see _onData). */
		this.wasRunning = dataStore.getSessions(this.channel).some(s => s.meta.running);
		this.rightCol = 0;

		/**
		 * The rows as displayed this frame: their positions and scales are on the way from the previous layout to
		 * targetRows while a layout animation runs (see _layoutFrame).  Each inherits its data (session, ttl, statistics,
		 * label) from a target row.  Everything that draws or hit-tests uses these.
		 */
		this.rows = [];
		/** The rows and layout for the current view, as last computed from the data (see _computeRows). */
		this.targetRows = [];
		/** Row layout animation state (see _setLayoutTarget). */
		this.layout = { from: new Map(), to: new Map(), order: [], src: new Map(), start: 0, active: false, built: false, sig: '' };
		this.needFull = true;
		this.dirtyX0 = Infinity;
		this.dirtyX1 = -Infinity;
		this.drawnRightCol = null;
		this.drawnMsPerCol = null;
		this.statsDirty = true;
		this.statsStale = false;
		this.lastStatsTime = 0;
		this.overlayDirty = true;
		this.overlayStatsStale = false;
		this.lastOverlayDraw = 0;
		this.axisDirty = true;
		this.lastAxisRightCol = null;
		this.axisLabels = new Map();
		this.hover = null;
		/** The session whose rows are highlighted (see setHighlight), or null. */
		this.highlightSid = null;
		this.colBuf = null;
		this.colBufRows = 0;
		this.drawnPendKey = '';
		this.metaVersionSeen = -1;
		this.configKey = '';
		this.emptyMessage = '';

		this.resetPerf();
		this.unsubscribe = dataStore.subscribe((ch) => this._onData(ch));
		this.resizeObserver = new ResizeObserver((entries) => this._onResize(entries[0]));
		try { this.resizeObserver.observe(root, { box: 'device-pixel-content-box' }); }
		catch { this.resizeObserver.observe(root); }
		this._onResize(null);
		// Creating the second bar layer's WebGL context takes some milliseconds: do it before the first zoom needs it.
		const idle = window.requestIdleCallback || ((cb) => setTimeout(cb, 500));
		idle(() => { if (this.layer && this.layer.isConnected && this.W > 1) this._layer2(); });
	}

	destroy()
	{
		this.unsubscribe();
		dataStore.forgetViewer(this);
		this._releaseBackend(this.backend);
		if (this.layer2) this._releaseBackend(this.layer2.backend);
		this.resizeObserver.disconnect();
		if (this.dprQuery) this.dprQuery.removeEventListener('change', this.onDprChange);
		this.layer.remove();
	}

	_canvas()
	{
		const c = document.createElement('canvas');
		c.style.cssText = 'position:absolute;left:0;display:block;image-rendering:pixelated;transform-origin:0 0;';
		// A 2D context restored after a GPU reset has lost its state and contents.
		c.addEventListener('contextrestored', () =>
		{
			for (const ctx of [this.ctxOverlay, this.ctxHover, this.ctxAxis]) if (ctx) ctx.fontName = null;
			this.labelKey = null;
			this.hoverDirty = true;
			if (this.ctxStars) this._drawStars();
			this.invalidateAll();
		});
		this.layer.appendChild(c);
		return c;
	}

	/** Picks the bar backend: WebGL2 unless 'cpu' is requested (or ?renderer=cpu is in the URL) or WebGL2 fails. */
	_createBackend(preference)
	{
		let pref = preference;
		try { pref = pref || new URLSearchParams(location.search).get('renderer'); } catch { /* ignore */ }
		if (pref !== 'cpu' && glContexts < MAX_GL_CONTEXTS)
		{
			const gl = GlBars.create(this.bars, () => this.invalidateAll());
			if (gl)
			{
				glContexts++;
				return gl;
			}
		}
		return new CpuBars(this.bars);
	}

	/** Gives back a bar backend's WebGL context at once (the browser would otherwise keep it until garbage collection). */
	_releaseBackend(backend)
	{
		if (!backend || !backend.isGl) return;
		glContexts--;
		try { backend.gl.getExtension('WEBGL_lose_context')?.loseContext(); } catch { /* ignore */ }
	}

	/** Name of the active bar backend ('webgl2' or 'canvas2d'). */
	get backendName() { return this.backend.isGl ? 'webgl2' : 'canvas2d'; }

	// ------------------------------------------------------------------ layout

	_onResize(entry)
	{
		const dpr = window.devicePixelRatio || 1;
		const rect = this.root.getBoundingClientRect();
		let W = Math.round(rect.width * dpr), totalH = Math.round(rect.height * dpr);
		const dev = entry && entry.devicePixelContentBoxSize && entry.devicePixelContentBoxSize[0];
		// The exact device size from the observer, unless it was measured at a different pixel ratio than the current one
		// (zooming the page or moving the window to another monitor); then the estimate stands until the next observation.
		if (dev && Math.abs(dev.inlineSize - W) <= 1 && Math.abs(dev.blockSize - totalH) <= 1)
		{
			W = dev.inlineSize;
			totalH = dev.blockSize;
		}
		this.setDeviceSize(W, totalH, dpr);
		this._watchPixelRatio(dpr);
	}

	/** Re-measures when the device pixel ratio changes; a resize observer does not reliably report that on its own. */
	_watchPixelRatio(dpr)
	{
		if (this.watchedDpr === dpr || typeof window.matchMedia !== 'function') return;
		if (this.dprQuery) this.dprQuery.removeEventListener('change', this.onDprChange);
		this.watchedDpr = dpr;
		this.onDprChange = this.onDprChange || (() => this._onResize(null));
		this.dprQuery = window.matchMedia(`(resolution: ${dpr}dppx)`);
		this.dprQuery.addEventListener('change', this.onDprChange);
	}

	/** Sizes the canvases to exactly W x totalH device pixels (graph plus time axis). */
	setDeviceSize(W, totalH, dpr)
	{
		const axisH = Math.round(22 * dpr);
		const H = Math.max(1, totalH - axisH);
		W = Math.max(1, W);
		const dprChanged = dpr !== this.dpr;
		this.dpr = dpr;
		if (W !== this.W || H !== this.H || axisH !== this.axisH || dprChanged)
		{
			this.W = W;
			this.H = H;
			this.axisH = axisH;
			this.labelKey = null; // resizing clears the canvases and resets their contexts
			for (const ctx of [this.ctxOverlay, this.ctxHover, this.ctxAxis]) ctx.fontName = null;
			for (const c of [this.stars, this.bars, this.overlay, this.hoverCanvas])
			{
				c.width = W;
				c.height = H;
				c.style.width = (W / dpr) + 'px';
				c.style.height = (H / dpr) + 'px';
				c.style.top = '0px';
			}
			this.axis.width = W;
			this.axis.height = axisH;
			this.axis.style.width = (W / dpr) + 'px';
			this.axis.style.height = (axisH / dpr) + 'px';
			this.axis.style.top = (H / dpr) + 'px';
			if (!this.backend.supportsWidth(W))
			{
				// Wider than the GPU's maximum texture size: switch to the Canvas 2D backend on a fresh canvas.
				const old = this.bars;
				this.bars = document.createElement('canvas');
				this.bars.style.cssText = old.style.cssText;
				this.bars.width = W;
				this.bars.height = H;
				old.replaceWith(this.bars);
				this.backend = new CpuBars(this.bars);
			}
			this._endZoomAnim();
			this._drawStars();
			this.backend.resize(W, H);
			this.colBuf = null;
			// A new size is shown at once: rows following the window edge with a delay would look like lag.
			this.layoutJump = true;
			this.invalidateAll();
		}
		// No sub-pixel correction of the canvases' position is needed: the browser already snaps a canvas to device
		// pixels. Adding one moved them by up to half a pixel, and at exactly half a pixel (common at 125% scaling) the
		// GPU sampled the wrong row on one side of the quad's diagonal.
	}

	/** Paints the starfield canvas (see STARS). */
	_drawStars()
	{
		const c = this.stars, ctx = this.ctxStars, dpr = this.dpr;
		ctx.fillStyle = '#000';
		ctx.fillRect(0, 0, c.width, c.height);
		const wCss = c.width / dpr, hCss = c.height / dpr;
		const px = Math.max(1, Math.round(dpr));
		for (let ty = 0; ty < hCss; ty += STAR_TILE)
		{
			for (let tx = 0; tx < wCss; tx += STAR_TILE)
			{
				for (const st of STARS)
				{
					const x = Math.round((tx + st.x) * dpr), y = Math.round((ty + st.y) * dpr);
					if (x >= c.width || y >= c.height) continue;
					const size = st.size === 0 ? 1 : st.size === 1 ? px : 2 * px;
					if (st.size === 2)
					{
						// A faint cross around the brightest stars.
						ctx.fillStyle = st.glow;
						ctx.fillRect(x - px, y, size + 2 * px, size);
						ctx.fillRect(x, y - px, size, size + 2 * px);
					}
					ctx.fillStyle = st.color;
					ctx.fillRect(x, y, size, size);
				}
			}
		}
	}

	invalidateAll()
	{
		this.needFull = true;
		this.statsDirty = true;
		this.overlayDirty = true;
		this.axisDirty = true;
	}

	// ------------------------------------------------------------------ view control

	get nowCol() { return Math.floor(this.opts.serverNow() / this.msPerCol); }

	/** The rightmost visible column. */
	currentRightCol() { return this.live ? this.nowCol : this.rightCol; }

	visibleRange()
	{
		const rc = this.currentRightCol();
		const lc = rc - this.W + 1;
		return { startMs: lc * this.msPerCol, endMs: (rc + 1) * this.msPerCol, msPerCol: this.msPerCol, live: this.live };
	}

	/** 'live' while following a running session, 'behind' while monitoring with the view scrolled back, otherwise null. */
	liveState()
	{
		if (!dataStore.getSessions(this.channel).some(s => s.meta.running)) return null;
		return this.live || this.slide?.live ? 'live' : 'behind';
	}

	/**
	 * Goes to the newest data: the live edge while monitoring, otherwise the end of the displayed sessions, sliding there
	 * when it is near (see _slideTo).  Clears the focus marker: following the clock and holding a point in view are
	 * mutually exclusive.
	 *
	 * Live view starts and ends only on request (this, a click, or panning); zooming never changes it.
	 */
	setLive()
	{
		this.focusMs = null;
		if (this._allStopped())
		{
			this._setRightCol(this._endCol(), true);
			return;
		}
		if (this.live || this.slide?.live) return;
		this._slideTo(this.nowCol, true);
	}

	/**
	 * Moves the view to a right edge column, sliding there quickly so that the eye can follow where it went (a jump would
	 * lose track of what is on screen).  With `live`, the slide ends at the present and then follows the clock.  Far
	 * moves jump at once, as do moves during a zoom animation.  Any other view change ends the slide (see _endSlide).
	 */
	_slideTo(rc, live = false)
	{
		const from = this.currentRightCol();
		this.slide = null;
		const dist = Math.abs(rc - from);
		if (dist === 0 || this.slideMs <= 0 || this.zoomAnim || dist > this.W * SLIDE_MAX_SCREENS)
		{
			this.live = live;
			if (!live) this.rightCol = rc;
			this._viewChanged();
			return;
		}
		this.live = false;
		this.rightCol = from;
		const dur = this.slideMs * (0.6 + 0.4 * Math.min(1, dist / this.W));
		this.slide = { from, to: rc, live, start: performance.now(), dur };
		this._viewChanged();
	}

	/** Moves a slide on (called at the start of each frame). */
	_stepSlide()
	{
		const s = this.slide;
		if (!s) return;
		const to = s.live ? this.nowCol : s.to;
		const p = Math.min(1, (performance.now() - s.start) / s.dur);
		if (p >= 1)
		{
			this._endSlide(true);
			return;
		}
		const e = 1 - Math.pow(1 - p, 3); // ease out: quick start, gentle arrival
		const rc = Math.round(s.from + (to - s.from) * e);
		if (rc !== this.rightCol)
		{
			this.rightCol = rc;
			this._viewChanged();
		}
	}

	/** Ends a slide: at its destination (`finish`), or where it has got to (when something else moves the view). */
	_endSlide(finish)
	{
		const s = this.slide;
		if (!s) return;
		this.slide = null;
		if (!finish) return;
		if (s.live) this.live = true;
		else this.rightCol = s.to;
		this._viewChanged();
	}

	/** Stops following the clock, keeping the view where it is. */
	pause()
	{
		this._endSlide(false);
		if (!this.live) return;
		this.rightCol = this.nowCol;
		this.live = false;
		this._viewChanged();
	}

	/** Places the focus marker at a time (pausing a live view, so that the time stays on screen); null removes it. */
	setFocus(ms)
	{
		if (ms != null) this.pause();
		this.focusMs = ms;
	}

	/** The time at a CSS-pixel x position: the middle of the column drawn there. */
	timeAtX(cssX)
	{
		const v = this.shownView();
		const col = Math.floor(v.t0 / v.ms + cssX * this.dpr);
		return (col + 0.5) * v.ms;
	}

	/** The CSS-pixel x position of the left edge of the column containing time `ms`, in the view on screen. */
	xOfTime(ms)
	{
		const v = this.shownView();
		if (this.zoomAnim) return (ms - v.t0) / v.ms / this.dpr;
		return Math.floor((ms - v.t0) / v.ms) / this.dpr;
	}

	/** The view on screen: its left edge in ms (`t0`) and ms per device column (`ms`), in between zoom levels while animating. */
	shownView()
	{
		if (this.zoomAnim) return this.zoomAnim.shown;
		return { t0: (this.currentRightCol() - this.W + 1) * this.msPerCol, ms: this.msPerCol };
	}

	/** True while monitoring with the view paused at (or within a couple of columns of) the newest data. */
	atNewest()
	{
		return !this.live && !this._allStopped() && this.liveState() != null && this.rightCol >= this.nowCol - 2;
	}

	/** True when sessions are displayed and none of them is still monitoring (a stopped run or a saved session). */
	_allStopped()
	{
		const sessions = dataStore.getSessions(this.channel);
		return sessions.length > 0 && !sessions.some(s => s.meta.running);
	}

	/** The right edge that shows the end of the data with a small margin. */
	_endCol() { return Math.floor(this._latestEnd() / this.msPerCol) + Math.floor(this.W * 0.02); }

	/**
	 * Pans by a number of device pixels (positive = towards older data).  Panning back from a live view pauses it; panning
	 * forward stops at the newest data and does not resume following the clock (see setLive).  Returns how many device
	 * pixels of a forward pan were left over at the newest data while monitoring: the caller may treat pulling on past it
	 * as a request to go live.
	 */
	panBy(dxDevice)
	{
		const d = Math.round(dxDevice);
		if (d === 0 || (this.live && d < 0)) return 0;
		this._endSlide(false);
		const cur = this.currentRightCol();
		let rc = cur - d;
		const { min, max } = this._panLimits();
		let over = 0;
		// A view beyond a limit (left there by a zoom) is never pulled back by a pan in the other direction.
		if (d < 0 && rc > Math.max(cur, max))
		{
			over = rc - Math.max(cur, max);
			rc = Math.max(cur, max);
		}
		if (d > 0) rc = Math.max(rc, Math.min(cur, min));
		const wasLive = this.live;
		this.live = false;
		if (wasLive || rc !== this.rightCol)
		{
			this.rightCol = rc;
			this._viewChanged();
		}
		return this._allStopped() ? 0 : over;
	}

	/**
	 * Keeps a paused view that is at (or past) the newest data there as time goes on, while a pull towards live view is
	 * held (see GraphView.showPull): otherwise new data would come in ahead of the pull and a further pull would pan.
	 */
	holdAtNewest()
	{
		if (this.live || this.slide || this._allStopped() || this.liveState() == null) return;
		const now = this.nowCol;
		if (this.rightCol < now)
		{
			this.rightCol = now;
			this._viewChanged();
		}
	}

	/**
	 * The range of right edge columns that panning may reach: from keeping a quarter of the view on the oldest data (or,
	 * when all the data is narrower than that, its end in view) to the newest data (now while monitoring, otherwise the
	 * end of the data with a small margin).
	 */
	_panLimits()
	{
		const max = this._allStopped() ? this._endCol() : this.nowCol;
		let min = -Infinity;
		const minMs = this._earliestStart();
		if (minMs != null)
		{
			min = Math.floor(minMs / this.msPerCol) + Math.floor(this.W * 0.75);
			const endMs = this._latestEnd();
			if (endMs != null) min = Math.min(min, Math.floor(endMs / this.msPerCol) + Math.floor(this.W * 0.02));
		}
		return { min: Math.min(min, max), max };
	}

	/**
	 * Moves the right edge of the view to a column, within the pan limits; with `slide`, quickly slides there (see
	 * _slideTo).  The view is paused there.
	 */
	_setRightCol(rc, slide = false)
	{
		const { min, max } = this._panLimits();
		rc = Math.max(min, Math.min(max, rc));
		if (slide)
		{
			this._slideTo(rc);
			return;
		}
		this._endSlide(false);
		this.live = false;
		this.rightCol = rc;
		this._viewChanged();
	}

	_earliestStart()
	{
		let min = null;
		for (const s of dataStore.getSessions(this.channel))
			if (min == null || s.meta.startMs < min) min = s.meta.startMs;
		return min;
	}

	_latestEnd()
	{
		let max = null;
		for (const s of dataStore.getSessions(this.channel))
		{
			const end = s.meta.endMs != null ? s.meta.endMs : this.opts.serverNow();
			if (max == null || end > max) max = end;
		}
		return max;
	}

	/** Moves the right edge of the view to a time, sliding there when it is near. */
	goTo(endMs)
	{
		this._setRightCol(Math.floor(endMs / this.msPerCol), true);
	}

	/**
	 * Changes zoom level.  A live view stays live, with the newest data at the right edge.  Otherwise the zoom keeps one
	 * time at a fixed screen position: the focus marker's, if it is in view, else the time at `anchorX` (device px), else
	 * the time in the middle of the view.  To keep it fixed, the view may extend past the newest or oldest data (only
	 * panning is limited to the data); zooming never starts or stops live view.  With `animate`, the change is shown as a
	 * quick continuous zoom (see _applyZoomAnim).
	 */
	setZoom(msPerCol, anchorX = null, animate = false)
	{
		if (msPerCol === this.msPerCol) return;
		this._endSlide(true);
		const fromView = this.shownView();
		const old = this.msPerCol;
		const oldLc = this.currentRightCol() - this.W + 1;
		this.msPerCol = msPerCol;
		if (animate) this._beginZoomAnim(fromView, old);
		else this._endZoomAnim();
		if (this.live)
		{
			this._viewChanged();
			return;
		}
		let ax, anchorMs;
		const fx = this.focusMs == null ? -1 : Math.floor(this.focusMs / old) - oldLc;
		if (fx >= 0 && fx < this.W)
		{
			ax = fx;
			anchorMs = this.focusMs;
		}
		else
		{
			ax = anchorX == null ? Math.floor(this.W / 2) : Math.max(0, Math.min(this.W - 1, Math.round(anchorX)));
			anchorMs = (oldLc + ax + 0.5) * old;
		}
		let rc = Math.floor(anchorMs / msPerCol) + (this.W - 1 - ax);
		// Keep some data in view.
		const start = this._earliestStart(), end = this._latestEnd();
		if (start != null && end != null)
		{
			const newest = Math.max(end, this._allStopped() ? end : this.opts.serverNow());
			rc = Math.max(Math.floor(start / msPerCol), Math.min(Math.floor(newest / msPerCol) + this.W - 1, rc));
		}
		this.rightCol = rc;
		this._viewChanged();
	}

	zoomStep(direction, anchorX = null, animate = false)
	{
		const ms = this.msPerCol;
		let next;
		if (direction > 0) next = ZOOM_LEVELS.find(z => z > ms) ?? ZOOM_LEVELS[ZOOM_LEVELS.length - 1];
		else next = [...ZOOM_LEVELS].reverse().find(z => z < ms) ?? ZOOM_LEVELS[0];
		this.setZoom(next, anchorX, animate);
	}

	/** Zooms to show the whole time span of all sessions. */
	fitAll()
	{
		const start = this._earliestStart();
		const end = this._latestEnd();
		if (start == null || end == null) return;
		this._endSlide(true);
		const span = Math.max(1000, end - start);
		// Not limited to the zoom steps: columns can be any whole number of milliseconds, so the data fills the view.
		const level = fitZoom(span / (this.W * 0.96));
		this._endZoomAnim();
		this.msPerCol = level;
		// Like any zoom, this does not start or stop live view.
		if (this.live) this._viewChanged();
		else if (this._allStopped()) this._setRightCol(Math.floor(end / level) + Math.floor(this.W * 0.02));
		else this._setRightCol(this.nowCol);
	}

	_viewChanged()
	{
		this.statsDirty = true;
		this.overlayDirty = true;
		this.axisDirty = true;
		if (this.drawnMsPerCol !== this.msPerCol) this.needFull = true;
		if (this.opts.onViewChanged) this.opts.onViewChanged();
	}

	/** Highlights the rows of one session (by id), or none (null). */
	setHighlight(sessionId)
	{
		if (this.highlightSid === sessionId) return;
		this.highlightSid = sessionId;
		this.hoverDirty = true;
	}

	setHover(cssX, cssY)
	{
		this.hover = cssX == null ? null : { x: cssX, y: cssY };
		this.hoverDirty = true;
	}

	// ------------------------------------------------------------------ data notifications

	_onData(ch)
	{
		if (ch.type === 'meta')
		{
			if (ch.channel != null && ch.channel !== this.channel) return;
			// Session bounds, route events or address lists may have changed: recompute everything (cheap).
			this.invalidateAll();
			// When monitoring starts, follow it.  (The toolbar's Start also asks for live view, but its request can arrive
			// while the previous, stopped run is still displayed.)  When monitoring stops, a live view stays on the end of
			// the data rather than scrolling on into empty time.
			const running = dataStore.getSessions(this.channel).some(s => s.meta.running);
			if (running && !this.wasRunning)
			{
				this.live = true;
				this.focusMs = null;
				this._viewChanged();
			}
			else if ((this.live || this.slide?.live) && this._allStopped()) this._setRightCol(this._endCol(), true);
			this.wasRunning = running;
			return;
		}
		const session = dataStore.sessions.get(ch.sessionId);
		if (!session || session.channel !== this.channel) return;
		if (ch.msPerCol !== this.msPerCol)
		{
			// Data of another zoom level arrived.  While the view still shows provisional data, it may be made from it.
			if (ch.bulk && !this.viewLoaded)
			{
				this.needFull = true;
				this.statsDirty = true;
			}
			return;
		}
		if (this.drawnRightCol == null) return;
		const lc = this.drawnRightCol - this.W + 1;
		const x0 = Math.max(0, ch.c0 - lc), x1 = Math.min(this.W, ch.c1 - lc);
		if (x1 <= x0) return;
		// Filling forward from the changed columns can change columns up to the fill lookback after them.
		this._markX(x0, Math.min(this.W, x1 + this._fillLookback() + 1));
		// Freshly loaded chunks update the statistics at once; live pings are folded in at a limited rate.
		if (ch.bulk) this.statsDirty = true;
		else this.statsStale = true;
	}

	_markX(x0, x1)
	{
		if (x0 < this.dirtyX0) this.dirtyX0 = x0;
		if (x1 > this.dirtyX1) this.dirtyX1 = x1;
	}

	_fillCols(ms = this.msPerCol)
	{
		let interval = 1000;
		for (const s of dataStore.getSessions(this.channel)) interval = s.meta.intervalMs || interval;
		// Each ping's bar extends until the next ping is due.  Pings are not sent exactly on schedule (timer resolution), so
		// allow 10% slack; otherwise a ping a millisecond late leaves a one-column gap between bars.  Columns wider than
		// the interval always contain a ping and need no filling.
		const per = interval / ms;
		return per < 1 ? 0 : Math.round(per) - 1 + Math.ceil(per * 0.1);
	}

	// ------------------------------------------------------------------ frame

	/** Draws whatever is needed.  Call once per animation frame. */
	frame()
	{
		const t0 = performance.now();
		this._frame();
		const dt = performance.now() - t0;
		const p = this.perf;
		p.frames++;
		p.totalMs += dt;
		if (dt > p.maxMs) p.maxMs = dt;
	}

	/** Frame timing statistics, for diagnostics (window.__pingtracer.renderer.perf). */
	resetPerf() { this.perf = { frames: 0, totalMs: 0, maxMs: 0, fullRedraws: 0, paints: 0, columns: 0 }; }

	_frame()
	{
		if (this.W <= 1 || this.H <= 1) return;
		const now = this.opts.serverNow();
		/** The time this frame was drawn for (see liveEdgeX). */
		this.frameNow = now;
		const cfg = sanitizeConfig(this.opts.getConfig());
		const configKey = [cfg.badThreshold, cfg.worseThreshold, cfg.upperLimit, cfg.lowerLimit, cfg.scalingMethodID,
			cfg.drawServerNames, cfg.monitorUnresponsiveHops, cfg.drawLastPing, cfg.drawAverage, cfg.drawJitter, cfg.drawMinMax, cfg.drawPacketLoss, cfg.drawLimitText].join(',');
		if (configKey !== this.configKey)
		{
			this.configKey = configKey;
			this.invalidateAll();
		}
		const metaVersion = dataStore.metaVersionOf(this.channel);
		if (metaVersion !== this.metaVersionSeen)
		{
			this.metaVersionSeen = metaVersion;
			this.statsDirty = true;
			this.overlayDirty = true;
			this.axisDirty = true;
			// Where each session has data (its start, end and the gaps between runs) decides which columns are drawn as
			// "outside"; redraw everything when that changes.
			let extentKey = '';
			for (const s of dataStore.getSessions(this.channel))
				extentKey += s.id + ':' + s.meta.startMs + ',' + s.meta.endMs + ',' + (s.meta.gaps ? s.meta.gaps.join(',') : '') + ';';
			if (extentKey !== this.extentKey)
			{
				this.extentKey = extentKey;
				this.invalidateAll();
			}
		}

		this._stepSlide();
		const rc = this.live ? Math.floor(now / this.msPerCol) : this.rightCol;
		const lc = rc - this.W + 1;
		const sessions = dataStore.getSessions(this.channel);
		let loaded = true;
		this.loadedSessions.clear();
		for (const s of sessions)
		{
			if (dataStore.ensure(s.id, this.msPerCol, lc, rc, now, this)) this.loadedSessions.add(s);
			else loaded = false;
		}
		this.viewLoaded = loaded;

		const t = performance.now();
		if (rc !== this.drawnRightCol)
		{
			// Following the clock only needs statistics refreshed now and then; any other move needs them at once.
			if (this.live) this.statsStale = true;
			else this.statsDirty = true;
		}
		if (this.statsDirty || (this.statsStale && t - this.lastStatsTime >= STATS_INTERVAL_MS))
		{
			this._computeRows(sessions, lc, rc, cfg);
			this._setLayoutTarget(this.targetRows, t);
			this.statsDirty = false;
			this.statsStale = false;
			this.lastStatsTime = t;
			this.overlayStatsStale = true;
		}
		// Row positions and scales of this frame.  Rows with a new height or scale need all their columns recomputed (bar
		// positions are precomputed integers); rows that only moved just need repainting, and the labels redrawing.
		const moved = this._layoutFrame(t, cfg);
		if (moved)
		{
			// The Canvas 2D backend paints rows where they are: any move needs a full repaint.
			if (moved.all || !this.backend.isGl) this.needFull = true;
			this.overlayDirty = true;
			this.hoverDirty = true;
		}

		const W = this.W, backend = this.backend, rows = this.rows;
		if (!this.colBuf || this.colBufRows < rows.length)
		{
			this.colBufRows = Math.max(16, Math.ceil((rows.length + 1) / 16) * 16);
			this.colBuf = new Uint16Array(this.colBufRows * W * 4);
			this.needFull = true;
		}
		if (backend.ensureTexture(W, this.colBufRows)) this.needFull = true;

		const scrolled = this.drawnRightCol != null && rc !== this.drawnRightCol;
		if (!this.needFull && scrolled)
		{
			const d = rc - this.drawnRightCol;
			if (Math.abs(d) >= W) this.needFull = true;
			else
			{
				// The column ring keeps every column still in view; only the exposed ones need computing.  The Canvas 2D
				// backend moves its pixels along; WebGL simply repaints with the new ring offset.
				if (!backend.isGl) backend.scroll(d);
				if (this.dirtyX0 !== Infinity) { this.dirtyX0 -= d; this.dirtyX1 -= d; }
				if (d > 0) this._markX(W - d, W);
				else this._markX(0, -d);
			}
		}

		const renderCtx = this._renderCtx(now, cfg, lc, this.msPerCol, this.colBuf, rows);
		const pendKey = this._updateRowFrameParams(now, lc);
		const pendChanged = pendKey !== this.drawnPendKey;
		if (!backend.isGl && pendChanged)
		{
			// Pending pings near the live edge change appearance as time passes; the shader handles this by itself.
			let timeout = 4000, interval = 1000;
			for (const s of sessions) { timeout = s.meta.timeoutMs || timeout; interval = s.meta.intervalMs || interval; }
			const liveCols = Math.ceil((timeout + interval * 2) / this.msPerCol) + 2;
			const nowX = Math.floor(now / this.msPerCol) - lc;
			const a = Math.max(0, nowX - liveCols), b = Math.min(W, nowX + 2);
			if (b > a) this._markX(a, b);
		}

		const fp = this._frameParams(lc, this.msPerCol);
		// The starfield's edges move as time passes (and when sessions change).
		const voidKey = this.msPerCol + ':' + fp.voidCol0 + ',' + fp.voidCol1;
		const voidChanged = voidKey !== this.drawnVoidKey;
		if (voidChanged && !backend.isGl && this.drawnVoid && this.drawnVoid.ms === this.msPerCol)
		{
			const old = this.drawnVoid;
			const ranges = [[Math.min(old.c0, fp.voidCol0), Math.max(old.c0, fp.voidCol0)], [Math.min(old.c1, fp.voidCol1) + 1, Math.max(old.c1, fp.voidCol1) + 1]];
			for (const [c0, c1] of ranges)
			{
				if (!Number.isFinite(c0) || !Number.isFinite(c1)) { this.needFull = true; continue; }
				const a = Math.max(0, c0 - lc), b = Math.min(W, c1 - lc);
				if (b > a) this._markX(a, b);
			}
		}
		else if (voidChanged && !backend.isGl) this.needFull = true;
		const full = this.needFull;
		const x0 = full ? 0 : Math.max(0, this.dirtyX0), x1 = full ? W : Math.min(W, this.dirtyX1);
		const perf = this.perf;
		if (x1 > x0)
		{
			this._computeColumns(renderCtx, x0, x1);
			perf.columns += x1 - x0;
		}
		// Rows whose height or scale changed (see _layoutFrame) need all their columns recomputed.
		const reshaped = full || !moved || moved.all ? [] : rows.filter(r => moved.recompute.has(r.key));
		for (const row of reshaped)
		{
			this._computeColumns({ ...renderCtx, rows: [row] }, 0, W);
			perf.columns += W;
		}
		if (backend.isGl)
		{
			for (const row of reshaped) backend.upload(this.colBuf, W, row.texRow, 1, 0, W);
			if (x1 > x0)
			{
				const tx0 = mod(lc + x0, W), n = x1 - x0;
				if (tx0 + n <= W) backend.upload(this.colBuf, W, 0, rows.length, tx0, tx0 + n);
				else
				{
					backend.upload(this.colBuf, W, 0, rows.length, tx0, W);
					backend.upload(this.colBuf, W, 0, rows.length, 0, tx0 + n - W);
				}
			}
			if (full || x1 > x0 || scrolled || pendChanged || voidChanged || moved)
			{
				backend.draw(fp, rows);
				perf.paints++;
				if (full) perf.fullRedraws++;
			}
		}
		else if (full)
		{
			backend.render(fp, this.colBuf, 0, W, rows, 0, this.H);
			perf.paints++;
			perf.fullRedraws++;
		}
		else if (x1 > x0)
		{
			backend.render(fp, this.colBuf, x0, x1, rows, 0, this.H);
			perf.paints++;
		}
		this.needFull = false;
		this.dirtyX0 = Infinity;
		this.dirtyX1 = -Infinity;
		this.drawnPendKey = pendKey;
		this.drawnVoidKey = voidKey;
		this.drawnVoid = { ms: this.msPerCol, c0: fp.voidCol0, c1: fp.voidCol1 };
		this.drawnRightCol = rc;
		this.drawnMsPerCol = this.msPerCol;

		if (this.overlayDirty || (this.overlayStatsStale && t - this.lastOverlayDraw > 250))
		{
			this._drawOverlay(renderCtx);
			// The value under the pointer depends on the row scales, which may have changed too.
			this.hoverDirty = this.hoverDirty || this.overlayDirty;
			this.overlayDirty = false;
			this.overlayStatsStale = false;
			this.lastOverlayDraw = t;
		}
		if (this.hoverDirty)
		{
			this._drawHover();
			this.hoverDirty = false;
		}
		if (this.zoomAnim) this._applyZoomAnim(lc, now, cfg);
		if (!this.zoomAnim && (this.axisDirty || rc !== this.lastAxisRightCol))
		{
			this._drawAxis(lc * this.msPerCol, this.msPerCol);
			this.axisDirty = false;
			this.lastAxisRightCol = rc;
		}
	}

	// ------------------------------------------------------------------ rows & statistics

	/**
	 * Rebuilds the row list, per-row statistics and the row layout for the visible columns, into targetRows.  The rows
	 * on screen follow it through _setLayoutTarget and _layoutFrame.
	 */
	_computeRows(sessions, lc, rc, cfg)
	{
		const ms = this.msPerCol;
		const rows = [];
		for (const s of sessions)
		{
			// Candidate TTLs: everything that has data in view (loaded, or provisional while loading).
			let maxTtl = 0, anyData = false;
			for (let ci = Math.floor(lc / CHUNK_COLS); ci <= Math.floor(rc / CHUNK_COLS); ci++)
			{
				const hops = dataStore.viewHops(s, ms, ci);
				if (!hops) continue;
				for (const ttl of hops.keys())
				{
					anyData = true;
					if (ttl > maxTtl) maxTtl = ttl;
				}
			}
			if (!anyData && !this.loadedSessions.has(s))
			{
				// Nothing to show yet, but the data is on its way: keep the rows as they were rather than briefly replace them
				// with empty, unlabeled ones (which would also move every row when the row count differs).
				const prevRows = this.targetRows.filter(r => r.session === s);
				if (prevRows.length > 0)
				{
					rows.push(...prevRows);
					continue;
				}
			}
			// A slot that is not monitored has no rows where it has no data, unless the configuration has it now (a program's
			// hosts take slots as they come, so it has none).  Those its configuration no longer has disappear when their
			// data leaves the view, so the graph shows the hosts in use at the time in view.
			const hideEmpty = !s.meta.running && (!!(cfg && cfg.processName) || (s.meta.slot || 0) > slotCount(cfg));
			const direct = s.meta.mode === 'direct';
			const sessionRows = [];
			let lastWithData = 0;
			if (!direct || (everTraced(s.meta) && maxTtl > 1))
			{
				for (let ttl = 1; ttl <= maxTtl; ttl++)
				{
					const row = this._rowFor(s, ttl, lc, rc, ms);
					sessionRows.push(row);
					if (row.stats.n > 0) lastWithData = ttl;
				}
			}
			// A host pinged directly is in row 1; but where the slot's traced route has data in view (hops beyond the first),
			// its rows are hops.  (The chunks read above can reach beyond the view, so this is decided by the rows.)
			if (direct && lastWithData <= 1)
			{
				const row = sessionRows[0] || this._rowFor(s, 1, lc, rc, ms);
				if (row.stats.n === 0 && hideEmpty) continue;
				row.direct = true;
				rows.push(row);
				continue;
			}
			let rowCount = lastWithData;
			if (rowCount === 0 && hideEmpty) continue;
			if (rowCount === 0)
			{
				// No data in view: keep a sensible set of (empty) rows rather than none.
				rowCount = s.meta.destTtl || 0;
				for (const t of s.repliedTtls) if (t > rowCount) rowCount = t;
				for (let ttl = sessionRows.length + 1; ttl <= rowCount; ttl++)
					sessionRows.push(this._rowFor(s, ttl, lc, rc, ms));
			}
			sessionRows.length = Math.min(sessionRows.length, rowCount);

			// Decide which rows are "silent" (shown collapsed): no replies in view, and either the hop has never replied
			// or replies did reach the destination during this time (so the silence is the router ignoring us, not an outage).
			let destReplied = false;
			for (const row of sessionRows)
				if (row.stats.succ > 0 && s.isTargetAddr(row.dominantAddr)) destReplied = true;
			for (const row of sessionRows)
			{
				const neverReplied = !s.repliedTtls.has(row.ttl);
				row.silent = row.stats.succ === 0 && (neverReplied || destReplied);
				row.collapsed = row.silent && !cfg.monitorUnresponsiveHops;
			}
			// Drop trailing silent rows (TTLs beyond the last hop that answers).  But while the destination has never been
			// reached, keep the first of them at full size: it stands for the destination not answering, which is the
			// most important thing to show (otherwise an unreachable target would show nothing but the working hops).
			let trailing = sessionRows.length;
			while (trailing > 0 && sessionRows[trailing - 1].silent) trailing--;
			if (trailing < sessionRows.length && !destReplied && !s.meta.destTtl && sessionRows[trailing].stats.n > 0)
			{
				const row = sessionRows[trailing];
				row.unreached = true;
				row.silent = false;
				row.collapsed = false;
				trailing++;
			}
			sessionRows.length = trailing;
			rows.push(...sessionRows);
		}

		// Assign heights (device pixels).  The rows share the height, with no minimum: however many there are, all of them
		// stay on screen (down to a device pixel each), and their text shrinks to suit (see _drawOverlay).  Collapsed rows
		// are thinner, but never taller than the others.  Rows thinner than 3 device pixels go without separators.
		const dpr = this.dpr;
		const H = this.H;
		this.separators = rows.length === 0 || H / rows.length >= 3;
		const sep = this.separators ? 1 : 0;
		const seps = Math.max(0, rows.length - 1) * sep;
		const collapsedH = Math.max(1, Math.min(Math.round(15 * dpr), Math.floor((H - seps) / Math.max(1, rows.length))));
		const nCollapsed = rows.filter(r => r.collapsed).length;
		const nNormal = rows.length - nCollapsed;
		const normalH = nNormal > 0 ? Math.max(1, Math.floor((H - seps - nCollapsed * collapsedH) / nNormal)) : 0;
		let extra = nNormal > 0 ? Math.max(0, H - seps - nCollapsed * collapsedH - normalH * nNormal) : 0;
		let y = 0;
		const stripH = Math.max(2, Math.round(3 * dpr));
		for (let i = 0; i < rows.length; i++)
		{
			const row = rows[i];
			let h = row.collapsed ? collapsedH : normalH;
			if (!row.collapsed && extra > 0) { h++; extra--; }
			row.y0 = y;
			row.plotH = h;
			row.h = h + (i < rows.length - 1 ? sep : 0);
			// The address strip (where the hop answered from more than one address in view) gives way in short rows: at
			// most a quarter of the row.
			row.strip = !row.collapsed && row.votes.size > 1 ? Math.min(stripH, Math.max(1, Math.floor(h / 4))) : 0;
			y += row.h;
			this._computeScale(row, cfg);
		}

		this.targetRows = rows;
		this.emptyMessage = rows.length === 0 ? (sessions.length === 0 ? '' : 'No data in this time range') : '';
	}

	/**
	 * Makes `rows` (with their computed layout) the layout that the rows on screen move to.  If any row's height,
	 * strip, vertical scale or collapsed state differs from the current target, or rows come or go, a layout animation
	 * starts from the layout on screen now: rows that come grow from nothing at their place, rows that go shrink to
	 * nothing, and scales change gradually.  Another change during the animation continues from wherever the rows are.
	 * Otherwise only the rows' data (statistics, labels) is replaced.
	 */
	_setLayoutTarget(rows, t)
	{
		const L = this.layout;
		const order = new Map();
		dataStore.getSessions(this.channel).forEach((s, i) => order.set(s.id, i));
		const to = new Map();
		for (const r of rows)
		{
			to.set(r.key, { tot: r.h, strip: r.strip, lo: r.lo, hi: r.hi, collapsed: r.collapsed, sid: r.session.id, ord: (order.get(r.session.id) ?? 0) * 1024 + r.ttl });
			L.src.set(r.key, r);
		}
		let same = to.size === L.to.size;
		if (same)
		{
			for (const [k, g] of to)
			{
				const o = L.to.get(k);
				if (!o || o.tot !== g.tot || o.strip !== g.strip || o.lo !== g.lo || o.hi !== g.hi || o.collapsed !== g.collapsed) { same = false; break; }
			}
		}
		L.built = false; // the rows on screen take the new data in the next _layoutFrame
		if (same) return;
		// Rows of sessions that come and go (the hosts of a monitored program) move like rows of a session that grows.  But
		// an entirely different set of sessions (another view or configuration) is not the same graph moving.
		const oldSids = new Set([...L.to.values()].map(g => g.sid));
		let shared = false;
		for (const g of to.values()) if (oldSids.has(g.sid)) { shared = true; break; }
		// A new size is shown at once (see resize), unless rows come or go or are moving: a list beside the graph that
		// grows as a monitored program's hosts come, for example, resizes the graph as a row arrives.
		let sameKeys = to.size === L.to.size;
		if (sameKeys) for (const k of to.keys()) if (!L.to.has(k)) { sameKeys = false; break; }
		const resized = this.layoutJump && sameKeys && !L.active;
		const jump = this.layoutAnimMs <= 0 || resized || this.rows.length === 0 || (to.size > 0 && !shared);
		this.layoutJump = false;
		const from = new Map();
		if (!jump)
		{
			// Continue from the layout on screen (in the middle of an earlier animation, from where the rows are now).
			const e = L.active && this.layoutAnimMs > 0 ? layoutEase(Math.min(1, (t - L.start) / this.layoutAnimMs)) : 1;
			for (const k of L.order)
			{
				const g = lerpGeo(L.from.get(k), L.to.get(k), e);
				if (g.tot > 0) from.set(k, g);
			}
		}
		const keys = new Set([...from.keys(), ...to.keys()]);
		// Rows in the new layout in their order; rows that leave stay after the row they followed (their sessions' order
		// numbers are out of date once they are gone).
		const sorted = [...to.keys()].sort((a, b) => to.get(a).ord - to.get(b).ord);
		const after = new Map(); // a remaining row (or null for the top) -> rows that leave right after it
		let prev = null;
		for (const k of L.order)
		{
			if (to.has(k)) prev = k;
			else if (from.has(k))
			{
				if (!after.has(prev)) after.set(prev, []);
				after.get(prev).push(k);
			}
		}
		L.order = after.size === 0 ? sorted : [...(after.get(null) ?? []), ...sorted.flatMap(k => [k, ...(after.get(k) ?? [])])];
		L.from = jump ? to : from;
		L.to = to;
		L.start = t;
		L.active = !jump;
		// Rows that are gone keep their last data while they shrink; forget the others.
		for (const k of [...L.src.keys()]) if (!keys.has(k)) L.src.delete(k);
	}

	/**
	 * Sets `this.rows` to the rows on screen at time `t` (see _setLayoutTarget): positions and scales interpolated
	 * between the previous layout and the target, with whole device pixels and rows that stay contiguous.
	 *
	 * Returns null if nothing moved since the last frame.  Otherwise returns { all, recompute }: `all` when the set or
	 * order of rows changed (every column-buffer row is reassigned), else `recompute`, the keys of the rows whose
	 * height, strip, scale or collapsed state changed.  Column records are relative to the row top, so a row that only
	 * moved needs no recomputing, just a repaint.
	 */
	_layoutFrame(t, cfg)
	{
		const L = this.layout;
		if (!L.active && L.built) return null;
		const p = L.active && this.layoutAnimMs > 0 ? Math.min(1, (t - L.start) / this.layoutAnimMs) : 1;
		const e = layoutEase(p);
		const rows = [];
		let cum = 0;
		for (const k of L.order)
		{
			const g = lerpGeo(L.from.get(k), L.to.get(k), e);
			const y0 = Math.round(cum);
			cum += g.tot;
			const h = Math.round(cum) - y0;
			if (h <= 0) continue;
			const row = displayRow(L.src.get(k));
			row.y0 = y0;
			row.h = h;
			row.lo = g.lo;
			row.hi = g.hi;
			row.collapsed = g.collapsed;
			row.stripF = g.strip;
			rows.push(row);
		}
		// Separators between rows (the last row has none), plot heights, strips and threshold zones.
		for (let i = 0; i < rows.length; i++)
		{
			const row = rows[i];
			const sep = i < rows.length - 1 && row.h >= 2 && this.separators ? 1 : 0;
			row.plotH = row.h - sep;
			row.strip = row.collapsed ? 0 : Math.max(0, Math.min(row.plotH - 1, Math.round(row.stripF)));
			row.yWorse = this._rowY(row, cfg.worseThreshold ?? 200);
			row.yBad = this._rowY(row, cfg.badThreshold ?? 100);
		}
		if (p >= 1)
		{
			L.active = false;
			L.from = L.to;
			L.order = L.order.filter(k => L.to.has(k));
			for (const k of [...L.src.keys()]) if (!L.to.has(k)) L.src.delete(k);
		}
		L.built = true;
		this.rows = rows;
		const shape = (r) => `${r.plotH}/${r.strip}/${r.lo}/${r.hi}/${r.collapsed ? 1 : 0}`;
		const keys = rows.map(r => r.key).join('|');
		const sig = keys + '#' + rows.map(r => r.y0 + '/' + shape(r)).join('|');
		if (sig === L.sig) return null;
		L.shapeSig = keys + '#' + rows.map(shape).join('|');
		const prev = L.shapes;
		L.sig = sig;
		L.shapes = new Map(rows.map(r => [r.key, shape(r)]));
		if (keys !== L.keys || !prev)
		{
			L.keys = keys;
			return { all: true, recompute: null };
		}
		const recompute = new Set();
		for (const r of rows) if (prev.get(r.key) !== L.shapes.get(r.key)) recompute.add(r.key);
		return { all: false, recompute };
	}

	_rowFor(s, ttl, lc, rc, ms)
	{
		const st = newStats();
		const votes = new Map();
		// Addresses near the right edge of the view decide the label, so it describes the route "now" (in view terms).
		const recentFrom = rc - Math.max(30, Math.floor(this.W * 0.1));
		const recentVotes = new Map();
		for (let ci = Math.floor(lc / CHUNK_COLS); ci <= Math.floor(rc / CHUNK_COLS); ci++)
		{
			const hops = dataStore.viewHops(s, ms, ci);
			const h = hops ? hops.get(ttl) : null;
			if (!h) continue;
			const base = ci * CHUNK_COLS;
			const i0 = Math.max(0, lc - base), i1 = Math.min(CHUNK_COLS - 1, rc - base);
			if (i0 === 0 && i1 === CHUNK_COLS - 1 && base + CHUNK_COLS <= recentFrom)
				mergeStats(st, votes, chunkSummary(h), base, null); // whole chunk in view: use its cached summary
			else
				accumulateRange(h, base, i0, i1, st, votes, recentFrom, recentVotes);
		}
		let dominant = ADDR_NONE, best = -1;
		for (const [a, v] of votes) if (v > best) { best = v; dominant = a; }
		const key = s.id + ':' + ttl;
		let labelAddr = dominant;
		const prev = this.targetRows.find(r => r.key === key);
		const prevLabel = prev ? prev.labelAddr : ADDR_NONE;
		if (!this.loadedSessions.has(s) && prevLabel !== ADDR_NONE && votes.has(prevLabel))
		{
			// While the view is still loading, the votes come partly from provisional data; keep the label as it was if
			// that address is still in view, so it does not change back and forth for the moment it takes to load.
			labelAddr = prevLabel;
		}
		else if (recentVotes.size > 0)
		{
			// Prefer the previous label on ties so load-balanced hops do not flicker between addresses.
			let bestRecent = -1;
			for (const [a, v] of recentVotes)
				if (v > bestRecent || (v === bestRecent && a === prevLabel)) { bestRecent = v; labelAddr = a; }
		}
		// When the row's newest data in view is from (the end of its column): the host then in the slot names the row.
		const seenMs = isFinite(st.seenCol) ? (st.seenCol + 1) * ms - 1 : Infinity;
		return { key, session: s, ttl, stats: st, votes, dominantAddr: dominant, labelAddr, seenMs, collapsed: false };
	}

	_computeScale(row, cfg)
	{
		const st = row.stats;
		const lowerLimit = cfg.lowerLimit ?? 0;
		const upperLimit = Math.max(lowerLimit + 1, cfg.upperLimit ?? 300);
		const plotCss = Math.max(1, (row.plotH - row.strip) / this.dpr);
		const hasData = st.succ > 0;
		let lo, hi;
		switch (cfg.scalingMethodID ?? SCALING_CLASSIC)
		{
			case SCALING_ZOOM:
				lo = hasData ? Math.max(lowerLimit, niceFloor(st.min * 0.9)) : lowerLimit;
				hi = hasData ? Math.min(upperLimit, niceCeil(st.max * 1.05)) : lowerLimit + plotCss;
				break;
			case SCALING_ZOOM_UNLIMITED:
				lo = hasData ? niceFloor(st.min * 0.9) : 0;
				hi = hasData ? niceCeil(st.max * 1.05) : plotCss;
				break;
			case SCALING_FIXED:
				lo = lowerLimit;
				hi = upperLimit;
				break;
			default: // classic: one millisecond per CSS pixel, expanding (up to the upper limit) to fit the data
				lo = lowerLimit;
				hi = lo + plotCss;
				if (hasData && st.max > hi) hi = Math.min(upperLimit, niceCeil(st.max * 1.1));
				hi = Math.max(hi, lo + 1);
				hi = Math.round(hi);
				break;
		}
		if (!(hi > lo)) hi = lo + 1;
		row.lo = lo;
		row.hi = hi;
		// Rows (relative to the row top) where the threshold background zones end.
		row.yWorse = this._rowY(row, cfg.worseThreshold ?? 200);
		row.yBad = this._rowY(row, cfg.badThreshold ?? 100);
	}

	/** Device row (relative to the top of the graph row) of a value on the row's vertical scale, clamped to the plot. */
	_rowY(row, v)
	{
		const plotTop = row.strip, plotBottom = row.plotH;
		const y = Math.round(plotBottom - (v - row.lo) * (plotBottom - plotTop) / (row.hi - row.lo));
		return y < plotTop ? plotTop : y > plotBottom ? plotBottom : y;
	}

	// ------------------------------------------------------------------ bars

	/** What _computeColumns needs to compute columns of a view whose left column is `lc` at `ms` per column into `buf`. */
	_renderCtx(now, cfg, lc, ms, buf, rows)
	{
		return {
			now, cfg, lc, ms, buf, rows, fillCols: this._fillCols(ms), maxBack: this._fillLookback(ms),
			bad: cfg.badThreshold ?? 100, worse: cfg.worseThreshold ?? 200, minCurtain: Math.max(1, Math.round(this.dpr)),
		};
	}

	/** Parameters shared by all rows for painting a view whose left column is `lc` at `ms` per column. */
	_frameParams(lc, ms = this.msPerCol)
	{
		const W = this.W;
		const hatchP = Math.max(5, Math.round(7 * this.dpr));
		// Columns before the oldest and after the newest data (now, while monitoring) show the starfield.
		let col0 = -Infinity, col1 = Infinity;
		const start = this._earliestStart(), end = this._latestEnd();
		if (start != null && end != null)
		{
			col0 = Math.floor(start / ms);
			col1 = Math.floor(end / ms);
		}
		return {
			W,
			H: this.H,
			lcMod: mod(lc, W),
			dash: Math.max(2, Math.round(3 * this.dpr)),
			hatchP,
			hatchW: Math.max(1, Math.round(this.dpr)),
			hatchOff: mod(lc, hatchP),
			voidCol0: col0,
			voidCol1: col1,
			voidL: Math.max(-1, Math.min(W, col0 - lc)),
			voidR: Math.max(-1, Math.min(W, col1 - lc)),
		};
	}

	/**
	 * Assigns each row its column-buffer row and the range of view columns shaded as "awaiting reply".  Returns a key
	 * that changes whenever any shaded range changes.
	 */
	_updateRowFrameParams(now, lc, ms = this.msPerCol, rows = this.rows)
	{
		let key = '';
		for (let i = 0; i < rows.length; i++)
		{
			const row = rows[i];
			row.texRow = i;
			row.pendX0 = 0x7FFFFFFF;
			row.pendX1 = -1;
			const s = row.session;
			// Shade pings awaiting a reply, but only on rows that are still being probed (not beyond the destination).
			const probed = s.meta.running && !s.meta.paused && !(s.meta.mode === 'trace' && s.meta.destTtl > 0 && row.ttl > s.meta.destTtl);
			if (probed && !row.collapsed)
			{
				const pendingFrom = now - (s.meta.timeoutMs || 4000) - (s.meta.intervalMs || 1000);
				row.pendX0 = Math.min(this.W + 1, Math.max(-1, Math.ceil(pendingFrom / ms) - lc));
				row.pendX1 = Math.max(-1, Math.min(this.W, Math.floor(now / ms) - lc));
				key += row.pendX0 + ',' + row.pendX1 + ';';
			}
		}
		return key;
	}

	/**
	 * Reduces view columns [x0, x1) of every row to column-buffer records (see BarsBackend.js), for the view, zoom
	 * level, buffer and rows given by `rc_` (see _renderCtx).  The loops work chunk by chunk with small integer indexes;
	 * absolute column numbers exceed 2^31 at fine zoom levels and would force slow floating-point arithmetic in the
	 * inner loop.
	 */
	_computeColumns(rc_, x0, x1)
	{
		const { lc, ms, buf, rows, fillCols, maxBack, bad, worse, minCurtain } = rc_;
		const W = this.W;
		const txStart = mod(lc + x0, W);
		if (!this.markerScratch || this.markerScratch.length !== W) this.markerScratch = new Uint8Array(W);
		const mk = this.markerScratch;
		for (let r = 0; r < rows.length; r++)
		{
			const row = rows[r];
			if (row.collapsed) continue;
			const rowBase = row.texRow * W;
			const plotTop = row.strip, plotBottom = row.plotH, plotH = plotBottom - plotTop;
			const lo = row.lo, scale = plotH / (row.hi - row.lo);
			const s = row.session, ttl = row.ttl;
			// View columns inside the session: column c is outside if it ends before the start or starts after the end.
			const xIn0 = Math.floor(s.meta.startMs / ms) - lc;
			const xIn1 = s.meta.endMs != null ? Math.floor(s.meta.endMs / ms) - lc : Infinity;
			// Gaps between runs, as ranges of view columns that lie entirely inside a gap ([gx0[i], gx1[i]], ascending).
			const gx0 = [], gx1 = [];
			if (s.meta.gaps)
				for (const [g0, g1] of s.meta.gaps)
				{
					const a = Math.ceil(g0 / ms) - lc, b = Math.floor(g1 / ms) - 1 - lc;
					if (b >= a && b >= x0 && a < x1) { gx0.push(a); gx1.push(b); }
				}
			let gi = 0;
			const isStrip = row.strip > 0;
			const markers = this._markersFor(s, ttl, lc + x0, lc + x1 - 1, ms);
			if (markers !== null) for (const [c, kind] of markers) mk[c - lc] = kind;

			// Fill-forward state: the last three non-empty columns (as view x) and the values of the last one.  See _fillAllows.
			let lastX = -Infinity, p2 = -Infinity, p3 = -Infinity;
			let lN = 0, lLost = 0, lSum = 0, lMax = 0, lAddr = ADDR_NONE, lFlags = 0;
			{
				const back = this._recentPings(s, ms, ttl, lc + x0, maxBack);
				if (back.length > 0)
				{
					const d = this._col(s, ms, ttl, back[0]);
					lastX = back[0] - lc; lN = d.n[d.i]; lLost = d.lost[d.i]; lSum = d.sum[d.i]; lMax = d.max[d.i]; lAddr = d.addr[d.i]; lFlags = d.flags[d.i];
					if (back.length > 1) p2 = back[1] - lc;
					if (back.length > 2) p3 = back[2] - lc;
				}
			}

			let tx = txStart;
			let palAddr = -1, palBits = 0; // palette lookup cache: consecutive columns usually share an address
			let x = x0;
			while (x < x1)
			{
				const ci = Math.floor((lc + x) / CHUNK_COLS);
				let i = lc + x - ci * CHUNK_COLS;
				const iEnd = Math.min(CHUNK_COLS, i + (x1 - x));
				const hops = dataStore.viewHops(s, ms, ci);
				const hc = hops ? hops.get(ttl) || null : null;
				const N = hc ? hc.n : null;
				const L = hc ? hc.lost : null, S = hc ? hc.sum : null, MX = hc ? hc.max : null, A = hc ? hc.addr : null, F = hc ? hc.flags : null;
				for (; i < iEnd; i++, x++)
				{
					while (gi < gx1.length && x > gx1[gi]) gi++;
					const inGap = gi < gx1.length && x >= gx0[gi];
					let n = 0, lost = 0, sum = 0, max = 0, addr = ADDR_NONE, flags = 0;
					if (N !== null && N[i] > 0)
					{
						n = N[i]; lost = L[i]; sum = S[i]; max = MX[i]; addr = A[i]; flags = F[i];
						p3 = p2; p2 = lastX; lastX = x;
						lN = n; lLost = lost; lSum = sum; lMax = max; lAddr = addr; lFlags = flags;
					}
					else if (inGap)
						lastX = p2 = p3 = -Infinity; // nothing was monitored: do not fill forward into or across the gap
					else if (x - lastX <= maxBack && _fillAllows(x, lastX, p2, p3, fillCols, maxBack))
					{
						n = lN; lost = lLost; sum = lSum; max = lMax; addr = lAddr; flags = lFlags;
					}

					const o = (rowBase + tx) * 4;
					if (++tx === W) tx = 0;
					let st, bTop = plotBottom, rTop = plotBottom, cBottom = plotTop;
					if (n === 0)
						st = x < xIn0 || x > xIn1 || inGap ? KIND_OUTSIDE : KIND_EMPTY;
					else
					{
						const succ = n - lost;
						if (succ === 0) st = KIND_LOST;
						else
						{
							const avg = sum / succ;
							let barTop = Math.round(plotBottom - (avg - lo) * scale);
							barTop = barTop < plotTop ? plotTop : barTop > plotBottom ? plotBottom : barTop;
							if (barTop === plotBottom && avg > lo) barTop = plotBottom - 1; // always show at least one pixel
							let rangeTop = Math.round(plotBottom - (max - lo) * scale);
							rangeTop = rangeTop < plotTop ? plotTop : rangeTop > barTop ? barTop : rangeTop;
							bTop = barTop;
							rTop = rangeTop;
							// Partial loss hangs from the top of the column like a curtain whose height is the loss fraction,
							// so it can be read quantitatively and light loss spread over many pings stays unobtrusive.
							if (lost > 0) cBottom = plotTop + Math.min(plotH, Math.max(minCurtain, Math.round(lost / n * plotH)));
							st = KIND_DATA | ((avg >= worse ? 2 : avg >= bad ? 1 : 0) << STATE_LEVEL_SHIFT);
						}
						if (isStrip && addr !== ADDR_NONE)
						{
							if (addr !== palAddr) { palAddr = addr; palBits = ((s.addressIndexAtHop(ttl, addr) % ADDRESS_PALETTE.length) + 1) << STATE_STRIP_SHIFT; }
							st |= palBits;
							// Columns where several addresses answered are dithered by absolute column parity, so the pattern
							// scrolls along with the data.  CHUNK_COLS is even, so the parity of i is the parity of the column.
							if ((flags & FLAG_MULTI_ADDR) && (i & 1)) st |= STATE_DIM;
						}
					}
					const m = mk[x];
					if (m !== 0) { st |= m << STATE_MARKER_SHIFT; mk[x] = 0; }
					buf[o] = bTop;
					buf[o + 1] = rTop;
					buf[o + 2] = cBottom;
					buf[o + 3] = st;
				}
			}
		}
	}

	/**
	 * Returns a Map(column -> marker kind) for a row, or null if none: 1 = hop address change, 2 = route change (of the
	 * destination's hop, its address or the host), 3 = a change of host made by editing the configuration (drawn wider
	 * and solid).
	 */
	_markersFor(s, ttl, c0, c1, ms)
	{
		const ev = s.routeEvents;
		if (ev.length === 0) return null;
		const t0 = c0 * ms, t1 = (c1 + 1) * ms;
		// Binary search for the first event >= t0.
		let a = 0, b = ev.length;
		while (a < b)
		{
			const m = (a + b) >> 1;
			if (ev[m].t < t0) a = m + 1; else b = m;
		}
		let map = null;
		for (let i = a; i < ev.length && ev[i].t < t1; i++)
		{
			const e = ev[i];
			if (e.initial) continue;
			let kind;
			if (e.kind === 'addr' && e.ttl === ttl) kind = 1;
			// A new target (the host name resolved to another address) changes the whole route, like a destination change;
			// so does another host in the slot.
			else if (e.kind === 'dest' || e.kind === 'target') kind = 2;
			else if (e.kind === 'host') kind = (e.value & HOST_CONFIGURED) ? 3 : 2;
			else continue;
			if (!map) map = new Map();
			const col = Math.floor(e.t / ms);
			// The strongest marker of a column wins: 3, then 1, then 2.
			const rank = k => (k === 3 ? 3 : k === 1 ? 2 : 1);
			for (let c = col; c <= (kind === 3 ? col + 1 : col); c++)
				if (!map.has(c) || rank(kind) > rank(map.get(c))) map.set(c, kind);
		}
		return map;
	}

	/** Random access to one column of one hop (slow path, used for look-behind and hit testing). */
	/**
	 * How far back (in columns) fill-forward looks for earlier pings.  Fill decisions depend only on the pings within
	 * this distance, so an incremental update gives the same result as painting from scratch.
	 */
	_fillLookback(ms = this.msPerCol)
	{
		return Math.min(4096, Math.max(3 * (this._fillCols(ms) + 1), Math.ceil(30000 / ms)));
	}

	/** Columns (absolute, newest first) of up to the three most recent non-empty columns in [c - maxBack, c). */
	_recentPings(s, ms, ttl, c, maxBack)
	{
		const out = [];
		const stop = c - maxBack;
		let col = c - 1;
		while (col >= stop && out.length < 3)
		{
			const ci = Math.floor(col / CHUNK_COLS);
			const base = ci * CHUNK_COLS;
			const hops = dataStore.viewHops(s, ms, ci);
			const h = hops ? hops.get(ttl) : null;
			if (h)
			{
				const N = h.n, iStop = Math.max(stop - base, 0);
				for (let i = col - base; i >= iStop && out.length < 3; i--)
					if (N[i] > 0) out.push(base + i);
			}
			col = base - 1;
		}
		return out;
	}

	_col(s, ms, ttl, c)
	{
		const ci = Math.floor(c / CHUNK_COLS);
		const hops = dataStore.viewHops(s, ms, ci);
		const h = hops ? hops.get(ttl) : null;
		if (!h) return null;
		const i = c - ci * CHUNK_COLS;
		return { n: h.n, lost: h.lost, sum: h.sum, min: h.min, max: h.max, addr: h.addr, flags: h.flags, i };
	}

	// ------------------------------------------------------------------ overlay

	_rowName(row, cfg)
	{
		const s = row.session;
		// The slot's host may have changed: name the one whose data is in view (the newest of it), else the one there now.
		if (row.direct)
		{
			const name = nameAt(s.meta, row.seenMs);
			// A host saved by its address alone (a program's host, saved before its name was found): its name, if known now.
			const a = row.labelAddr !== ADDR_NONE ? s.addresses.get(row.labelAddr) : null;
			return a && a.ip === name && a.host && (cfg.drawServerNames ?? true) ? `${a.host} [${a.ip}]` : name;
		}
		if (row.unreached) return `* no reply: ${hostAt(s.meta, row.seenMs)} not reached`;
		const a = row.labelAddr !== ADDR_NONE ? s.addresses.get(row.labelAddr) : null;
		if (!a) return row.collapsed ? '* no reply' : (row.stats.n > 0 ? '* no reply' : '');
		const showNames = cfg.drawServerNames ?? true;
		return showNames && a.host ? `${a.host} [${a.ip}]` : a.ip;
	}

	/**
	 * Draws the row labels and statistics.  Text drawing is the most expensive part of a frame, so the labels are first
	 * built as plain data and only redrawn when that data (or the canvas size) changed: panning or new data usually
	 * leaves the label text as it was.
	 */
	_drawOverlay(rc_)
	{
		const { cfg } = rc_;
		const dpr = this.dpr;
		// Text shrinks in rows too short for it.  Rows of a kind share the size that suits the shortest of them in the
		// target layout, so the text is one size (rows differ by a pixel); a row that is shorter for the moment (growing
		// in or shrinking away, see _layoutFrame), or has an address strip to make room for, shrinks its text further.
		let fullRoom = Infinity, stripRoom = Infinity, collapsedRoom = Infinity;
		for (const r of this.targetRows)
		{
			if (r.collapsed) collapsedRoom = Math.min(collapsedRoom, r.plotH / dpr);
			else if (r.strip) stripRoom = Math.min(stripRoom, (r.plotH - r.strip) / dpr);
			else fullRoom = Math.min(fullRoom, r.plotH / dpr);
		}
		if (fullRoom === Infinity) fullRoom = stripRoom;
		const scaleFor = (room, full, shared) =>
		{
			let s = Math.min(1, room / full, shared / full);
			s = Math.floor(s * 32) / 32; // a few sizes, rather than one per pixel of height
			return s * 12 * dpr < MIN_TEXT_DEV_PX ? 0 : s;
		};
		const labels = [];
		const shrunk = new Map();
		for (const row of this.rows)
		{
			if (row.collapsed)
			{
				const scale = scaleFor(row.plotH / dpr, COLLAPSED_LABEL_ROOM, collapsedRoom);
				if (scale > 0)
					labels.push({ collapsed: true, scale, y0: row.y0, plotH: row.plotH, text: `${row.ttl}  ${this._rowName(row, cfg) || '* no reply'}` });
				continue;
			}
			const st = row.stats;
			const parts = [];
			if (cfg.drawPacketLoss ?? true)
				parts.push(st.n > 0 ? `${formatPct(st.lost / st.n * 100)} loss` : '');
			const ints = [];
			if ((cfg.drawLastPing ?? true) && st.last != null) ints.push(`last ${Math.round(st.last)}`);
			if ((cfg.drawAverage ?? true) && st.succ > 0) ints.push(`avg ${Math.round(st.sum / st.succ)}`);
			if ((cfg.drawJitter ?? false) && st.jitterN > 0) ints.push(`jitter ${Math.round(st.jitterSum / st.jitterN)}`);
			if ((cfg.drawMinMax ?? false) && st.succ > 0) ints.push(`min ${st.min}`, `max ${st.max}`);
			if (ints.length) parts.push(ints.join('  '));
			const stats = parts.filter(p => p).join('   ');
			const scale = scaleFor((row.plotH - row.strip) / dpr, LABEL_ROOM, fullRoom);
			// The tooltip shows what is hard to read or left out (see rowStatsShrunk).
			if (scale < 1 && stats) shrunk.set(row.key, stats);
			if (scale === 0) continue;
			const hasSwatch = row.strip && row.labelAddr !== ADDR_NONE;
			labels.push({
				scale,
				y0: row.y0, plotH: row.plotH, strip: row.strip,
				prefix: row.direct ? '' : `${row.ttl}  `,
				name: this._rowName(row, cfg),
				others: row.votes.size - 1,
				stats,
				dim: st.n === 0,
				lossy: st.n > 0 && st.lost > 0,
				swatch: hasSwatch ? ADDRESS_PALETTE_CSS[s_addrIndex(row, row.labelAddr) % ADDRESS_PALETTE_CSS.length] : null,
				limits: cfg.drawLimitText ? [String(Math.round(row.hi)), String(Math.round(row.lo))] : null,
			});
		}
		this.shrunkStats = shrunk;
		// Where one session's rows end and the next one's begin (several traced routes, e.g. the hosts of a program), in
		// device pixels: a line there tells the routes apart.
		const bounds = [];
		for (let i = 1; i < this.rows.length; i++)
			if (this.rows[i].session !== this.rows[i - 1].session && !(this.rows[i].direct && this.rows[i - 1].direct)) bounds.push(Math.max(0, this.rows[i].y0 - 1));
		const key = JSON.stringify([this.W, this.H, dpr, this.emptyMessage, labels, bounds]);
		if (key === this.labelKey) return;
		this.labelKey = key;
		perfCount(this, 'labelDraws');

		const ctx = this.ctxOverlay;
		ctx.setTransform(1, 0, 0, 1, 0, 0);
		ctx.clearRect(0, 0, this.W, this.H);
		ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
		ctx.textBaseline = 'top';
		const wCss = this.W / dpr;

		for (const l of labels)
		{
			const yCss = l.y0 / dpr;
			// Keep the label inside its row: a shrunk label's background (and possibly its text) does not quite fit.
			const clip = l.scale < 1 || l.plotH / dpr < (l.collapsed ? COLLAPSED_LABEL_ROOM : LABEL_ROOM + 2 + l.strip / dpr);
			if (clip)
			{
				ctx.save();
				ctx.beginPath();
				ctx.rect(0, yCss, wCss, l.plotH / dpr);
				ctx.clip();
			}
			this._drawLabel(ctx, l, yCss, wCss);
			if (clip)
			{
				ctx.restore();
				ctx.fontName = null; // restore() also reverted the font
			}
		}

		if (bounds.length > 0)
		{
			ctx.setTransform(1, 0, 0, 1, 0, 0);
			ctx.fillStyle = SESSION_BOUNDARY_COLOR;
			const h = Math.max(1, Math.round(dpr));
			for (const y of bounds) ctx.fillRect(0, y - h + 1, this.W, h);
			ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
		}

		if (this.emptyMessage)
		{
			setFont(ctx, '14px "Segoe UI", system-ui, sans-serif');
			ctx.fillStyle = '#777';
			const tw = textWidth(ctx, this.emptyMessage);
			ctx.fillText(this.emptyMessage, (wCss - tw) / 2, this.H / dpr / 2 - 8);
		}
	}

	/** Draws one row label (see _drawOverlay) with its top at `yCss`. */
	_drawLabel(ctx, l, yCss, wCss)
	{
		const dpr = this.dpr;
		{
			const k = l.scale;
			if (l.collapsed)
			{
				setFont(ctx, labelFont(k, true));
				ctx.fillStyle = '#6c6c78';
				ctx.fillText(l.text, 5 * k, yCss + Math.max(0, (l.plotH / dpr - 11 * k) / 2));
				return;
			}
			setFont(ctx, labelFont(k, false));
			const othersText = l.others > 0 ? `  +${l.others}` : '';
			const statsW = l.stats ? textWidth(ctx, l.stats) : 0;
			const othersW = othersText ? textWidth(ctx, othersText) : 0;
			const swatchW = l.swatch ? 12 * k : 0;
			const gap = 16 * k;
			// In a narrow window, shorten the name rather than push the statistics out of view.
			const nameRoom = wCss - 14 * k - swatchW - othersW - (l.stats ? statsW + gap : 0) - textWidth(ctx, l.prefix);
			const head = l.prefix + fitText(ctx, l.name, Math.max(nameRoom, 40 * k));
			const headW = textWidth(ctx, head);
			const y = yCss + l.strip / dpr + 2 * k;
			ctx.fillStyle = 'rgba(0,0,0,0.62)';
			ctx.fillRect(1, y - k, headW + othersW + (l.stats ? statsW + gap : 0) + 8 * k + swatchW, 16 * k);
			let x = 5 * k;
			if (l.swatch)
			{
				// Swatch matching the address strip color.
				ctx.fillStyle = l.swatch;
				ctx.fillRect(x, y + 3 * k, 8 * k, 8 * k);
				x += 12 * k;
			}
			ctx.fillStyle = l.dim ? '#9a9aa6' : '#f0f0f0';
			ctx.fillText(head, x, y);
			x += headW;
			if (othersText)
			{
				ctx.fillStyle = '#8fd8ff';
				ctx.fillText(othersText, x, y);
				x += othersW;
			}
			if (l.stats)
			{
				ctx.fillStyle = l.lossy ? '#ff9a9a' : '#b8c4b8';
				ctx.fillText(l.stats, x + gap, y);
			}
			if (l.limits)
			{
				const [hiT, loT] = l.limits;
				setFont(ctx, labelFont(k, true));
				ctx.fillStyle = '#c0c0c0';
				ctx.fillText(hiT, wCss - textWidth(ctx, hiT) - 4, y);
				ctx.textBaseline = 'bottom';
				ctx.fillText(loT, wCss - textWidth(ctx, loT) - 4, (l.y0 + l.plotH) / dpr - 1);
				ctx.textBaseline = 'top';
			}
		}
	}

	/** Draws the hover crosshair and the value under the pointer on its own canvas, so pointer moves do not redraw text. */
	_drawHover()
	{
		const ctx = this.ctxHover;
		const dpr = this.dpr;
		ctx.setTransform(1, 0, 0, 1, 0, 0);
		ctx.clearRect(0, 0, this.W, this.H);
		if (this.highlightSid != null)
		{
			// A frame around the highlighted session's rows, with a faint tint.
			let y0 = Infinity, y1 = -Infinity;
			for (const row of this.rows)
				if (row.session.id === this.highlightSid) { y0 = Math.min(y0, row.y0); y1 = Math.max(y1, row.y0 + row.h); }
			if (y1 > y0)
			{
				const lw = Math.max(2, Math.round(2 * dpr));
				ctx.fillStyle = 'rgba(140, 196, 255, 0.10)';
				ctx.fillRect(0, y0, this.W, y1 - y0);
				ctx.strokeStyle = 'rgba(140, 196, 255, 0.9)';
				ctx.lineWidth = lw;
				ctx.strokeRect(lw / 2, y0 + lw / 2, this.W - lw, y1 - y0 - lw);
			}
		}
		if (!this.hover) return;
		ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
		const xDev = Math.floor(this.hover.x * dpr);
		const xCss = (xDev + 0.5) / dpr;
		ctx.strokeStyle = 'rgba(255,255,255,0.45)';
		ctx.lineWidth = 1 / dpr;
		ctx.beginPath();
		ctx.moveTo(xCss, 0);
		ctx.lineTo(xCss, this.H / dpr);
		ctx.stroke();
		const row = this.rowAt(this.hover.y * dpr);
		if (!row || row.collapsed) return;
		const yDev = Math.floor(this.hover.y * dpr);
		const plotTop = row.y0 + row.strip, plotBottom = row.y0 + row.plotH;
		if (yDev < plotTop || yDev >= plotBottom) return;
		const yCss = (yDev + 0.5) / dpr;
		ctx.beginPath();
		ctx.moveTo(0, yCss);
		ctx.lineTo(this.W / dpr, yCss);
		ctx.stroke();
		const msVal = row.lo + (plotBottom - yDev) / (plotBottom - plotTop) * (row.hi - row.lo);
		const t = `${Math.round(msVal)} ms`;
		setFont(ctx, FONT_SMALL);
		ctx.textBaseline = 'top';
		const tw = textWidth(ctx, t);
		const lx = this.hover.x + 8 + tw > this.W / dpr ? this.hover.x - tw - 8 : this.hover.x + 8;
		ctx.fillStyle = 'rgba(0,0,0,0.7)';
		ctx.fillRect(lx - 2, yCss - 14, tw + 4, 13);
		ctx.fillStyle = '#fff';
		ctx.fillText(t, lx, yCss - 13);
	}

	// ------------------------------------------------------------------ zoom animation

	/*
	 * Columns exist only at whole zoom levels (the server aggregates them), so a zoom step cannot be drawn at in-between
	 * levels.  Instead the renderer switches to the new level at once and, for zoomAnimMs, stretches two images
	 * horizontally on the GPU (CSS transforms) to an in-between view that zooms smoothly about the point that stays fixed:
	 * the new level on the main bar canvas, and another zoom level on a second bar layer (see _layer2).  The finer of the
	 * two is shown on top: it is the one that is shrunk, so the coarser one, being stretched, fills the edges around it.
	 * Zooming out, the finer old level keeps its detail on top and fades out at the end.
	 *
	 * Both layers are drawn from the data in every frame, with the rows on screen (this.rows).  So they always agree on
	 * row positions, heights and vertical scales, which move smoothly to the new view's layout (see _setLayoutTarget),
	 * and differ only in horizontal detail.  (A copy of the old image would keep the old layout, and wherever the new
	 * view's scales or rows differ, a seam would run between the two images.)
	 */

	/**
	 * Starts, or during an animation retargets, a zoom animation from `fromView` (the view on screen) to the current view.
	 * `oldMs` is the zoom level before this step.  Picks the level for the second layer among the levels already on screen
	 * (the previous level, and the second layer's): zooming out, the nearest one that is at most as coarse as the view on
	 * screen, which keeps its detail; zooming in, the nearest one at least as coarse, which fills the edges that the new
	 * view, shrunk, leaves open.
	 */
	_beginZoomAnim(fromView, oldMs)
	{
		if (this.drawnRightCol == null) return;
		const a = this.zoomAnim;
		const newMs = this.msPerCol, shownMs = fromView.ms;
		const candidates = [oldMs];
		if (a && a.layerMs != null) candidates.push(a.layerMs);
		let layerMs = null;
		for (const c of candidates)
		{
			if (c === newMs) continue;
			const fits = newMs > shownMs ? c <= shownMs && (layerMs == null || c > layerMs) : c >= shownMs && (layerMs == null || c < layerMs);
			if (fits) layerMs = c;
		}
		// The second layer's view stays put for the whole step, centered on the view the step starts from.  Every view in
		// between is nested between that one and the new one, so a coarser layer centered there covers them all, and a
		// finer one keeps as much detail on screen as it can.
		const W = this.W;
		const layerLc = layerMs == null ? null : Math.floor((fromView.t0 + W * fromView.ms / 2) / layerMs) - Math.floor(W / 2);
		this.zoomAnim = { from: fromView, shown: fromView, start: performance.now(), layerMs, layerLc, onTop: null, layerKey: null };
	}

	_endZoomAnim()
	{
		if (!this.zoomAnim) return;
		this.zoomAnim = null;
		this.bars.style.transform = '';
		if (this.layer2)
		{
			this.layer2.canvas.style.display = 'none';
			this.layer2.canvas.style.opacity = '';
		}
		this.axisDirty = true;
	}

	/**
	 * The second bar layer, sized like the graph, with room for the rows on screen.  Created on first use, with the same
	 * kind of backend as the main layer (both produce identical pixels).
	 */
	_layer2()
	{
		let L = this.layer2;
		if (!L)
		{
			let canvas = document.createElement('canvas');
			canvas.style.cssText = this.bars.style.cssText;
			let backend = this.backend.isGl && glContexts < MAX_GL_CONTEXTS ? GlBars.create(canvas, () => {}) : null;
			if (backend) glContexts++;
			else
			{
				// A canvas that has tried WebGL cannot give a 2D context any more.
				canvas = document.createElement('canvas');
				canvas.style.cssText = this.bars.style.cssText;
				backend = new CpuBars(canvas);
			}
			canvas.style.display = 'none';
			this.bars.before(canvas);
			L = this.layer2 = { canvas, backend, buf: null, bufRows: 0, W: 0, H: 0 };
		}
		const W = this.W, H = this.H;
		if (L.W !== W || L.H !== H)
		{
			L.canvas.width = W;
			L.canvas.height = H;
			L.canvas.style.width = this.bars.style.width;
			L.canvas.style.height = this.bars.style.height;
			L.canvas.style.top = '0px';
			L.backend.resize(W, H);
			L.W = W;
			L.H = H;
			L.buf = null;
		}
		const cap = Math.max(16, Math.ceil((this.rows.length + 1) / 16) * 16);
		if (!L.buf || L.bufRows < cap)
		{
			L.bufRows = cap;
			L.buf = new Uint16Array(cap * W * 4);
			L.reset = true;
		}
		// A new buffer or texture holds nothing yet: the next _drawLayer2 recomputes everything.
		if (L.backend.ensureTexture(W, L.bufRows)) L.reset = true;
		return L;
	}

	/** Places and draws the two layers for this frame of the zoom animation (`lc`: the main view's left column), or ends it. */
	_applyZoomAnim(lc, now, cfg)
	{
		const a = this.zoomAnim;
		const p = Math.min(1, (performance.now() - a.start) / this.zoomAnimMs);
		if (p >= 1)
		{
			this._endZoomAnim();
			return;
		}
		const to = { t0: lc * this.msPerCol, ms: this.msPerCol };
		const from = a.from;
		const e = 1 - Math.pow(1 - p, 3); // ease out: fast at first, so the response to the wheel feels immediate
		// Zoom geometrically about the screen position that shows the same time in both views.  (It is the anchor of the
		// zoom, unless the new view was clamped at the end of the data.)
		const ms = from.ms * Math.pow(to.ms / from.ms, e);
		let t0;
		const dms = from.ms - to.ms;
		if (Math.abs(dms) > to.ms * 1e-9) t0 = from.t0 + (to.t0 - from.t0) / dms * (from.ms - ms);
		else t0 = from.t0 + (to.t0 - from.t0) * e;
		a.shown = { t0, ms };

		const place = (canvas, view) =>
		{
			const k = view.ms / ms, tx = (view.t0 - t0) / ms / this.dpr;
			canvas.style.transform = `translateX(${tx}px) scaleX(${k})`;
		};
		place(this.bars, to);
		if (a.layerMs != null) this._drawLayer2(a, p, now, cfg, place);
		else if (this.layer2) this.layer2.canvas.style.display = 'none';
		this._drawAxis(t0, ms);
	}

	/**
	 * Draws the second layer of a zoom animation: zoom level a.layerMs in the view a.layerLc (see _beginZoomAnim), with
	 * the rows on screen.  On top (when it is the finer level), only the columns that have loaded are drawn, so that the
	 * main layer shows through elsewhere, and it fades out over the end of the animation.  Its columns are only
	 * recomputed when the rows' heights or scales, the data or the pending-reply shading changed, and it is only
	 * repainted when rows also moved; otherwise it is just placed.
	 */
	_drawLayer2(a, p, now, cfg, place)
	{
		const L = this._layer2();
		const W = this.W, m = a.layerMs, lc2 = a.layerLc;
		const onTop = m < this.msPerCol;
		// Own copies of the rows: the pending-reply shading depends on the view.
		const rows = this.rows.map(r => ({ ...r }));
		const pendKey = this._updateRowFrameParams(now, lc2, m, rows);
		const dataKey = `${this.layout.shapeSig}#${dataStore.dataVersion}#${pendKey}#${m}:${lc2}:${onTop ? 1 : 0}:${W}x${this.H}`;
		const paintKey = dataKey + '#' + this.layout.sig;
		if (L.reset)
		{
			L.reset = false;
			a.layerKey = null;
		}
		if (dataKey !== a.layerKey || L.backend.lost)
		{
			a.layerKey = dataKey;
			a.layerPaintKey = paintKey;
			this._computeColumns(this._renderCtx(now, cfg, lc2, m, L.buf, rows), 0, W);
			this.perf.columns += W;
			if (L.backend.isGl) L.backend.upload(L.buf, W, 0, rows.length, 0, W);
			this._paintLayer2(L, rows, m, lc2, onTop);
		}
		else if (paintKey !== a.layerPaintKey)
		{
			a.layerPaintKey = paintKey;
			this._paintLayer2(L, rows, m, lc2, onTop);
		}
		place(L.canvas, { t0: lc2 * m, ms: m });
		L.canvas.style.display = '';
		if (onTop !== a.onTop)
		{
			if (onTop) this.bars.after(L.canvas);
			else this.bars.before(L.canvas);
			a.onTop = onTop;
		}
		const opacity = onTop && p > ZOOM_FADE_FROM ? 1 - (p - ZOOM_FADE_FROM) / (1 - ZOOM_FADE_FROM) : 1;
		L.canvas.style.opacity = opacity < 1 ? String(opacity) : '';
	}

	/** Paints the second layer from its column buffer (see _drawLayer2). */
	_paintLayer2(L, rows, m, lc2, onTop)
	{
		const W = this.W;
		const fp = this._frameParams(lc2, m);
		if (onTop)
		{
			// The loaded columns around the middle (data of this level is not requested any more, and a column without it
			// would hide the main layer's).
			for (const s of dataStore.getSessions(this.channel))
			{
				const first = Math.floor(lc2 / CHUNK_COLS), last = Math.floor((lc2 + W - 1) / CHUNK_COLS);
				const mid = Math.floor((lc2 + Math.floor(W / 2)) / CHUNK_COLS);
				if (!dataStore.isLoaded(s, m, mid))
				{
					fp.voidL = W;
					fp.voidR = -1;
					break;
				}
				let c0 = mid, c1 = mid;
				while (c0 > first && dataStore.isLoaded(s, m, c0 - 1)) c0--;
				while (c1 < last && dataStore.isLoaded(s, m, c1 + 1)) c1++;
				fp.voidL = Math.max(fp.voidL, c0 * CHUNK_COLS - lc2);
				fp.voidR = Math.min(fp.voidR, (c1 + 1) * CHUNK_COLS - 1 - lc2);
			}
		}
		const backend = L.backend;
		if (backend.isGl) backend.draw(fp, rows);
		else backend.render(fp, L.buf, 0, W, rows, 0, this.H);
		this.perf.paints++;
	}

	// ------------------------------------------------------------------ time axis

	/** Draws the time axis for a view whose left edge is at `startMs` and whose columns are `ms` wide (both may be fractional). */
	_drawAxis(startMs, ms)
	{
		const ctx = this.ctxAxis;
		const dpr = this.dpr;
		const W = this.W, H = this.axisH;
		ctx.setTransform(1, 0, 0, 1, 0, 0);
		ctx.fillStyle = '#0b0b10';
		ctx.fillRect(0, 0, W, H);
		ctx.fillStyle = '#3a3a48';
		ctx.fillRect(0, 0, W, 1);

		const pxPerMs = 1 / ms;
		const minSpacingDev = 110 * dpr;
		let interval = AXIS_INTERVALS[AXIS_INTERVALS.length - 1];
		for (const iv of AXIS_INTERVALS) if (iv * pxPerMs >= minSpacingDev) { interval = iv; break; }

		const endMs = startMs + W * ms;
		const tz = -new Date(startMs).getTimezoneOffset() * 60000;
		let t = Math.ceil((startMs + tz) / interval) * interval - tz;
		setFont(ctx, `${Math.round(11 * dpr)}px "Segoe UI", system-ui, sans-serif`);
		ctx.textBaseline = 'middle';
		// Tick labels: positions first, to decide on the date at the left edge.
		const labels = [];
		let firstDateLabelX = Infinity; // left edge of the first label that shows a date
		for (; t <= endMs; t += interval)
		{
			const x = Math.floor((t - startMs) / ms);
			ctx.fillStyle = '#5a5a6a';
			ctx.fillRect(x, 1, 1, Math.round(5 * dpr));
			const { label, isMidnight } = this._axisLabel(t, interval);
			const lx = x + Math.round(3 * dpr), tw = textWidth(ctx, label);
			if (lx + tw > W) continue; // would be cut off at the right edge
			const isDate = isMidnight || interval >= 86400000;
			labels.push({ label, lx, tw, isMidnight, isDate });
			if (isDate && lx < firstDateLabelX) firstDateLabelX = lx;
		}

		// The date of the leftmost ping in view (of the left edge when no ping is in view), as the WinForms UI showed it.
		// Time labels under it give way; a later label that shows a date does not, and then this date is left out.
		let dateEnd = -Infinity;
		let dateLabel = null;
		const pad = Math.round(4 * dpr);
		{
			let tDate = startMs;
			const first = this._earliestStart();
			if (first != null && first > startMs && first < endMs) tDate = first;
			const d = new Date(tDate);
			const label = `${d.getFullYear()}-${d.getMonth() + 1}-${d.getDate()}`;
			const tw = textWidth(ctx, label);
			if (pad + tw + pad * 2 <= firstDateLabelX && pad + tw <= W)
			{
				dateLabel = label;
				dateEnd = pad + tw + pad;
			}
		}
		for (const l of labels)
		{
			if (!l.isDate && l.lx < dateEnd + pad) continue;
			ctx.fillStyle = l.isMidnight ? '#e6e6a0' : '#b4b4c0';
			ctx.fillText(l.label, l.lx, H / 2 + 1);
		}
		if (dateLabel)
		{
			ctx.fillStyle = '#e6e6a0';
			ctx.fillText(dateLabel, pad, H / 2 + 1);
		}

		// Route change ticks.
		for (const s of dataStore.getSessions(this.channel))
		{
			for (const e of s.routeEvents)
			{
				if (e.initial || e.t < startMs || e.t >= endMs) continue;
				const x = Math.floor((e.t - startMs) / ms);
				const configured = e.kind === 'host' && (e.value & HOST_CONFIGURED) !== 0;
				ctx.fillStyle = e.kind === 'addr' ? cssOf(C.marker) : configured ? cssOf(C.hostMarker) : cssOf(C.destMarker);
				const tri = Math.round((configured ? 5.5 : 4) * dpr);
				ctx.beginPath();
				ctx.moveTo(x - tri, 1);
				ctx.lineTo(x + tri + 1, 1);
				ctx.lineTo(x + 0.5, 1 + tri * 1.5);
				ctx.closePath();
				ctx.fill();
			}
		}
	}

	/** Formats an axis tick label.  Date formatting is slow, so labels are cached (the axis redraws as time passes). */
	_axisLabel(t, interval)
	{
		const key = t + ':' + (interval >= 86400000 ? 'd' : interval >= 60000 ? 'm' : 's');
		let v = this.axisLabels.get(key);
		if (v) return v;
		const d = new Date(t);
		const isMidnight = d.getHours() === 0 && d.getMinutes() === 0 && d.getSeconds() === 0;
		let label;
		if (interval >= 86400000) label = AXIS_FMT.day.format(d);
		else if (isMidnight) label = AXIS_FMT.weekday.format(d);
		else if (interval >= 60000) label = AXIS_FMT.minute.format(d);
		else label = AXIS_FMT.second.format(d);
		v = { label, isMidnight };
		if (this.axisLabels.size > 2000) this.axisLabels.clear();
		this.axisLabels.set(key, v);
		return v;
	}

	// ------------------------------------------------------------------ live edge

	/**
	 * CSS x of the left edge of the first column after now, in the view on screen, or null when not monitoring.  Nothing
	 * is drawn right of it: during a zoom animation it is also right of the second layer's newest column.
	 */
	liveEdgeX()
	{
		if (this.liveState() == null) return null;
		const v = this.shownView();
		// The time the bars on screen were drawn for, so that the edge matches their pending area exactly.
		const now = this.frameNow ?? this.opts.serverNow();
		let t = (Math.floor(now / this.msPerCol) + 1) * this.msPerCol;
		if (this.zoomAnim && this.zoomAnim.layerMs != null)
		{
			const ms = this.zoomAnim.layerMs;
			t = Math.max(t, (Math.floor(now / ms) + 1) * ms);
		}
		return Math.ceil((t - v.t0) / v.ms) / this.dpr;
	}

	/**
	 * Paints each row's recent health into a lamp canvas `cssW` wide beside the graph (the live strip): loss among
	 * recent pings whose outcome is final hangs from the top in red, in proportion, like the bars; below it, the average
	 * latency color of recent replies, or gray while replies are overdue.  See SessionData.recentHealth.
	 */
	drawLamps(canvas, cssW)
	{
		const dpr = this.dpr, W = Math.max(1, Math.round(cssW * dpr)), H = this.H;
		if (canvas.width !== W || canvas.height !== H)
		{
			canvas.width = W;
			canvas.height = H;
			canvas.style.width = (W / dpr) + 'px';
			canvas.style.height = (H / dpr) + 'px';
		}
		const ctx = canvas.getContext('2d');
		ctx.clearRect(0, 0, W, H);
		const now = this.opts.serverNow();
		const cfg = sanitizeConfig(this.opts.getConfig());
		const bad = cfg.badThreshold ?? 100, worse = cfg.worseThreshold ?? 200;
		for (const row of this.rows)
		{
			const s = row.session;
			const probed = s.meta.running && !s.meta.paused && !(s.meta.mode === 'trace' && s.meta.destTtl > 0 && row.ttl > s.meta.destTtl);
			if (row.collapsed || !probed) continue;
			const top = row.y0 + row.strip, bottom = row.y0 + row.plotH, h = bottom - top;
			if (h <= 0) continue;
			const lamp = healthLamp(s.recentHealth(row.ttl, now), bad, worse);
			let red = 0;
			if (lamp.lost > 0) red = Math.min(h, Math.max(Math.round(2 * dpr), Math.round(lamp.lost * h)));
			if (red < h)
			{
				ctx.fillStyle = lamp.color;
				ctx.fillRect(0, top + red, W, h - red);
			}
			if (red > 0)
			{
				ctx.fillStyle = LAMP_LOST;
				ctx.fillRect(0, top, W, red);
			}
		}
	}

	// ------------------------------------------------------------------ hit testing

	rowAt(yDev)
	{
		for (const row of this.rows)
			if (yDev >= row.y0 && yDev < row.y0 + row.h) return row;
		return null;
	}

	/**
	 * The statistics (over the view) that a row's label shows, if the row is too short to show them at their usual size;
	 * otherwise null.
	 */
	rowStatsShrunk(row)
	{
		return this.shrunkStats.get(row.key) ?? null;
	}

	/** Describes what is under a CSS-pixel position, for the tooltip. */
	hitTest(cssX, cssY)
	{
		const xDev = Math.floor(cssX * this.dpr), yDev = Math.floor(cssY * this.dpr);
		if (xDev < 0 || xDev >= this.W || yDev < 0 || yDev >= this.H) return null;
		const row = this.rowAt(yDev);
		if (!row) return null;
		const rc = this.drawnRightCol != null ? this.drawnRightCol : this.currentRightCol();
		return this._cellInfo(row, rc - this.W + 1 + xDev, rc - this.W + 1);
	}

	/** What one row shows at the column containing time `t` (for the focus marker's tooltip): see hitTest. */
	columnInfo(t)
	{
		const rc = this.drawnRightCol != null ? this.drawnRightCol : this.currentRightCol();
		const c = Math.floor(t / this.msPerCol);
		return this.rows.filter(row => !row.collapsed).map(row => this._cellInfo(row, c, rc - this.W + 1));
	}

	/** Describes absolute column `c` of a row, in a view whose leftmost column is `lc`. */
	_cellInfo(row, c, lc)
	{
		const xDev = c - lc;
		const ms = this.msPerCol;
		const s = row.session;
		// Whether the session was not monitoring at this column (before it started, after it ended, or in a gap), as the
		// bars show it (see _computeColumns).
		let outside = c < Math.floor(s.meta.startMs / ms) || (s.meta.endMs != null && c > Math.floor(s.meta.endMs / ms));
		if (!outside && s.meta.gaps)
			for (const [g0, g1] of s.meta.gaps)
				if (c >= Math.ceil(g0 / ms) && c <= Math.floor(g1 / ms) - 1) { outside = true; break; }
		let d = this._col(s, ms, row.ttl, c);
		let filled = false;
		if (!d || d.n[d.i] === 0)
		{
			// The same fill-forward rule as the bars (see _fillAllows).
			const maxBack = this._fillLookback();
			const back = this._recentPings(s, ms, row.ttl, c, maxBack);
			if (back.length > 0 && _fillAllows(c, back[0], back[1] ?? -Infinity, back[2] ?? -Infinity, this._fillCols(), maxBack))
			{
				c = back[0];
				d = this._col(s, ms, row.ttl, c);
				filled = true;
			}
		}
		const info = {
			row,
			ttl: row.ttl,
			direct: !!row.direct,
			sessionName: nameAt(s.meta, c * ms),
			startMs: c * ms,
			endMs: (c + 1) * ms,
			msPerCol: ms,
			filled,
			n: 0, lost: 0, min: null, max: null, avg: null, address: null, host: null, multi: false,
			isDestination: false,
			// The gray area at the live edge: pings sent here have not been answered (or timed out) yet.
			pending: !(d && d.n[d.i] > 0) && xDev >= row.pendX0 && xDev <= row.pendX1,
			outside,
		};
		if (d && d.n[d.i] > 0)
		{
			const i = d.i;
			info.n = d.n[i];
			info.lost = d.lost[i];
			const succ = info.n - info.lost;
			if (succ > 0)
			{
				info.min = d.min[i];
				info.max = d.max[i];
				info.avg = d.sum[i] / succ;
			}
			const a = d.addr[i];
			if (a !== ADDR_NONE)
			{
				const ad = s.addresses.get(a);
				info.address = ad ? ad.ip : '?';
				info.host = ad ? ad.host : '';
				info.isDestination = s.isTargetAddr(a);
			}
			info.multi = (d.flags[i] & FLAG_MULTI_ADDR) !== 0;
		}
		// Route events in this column.
		info.events = s.routeEvents.filter(e => !e.initial && e.t >= info.startMs && e.t < info.endMs && (e.kind !== 'addr' || e.ttl === row.ttl))
			.map(e => e.kind === 'dest'
				? `Destination moved to hop ${e.ttl}` + (e.value ? ` (was ${e.value})` : '')
				: e.kind === 'target'
					? `Host now resolves to ${(s.addresses.get(e.value) || {}).ip || '?'}`
					: e.kind === 'host'
						? `${(e.value & HOST_CONFIGURED) ? 'Configuration changed' : 'Host changed'}: now ${(occupantAt(s.meta, e.t) || s.meta).displayName}`
						: `Now answering from ${(s.addresses.get(e.value) || {}).ip || '?'}`);
		return info;
	}
}

/**
 * A row as displayed (see GraphRenderer._layoutFrame): the data of target row `src` and room for this frame's geometry.
 * A plain object of one shape: deriving it with Object.create(src) would turn every freshly computed target row into
 * a prototype, which makes V8 invalidate inline caches all over the renderer.
 */
function displayRow(src)
{
	return {
		key: src.key, session: src.session, ttl: src.ttl, stats: src.stats, votes: src.votes, dominantAddr: src.dominantAddr,
		labelAddr: src.labelAddr, seenMs: src.seenMs, silent: !!src.silent, unreached: !!src.unreached, direct: !!src.direct,
		collapsed: false, y0: 0, h: 0, plotH: 0, strip: 0, stripF: 0, lo: 0, hi: 1, yWorse: 0, yBad: 0, texRow: 0, pendX0: 0, pendX1: -1,
	};
}

/** Easing of layout animations: fast at first, like the zoom animation they usually accompany. */
function layoutEase(p) { return 1 - Math.pow(1 - p, 3); }

/**
 * Row geometry between two layouts (see GraphRenderer._setLayoutTarget).  A row missing from one side has zero height
 * there and otherwise the same geometry, so it grows or shrinks in place.
 */
function lerpGeo(f, g, e)
{
	if (!f) f = { ...g, tot: 0 };
	if (!g) g = { ...f, tot: 0 };
	if (e >= 1) return g;
	return {
		tot: f.tot + (g.tot - f.tot) * e,
		strip: f.strip + (g.strip - f.strip) * e,
		lo: f.lo + (g.lo - f.lo) * e,
		hi: f.hi + (g.hi - f.hi) * e,
		collapsed: g.tot > 0 ? g.collapsed : f.collapsed,
		sid: g.sid,
		ord: g.ord,
	};
}

function newStats()
{
	return { n: 0, lost: 0, succ: 0, sum: 0, min: Infinity, max: -Infinity, last: null, lastCol: -Infinity, seenCol: -Infinity, jitterSum: 0, jitterN: 0, firstAvg: null, prevAvg: null };
}

/** Adds columns [i0, i1] of a hop chunk (whose first column is `base`) to running row statistics. */
function accumulateColumns(h, base, i0, i1, st, votes, recentFrom, recentVotes)
{
	const N = h.n, L = h.lost, S = h.sum, MIN = h.min, MAX = h.max, A = h.addr;
	for (let i = i0; i <= i1; i++)
	{
		const n = N[i];
		if (n === 0) continue;
		const lost = L[i], succ = n - lost;
		st.n += n;
		if (base + i > st.seenCol) st.seenCol = base + i;
		st.lost += lost;
		if (succ === 0) continue;
		st.succ += succ;
		st.sum += S[i];
		if (MIN[i] < st.min) st.min = MIN[i];
		if (MAX[i] > st.max) st.max = MAX[i];
		const avg = S[i] / succ;
		if (base + i > st.lastCol) { st.lastCol = base + i; st.last = succ === 1 ? S[i] : avg; }
		if (st.prevAvg !== null) { st.jitterSum += Math.abs(avg - st.prevAvg); st.jitterN++; }
		else if (st.firstAvg === null) st.firstAvg = avg;
		st.prevAvg = avg;
		const a = A[i];
		if (a !== ADDR_NONE)
		{
			votes.set(a, (votes.get(a) || 0) + succ);
			if (recentVotes !== null && base + i >= recentFrom) recentVotes.set(a, (recentVotes.get(a) || 0) + succ);
		}
	}
}

/** Statistics of a whole hop chunk, cached until the chunk changes. lastCol is relative to the chunk. */
function chunkSummary(h)
{
	if (h.summary && h.summaryVersion === h.version) return h.summary;
	const st = newStats();
	const votes = new Map();
	accumulateColumns(h, 0, 0, CHUNK_COLS - 1, st, votes, 0, null);
	st.votes = votes;
	h.summary = st;
	h.summaryVersion = h.version;
	return st;
}

/** Columns per block summary within a chunk (see accumulateRange). */
const BLOCK_COLS = 16;

/** Statistics of one block of BLOCK_COLS columns of a hop chunk, cached until the chunk changes. lastCol is relative to the chunk. */
function blockSummary(h, b)
{
	if (h.blockVersion !== h.version)
	{
		h.blocks = Array.from({ length: CHUNK_COLS / BLOCK_COLS });
		h.blockVersion = h.version;
	}
	let sm = h.blocks[b];
	if (sm === undefined)
	{
		sm = newStats();
		const votes = new Map();
		accumulateColumns(h, 0, b * BLOCK_COLS, b * BLOCK_COLS + BLOCK_COLS - 1, sm, votes, 0, null);
		sm.votes = votes;
		h.blocks[b] = sm;
	}
	return sm;
}

/**
 * Adds columns [i0, i1] of a hop chunk to running row statistics, using cached block summaries for whole blocks (that
 * do not straddle `recentFrom`) and single columns elsewhere.  The result equals accumulateColumns over the same range.
 */
function accumulateRange(h, base, i0, i1, st, votes, recentFrom, recentVotes)
{
	let i = i0;
	while (i <= i1)
	{
		const b = Math.floor(i / BLOCK_COLS), bStart = b * BLOCK_COLS, bEnd = bStart + BLOCK_COLS - 1;
		if (i === bStart && bEnd <= i1)
		{
			const allRecent = base + bStart >= recentFrom, noneRecent = base + bEnd < recentFrom;
			if (allRecent || noneRecent)
			{
				mergeStats(st, votes, blockSummary(h, b), base, allRecent ? recentVotes : null);
				i = bEnd + 1;
				continue;
			}
		}
		const end = Math.min(i1, bEnd);
		accumulateColumns(h, base, i, end, st, votes, recentFrom, recentVotes);
		i = end + 1;
	}
}

/**
 * Adds a chunk or block summary to running row statistics, as if its columns had been accumulated one by one.  Its
 * address votes also go to `recentVotes` when that is given (all of its columns are in the recent region).
 */
function mergeStats(st, votes, sm, base, recentVotes)
{
	if (sm.n === 0) return;
	st.n += sm.n;
	if (base + sm.seenCol > st.seenCol) st.seenCol = base + sm.seenCol;
	st.lost += sm.lost;
	if (sm.succ === 0) return;
	st.succ += sm.succ;
	st.sum += sm.sum;
	if (sm.min < st.min) st.min = sm.min;
	if (sm.max > st.max) st.max = sm.max;
	if (base + sm.lastCol > st.lastCol) { st.lastCol = base + sm.lastCol; st.last = sm.last; }
	if (st.prevAvg !== null) { st.jitterSum += Math.abs(sm.firstAvg - st.prevAvg); st.jitterN++; }
	else if (st.firstAvg === null) st.firstAvg = sm.firstAvg;
	st.jitterSum += sm.jitterSum;
	st.jitterN += sm.jitterN;
	st.prevAvg = sm.prevAvg;
	for (const [a, v] of sm.votes)
	{
		votes.set(a, (votes.get(a) || 0) + v);
		if (recentVotes) recentVotes.set(a, (recentVotes.get(a) || 0) + v);
	}
}

function mod(a, n)
{
	const m = a % n;
	return m < 0 ? m + n : m;
}

function s_addrIndex(row, addr)
{
	return row.session.addressIndexAtHop(row.ttl, addr);
}

/**
 * Fill-forward rule: an empty column x shows the most recent ping p1 when it lies where no newer ping was due yet.  When
 * the next ping is due is judged from the recent spacing between pings (the smaller of the last two gaps, since one of
 * them may span an outage) plus 10% for timing jitter, and never less than `fillCols` (the current ping interval).  So
 * data recorded before the ping rate was changed keeps its solid bars, while a missing ping still leaves a gap.  Only
 * pings within `maxBack` columns of x count (p2 and p3 are -Infinity when unknown).
 */
function _fillAllows(x, p1, p2, p3, fillCols, maxBack)
{
	const lo = x - maxBack;
	let gap = Infinity;
	if (p2 >= lo) gap = p1 - p2;
	if (p3 >= lo) gap = Math.min(gap, p2 - p3);
	let allow = fillCols;
	if (gap !== Infinity) allow = Math.max(allow, gap - 1 + (gap >= 2 ? Math.ceil(gap * 0.1) : 0));
	return x - p1 <= allow;
}

const CONFIG_NUMBER_DEFAULTS = { badThreshold: 100, worseThreshold: 200, upperLimit: 300, lowerLimit: 0, scalingMethodID: 0 };

/**
 * The configuration with its numeric settings made usable: while the user edits a field it can be empty or not a
 * number (the editor previews every keystroke), and such a value falls back to the default instead of breaking the
 * scale arithmetic.
 */
function sanitizeConfig(cfg)
{
	const out = { ...cfg };
	for (const [key, def] of Object.entries(CONFIG_NUMBER_DEFAULTS))
	{
		const v = out[key];
		out[key] = (typeof v === 'number' && Number.isFinite(v)) ? v
			: (typeof v === 'string' && v.trim() !== '' && Number.isFinite(+v)) ? +v : def;
	}
	return out;
}

/** Shortens text with an ellipsis so that it fits in `maxWidth` (in the context's current font). */
function fitText(ctx, text, maxWidth)
{
	if (!text || textWidth(ctx, text) <= maxWidth) return text;
	let lo = 0, hi = text.length;
	while (lo < hi)
	{
		const mid = (lo + hi + 1) >> 1;
		if (textWidth(ctx, text.slice(0, mid) + '…') <= maxWidth) lo = mid; else hi = mid - 1;
	}
	return text.slice(0, lo).trimEnd() + '…';
}

function formatPct(p)
{
	if (p === 0) return '0%';
	if (p < 0.1) return '<0.1%';
	if (p < 10) return p.toFixed(1) + '%';
	return Math.round(p) + '%';
}
