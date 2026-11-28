<template>
	<div class="graph-view" ref="root" tabindex="0" @wheel.prevent="onWheel" @keydown="onKeyDown">
		<div class="plot" ref="plot"
			@pointerdown="onPointerDown" @pointermove="onPointerMove" @pointerup="onPointerUp"
			@pointercancel="onPointerCancel" @pointerleave="onPointerLeave">
			<div ref="focusMarker" class="focus-marker" style="display: none"><span ref="focusLabel" class="focus-label"></span></div>
			<div v-if="hint" class="zoom-hint" :style="{ left: hint.x + 'px', top: hint.y + 'px' }">Click a spot to zoom in on it</div>
			<div v-if="tip" class="tooltip" :style="tipStyle">
				<div class="tip-title">{{ tip.title }}</div>
				<div class="tip-time">{{ tip.time }}</div>
				<div v-if="tip.address" class="tip-addr">
					<span class="swatch" v-if="tip.swatch" :style="{ background: tip.swatch }"></span>{{ tip.address }}
					<span v-if="tip.host" class="tip-host">{{ tip.host }}</span>
				</div>
				<div v-if="tip.multi" class="tip-note">Several addresses answered in this interval (load balancing)</div>
				<div class="tip-value" :class="tip.valueClass">{{ tip.value }}</div>
				<div v-for="e in tip.events" :key="e" class="tip-event">⟂ {{ e }}</div>
			</div>
		</div>
		<div v-if="liveState === 'live'" class="live-strip live" title="Live: showing the latest data as it arrives">
			<span class="live-dot"></span><span class="strip-text">LIVE</span>
		</div>
		<div v-else-if="liveState === 'behind'" class="live-strip behind" :style="{ '--pull': pull }"
			title="Paused. Click to go live (End)" @click="goLive">
			<span class="strip-icon">⇥</span><span class="strip-text">GO LIVE<span class="strip-lag">{{ lagText }}</span></span>
		</div>
	</div>
</template>

<script>
import { GraphRenderer, ZOOM_LEVELS, ADDRESS_PALETTE_CSS, isValidZoom } from '@/library/GraphRenderer';
import socket from '@/library/WebSocketService';
import { formatColumnRange, formatClock, formatSpan } from '@/library/format';

const ZOOM_STORAGE_KEY = 'pingtracer.msPerCol';
/** Set once the user has placed a focus marker, after which the hint that explains it is no longer shown. */
const HINT_STORAGE_KEY = 'pingtracer.focusHintDone';
/** Wheel movement (CSS px) per zoom step for touchpads and smooth-scrolling wheels; a classic wheel notch is 100. */
const WHEEL_STEP = 50;
/** How far (CSS px) a pan must pull on past the newest data to go live. */
const PULL_TO_LIVE = 36;
/** Change in the distance between two fingers that zooms one step. */
const PINCH_STEP = 1.35;
/** Movement (CSS px) below which a press is a click or tap rather than a drag. */
const CLICK_SLOP = { mouse: 3, other: 8 };
/** Distance (CSS px) from the focus marker within which a click or tap removes it. */
const MARKER_HIT = { mouse: 5, other: 14 };
const DOUBLE_CLICK_MS = 400;

function storageGet(key) { try { return localStorage.getItem(key); } catch { return null; } }
function storageSet(key, value) { try { localStorage.setItem(key, value); } catch { /* storage unavailable */ } }

export default {
	name: 'GraphView',
	props: {
		config: { type: Object, default: null },
		/** While viewing a saved session, zoom changes are not remembered as the user's preferred live zoom. */
		historyMode: { type: Boolean, default: false },
	},
	emits: ['viewChanged'],
	data()
	{
		return {
			tip: null,
			tipX: 0,
			tipY: 0,
			/** See GraphRenderer.liveState. */
			liveState: null,
			/** How far behind the newest data a paused view is, e.g. "14 min behind". */
			lagText: '',
			/** Progress (0..1) of pulling a pan past the newest data towards going live. */
			pull: 0,
			/** Position of the hint that explains the focus marker, or null. */
			hint: null,
		};
	},
	computed: {
		tipStyle()
		{
			const w = this.$refs.plot ? this.$refs.plot.clientWidth : 1000;
			const h = this.$refs.plot ? this.$refs.plot.clientHeight : 600;
			const left = this.tipX + 18 + 300 > w ? Math.max(4, this.tipX - 318) : this.tipX + 18;
			const top = Math.min(this.tipY + 16, h - 120);
			return { left: left + 'px', top: Math.max(4, top) + 'px' };
		},
	},
	created()
	{
		this.renderer = null;
		this.raf = 0;
		/** The pointer pressed on the graph: a click or tap until it moves, then a drag that pans. */
		this.drag = null;
		/** Positions of the pointers pressed on the graph, by pointerId (two of them make a pinch). */
		this.pointers = new Map();
		this.pinch = null;
		this.lastTap = null;
		this.mouse = null;
		this.lastViewEmit = 0;
		this.wheelAcc = 0;
		this.wheelTime = 0;
		this.wheelPull = 0;
		this.wheelPullTime = 0;
		this.tipKey = '';
		this.hintTimer = 0;
		this.hintShownAt = -Infinity;
		this.hintCount = 0;
		this.marker = { shown: false, x: null, key: '', labelW: 0 };
	},
	mounted()
	{
		this.renderer = new GraphRenderer(this.$refs.plot, {
			getConfig: () => this.config,
			serverNow: () => socket.serverNow(),
			onViewChanged: () => this.emitView(true),
		});
		// Diagnostics hook for the browser console (see RenderSelfTest.js).
		window.__pingtracer = {
			renderer: this.renderer,
			socket,
			view: this,
			selfTest: async (options) => (await import('@/library/RenderSelfTest')).runSelfTest(this.renderer, GraphRenderer, options),
		};
		const saved = parseInt(storageGet(ZOOM_STORAGE_KEY), 10);
		if (isValidZoom(saved)) this.renderer.msPerCol = saved;
		const loop = () =>
		{
			this.raf = requestAnimationFrame(loop);
			this.renderer.frame();
			this.updateMarker();
			if (this.mouse && !this.drag) this.updateTip();
			this.emitView(false);
		};
		this.raf = requestAnimationFrame(loop);
	},
	beforeUnmount()
	{
		cancelAnimationFrame(this.raf);
		clearTimeout(this.hintTimer);
		this.renderer.destroy();
	},
	methods: {
		// ----- API for the toolbar -----
		zoomIn() { this.renderer.zoomStep(-1, null, true); this.saveZoom(); },
		zoomOut() { this.renderer.zoomStep(1, null, true); this.saveZoom(); },
		goLive() { this.renderer.setLive(); },
		fitAll() { this.renderer.fitAll(); this.saveZoom(); },
		pageBack() { this.renderer.panBy(this.renderer.W * 0.9); },
		pageForward() { this.panForward(this.renderer.W * 0.9); },
		setDefaultZoomForInterval(intervalMs)
		{
			if (storageGet(ZOOM_STORAGE_KEY)) return;
			const dprCols = Math.max(1, Math.round(window.devicePixelRatio || 1));
			const want = intervalMs / (2 * dprCols);
			let best = ZOOM_LEVELS[0];
			for (const z of ZOOM_LEVELS) if (Math.abs(Math.log(z / want)) < Math.abs(Math.log(best / want))) best = z;
			this.renderer.setZoom(best);
		},
		saveZoom()
		{
			if (this.historyMode) return;
			storageSet(ZOOM_STORAGE_KEY, String(this.renderer.msPerCol));
		},
		restoreSavedZoom()
		{
			const saved = parseInt(storageGet(ZOOM_STORAGE_KEY), 10);
			if (isValidZoom(saved)) this.renderer.setZoom(saved);
			this.renderer.setLive();
		},
		focus() { this.$refs.root.focus(); },

		/** Pans towards newer data; at the newest data already, this goes live instead (keyboard and toolbar). */
		panForward(dxDevice)
		{
			const r = this.renderer;
			if (r.atNewest()) r.setLive();
			else r.panBy(-dxDevice);
		},

		emitView(force)
		{
			const t = performance.now();
			if (!force && t - this.lastViewEmit < 250) return;
			this.lastViewEmit = t;
			const r = this.renderer;
			this.liveState = r.liveState();
			const v = r.visibleRange();
			if (this.liveState === 'behind')
			{
				const lag = socket.serverNow() - v.endMs;
				this.lagText = lag >= 1000 ? formatSpan(lag) + ' behind' : '';
			}
			this.$emit('viewChanged', { ...v, widthPx: r.W, dpr: r.dpr });
		},

		// ----- Focus marker -----
		/** CSS x of the focus marker's line (the middle of its column), or null without a marker. */
		focusX()
		{
			const r = this.renderer;
			if (r.focusMs == null) return null;
			return r.xOfTime(r.focusMs) + (r.zoomAnim ? 0 : 0.5 / r.dpr);
		},
		/** Moves the marker element to the marker's time on screen (called every frame; touches the DOM only on change). */
		updateMarker()
		{
			const r = this.renderer, m = this.marker, el = this.$refs.focusMarker;
			const x = this.focusX();
			const show = x != null && x >= -2 && x <= r.W / r.dpr + 2;
			if (show !== m.shown)
			{
				el.style.display = show ? '' : 'none';
				m.shown = show;
			}
			if (!show) return;
			const label = this.$refs.focusLabel;
			const fine = r.msPerCol < 1000;
			const key = r.focusMs + ':' + fine;
			if (key !== m.key)
			{
				m.key = key;
				const d = new Date(r.focusMs);
				const date = d.toDateString() === new Date().toDateString() ? '' : d.toLocaleDateString([], { month: 'short', day: 'numeric' }) + ' ';
				label.textContent = date + formatClock(r.focusMs, fine);
				m.labelW = label.offsetWidth;
				m.x = null;
			}
			if (x !== m.x)
			{
				el.style.transform = `translateX(${x}px)`;
				// The time label is centered under the line, but kept inside the graph near its edges.
				const plotW = r.W / r.dpr;
				const off = Math.max(2 - x, Math.min(plotW - 2 - m.labelW - x, -m.labelW / 2));
				label.style.transform = `translateX(${off}px)`;
				m.x = x;
			}
		},
		/** A click or tap that did not drag: places the focus marker there, or removes it when on it.  Twice zooms in. */
		onTap(p, pointerType)
		{
			const r = this.renderer;
			const kind = pointerType === 'mouse' ? 'mouse' : 'other';
			const now = performance.now();
			const last = this.lastTap;
			const isDouble = last && now - last.t < DOUBLE_CLICK_MS && Math.abs(p.x - last.x) < 12 && Math.abs(p.y - last.y) < 12;
			this.lastTap = isDouble ? null : { t: now, x: p.x, y: p.y };
			if (isDouble)
			{
				r.setFocus(r.timeAtX(p.x));
				r.zoomStep(-1, null, true);
				this.saveZoom();
			}
			else
			{
				const fx = this.focusX();
				if (fx != null && Math.abs(p.x - fx) <= MARKER_HIT[kind]) r.setFocus(null);
				else
				{
					r.setFocus(r.timeAtX(p.x));
					this.hideHint(true);
				}
			}
			// Touch has no hover: show the details of the tapped spot.
			if (kind !== 'mouse')
			{
				this.mouse = p;
				r.setHover(p.x, p.y);
			}
		},
		/** Explains the focus marker when someone zooms a live view with the pointer away from the newest data. */
		maybeShowHint(p)
		{
			if (this.hintCount >= 3 || performance.now() - this.hintShownAt < 20000 || storageGet(HINT_STORAGE_KEY)) return;
			this.hintCount++;
			this.hintShownAt = performance.now();
			const w = this.$refs.plot.clientWidth;
			this.hint = { x: Math.max(4, Math.min(w - 200, p.x + 14)), y: Math.max(4, p.y - 30) };
			clearTimeout(this.hintTimer);
			this.hintTimer = setTimeout(() => this.hideHint(false), 2500);
		},
		hideHint(learned)
		{
			if (learned) storageSet(HINT_STORAGE_KEY, '1');
			clearTimeout(this.hintTimer);
			this.hint = null;
		},

		// ----- Pointer (mouse, touch, pen) -----
		localPos(e)
		{
			const rect = this.$refs.plot.getBoundingClientRect();
			return { x: e.clientX - rect.left, y: e.clientY - rect.top };
		},
		onPointerDown(e)
		{
			if (e.pointerType === 'mouse' && e.button !== 0) return;
			this.$refs.root.focus({ preventScroll: true });
			e.preventDefault();
			try { this.$refs.plot.setPointerCapture(e.pointerId); } catch { /* pointer already gone */ }
			const p = this.localPos(e);
			this.pointers.set(e.pointerId, p);
			if (this.pointers.size === 1)
			{
				this.drag = { id: e.pointerId, type: e.pointerType, startX: p.x, startY: p.y, lastX: p.x, moved: false, pull: 0 };
			}
			else if (this.pointers.size === 2)
			{
				// A second finger turns the gesture into a pinch.
				this.drag = null;
				this.pull = 0;
				const [a, b] = [...this.pointers.values()];
				this.pinch = { ref: Math.max(1, Math.hypot(a.x - b.x, a.y - b.y)) };
				this.mouse = null;
				this.tip = null;
				this.renderer.setHover(null, null);
			}
		},
		onPointerMove(e)
		{
			const p = this.localPos(e);
			if (this.pointers.has(e.pointerId)) this.pointers.set(e.pointerId, p);
			if (this.pinch)
			{
				if (this.pointers.size >= 2) this.onPinchMove();
				return;
			}
			const d = this.drag;
			const isMouse = e.pointerType === 'mouse';
			if (d && d.id === e.pointerId)
			{
				if (!d.moved)
				{
					const slop = CLICK_SLOP[isMouse ? 'mouse' : 'other'];
					if (Math.abs(p.x - d.startX) <= slop && Math.abs(p.y - d.startY) <= slop)
					{
						if (isMouse) this.hoverAt(p);
						return;
					}
					d.moved = true;
				}
				this.dragTo(d, p.x);
				if (isMouse)
				{
					this.mouse = p;
					this.renderer.setHover(p.x, p.y);
				}
				this.tip = null;
				return;
			}
			if (isMouse && !d) this.hoverAt(p);
		},
		/** Pans with a drag.  Dragging on past the newest data fills the live strip; far enough, it goes live. */
		dragTo(d, x)
		{
			const r = this.renderer;
			const dxDev = Math.round((x - d.lastX) * r.dpr);
			if (dxDev === 0) return;
			// Dragging right pulls older data into view.
			const over = r.panBy(dxDev);
			d.lastX += dxDev / r.dpr;
			if (over > 0) d.pull += over / r.dpr;
			else if (dxDev > 0) d.pull = 0;
			if (d.pull >= PULL_TO_LIVE)
			{
				r.setLive();
				d.pull = 0;
			}
			this.pull = Math.min(1, d.pull / PULL_TO_LIVE);
		},
		onPinchMove()
		{
			const [a, b] = [...this.pointers.values()];
			const dist = Math.max(1, Math.hypot(a.x - b.x, a.y - b.y));
			const ratio = dist / this.pinch.ref;
			if (ratio < PINCH_STEP && ratio > 1 / PINCH_STEP) return;
			this.renderer.zoomStep(ratio > 1 ? -1 : 1, (a.x + b.x) / 2 * this.renderer.dpr, false);
			this.pinch.ref = dist;
			this.saveZoom();
		},
		onPointerUp(e)
		{
			const d = this.drag;
			this.pointers.delete(e.pointerId);
			if (this.pinch)
			{
				// The fingers left after a pinch do not pan.
				if (this.pointers.size === 0) this.pinch = null;
				return;
			}
			if (!d || d.id !== e.pointerId) return;
			this.drag = null;
			this.pull = 0;
			if (!d.moved) this.onTap(this.localPos(e), d.type);
			else if (d.type === 'mouse') this.updateTip();
		},
		onPointerCancel(e)
		{
			this.pointers.delete(e.pointerId);
			if (this.pointers.size === 0) this.pinch = null;
			if (this.drag && this.drag.id === e.pointerId) this.drag = null;
			this.pull = 0;
		},
		onPointerLeave(e)
		{
			if (e.pointerType !== 'mouse' || this.drag) return;
			this.mouse = null;
			this.tip = null;
			this.renderer.setHover(null, null);
		},
		hoverAt(p)
		{
			this.mouse = p;
			this.renderer.setHover(p.x, p.y);
			this.updateTip();
		},
		onWheel(e)
		{
			const r = this.renderer;
			const p = this.localPos(e);
			if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY))
			{
				// Horizontal scrolling pans, and pulls into live view like a drag (a pause in scrolling starts over).
				const d = (Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY);
				const now = performance.now();
				if (now - this.wheelPullTime > 400) this.wheelPull = 0;
				this.wheelPullTime = now;
				const over = r.panBy(-d * r.dpr);
				if (over > 0) this.wheelPull += over / r.dpr;
				else if (d < 0) this.wheelPull = 0;
				if (this.wheelPull >= PULL_TO_LIVE)
				{
					r.setLive();
					this.wheelPull = 0;
				}
				return;
			}
			if (e.deltaY === 0) return;
			// A mouse wheel notch is one zoom step, shown as a quick animation so the jump is easy to follow.  Touchpads,
			// pinch gestures and smooth-scrolling wheels send many small deltas; add them up so that a step needs about as
			// much scrolling as a notch, instead of every tiny event zooming a whole step.  Those steps are not animated:
			// they come in quick succession as the fingers move.
			const dy = e.deltaMode === 1 ? e.deltaY * 33 : e.deltaMode === 2 ? e.deltaY * 800 : e.deltaY;
			const now = performance.now();
			if (now - this.wheelTime > 400 || Math.sign(dy) !== Math.sign(this.wheelAcc)) this.wheelAcc = 0;
			this.wheelTime = now;
			const notch = Math.abs(dy) >= WHEEL_STEP;
			if (!notch)
			{
				this.wheelAcc += dy;
				if (Math.abs(this.wheelAcc) < WHEEL_STEP) return;
			}
			this.wheelAcc = 0;
			const plotW = r.W / r.dpr;
			// Zooming in on a live view keeps the newest data in view, wherever the pointer is; say how to zoom elsewhere.
			if (r.live && dy < 0 && p.x < plotW * 0.75) this.maybeShowHint(p);
			r.zoomStep(dy > 0 ? 1 : -1, Math.min(p.x, plotW) * r.dpr, notch);
			this.saveZoom();
		},
		onKeyDown(e)
		{
			const r = this.renderer;
			switch (e.key)
			{
				case 'End': r.setLive(); break;
				case 'Escape':
					if (r.focusMs == null) return;
					r.setFocus(null);
					break;
				case 'Home': { const s = r._earliestStart(); if (s != null) r.goTo(s + r.W * r.msPerCol * 0.75); break; }
				case 'PageUp': this.pageBack(); break;
				case 'PageDown': this.pageForward(); break;
				case 'ArrowLeft': r.panBy(r.W * 0.1); break;
				case 'ArrowRight': this.panForward(r.W * 0.1); break;
				case '+': case '=': this.zoomIn(); break;
				case '-': case '_': this.zoomOut(); break;
				case 'f': case 'F': this.fitAll(); break;
				default: return;
			}
			e.preventDefault();
		},

		// ----- Tooltip -----
		updateTip()
		{
			if (!this.mouse) { this.tip = null; this.tipKey = ''; return; }
			const info = this.renderer.hitTest(this.mouse.x, this.mouse.y);
			this.tipX = this.mouse.x;
			this.tipY = this.mouse.y;
			if (!info) { this.tip = null; this.tipKey = ''; return; }
			const title = info.ttl === 0 ? info.sessionName
				: info.row.unreached ? `Hop ${info.ttl} and beyond: ${info.row.session.meta.target} has not answered`
					: `Hop ${info.ttl}`;
			const time = formatColumnRange(info.startMs, info.endMs, info.msPerCol);
			let value, valueClass = '';
			const succ = info.n - info.lost;
			if (info.n === 0)
			{
				value = info.pending ? 'Waiting for a reply…' : info.row.collapsed ? 'This hop does not answer pings' : 'No data';
				valueClass = 'muted';
			}
			else if (succ === 0)
			{
				value = info.n === 1 ? 'Lost (no reply)' : `All ${info.n} pings lost`;
				valueClass = 'bad';
			}
			else if (info.n === 1)
			{
				value = `${Math.round(info.avg)} ms`;
			}
			else
			{
				value = `avg ${Math.round(info.avg)} ms · min ${info.min} · max ${info.max} · ${info.n} pings`;
				if (info.lost > 0)
				{
					value += ` · ${info.lost} lost (${(info.lost / info.n * 100).toFixed(info.lost / info.n < 0.1 ? 1 : 0)}%)`;
					valueClass = 'warn';
				}
			}
			let swatch = null;
			if (info.address && info.row.strip)
			{
				const s = info.row.session;
				const ids = [...s.addresses.entries()].find(([, a]) => a.ip === info.address);
				if (ids) swatch = ADDRESS_PALETTE_CSS[s.addressIndexAtHop(info.ttl, ids[0]) % ADDRESS_PALETTE_CSS.length];
			}
			const tip = {
				title,
				time,
				address: info.address ? info.address + (info.isDestination && info.ttl !== 0 ? '  (destination)' : '') : '',
				host: info.host,
				multi: info.multi,
				value,
				valueClass,
				swatch,
				events: info.events,
			};
			const key = JSON.stringify(tip);
			if (key !== this.tipKey)
			{
				this.tipKey = key;
				this.tip = tip;
			}
		},
	},
};

</script>

<style scoped>
.graph-view {
	position: relative;
	flex: 1;
	min-height: 0;
	display: flex;
	overflow: hidden;
	background: #000;
	outline: none;
	user-select: none;
}

.plot {
	position: relative;
	flex: 1;
	min-width: 0;
	overflow: hidden;
	cursor: crosshair;
	touch-action: none;
}

/* ----- Live strip: reserved space at the right edge; solid while live, a "go live" button while paused ----- */
.live-strip {
	position: relative;
	flex: none;
	width: 22px;
	display: flex;
	flex-direction: column;
	align-items: center;
	gap: 8px;
	padding-top: 8px;
	box-sizing: border-box;
	font: 600 10px/1 'Segoe UI', system-ui, sans-serif;
	letter-spacing: 0.12em;
	touch-action: none;
}
.strip-text {
	writing-mode: vertical-rl;
	white-space: nowrap;
}
.live-strip.live {
	color: #fff;
	background: linear-gradient(to right, #12305e, #2a62b8);
	border-left: 2px solid #8cc4ff;
	box-shadow: -2px 0 10px rgba(100, 170, 255, 0.35);
}
.live-dot {
	flex: none;
	width: 7px;
	height: 7px;
	border-radius: 50%;
	background: #e8f3ff;
	box-shadow: 0 0 6px #9ccaff;
	animation: live-pulse 2s ease-in-out infinite;
}
@keyframes live-pulse {
	50% { opacity: 0.35; }
}
@media (prefers-reduced-motion: reduce) {
	.live-dot { animation: none; }
}
.live-strip.behind {
	cursor: pointer;
	color: #c4c4d8;
	background: #15151e;
	border-left: 2px solid #3c3c54;
}
/* Fills in as a pan pulls on past the newest data (see PULL_TO_LIVE). */
.live-strip.behind::before {
	content: '';
	position: absolute;
	inset: 0;
	background: linear-gradient(to right, #12305e, #2a62b8);
	opacity: calc(var(--pull, 0) * 0.9);
	pointer-events: none;
}
.live-strip.behind > * { position: relative; }
.live-strip.behind:hover { color: #fff; background: #1d2a44; border-left-color: #8cc4ff; }
.strip-icon { font-size: 13px; letter-spacing: 0; }
.strip-lag {
	margin-top: 10px;
	font-weight: 400;
	letter-spacing: 0.04em;
	color: #9a9ab4;
}
.live-strip.behind:hover .strip-lag { color: #c8d8f0; }

/* ----- Focus marker: the time that zooming keeps in place ----- */
.focus-marker {
	position: absolute;
	left: -1px;
	top: 0;
	bottom: 0;
	width: 2px;
	z-index: 4;
	pointer-events: none;
	background: rgba(120, 180, 255, 0.75);
	box-shadow: 0 0 4px rgba(120, 180, 255, 0.5);
}
.focus-label {
	position: absolute;
	bottom: 3px;
	left: 1px;
	padding: 0 5px;
	border-radius: 3px;
	white-space: nowrap;
	font: 500 11px/16px 'Segoe UI', system-ui, sans-serif;
	color: #fff;
	background: #2a62b8;
}

.zoom-hint {
	position: absolute;
	z-index: 11;
	pointer-events: none;
	padding: 4px 9px;
	border-radius: 4px;
	font-size: 12px;
	color: #fff;
	background: rgba(42, 98, 184, 0.95);
	box-shadow: 0 3px 10px rgba(0, 0, 0, 0.5);
	animation: hint-in 0.15s ease-out;
}
@keyframes hint-in {
	from { opacity: 0; transform: translateY(4px); }
}

.tooltip {
	position: absolute;
	z-index: 10;
	pointer-events: none;
	background: rgba(18, 18, 26, 0.96);
	border: 1px solid #3c3c50;
	border-radius: 4px;
	padding: 6px 9px;
	font-size: 12px;
	line-height: 1.45;
	color: #ddd;
	max-width: 300px;
	box-shadow: 0 4px 14px rgba(0, 0, 0, 0.5);
}

.tip-title { font-weight: 600; color: #fff; }
.tip-time { color: #9a9aac; font-size: 11px; }
.tip-addr { font-family: Consolas, monospace; color: #cfe; margin-top: 2px; }
.tip-host { display: block; font-family: 'Segoe UI', system-ui, sans-serif; color: #9ab; font-size: 11px; word-break: break-all; }
.tip-note { color: #8fd8ff; font-size: 11px; }
.tip-value { margin-top: 3px; color: #9f9; }
.tip-value.bad { color: #ff6b6b; }
.tip-value.warn { color: #ffcf6b; }
.tip-value.muted { color: #888; }
.tip-event { color: #4fd0ff; font-size: 11px; margin-top: 2px; }
.swatch { display: inline-block; width: 9px; height: 9px; border-radius: 2px; margin-right: 5px; vertical-align: 0; }
</style>
