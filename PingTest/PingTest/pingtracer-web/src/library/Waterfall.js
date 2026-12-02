/**
 * Waterfalls: the compact view of a configuration on the overview page (see ui-roadmap.md).
 *
 * A waterfall is a grid of cells.  Each row is a host (a hop of a traced route, or a host pinged directly) and each
 * column is a slice of time; new columns appear at the right and move left as they age, as in the full graph.  A cell's
 * color says how that host did in that slice: its average round trip time on a green → yellow → orange ramp anchored
 * at the configuration's "bad" and "worse" thresholds (the colors of the full graph's bars at those thresholds), red
 * for lost pings (blended in proportion to the fraction lost), gray for a hop that is not answering pings while the
 * destination is (routers often ignore pings; that is not an outage).
 *
 * Cost model
 * ----------
 * - Every waterfall on the page shares one time scale (ms per column) and one scheduler.  Columns are aligned to
 *   absolute time, so all waterfalls step left together, once per column, and need no animation loop.  A waterfall is
 *   redrawn only when its data changed or a column boundary passed, at most once per animation frame.
 * - A redraw reads the column cache of the DataStore (the same cache the full graph uses, at the waterfall's zoom
 *   level), computes one color per cell, expands the cells to device pixels and copies them to a 2D canvas with one
 *   putImageData.  A few hundred cells per waterfall: microseconds of work.
 * - Canvases are sized in exact device pixels (cells are a whole number of device pixels wide), so the browser
 *   composites them without resampling.
 * - Nothing here touches Vue reactivity; a waterfall reports its one-line summary through a callback.
 */
import dataStore, { CHUNK_COLS, ADDR_NONE } from './DataStore';
import socket from './WebSocketService';

/** Width (and minimum height) of a cell, in CSS pixels; rounded to whole device pixels. */
export const CELL_CSS = 2;
/** Height of a waterfall, in CSS pixels, unless it has too many rows to fit (each row needs at least a cell). */
export const HEIGHT_CSS = 48;
/** Results never fill forward further than this (ms) into columns without results of their own (see _gather). */
const MAX_FILL_MS = 30000;
/** A destination row is this many times as tall as a hop on the way to it. */
const DEST_WEIGHT = 2;

/** Choices of time per column (ms), offered on the overview page. */
export const CELL_DURATIONS = [1000, 2000, 5000, 10000, 30000, 60000, 300000, 900000, 3600000];
export const DEFAULT_CELL_MS = 5000;

const LITTLE_ENDIAN = new Uint8Array(new Uint32Array([1]).buffer)[0] === 1;
/** A color packed for a Uint32Array view of ImageData. */
function pack(r, g, b)
{
	return LITTLE_ENDIAN ? ((255 << 24) | (b << 16) | (g << 8) | r) >>> 0 : ((r << 24) | (g << 16) | (b << 8) | 255) >>> 0;
}

/** Latency ramp stops (RGB); positions come from the configuration's thresholds (see buildRamp). */
const DARK_GREEN = [24, 84, 24];
const GREEN = [64, 150, 64]; // the full graph's color below the "bad" threshold
const OLIVE = [150, 150, 0]; // ... above it
const YELLOW = [240, 230, 0]; // ... above the "worse" threshold
const ORANGE = [255, 120, 0];
const RED = [255, 0, 0]; // lost pings, as in the full graph

export const COLORS = Object.freeze({
	outside: [12, 12, 17], // not monitoring at that time
	empty: [30, 30, 38], // monitoring, but no result in this cell
	silent: [62, 62, 72], // a hop that does not answer pings (while the destination does)
	separator: [0, 0, 0], // between the hosts of a configuration with several
});
const C_OUTSIDE = pack(...COLORS.outside), C_EMPTY = pack(...COLORS.empty), C_SILENT = pack(...COLORS.silent), C_SEP = pack(...COLORS.separator);
const C_LOST = pack(...RED);

const RAMP_SIZE = 1024;
/** Loss fractions are shown in this many steps (see buildRamp). */
const LOSS_STEPS = 16;
const rampCache = new WeakMap();

/**
 * The latency ramp for a configuration: RAMP_SIZE colors from 0 to `top` ms, and the same colors blended toward red for
 * each of LOSS_STEPS loss fractions (lossPacked[(step - 1) * RAMP_SIZE + i]), so drawing a cell never computes a color.
 */
function buildRamp(cfg)
{
	const cached = cfg && rampCache.get(cfg);
	if (cached) return cached;
	const bad = Math.max(1, cfg?.badThreshold ?? 100);
	const worse = Math.max(bad + 1, cfg?.worseThreshold ?? 200);
	const top = Math.max(worse * 1.5, cfg?.upperLimit ?? 300);
	const stops = [[0, DARK_GREEN], [bad / 2, GREEN], [bad, OLIVE], [worse, YELLOW], [top, ORANGE]];
	const rgb = new Uint8Array(RAMP_SIZE * 3);
	const packed = new Uint32Array(RAMP_SIZE);
	let k = 0;
	for (let i = 0; i < RAMP_SIZE; i++)
	{
		const v = i / (RAMP_SIZE - 1) * top;
		while (k < stops.length - 2 && v > stops[k + 1][0]) k++;
		const [v0, c0] = stops[k], [v1, c1] = stops[k + 1];
		const f = Math.max(0, Math.min(1, (v - v0) / (v1 - v0)));
		for (let j = 0; j < 3; j++) rgb[i * 3 + j] = Math.round(c0[j] + (c1[j] - c0[j]) * f);
		packed[i] = pack(rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2]);
	}
	const lossPacked = new Uint32Array(LOSS_STEPS * RAMP_SIZE);
	for (let step = 1; step <= LOSS_STEPS; step++)
		for (let i = 0; i < RAMP_SIZE; i++)
			lossPacked[(step - 1) * RAMP_SIZE + i] = pack(...mixLoss(rgb[i * 3], rgb[i * 3 + 1], rgb[i * 3 + 2], step / LOSS_STEPS));
	const ramp = { rgb, packed, lossPacked, scale: (RAMP_SIZE - 1) / top, bad, worse };
	if (cfg) rampCache.set(cfg, ramp);
	return ramp;
}

/** The CSS color of a latency (and loss fraction) for a configuration, for text and badges outside the canvas. */
export function healthCss(cfg, avg, lossFraction)
{
	const ramp = buildRamp(cfg);
	let r = RED[0], g = RED[1], b = RED[2];
	if (avg != null)
	{
		const i = Math.min(RAMP_SIZE - 1, Math.round(avg * ramp.scale)) * 3;
		[r, g, b] = [ramp.rgb[i], ramp.rgb[i + 1], ramp.rgb[i + 2]];
		if (lossFraction > 0) [r, g, b] = mixLoss(r, g, b, lossFraction);
	}
	return `rgb(${r}, ${g}, ${b})`;
}

/** Blends a latency color toward red by a loss fraction; even light loss shows clearly. */
function mixLoss(r, g, b, f)
{
	const w = 0.35 + 0.65 * Math.min(1, f);
	return [Math.round(r + (RED[0] - r) * w), Math.round(g + (RED[1] - g) * w), Math.round(b + (RED[2] - b) * w)];
}

// Cell kinds.
const K_OUTSIDE = 0, K_EMPTY = 1, K_DATA = 2, K_FILLED = 3;

/**
 * One waterfall: a configuration's sessions (its channel in the DataStore) drawn onto a canvas.  Register it with the
 * scheduler (`waterfalls.add`) to have it drawn.
 */
export class WaterfallView
{
	/**
	 * @param {HTMLCanvasElement} canvas
	 * @param {string} channel  'cfg:<guid>'
	 * @param {(summary: object) => void} onDrawn  called after every redraw with the summary (see _summarize)
	 */
	constructor(canvas, channel, onDrawn)
	{
		this.canvas = canvas;
		this.ctx = canvas.getContext('2d', { alpha: false });
		this.channel = channel;
		this.onDrawn = onDrawn;
		this.cfg = null;
		this.ramp = buildRamp(null);
		this.W = 0;
		this.H = 0;
		this.dpr = 1;
		/** Rows drawn last: { s, ttl, dest, unreached, silent, y0, h } (device pixels). */
		this.rows = [];
		this.cols = 0;
		this.cellW = 1;
		/** Device pixels left of the first column (the width is not always a whole number of cells). */
		this.xOff = 0;
		/** Absolute column number of the rightmost column, and the time per column, of the last redraw. */
		this.rc = 0;
		this.ms = DEFAULT_CELL_MS;
		this.image = null;
		// Per-cell scratch (row-major, rows x cols), reused between redraws.
		this.cap = 0;
		this.kind = null;
		this.n = null;
		this.lost = null;
		this.avg = null;
	}

	setConfig(cfg)
	{
		if (cfg === this.cfg) return;
		this.cfg = cfg;
		this.ramp = buildRamp(cfg);
		waterfalls.invalidate(this);
	}

	/** Sets the width in device pixels (the height follows from the rows). */
	setWidth(W, dpr)
	{
		W = Math.max(1, Math.floor(W));
		if (W === this.W && dpr === this.dpr) return;
		this.W = W;
		this.dpr = dpr;
		waterfalls.invalidate(this);
	}

	destroy()
	{
		waterfalls.remove(this);
		dataStore.forgetViewer(this);
	}

	// ------------------------------------------------------------------ rows

	/** The rows of a session for columns [lc, rc]. */
	_sessionRows(s, ms, lc, rc)
	{
		if (s.meta.mode === 'direct') return [{ s, ttl: 0, dest: true, unreached: false }];
		let maxTtl = 0;
		for (let ci = Math.floor(lc / CHUNK_COLS); ci <= Math.floor(rc / CHUNK_COLS); ci++)
		{
			const hops = dataStore.viewHops(s, ms, ci);
			if (hops) for (const ttl of hops.keys()) if (ttl > maxTtl) maxTtl = ttl;
		}
		const destTtl = s.meta.destTtl || 0;
		const rows = [];
		// Hops that have never answered a ping are left out (they would only ever be gray).
		const last = destTtl || maxTtl;
		let lastReplied = 0;
		for (let ttl = 1; ttl <= last; ttl++)
		{
			if (ttl === destTtl || s.repliedTtls.has(ttl))
			{
				rows.push({ s, ttl, dest: ttl === destTtl, unreached: false });
				lastReplied = ttl;
			}
		}
		// The destination has not answered (yet): the first hop beyond the last one that answers stands for it, as in the
		// full graph, since "destination not reached" is the most important thing to show.
		if (!destTtl && maxTtl > lastReplied)
			rows.push({ s, ttl: lastReplied + 1, dest: true, unreached: true });
		return rows;
	}

	/** Assigns each row its device-pixel position; returns the total height. */
	_layoutRows(rows, sessionCount)
	{
		const cw = this.cellW;
		const R = rows.length;
		if (R === 0) return Math.max(cw, Math.round(HEIGHT_CSS * this.dpr));
		// A line between the hosts of a configuration with several, when the rows are tall enough to spare it.
		const want = Math.round(HEIGHT_CSS * this.dpr);
		const sepPx = sessionCount > 1 && (want - (sessionCount - 1)) / R >= 3 ? 1 : 0;
		const seps = sepPx * (sessionCount - 1);
		const avail = Math.max(want - seps, R * cw);
		const hasHops = rows.some(r => !r.dest);
		const weights = rows.map(r => (r.dest && hasHops ? DEST_WEIGHT : 1));
		const total = weights.reduce((a, b) => a + b, 0);
		const hs = weights.map(w => Math.max(cw, Math.floor(avail * w / total)));
		let left = avail - hs.reduce((a, b) => a + b, 0);
		// Spread the remainder (or take back the excess), destinations first.
		const order = rows.map((r, i) => i).sort((a, b) => weights[b] - weights[a]);
		for (let k = 0; left !== 0 && k < 10000; k++)
		{
			const i = order[k % R];
			if (left > 0) { hs[i]++; left--; }
			else if (hs[i] > cw) { hs[i]--; left++; }
		}
		let y = 0;
		for (let i = 0; i < R; i++)
		{
			if (i > 0 && rows[i].s !== rows[i - 1].s) y += sepPx;
			rows[i].y0 = y;
			rows[i].h = hs[i];
			y += hs[i];
		}
		return y;
	}

	// ------------------------------------------------------------------ drawing

	/** Redraws for time `now` (server clock) at `ms` per column. */
	draw(now, ms)
	{
		if (this.W <= 0) return;
		const dpr = this.dpr;
		const cw = this.cellW = Math.max(1, Math.round(CELL_CSS * dpr));
		const cols = this.cols = Math.max(1, Math.floor(this.W / cw));
		this.xOff = this.W - cols * cw;
		const rc = Math.floor(now / ms), lc = rc - cols + 1;
		this.rc = rc;
		this.ms = ms;

		const sessions = dataStore.getSessions(this.channel);
		const rows = [];
		let sessionCount = 0;
		for (const s of sessions)
		{
			dataStore.ensure(s.id, ms, lc, rc, now, this, false);
			const sr = this._sessionRows(s, ms, lc, rc);
			if (sr.length > 0) sessionCount++;
			rows.push(...sr);
		}
		const H = this._layoutRows(rows, sessionCount);
		this.rows = rows;

		this._gather(rows, lc, cols, ms);
		this._paint(rows, cols, H);
		if (this.onDrawn) this.onDrawn(this._summarize(rows, cols, now));
	}

	/** Reads every cell's statistics into the scratch arrays, filling short gaps forward. */
	_gather(rows, lc, cols, ms)
	{
		const need = rows.length * cols;
		if (this.cap < need)
		{
			this.cap = Math.max(need, this.cap * 2);
			this.kind = new Uint8Array(this.cap);
			this.n = new Uint16Array(this.cap);
			this.lost = new Uint16Array(this.cap);
			this.avg = new Float32Array(this.cap);
		}
		const K = this.kind, N = this.n, L = this.lost, A = this.avg;
		for (let r = 0; r < rows.length; r++)
		{
			const row = rows[r], s = row.s, ttl = row.ttl, base = r * cols;
			const startMs = s.meta.startMs, endMs = s.meta.endMs;
			const gaps = s.meta.gaps || [];
			// A result fills the following columns up to one ping interval later, so slow pings at a fine time scale still
			// make a solid row (and the newest column does not flicker empty after each column boundary).  A row probed less
			// often than that (the route tracer probes an unreached destination only every few intervals) fills up to the
			// spacing of its last two results, within reason.
			const fillBase = Math.max(1, Math.ceil((s.meta.intervalMs || 1000) / ms));
			const fillMax = Math.max(fillBase, Math.ceil(MAX_FILL_MS / ms));
			let fill = fillBase;
			let lastX = -Infinity, lN = 0, lLost = 0, lAvg = 0;
			let succ = 0;
			let gi = 0;
			let x = 0;
			while (x < cols)
			{
				const ci = Math.floor((lc + x) / CHUNK_COLS);
				let i = lc + x - ci * CHUNK_COLS;
				const iEnd = Math.min(CHUNK_COLS, i + (cols - x));
				const hops = dataStore.viewHops(s, ms, ci);
				const h = hops ? hops.get(ttl) || null : null;
				for (; i < iEnd; i++, x++)
				{
					const o = base + x;
					const t0 = (lc + x) * ms, t1 = t0 + ms;
					const n = h !== null ? h.n[i] : 0;
					if (n > 0)
					{
						const lost = h.lost[i];
						const avg = n > lost ? h.sum[i] / (n - lost) : 0;
						K[o] = K_DATA; N[o] = n; L[o] = lost; A[o] = avg;
						fill = lastX === -Infinity ? fillBase : Math.max(fillBase, Math.min(fillMax, x - lastX));
						lastX = x; lN = n; lLost = lost; lAvg = avg;
						succ += n - lost;
						continue;
					}
					while (gi < gaps.length && gaps[gi][1] <= t0) gi++;
					const inGap = gi < gaps.length && gaps[gi][0] <= t0 && t1 <= gaps[gi][1];
					if (t1 <= startMs || (endMs != null && t0 >= endMs) || inGap)
					{
						K[o] = K_OUTSIDE;
						lastX = -Infinity;
						fill = fillBase;
					}
					else if (x - lastX <= fill)
					{
						K[o] = K_FILLED; N[o] = lN; L[o] = lLost; A[o] = lAvg;
					}
					else K[o] = K_EMPTY;
				}
			}
			row.succ = succ;
		}
		// A hop with no replies in view while its destination answers is ignoring pings: gray, not red.
		const destOk = new Set();
		for (const row of rows) if (row.dest && row.succ > 0) destOk.add(row.s);
		for (const row of rows) row.silent = !row.dest && row.succ === 0 && destOk.has(row.s);
	}

	/** Colors the cells and copies them to the canvas. */
	_paint(rows, cols, H)
	{
		const W = this.W, cw = this.cellW, xOff = this.xOff;
		if (this.canvas.width !== W || this.canvas.height !== H || !this.image)
		{
			this.canvas.width = W;
			this.canvas.height = H;
			this.canvas.style.width = (W / this.dpr) + 'px';
			this.canvas.style.height = (H / this.dpr) + 'px';
			this.image = this.ctx.createImageData(W, H);
			this.px = new Uint32Array(this.image.data.buffer);
		}
		this.H = H;
		const px = this.px;
		if (rows.length === 0) px.fill(C_OUTSIDE);
		const K = this.kind, N = this.n, L = this.lost, A = this.avg;
		const { packed, lossPacked, scale } = this.ramp;
		for (let r = 0; r < rows.length; r++)
		{
			const row = rows[r], base = r * cols;
			const line = row.y0 * W;
			if (xOff > 0) px.fill(C_OUTSIDE, line, line + xOff);
			for (let x = 0; x < cols; x++)
			{
				const o = base + x;
				const k = K[o];
				let c;
				if (k === K_OUTSIDE) c = C_OUTSIDE;
				else if (k === K_EMPTY) c = C_EMPTY;
				else
				{
					const n = N[o], lost = L[o];
					if (lost >= n) c = row.silent ? C_SILENT : C_LOST;
					else
					{
						const li = Math.min(RAMP_SIZE - 1, Math.round(A[o] * scale));
						if (lost === 0) c = packed[li];
						else c = lossPacked[(Math.max(1, Math.round(lost / n * LOSS_STEPS)) - 1) * RAMP_SIZE + li];
					}
				}
				// Cells are a few pixels wide: a plain loop beats fill()'s call overhead.
				for (let p = line + xOff + x * cw, pEnd = p + cw; p < pEnd; p++) px[p] = c;
			}
			// The other lines of the row are copies of its first, then any separator lines below it.
			for (let y = 1; y < row.h; y++) px.copyWithin(line + y * W, line, line + W);
			const next = r + 1 < rows.length ? rows[r + 1].y0 : H;
			if (next > row.y0 + row.h) px.fill(C_SEP, (row.y0 + row.h) * W, next * W);
		}
		this.ctx.putImageData(this.image, 0, 0);
	}

	/**
	 * The card's one-line summary: for the destinations, the recent average round trip time (the worst of them, with
	 * several) and the loss over the columns in view.
	 */
	_summarize(rows, cols, now)
	{
		const K = this.kind, N = this.n, L = this.lost;
		let n = 0, lost = 0, avg = null, overdue = false, recentLoss = 0, dests = 0;
		for (let r = 0; r < rows.length; r++)
		{
			const row = rows[r];
			if (!row.dest) continue;
			dests++;
			for (let x = 0, o = r * cols; x < cols; x++, o++)
				if (K[o] === K_DATA) { n += N[o]; lost += L[o]; }
			const h = row.s.recentHealth(row.ttl, now);
			if (!h) continue;
			if (h.avg != null && (avg === null || h.avg > avg)) avg = h.avg;
			if (h.overdue) overdue = true;
			if (h.n > 0) recentLoss = Math.max(recentLoss, h.lost / h.n);
		}
		return { dests, rows: rows.length, n, lost, avg, overdue, recentLoss, spanMs: cols * this.ms };
	}

	// ------------------------------------------------------------------ hit testing

	/** The cell under a point (CSS pixels from the canvas's top left), or null. */
	hit(xCss, yCss)
	{
		const x = xCss * this.dpr, y = yCss * this.dpr;
		const col = Math.floor((x - this.xOff) / this.cellW);
		if (col < 0 || col >= this.cols) return null;
		const row = this.rows.find(r => y >= r.y0 && y < r.y0 + r.h);
		if (!row) return null;
		return { row, c: this.rc - this.cols + 1 + col };
	}

	/** What a tooltip says about a cell (see hit). */
	describe({ row, c })
	{
		const s = row.s, ms = this.ms;
		const ci = Math.floor(c / CHUNK_COLS), i = c - ci * CHUNK_COLS;
		const hops = dataStore.viewHops(s, ms, ci);
		const h = hops ? hops.get(row.ttl) : null;
		const n = h ? h.n[i] : 0;
		const addrId = h && n > 0 ? h.addr[i] : ADDR_NONE;
		const a = addrId !== ADDR_NONE ? s.addresses.get(addrId) : null;
		let host;
		if (row.ttl === 0) host = s.meta.displayName + (s.meta.target && s.meta.target !== s.meta.displayName ? ` [${s.meta.target}]` : '');
		else if (row.unreached) host = `${s.meta.target || s.meta.displayName}: not reached`;
		else if (a) host = a.host ? `${a.host} [${a.ip}]` : a.ip;
		else host = this._hopName(row) || 'No reply';
		const sessions = dataStore.getSessions(this.channel);
		const title = row.ttl === 0 ? host : `Hop ${row.ttl}${row.dest ? ' (destination)' : ''}: ${host}`;
		const out = { title, group: sessions.length > 1 && row.ttl !== 0 ? s.meta.displayName : null, startMs: c * ms, endMs: (c + 1) * ms, n };
		if (n > 0)
		{
			const lost = h.lost[i], succ = n - lost;
			out.lost = lost;
			if (succ > 0)
			{
				out.avg = h.sum[i] / succ;
				out.min = h.min[i];
				out.max = h.max[i];
			}
		}
		out.silent = row.silent;
		return out;
	}

	/** The address a hop answered from most recently (for a cell without replies). */
	_hopName(row)
	{
		const list = row.s.hopAddresses.get(row.ttl);
		const a = list && list.length > 0 ? row.s.addresses.get(list[list.length - 1]) : null;
		return a ? (a.host ? `${a.host} [${a.ip}]` : a.ip) : null;
	}
}

/**
 * Draws every waterfall on the page: one time scale, one frame callback, redrawing only the waterfalls that need it
 * (new data in their channel, a resize, or a column boundary passing).
 */
class WaterfallScheduler
{
	constructor()
	{
		/** @type {Set<WaterfallView>} */
		this.views = new Set();
		this.dirty = new Set();
		this.ms = DEFAULT_CELL_MS;
		this.raf = 0;
		this.tickTimer = 0;
		this.unsubscribe = null;
		/** Timing of recent frames, for diagnostics (window.__waterfalls.perf). */
		this.perf = { frames: 0, drawn: 0, lastMs: 0, maxMs: 0, totalMs: 0 };
	}

	add(view)
	{
		this.views.add(view);
		if (!this.unsubscribe) this.unsubscribe = dataStore.subscribe(ch => this._onData(ch));
		this._scheduleTick();
		this.invalidate(view);
	}

	remove(view)
	{
		this.views.delete(view);
		this.dirty.delete(view);
		if (this.views.size === 0)
		{
			if (this.unsubscribe) this.unsubscribe();
			this.unsubscribe = null;
			clearTimeout(this.tickTimer);
			this.tickTimer = 0;
		}
	}

	setMsPerCol(ms)
	{
		if (ms === this.ms) return;
		this.ms = ms;
		for (const v of this.views) this.dirty.add(v);
		this._scheduleTick();
		this._request();
	}

	invalidate(view)
	{
		if (!this.views.has(view)) return;
		this.dirty.add(view);
		this._request();
	}

	_onData(change)
	{
		if (change.type === 'columns')
		{
			if (change.msPerCol !== this.ms) return; // another zoom level (a full graph's)
			const s = dataStore.sessions.get(change.sessionId);
			if (s) this._invalidateChannel(s.channel);
		}
		else if (change.type === 'meta') this._invalidateChannel(change.channel);
	}

	_invalidateChannel(channel)
	{
		for (const v of this.views) if (channel == null || v.channel === channel) this.dirty.add(v);
		this._request();
	}

	/** Redraws everything when the next column begins. */
	_scheduleTick()
	{
		clearTimeout(this.tickTimer);
		if (this.views.size === 0) return;
		const now = socket.serverNow();
		const next = (Math.floor(now / this.ms) + 1) * this.ms;
		this.tickTimer = setTimeout(() =>
		{
			for (const v of this.views) this.dirty.add(v);
			this._request();
			this._scheduleTick();
		}, Math.max(10, next - now + 5));
	}

	_request()
	{
		if (this.raf || this.dirty.size === 0) return;
		this.raf = requestAnimationFrame(() => this._frame());
	}

	_frame()
	{
		this.raf = 0;
		const t0 = performance.now();
		const now = socket.serverNow();
		const list = [...this.dirty];
		this.dirty.clear();
		for (const v of list)
		{
			try { v.draw(now, this.ms); }
			catch (err) { console.error('Waterfall redraw failed', err); }
		}
		const dt = performance.now() - t0;
		const p = this.perf;
		p.frames++;
		p.drawn += list.length;
		p.lastMs = dt;
		p.totalMs += dt;
		if (dt > p.maxMs) p.maxMs = dt;
	}

	/** Redraws every waterfall now, `times` times over; returns the average milliseconds per pass (for diagnostics). */
	benchmark(times = 100)
	{
		const now = socket.serverNow();
		const t0 = performance.now();
		for (let k = 0; k < times; k++) for (const v of this.views) v.draw(now, this.ms);
		return { views: this.views.size, msPerPass: (performance.now() - t0) / times };
	}
}

export const waterfalls = new WaterfallScheduler();
if (typeof window !== 'undefined') window.__waterfalls = waterfalls;
