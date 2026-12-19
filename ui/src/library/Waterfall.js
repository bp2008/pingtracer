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
 * - Every waterfall on the page shares one time scale (ms per column, or several for a stepped scale whose older columns
 *   cover more time; see SCALES) and one scheduler.  Columns are aligned to absolute time, so all waterfalls step left
 *   together, once per (newest) column, and need no animation loop.  A waterfall is redrawn only when its data changed
 *   or a column boundary passed, at most once per animation frame.
 * - A redraw reads the column cache of the DataStore (the same cache the full graph uses, at the waterfall's zoom
 *   levels), computes one color per cell, expands the cells to device pixels and copies them to a 2D canvas with one
 *   putImageData.  A few hundred cells per waterfall: microseconds of work.
 * - Canvases are sized in exact device pixels (cells are a whole number of device pixels wide), so the browser
 *   composites them without resampling.
 * - Nothing here touches Vue reactivity; a waterfall reports its one-line summary through a callback.
 */
import dataStore, { CHUNK_COLS, ADDR_NONE, everTraced, hostAt, nameAt } from './DataStore';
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

/**
 * Time scales of the overview.  A scale is a list of column durations (ms), newest (rightmost) first.  With one, every
 * column covers the same time.  With several ("stepped"), the columns are split evenly between them and older columns
 * cover more time, each duration a whole multiple of the one before it (so the columns of every level line up; see
 * planColumns).
 */
export const SCALES = [
	...CELL_DURATIONS.map(ms => ({ id: String(ms), levels: [ms] })),
	{ id: 'step-1s-1m', levels: [1000, 5000, 10000, 30000, 60000] },
	{ id: 'step-1s-1h', levels: [1000, 5000, 30000, 60000, 300000, 900000, 3600000] },
	{ id: 'step-5s-15m', levels: [5000, 30000, 60000, 300000, 900000] },
	{ id: 'step-1m-1h', levels: [60000, 300000, 900000, 3600000] },
];
export const DEFAULT_SCALE = SCALES.find(s => s.id === String(DEFAULT_CELL_MS));

export function scaleById(id)
{
	return SCALES.find(s => s.id === String(id)) || DEFAULT_SCALE;
}

/** How many columns each level of a scale gets, newest level first: an even split, the remainder to the oldest. */
export function columnsPerLevel(levels, cols)
{
	const L = Math.max(1, Math.min(levels.length, cols));
	const per = Math.floor(cols / L);
	const out = new Array(L).fill(per);
	out[L - 1] += cols - per * L;
	return out;
}

/** The time a waterfall of `cols` columns shows at a scale (approximately: the oldest column moves in steps). */
export function scaleSpanMs(levels, cols)
{
	return columnsPerLevel(levels, cols).reduce((sum, n, k) => sum + n * levels[k], 0);
}

/**
 * Places the columns of a scale: segments of whole columns of one level each, right to left.  The time from the newest
 * column back to the start of a segment is always a whole number of that segment's columns, but rarely of the next,
 * coarser level's: the time between them, less than one coarser column, is that level's newest column, still filling
 * up (as the newest column of all is), made from the finer level's columns.  So the segments cover time without gaps or
 * overlaps, and a column moves left by one cell each time a column of its own level completes.
 *
 * @returns {{ ms, lc, rc, x0, partial: null | { x, ms, a, b, t0, t1 } }[]}  newest first; screen columns x0.. hold
 *   columns lc..rc at `ms` per column, and a partial newest column at screen column `x` is made of columns a..b at the
 *   finer level `partial.ms` and covers [t0, t1).
 */
export function planColumns(levels, cols, now)
{
	const counts = columnsPerLevel(levels, cols);
	const segs = [];
	let x1 = cols; // screen column after the segment
	let B = 0; // start time of the segment placed last
	for (let k = 0; k < counts.length; k++)
	{
		const ms = levels[k];
		let n = counts[k], rc, partial = null;
		if (k === 0) rc = Math.floor(now / ms);
		else
		{
			const P = Math.floor(B / ms) * ms;
			if (P < B && n > 0)
			{
				const m = levels[k - 1];
				partial = { x: x1 - 1, ms: m, a: P / m, b: B / m - 1, t0: P, t1: B };
				n--;
				x1--;
			}
			rc = P / ms - 1;
		}
		const lc = rc - n + 1;
		segs.push({ ms, lc, rc, x0: x1 - n, partial });
		x1 -= n;
		B = lc * ms;
	}
	return segs;
}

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
		/** Where the columns of the last redraw came from (see planColumns). */
		this.segs = [];
		/** One key per zoom level for DataStore.ensure, which keeps only the chunks of each viewer's latest call. */
		this.levelViewers = new Map();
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
		for (const v of this.levelViewers.values()) dataStore.forgetViewer(v);
		this.levelViewers.clear();
	}

	_viewerFor(ms)
	{
		let v = this.levelViewers.get(ms);
		if (!v) this.levelViewers.set(ms, v = { ms });
		return v;
	}

	// ------------------------------------------------------------------ rows

	/** The rows of a session for the columns of `ranges` ({ ms, lo, hi }). */
	_sessionRows(s, ranges)
	{
		let maxTtl = 0;
		for (const { ms, lo, hi } of ranges)
		{
			for (let ci = Math.floor(lo / CHUNK_COLS); ci <= Math.floor(hi / CHUNK_COLS); ci++)
			{
				const hops = dataStore.viewHops(s, ms, ci);
				if (hops) for (const ttl of hops.keys()) if (ttl > maxTtl) maxTtl = ttl;
			}
		}
		// A host pinged directly is in row 1; but where the slot had a traced route in view, its rows are hops.
		if (s.meta.mode === 'direct' && !(everTraced(s.meta) && maxTtl > 1)) return [{ s, ttl: 1, dest: true, direct: true, unreached: false }];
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

	/** Redraws for time `now` (server clock) at a time scale (a list of column durations; see SCALES). */
	draw(now, levels)
	{
		if (this.W <= 0) return;
		const dpr = this.dpr;
		const cw = this.cellW = Math.max(1, Math.round(CELL_CSS * dpr));
		const cols = this.cols = Math.max(1, Math.floor(this.W / cw));
		this.xOff = this.W - cols * cw;
		const segs = this.segs = planColumns(levels, cols, now);
		// The columns needed of each level: its segment, and the finer columns that make up the next segment's partial one.
		const ranges = segs.map(g => ({ ms: g.ms, lo: g.lc, hi: g.rc }));
		for (let k = 1; k < segs.length; k++)
			if (segs[k].partial) ranges[k - 1].lo = Math.min(ranges[k - 1].lo, segs[k].partial.a);

		const sessions = dataStore.getSessions(this.channel);
		const rows = [];
		let sessionCount = 0;
		for (const s of sessions)
		{
			for (const r of ranges)
				if (r.hi >= r.lo) dataStore.ensure(s.id, r.ms, r.lo, r.hi, now, this._viewerFor(r.ms), false);
			const sr = this._sessionRows(s, ranges);
			if (sr.length > 0) sessionCount++;
			rows.push(...sr);
		}
		const H = this._layoutRows(rows, sessionCount);
		this.rows = rows;

		this._gather(rows, segs, cols);
		this._paint(rows, cols, H);
		if (this.onDrawn) this.onDrawn(this._summarize(rows, cols, now));
	}

	/** Combines columns a..b of a hop at a zoom level (for a partial column); null if none has results. */
	static _combine(s, ttl, ms, a, b)
	{
		let n = 0, lost = 0, sum = 0, min = Infinity, max = 0, addr = ADDR_NONE;
		for (let c = a; c <= b; c++)
		{
			const ci = Math.floor(c / CHUNK_COLS), i = c - ci * CHUNK_COLS;
			const hops = dataStore.viewHops(s, ms, ci);
			const h = hops ? hops.get(ttl) : null;
			if (!h || h.n[i] === 0) continue;
			n += h.n[i];
			lost += h.lost[i];
			if (h.n[i] > h.lost[i])
			{
				sum += h.sum[i];
				if (h.min[i] < min) min = h.min[i];
				if (h.max[i] > max) max = h.max[i];
				if (h.addr[i] !== ADDR_NONE) addr = h.addr[i];
			}
		}
		return n > 0 ? { n, lost, sum, min, max, addr } : null;
	}

	/** Reads every cell's statistics into the scratch arrays, filling short gaps forward. */
	_gather(rows, segs, cols)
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
			const intervalMs = s.meta.intervalMs || 1000;
			// A result fills the following columns up to one ping interval later (rounded up to whole columns), so slow pings
			// at a fine time scale still make a solid row (and the newest column does not flicker empty after each column
			// boundary).  A row probed less often than that (the route tracer probes an unreached destination only every few
			// intervals) fills up to the spacing of its last two results, within reason.
			let lastT0 = -Infinity, lastEnd = -Infinity, spacing = 0, lN = 0, lLost = 0, lAvg = 0;
			let succ = 0;
			let gi = 0;
			// Columns without results of their own: outside the session (or in a gap), filled forward, or empty.
			const noResult = (o, t0, t1, fillBase, fillMax) =>
			{
				while (gi < gaps.length && gaps[gi][1] <= t0) gi++;
				const inGap = gi < gaps.length && gaps[gi][0] <= t0 && t1 <= gaps[gi][1];
				if (t1 <= startMs || (endMs != null && t0 >= endMs) || inGap)
				{
					K[o] = K_OUTSIDE;
					lastEnd = lastT0 = -Infinity;
					spacing = 0;
				}
				else if (t0 - lastEnd < Math.max(fillBase, Math.min(fillMax, spacing)))
				{
					K[o] = K_FILLED; N[o] = lN; L[o] = lLost; A[o] = lAvg;
				}
				else K[o] = K_EMPTY;
			};
			// Segments oldest first, so results fill forward in time.
			for (let k = segs.length - 1; k >= 0; k--)
			{
				const seg = segs[k], ms = seg.ms;
				const fillBase = Math.ceil(intervalMs / ms) * ms;
				const fillMax = Math.max(fillBase, Math.ceil(MAX_FILL_MS / ms) * ms);
				const lc = seg.lc, x0 = seg.x0, xEnd = x0 + (seg.rc - lc + 1);
				let x = x0;
				while (x < xEnd)
				{
					const ci = Math.floor((lc + x - x0) / CHUNK_COLS);
					let i = lc + x - x0 - ci * CHUNK_COLS;
					const iEnd = Math.min(CHUNK_COLS, i + (xEnd - x));
					const hops = dataStore.viewHops(s, ms, ci);
					const h = hops ? hops.get(ttl) || null : null;
					for (; i < iEnd; i++, x++)
					{
						const o = base + x;
						const t0 = (lc + x - x0) * ms;
						const n = h !== null ? h.n[i] : 0;
						if (n > 0)
						{
							const lost = h.lost[i];
							const avg = n > lost ? h.sum[i] / (n - lost) : 0;
							K[o] = K_DATA; N[o] = n; L[o] = lost; A[o] = avg;
							spacing = lastT0 === -Infinity ? 0 : t0 - lastT0;
							lastT0 = t0; lastEnd = t0 + ms; lN = n; lLost = lost; lAvg = avg;
							succ += n - lost;
						}
						else noResult(o, t0, t0 + ms, fillBase, fillMax);
					}
				}
				const p = seg.partial;
				if (p)
				{
					const o = base + p.x;
					const st = WaterfallView._combine(s, ttl, p.ms, p.a, p.b);
					if (st)
					{
						const avg = st.n > st.lost ? st.sum / (st.n - st.lost) : 0;
						K[o] = K_DATA; N[o] = Math.min(0xFFFF, st.n); L[o] = Math.min(0xFFFF, st.lost); A[o] = avg;
						spacing = lastT0 === -Infinity ? 0 : p.t0 - lastT0;
						lastT0 = p.t0; lastEnd = p.t1; lN = N[o]; lLost = L[o]; lAvg = avg;
						succ += st.n - st.lost;
					}
					else noResult(o, p.t0, p.t1, fillBase, fillMax);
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
		let n = 0, lost = 0, avg = null, overdue = false, recentLoss = 0, recentN = 0, dests = 0;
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
			recentN += h.n;
		}
		const segs = this.segs, first = segs[0], last = segs[segs.length - 1];
		const spanMs = (first.rc + 1) * first.ms - (last.rc >= last.lc ? last.lc * last.ms : last.partial ? last.partial.t0 : (last.rc + 1) * last.ms);
		// recentN: recent pings whose outcome is final (until there are some, no reply yet does not mean "not answering").
		return { dests, rows: rows.length, n, lost, avg, overdue, recentLoss, recentN, spanMs };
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
		for (const g of this.segs)
		{
			if (g.partial && g.partial.x === col) return { row, ms: g.partial.ms, a: g.partial.a, b: g.partial.b, t0: g.partial.t0, t1: g.partial.t1 };
			if (col >= g.x0 && col <= g.x0 + g.rc - g.lc)
			{
				const c = g.lc + col - g.x0;
				return { row, ms: g.ms, a: c, b: c, t0: c * g.ms, t1: (c + 1) * g.ms };
			}
		}
		return null;
	}

	/** What a tooltip says about a cell (see hit). */
	describe({ row, ms, a: ca, b: cb, t0, t1 })
	{
		const s = row.s;
		const st = WaterfallView._combine(s, row.ttl, ms, ca, cb);
		const n = st ? st.n : 0;
		const addrId = st ? st.addr : ADDR_NONE;
		const a = addrId !== ADDR_NONE ? s.addresses.get(addrId) : null;
		// The slot's host may have changed since: name the one it had then.
		const name = nameAt(s.meta, t1 - 1);
		let host;
		if (row.direct) host = name + (name === s.meta.displayName && s.meta.target && s.meta.target !== name ? ` [${s.meta.target}]` : '');
		else if (row.unreached) host = `${hostAt(s.meta, t1 - 1)}: not reached`;
		else if (a) host = a.host ? `${a.host} [${a.ip}]` : a.ip;
		else host = this._hopName(row) || 'No reply';
		const sessions = dataStore.getSessions(this.channel);
		const title = row.direct ? host : `Hop ${row.ttl}${row.dest ? ' (destination)' : ''}: ${host}`;
		const out = { title, group: sessions.length > 1 && !row.direct ? name : null, startMs: t0, endMs: t1, n };
		if (n > 0)
		{
			const succ = n - st.lost;
			out.lost = st.lost;
			if (succ > 0)
			{
				out.avg = st.sum / succ;
				out.min = st.min;
				out.max = st.max;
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
		/** The time scale: column durations, newest first (see SCALES); the newest sets when columns step. */
		this.levels = DEFAULT_SCALE.levels;
		this.levelSet = new Set(this.levels);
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

	setScale(levels)
	{
		if (levels.length === this.levels.length && levels.every((ms, k) => ms === this.levels[k])) return;
		this.levels = levels;
		this.levelSet = new Set(levels);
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
			if (!this.levelSet.has(change.msPerCol)) return; // another zoom level (a full graph's)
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

	/** Redraws everything when the next column begins (the newest level's: coarser columns step on its boundaries too). */
	_scheduleTick()
	{
		clearTimeout(this.tickTimer);
		if (this.views.size === 0) return;
		const now = socket.serverNow();
		const ms = this.levels[0];
		const next = (Math.floor(now / ms) + 1) * ms;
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
			try { v.draw(now, this.levels); }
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
		for (let k = 0; k < times; k++) for (const v of this.views) v.draw(now, this.levels);
		return { views: this.views.size, msPerPass: (performance.now() - t0) / times };
	}
}

export const waterfalls = new WaterfallScheduler();
if (typeof window !== 'undefined') window.__waterfalls = waterfalls;
