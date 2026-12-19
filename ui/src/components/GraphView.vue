<template>
	<div class="graph-view" ref="root" tabindex="0" @wheel.prevent="onWheel" @keydown="onKeyDown">
		<div class="plot" ref="plot"
			@pointerdown="onPointerDown" @pointermove="onPointerMove" @pointerup="onPointerUp"
			@pointercancel="onPointerCancel" @pointerleave="onPointerLeave">
			<div ref="liveEdge" class="live-edge" style="display: none"></div>
			<div ref="pullLive" class="pull-live" style="display: none" aria-hidden="true">
				<div ref="pullGlow" class="pull-glow"></div>
				<div ref="pullBadge" class="pull-badge">
					<svg class="pull-svg" viewBox="0 0 44 44">
						<circle class="pull-track" cx="22" cy="22" r="18" />
						<circle ref="pullRing" class="pull-ring" cx="22" cy="22" r="18" />
					</svg>
					<span ref="pullIcon" class="pull-icon">⇥</span>
					<span ref="pullText" class="pull-text">Pull to go live</span>
				</div>
			</div>
			<div ref="focusMarker" class="focus-marker" style="display: none"><span ref="focusLabel" class="focus-label"></span></div>
			<div ref="focusTip" class="focus-tip" v-show="focusTip && focusTipShown">
				<template v-if="focusTip">
					<div class="tip-time">{{ focusTip.time }}</div>
					<div class="ft-rows">
						<template v-for="r in focusTip.rows" :key="r.key">
							<span class="ft-hop">{{ r.hop }}</span><span class="ft-name">{{ r.name }}</span><span class="ft-value" :class="r.cls">{{ r.value }}</span>
						</template>
					</div>
				</template>
			</div>
			<div v-if="hint" class="zoom-hint" :style="{ left: hint.x + 'px', top: hint.y + 'px' }">Click a spot to zoom in on it</div>
			<div v-if="toast" :key="toast.id" class="pause-toast" :style="{ left: toast.x + 'px', top: toast.y + 'px' }">
				<span class="pause-icon" aria-hidden="true"></span>
				<span><strong>Live view paused</strong><span class="toast-sub">GO LIVE (right edge) or End to resume</span></span>
			</div>
			<div v-if="tip" ref="tip" class="tooltip" :style="tipStyle">
				<div class="tip-title">{{ tip.title }}</div>
				<div class="tip-time">{{ tip.time }}</div>
				<div v-if="tip.address" class="tip-addr">
					<span class="swatch" v-if="tip.swatch" :style="{ background: tip.swatch }"></span>{{ tip.address }}
					<span v-if="tip.host" class="tip-host">{{ tip.host }}</span>
				</div>
				<div v-if="tip.multi" class="tip-note">Several addresses answered in this interval (load balancing)</div>
				<div class="tip-value" :class="tip.valueClass">{{ tip.value }}</div>
				<div v-for="e in tip.events" :key="e" class="tip-event">⟂ {{ e }}</div>
				<div v-if="tip.rowStats" class="tip-row" :class="{ lossy: tip.rowLossy }"><span class="tip-row-label">In view:</span> {{ tip.rowStats }}</div>
				<div v-if="tip.paused" class="tip-paused">⏸ Paused: GO LIVE (right edge) or End to resume</div>
			</div>
		</div>
		<div v-if="liveState" class="live-strip" :class="[liveState, { flash: blink }]" :style="{ '--pull': pull }"
			:title="liveState === 'live' ? 'Live: showing the latest data as it arrives. Colors: recent health of each row.'
				: 'Paused. Click to go live (End). Colors: recent health of each row.'"
			@click="liveState === 'behind' && goLive()">
			<canvas ref="lamps" class="lamps"></canvas>
			<div class="strip-label">
				<template v-if="liveState === 'live'"><span class="live-dot"></span><span class="strip-text">LIVE</span></template>
				<template v-else><span class="strip-icon">⇥</span><span class="strip-text">GO LIVE<span class="strip-lag">{{ lagText }}</span></span></template>
			</div>
		</div>
	</div>
</template>

<script>
import { GraphRenderer, ZOOM_LEVELS, ADDRESS_PALETTE_CSS, isValidZoom } from '@/library/GraphRenderer';
import socket from '@/library/WebSocketService';
import { formatColumnRange, formatClock, formatSpan } from '@/library/format';
import { hostAt } from '@/library/DataStore';

const ZOOM_STORAGE_KEY = 'pingtracer.msPerCol';
/** Set once the user has placed a focus marker, after which the hint that explains it is no longer shown. */
const HINT_STORAGE_KEY = 'pingtracer.focusHintDone';
/** Wheel movement (CSS px) per zoom step for touchpads and smooth-scrolling wheels; a classic wheel notch is 100. */
const WHEEL_STEP = 50;
/** How far (CSS px) a pan must pull on past the newest data to go live (on release). */
const PULL_TO_LIVE = 80;
/** Horizontal wheel scrolling counts this much of its movement as pull (a classic notch is 100 px). */
const WHEEL_PULL_FACTOR = 0.5;
/** A pull made by wheel scrolling ends (going live, if far enough) once the scrolling has stopped this long. */
const WHEEL_PULL_END_MS = 250;
/** Circumference of the progress ring of the pull-to-live indicator (r = 18). */
const PULL_RING_LEN = 2 * Math.PI * 18;
/** Change in the distance between two fingers that zooms one step. */
const PINCH_STEP = 1.35;
/** Movement (CSS px) below which a press is a click or tap rather than a drag. */
const CLICK_SLOP = { mouse: 3, other: 8 };
/** Distance (CSS px) from the focus marker within which a click or tap removes it. */
const MARKER_HIT = { mouse: 5, other: 14 };
const DOUBLE_CLICK_MS = 400;
/** Width (CSS px) of the column of per-row health lamps in the live strip. */
const LAMP_W = 9;
/** How long the "paused" notice stays up. */
const TOAST_MS = 2600;

function storageGet(key) { try { return localStorage.getItem(key); } catch { return null; } }
function storageSet(key, value) { try { localStorage.setItem(key, value); } catch { /* storage unavailable */ } }

export default {
	name: 'GraphView',
	props: {
		/** The channel whose sessions are drawn (see DataStore.getSessions).  Fixed: give the component a new key to change it. */
		channel: { type: String, default: '' },
		config: { type: Object, default: null },
		/** While viewing a saved session, zoom changes are not remembered as the user's preferred live zoom. */
		historyMode: { type: Boolean, default: false },
		/** The id of the session whose rows are highlighted (hovered in the list of a program's hosts), or null. */
		highlightSession: { type: Number, default: null },
	},
	emits: ['viewChanged', 'hoverSession'],
	data()
	{
		return {
			tip: null,
			/** The pointer's position for the tooltip, in viewport coordinates. */
			tipX: 0,
			tipY: 0,
			/** The tooltip's size as last rendered, to keep it inside the window. */
			tipW: 300,
			tipH: 120,
			/** See GraphRenderer.liveState. */
			liveState: null,
			/** How far behind the newest data a paused view is, e.g. "14 min behind". */
			lagText: '',
			/** Progress (0..1) of pulling a pan past the newest data towards going live. */
			pull: 0,
			/** Position of the hint that explains the focus marker, or null. */
			hint: null,
			/** The notice shown where the pointer is when an action pauses a live view, or null. */
			toast: null,
			/** Contents of the focus marker's tooltip (see updateFocusTip), or null. */
			focusTip: null,
			/** Whether the focus marker, and with it its tooltip, is on screen. */
			focusTipShown: false,
			/** Alternates once a second while paused, to make the Go live buttons flash. */
			blink: false,
		};
	},
	computed: {
		/**
		 * The tooltip is positioned in the window, not the pane, so that it can extend beyond a short pane: beside the
		 * pointer, or on its other side where the window ends.
		 */
		tipStyle()
		{
			const W = window.innerWidth, H = window.innerHeight;
			const left = this.tipX + 18 + this.tipW > W - 4 ? this.tipX - 18 - this.tipW : this.tipX + 18;
			const top = this.tipY + 16 + this.tipH > H - 4 ? this.tipY - 12 - this.tipH : this.tipY + 16;
			return { left: Math.max(4, left) + 'px', top: Math.max(4, top) + 'px' };
		},
	},
	watch: {
		highlightSession(id)
		{
			if (this.renderer) this.renderer.setHighlight(id);
		},
		tip: {
			flush: 'post',
			handler()
			{
				const el = this.$refs.tip;
				if (!el) return;
				if (el.offsetWidth !== this.tipW) this.tipW = el.offsetWidth;
				if (el.offsetHeight !== this.tipH) this.tipH = el.offsetHeight;
			},
		},
		liveState(state)
		{
			// Flash the Go live buttons once a second while paused.  A timer toggling a class repaints only on the
			// change, unlike a CSS animation; with reduced motion they simply stay highlighted.
			clearInterval(this.blinkTimer);
			this.blinkTimer = 0;
			this.blink = state === 'behind';
			if (state === 'behind' && !window.matchMedia?.('(prefers-reduced-motion: reduce)').matches)
				this.blinkTimer = setInterval(() => { this.blink = !this.blink; this.emitView(true); }, 1000);
			this.emitView(true);
		},
	},
	created()
	{
		this.renderer = null;
		this.hoveredSession = null;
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
		this.wheelPullTimer = 0;
		/** State of the pull-to-live indicator (see showPull). */
		this.pullUi = { shown: false, ending: false, px: -1, y: 0, armed: false, endTimer: 0 };
		this.tipKey = '';
		this.hintTimer = 0;
		this.hintShownAt = -Infinity;
		this.hintCount = 0;
		this.marker = { shown: false, x: null, key: '', labelW: 0 };
		this.edge = { shown: false, x: null };
		this.focusTipState = { time: 0, key: '', x: null, top: null, w: 0, h: 0, measure: false, below: false };
		this.lampTime = 0;
		this.toastTimer = 0;
		this.toastId = 0;
		this.blinkTimer = 0;
	},
	mounted()
	{
		this.renderer = new GraphRenderer(this.$refs.plot, {
			channel: this.channel,
			getConfig: () => this.config,
			serverNow: () => socket.serverNow(),
			onViewChanged: () => this.emitView(true),
		});
		this.renderer.setHighlight(this.highlightSession);
		this.exposeDiagnostics();
		const saved = parseInt(storageGet(ZOOM_STORAGE_KEY), 10);
		if (isValidZoom(saved)) this.renderer.msPerCol = saved;
		const loop = () =>
		{
			this.raf = requestAnimationFrame(loop);
			// While a pull towards live view is held, keep the newest data at the edge it is pulled from.
			if (this.pullUi.shown && !this.pullUi.ending) this.renderer.holdAtNewest();
			this.renderer.frame();
			const t = performance.now();
			this.updateMarker();
			this.updateFocusTip(t);
			this.updateLiveEdge();
			if (t - this.lampTime >= 250 && this.$refs.lamps)
			{
				this.lampTime = t;
				this.renderer.drawLamps(this.$refs.lamps, LAMP_W);
			}
			if (this.mouse && !this.drag) this.updateTip();
			this.emitView(false);
		};
		this.raf = requestAnimationFrame(loop);
	},
	beforeUnmount()
	{
		cancelAnimationFrame(this.raf);
		clearTimeout(this.hintTimer);
		clearTimeout(this.toastTimer);
		clearInterval(this.blinkTimer);
		clearTimeout(this.wheelPullTimer);
		clearTimeout(this.pullUi.endTimer);
		this.renderer.destroy();
		if (window.__pingtracer && window.__pingtracer.view === this) window.__pingtracer = null;
	},
	methods: {
		/** Points the browser console's diagnostics hook at this graph (see RenderSelfTest.js); the active pane calls it. */
		exposeDiagnostics()
		{
			window.__pingtracer = {
				renderer: this.renderer,
				socket,
				view: this,
				selfTest: async (options) => (await import('@/library/RenderSelfTest')).runSelfTest(this.renderer, GraphRenderer, options),
			};
		},
		// ----- API for the toolbar -----
		zoomIn() { this.renderer.zoomStep(-1, null, true); this.saveZoom(); },
		zoomOut() { this.renderer.zoomStep(1, null, true); this.saveZoom(); },
		goLive() { this.renderer.setLive(); },
		fitAll() { this.renderer.fitAll(); this.saveZoom(); },
		pageBack() { this.pausing(null, () => this.renderer.panBy(this.renderer.W * 0.9)); },
		pageForward() { this.panForward(this.renderer.W * 0.9); },
		setDefaultZoomForInterval(intervalMs)
		{
			if (storageGet(ZOOM_STORAGE_KEY)) return;
			if (!(intervalMs > 0)) intervalMs = 1000;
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
			this.$emit('viewChanged', { ...v, widthPx: r.W, dpr: r.dpr, blink: this.blink });
		},

		// ----- Pausing -----
		/**
		 * Runs an input action; if it paused a live view, says so where the pointer is (`p`, CSS px in the graph; null
		 * for the middle of the graph), since a stray click or drag pausing the view could otherwise go unnoticed.
		 */
		pausing(p, fn)
		{
			const r = this.renderer;
			const wasLive = r.live;
			fn();
			if (wasLive && !r.live && r.liveState() === 'behind') this.showPausedToast(p);
		},
		showPausedToast(p)
		{
			const w = this.$refs.plot.clientWidth, h = this.$refs.plot.clientHeight;
			const x = p ? p.x : w / 2, y = p ? p.y : h / 2;
			// Centered on the pointer horizontally, just above it, inside the graph.
			const halfW = 150, height = 46;
			this.toast = {
				id: ++this.toastId,
				x: Math.max(halfW + 4, Math.min(w - halfW - 4, x)),
				y: y - height - 14 >= 4 ? y - height - 14 : Math.min(h - height - 4, y + 22),
			};
			clearTimeout(this.toastTimer);
			this.toastTimer = setTimeout(() => { this.toast = null; }, TOAST_MS);
		},

		// ----- Live edge -----
		/** Moves the line that marks the present (right of all data, so it never covers any). */
		updateLiveEdge()
		{
			const r = this.renderer, e = this.edge, el = this.$refs.liveEdge;
			const x = r.liveEdgeX();
			const show = x != null && x < r.W / r.dpr - 0.5 && x > -40;
			if (show !== e.shown)
			{
				el.style.display = show ? '' : 'none';
				e.shown = show;
			}
			if (show && x !== e.x)
			{
				el.style.transform = `translateX(${x}px)`;
				e.x = x;
			}
		},

		// ----- Focus marker's tooltip -----
		/** Keeps the focus marker's tooltip beside the marker, and its contents current (a few times a second). */
		updateFocusTip(t)
		{
			const r = this.renderer, st = this.focusTipState, el = this.$refs.focusTip;
			const shown = this.marker.shown && r.focusMs != null;
			if (shown !== this.focusTipShown) this.focusTipShown = shown;
			if (!shown) return;
			if (t - st.time >= 250 || this.focusTip == null)
			{
				st.time = t;
				const tip = this.buildFocusTip();
				const key = JSON.stringify(tip);
				if (key !== st.key)
				{
					st.key = key;
					this.focusTip = tip;
					st.measure = true;
					st.x = null;
					return; // measure its size once Vue has rendered it
				}
			}
			if (st.measure)
			{
				st.w = el.offsetWidth;
				st.h = el.offsetHeight;
				st.measure = false;
				st.x = null;
			}
			// At the top of the graph, or at the bottom while the pointer is in the top half, so that it stays out of the
			// way.  The pointer must pass a little beyond the middle to move it, so that it does not flip back and forth.
			const plotH = this.$refs.plot.clientHeight;
			if (this.mouse)
			{
				if (this.mouse.y < plotH * 0.45) st.below = true;
				else if (this.mouse.y > plotH * 0.55) st.below = false;
			}
			const top = st.below ? Math.max(6, plotH - r.axisH / r.dpr - 6 - st.h) : 6;
			const x = this.marker.x;
			if (x === st.x && top === st.top) return;
			st.x = x;
			st.top = top;
			const plotW = r.W / r.dpr;
			let left = x + 12;
			if (left + st.w > plotW - 4) left = x - 12 - st.w;
			left = Math.max(4, left);
			el.style.transform = `translate(${left}px, ${top}px)`;
		},
		buildFocusTip()
		{
			const r = this.renderer;
			const infos = r.columnInfo(r.focusMs);
			const c = Math.floor(r.focusMs / r.msPerCol);
			const rows = infos.map((info) =>
			{
				const succ = info.n - info.lost;
				let value, cls = '';
				if (info.n === 0) { value = info.pending ? 'waiting' : info.outside ? 'not monitored' : 'no data'; cls = 'muted'; }
				else if (succ === 0) { value = info.n === 1 ? 'lost' : `${info.n}/${info.n} lost`; cls = 'bad'; }
				else
				{
					value = `${Math.round(info.avg)} ms`;
					if (info.n > 1 && info.max > info.avg + 0.5) value += ` (max ${info.max})`;
					if (info.lost > 0) { value += ` · ${Math.round(info.lost / info.n * 100)}% lost`; cls = 'warn'; }
				}
				const s = info.row.session;
				return {
					key: s.id + ':' + info.ttl,
					hop: info.direct ? '' : String(info.ttl),
					name: info.direct ? info.sessionName : info.row.unreached ? 'and beyond' : (info.host || info.address || ''),
					value,
					cls,
				};
			});
			return { time: formatColumnRange(c * r.msPerCol, (c + 1) * r.msPerCol, r.msPerCol), rows };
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
					this.pausing(p, () => r.setFocus(r.timeAtX(p.x)));
					this.hideHint(true);
				}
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
				this.endPull(false);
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
				this.pausing(p, () => this.dragTo(d, p.x, p.y));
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
		/**
		 * Pans with a drag.  Dragging on past the newest data pulls out the go-live indicator instead (the graph stays
		 * put); released far enough out, it goes live (see onPointerUp).  Dragging back first pushes the indicator in.
		 */
		dragTo(d, x, y)
		{
			const r = this.renderer;
			let dxDev = Math.round((x - d.lastX) * r.dpr);
			if (dxDev === 0) return;
			d.lastX += dxDev / r.dpr;
			if (d.pull > 0 && dxDev > 0)
			{
				const back = Math.min(d.pull, dxDev / r.dpr);
				d.pull -= back;
				dxDev -= Math.round(back * r.dpr);
			}
			let over = 0;
			if (d.pull > 0 && dxDev < 0)
			{
				// Already pulling: the view is held at the newest data (see the frame loop), so all of it is pull.
				over = -dxDev;
			}
			// Dragging right pulls older data into view.
			else if (dxDev !== 0) over = r.panBy(dxDev);
			if (over > 0) d.pull += over / r.dpr;
			this.showPull(d.pull, y);
		},

		// ----- Pull to go live -----
		/**
		 * Shows how far a pan has pulled on past the newest data (CSS px), like pull-to-refresh: a glow stretches out of
		 * the live strip, and a badge on its edge fills its ring as the pull nears the distance that goes live.
		 */
		showPull(px, y)
		{
			const u = this.pullUi, el = this.$refs.pullLive;
			if (!el) return;
			this.pull = Math.min(1, px / PULL_TO_LIVE);
			if (px <= 0)
			{
				if (u.shown) this.endPull(false);
				return;
			}
			clearTimeout(u.endTimer);
			if (!u.shown || u.ending)
			{
				u.ending = false;
				el.classList.remove('ending', 'done', 'armed');
				el.style.display = '';
				u.shown = true;
				u.armed = false;
				u.px = -1;
			}
			const plotH = this.$refs.plot.clientHeight;
			const r = this.renderer;
			const by = Math.max(40, Math.min(plotH - r.axisH / r.dpr - 52, y));
			if (px === u.px && by === u.y) return;
			u.px = px;
			u.y = by;
			const prog = Math.min(1, px / PULL_TO_LIVE);
			// The glow grows with the pull, then much more slowly beyond the distance that goes live.
			const w = 18 + Math.min(px, PULL_TO_LIVE) * 1.5 + Math.min(60, Math.max(0, px - PULL_TO_LIVE) * 0.3);
			this.$refs.pullGlow.style.width = w + 'px';
			const badge = this.$refs.pullBadge;
			badge.style.transform = `translate(${-w - 22}px, ${by - 22}px)`;
			badge.style.opacity = String(Math.min(1, prog / 0.3));
			this.$refs.pullRing.style.strokeDashoffset = String(PULL_RING_LEN * (1 - prog));
			this.$refs.pullIcon.style.transform = `translateX(${(prog - 1) * 6}px) rotate(${(1 - prog) * -90}deg)`;
			const armed = px >= PULL_TO_LIVE;
			if (armed !== u.armed)
			{
				u.armed = armed;
				el.classList.toggle('armed', armed);
				this.$refs.pullText.textContent = armed ? 'Release to go live' : 'Pull to go live';
			}
		},
		/** Ends a pull: going live (`commit`) with a flourish, or pushing the indicator back in. */
		endPull(commit)
		{
			const u = this.pullUi, el = this.$refs.pullLive;
			this.pull = 0;
			if (!u.shown || !el) return;
			if (commit) this.renderer.setLive();
			u.ending = true;
			el.classList.add('ending');
			el.classList.toggle('done', commit);
			if (!commit)
			{
				// Pushed back in: the glow shrinks into the strip.
				this.$refs.pullGlow.style.width = '0px';
				const badge = this.$refs.pullBadge;
				badge.style.transform = `translate(-22px, ${u.y - 22}px)`;
				badge.style.opacity = '0';
			}
			clearTimeout(u.endTimer);
			u.endTimer = setTimeout(() =>
			{
				el.style.display = 'none';
				el.classList.remove('ending', 'done', 'armed');
				u.shown = false;
				u.ending = false;
				u.armed = false;
				u.px = -1;
				this.$refs.pullText.textContent = 'Pull to go live';
			}, commit ? 450 : 200);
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
			if (d.pull > 0) this.endPull(d.pull >= PULL_TO_LIVE);
			if (!d.moved) this.onTap(this.localPos(e), d.type);
			else if (d.type === 'mouse') this.updateTip();
		},
		onPointerCancel(e)
		{
			this.pointers.delete(e.pointerId);
			if (this.pointers.size === 0) this.pinch = null;
			if (this.drag && this.drag.id === e.pointerId) this.drag = null;
			this.endPull(false);
		},
		onPointerLeave(e)
		{
			if (e.pointerType !== 'mouse' || this.drag) return;
			this.mouse = null;
			this.tip = null;
			this.renderer.setHover(null, null);
			this.emitHoverSession(null);
		},
		hoverAt(p)
		{
			this.mouse = p;
			this.renderer.setHover(p.x, p.y);
			this.updateTip();
			const row = this.renderer.rowAt(p.y * this.renderer.dpr);
			this.emitHoverSession(row ? row.session.id : null);
		},
		/** Says which session's rows the mouse is over (or null), when that changes. */
		emitHoverSession(id)
		{
			if (id === this.hoveredSession) return;
			this.hoveredSession = id;
			this.$emit('hoverSession', id);
		},
		onWheel(e)
		{
			const r = this.renderer;
			const p = this.localPos(e);
			if (e.shiftKey || Math.abs(e.deltaX) > Math.abs(e.deltaY))
			{
				// Horizontal scrolling pans, and pulls out the go-live indicator like a drag.  The pull ends when the
				// scrolling stops: going live if it was far enough out.
				let d = (Math.abs(e.deltaX) > Math.abs(e.deltaY) ? e.deltaX : e.deltaY);
				if (e.deltaMode === 1) d *= 33;
				if (this.wheelPull > 0 && d < 0)
				{
					const back = Math.min(this.wheelPull / WHEEL_PULL_FACTOR, -d);
					this.wheelPull = Math.max(0, this.wheelPull - back * WHEEL_PULL_FACTOR);
					d += back;
				}
				let over = 0;
				if (d !== 0) this.pausing(p, () => { over = r.panBy(-d * r.dpr); });
				if (over > 0) this.wheelPull += over / r.dpr * WHEEL_PULL_FACTOR;
				clearTimeout(this.wheelPullTimer);
				if (this.wheelPull > 0 || this.pullUi.shown)
				{
					this.showPull(this.wheelPull, p.y);
					this.wheelPullTimer = setTimeout(() =>
					{
						const commit = this.wheelPull >= PULL_TO_LIVE;
						this.wheelPull = 0;
						this.endPull(commit);
					}, WHEEL_PULL_END_MS);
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
			const wasLive = r.live;
			this.handleKey(e);
			if (wasLive && !r.live && r.liveState() === 'behind') this.showPausedToast(this.mouse);
		},
		handleKey(e)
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
			const plot = this.$refs.plot.getBoundingClientRect();
			this.tipX = plot.left + this.mouse.x;
			this.tipY = plot.top + this.mouse.y;
			if (!info) { this.tip = null; this.tipKey = ''; return; }
			const title = info.direct ? info.sessionName
				: info.row.unreached ? `Hop ${info.ttl} and beyond: ${hostAt(info.row.session.meta, info.startMs)} has not answered`
					: `Hop ${info.ttl}`;
			const time = formatColumnRange(info.startMs, info.endMs, info.msPerCol);
			let value, valueClass = '';
			const succ = info.n - info.lost;
			if (info.n === 0)
			{
				value = info.pending ? 'Waiting for a reply…' : info.row.collapsed ? 'This hop does not answer pings'
					: info.outside ? 'Not monitored at this time' : 'No data';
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
				address: info.address ? info.address + (info.isDestination && !info.direct ? '  (destination)' : '') : '',
				host: info.host,
				multi: info.multi,
				value,
				valueClass,
				swatch,
				events: info.events,
				paused: this.liveState === 'behind',
				// The row's label is too small to read, or left out: repeat its statistics.
				rowStats: null,
				rowLossy: false,
			};
			const shrunk = this.renderer.rowStatsShrunk(info.row);
			if (shrunk)
			{
				tip.rowStats = shrunk.split(/\s{2,}/).join(' · ');
				tip.rowLossy = info.row.stats.n > 0 && info.row.stats.lost > 0;
			}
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
	width: 28px;
	display: flex;
	box-sizing: border-box;
	border-left: 2px solid transparent;
	font: 600 10px/1 'Segoe UI', system-ui, sans-serif;
	letter-spacing: 0.12em;
	touch-action: none;
}
/* Each row's recent health, beside the row (see GraphRenderer.drawLamps). */
.lamps {
	flex: none;
	display: block;
	align-self: flex-start;
	background: rgba(0, 0, 0, 0.55);
}
.strip-label {
	flex: 1;
	display: flex;
	flex-direction: column;
	align-items: center;
	gap: 8px;
	padding-top: 8px;
}
.strip-text {
	writing-mode: vertical-rl;
	white-space: nowrap;
}
.live-strip.live {
	color: #fff;
	background: linear-gradient(to right, #12305e, #2a62b8);
	border-left-color: #8cc4ff;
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
	border-left-color: #3c3c54;
}
.live-strip.behind .strip-label { position: relative; }
/* The label part (right of the lamps) flashes once a second while paused (see the liveState watcher). */
.live-strip.behind.flash .strip-label {
	color: #fff;
	background: #d07a10;
}
/* Fills in as a pan pulls on past the newest data (see PULL_TO_LIVE). */
.live-strip.behind .strip-label::before {
	content: '';
	position: absolute;
	inset: 0;
	background: linear-gradient(to right, #12305e, #2a62b8);
	opacity: var(--pull, 0);
	pointer-events: none;
}
.live-strip.behind .strip-label > * { position: relative; }
.live-strip.behind:hover { color: #fff; border-left-color: #8cc4ff; }
.live-strip.behind:hover .strip-label { background: #1d2a44; }
.strip-icon { font-size: 13px; letter-spacing: 0; }
.strip-lag {
	margin-top: 10px;
	font-weight: 400;
	letter-spacing: 0.04em;
	opacity: 0.8;
}

/* ----- The present: a line just right of the newest data, fading into the future ----- */
.live-edge {
	position: absolute;
	left: 0;
	top: 0;
	bottom: 22px;
	width: 26px;
	z-index: 3;
	pointer-events: none;
	background: linear-gradient(to right, rgba(200, 228, 255, 0.95) 0, rgba(200, 228, 255, 0.95) 2px,
		rgba(90, 160, 255, 0.4) 2px, rgba(90, 160, 255, 0) 100%);
}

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

/* ----- Go-live indicator, pulled out of the live strip by panning on past the newest data ----- */
.pull-live {
	position: absolute;
	top: 0;
	right: 0;
	bottom: 22px;
	width: 0;
	z-index: 8;
	pointer-events: none;
}
.pull-glow {
	position: absolute;
	top: 0;
	right: 0;
	bottom: 0;
	width: 0;
	background: linear-gradient(to left, rgba(42, 98, 184, 0.7), rgba(42, 98, 184, 0.25) 60%, rgba(42, 98, 184, 0));
	border-right: 2px solid rgba(140, 196, 255, 0.8);
}
.pull-live.armed .pull-glow {
	background: linear-gradient(to left, rgba(60, 130, 230, 0.9), rgba(60, 130, 230, 0.35) 60%, rgba(60, 130, 230, 0));
	border-right-color: #cfe6ff;
}
.pull-badge {
	position: absolute;
	right: 0;
	top: 0;
	width: 44px;
	height: 44px;
	margin-right: -44px;
	border-radius: 50%;
	background: #10182a;
	box-shadow: 0 2px 10px rgba(0, 0, 0, 0.6);
	transition: background-color 0.12s, scale 0.12s;
}
.pull-svg {
	position: absolute;
	inset: 0;
	width: 44px;
	height: 44px;
	transform: rotate(-90deg);
}
.pull-track { fill: none; stroke: #2c3650; stroke-width: 3; }
.pull-ring {
	fill: none;
	stroke: #8cc4ff;
	stroke-width: 3;
	stroke-linecap: round;
	stroke-dasharray: 113.1;
	stroke-dashoffset: 113.1;
}
.pull-icon {
	position: absolute;
	inset: 0;
	display: flex;
	align-items: center;
	justify-content: center;
	color: #8cc4ff;
	font: 600 18px/1 'Segoe UI', system-ui, sans-serif;
}
.pull-text {
	position: absolute;
	top: 50px;
	left: 50%;
	transform: translateX(-50%);
	white-space: nowrap;
	padding: 2px 7px;
	border-radius: 3px;
	background: rgba(10, 16, 30, 0.85);
	color: #cfe6ff;
	font-size: 11px;
}
.pull-live.armed .pull-badge { background: #2a62b8; scale: 1.12; }
.pull-live.armed .pull-ring { stroke: #fff; }
.pull-live.armed .pull-icon { color: #fff; }
.pull-live.armed .pull-text { background: #2a62b8; color: #fff; }
/* Ending: pushed back in, or gone live. */
.pull-live.ending .pull-glow { transition: width 0.18s ease-in, opacity 0.18s; }
.pull-live.ending .pull-badge { transition: transform 0.18s ease-in, opacity 0.18s; }
.pull-live.done .pull-glow { transition: opacity 0.4s ease-out; opacity: 0; }
.pull-live.done .pull-badge { transition: opacity 0.4s ease-out, scale 0.4s ease-out; opacity: 0 !important; scale: 1.5; }
@media (prefers-reduced-motion: reduce) {
	.pull-live.ending .pull-glow, .pull-live.ending .pull-badge { transition: none; }
}

/* ----- Focus marker's tooltip: the whole column at the marker; below the pointer's tooltip ----- */
.focus-tip {
	position: absolute;
	left: 0;
	top: 0;
	z-index: 7;
	pointer-events: none;
	max-width: 340px;
	max-height: calc(100% - 40px);
	overflow: hidden;
	background: rgba(14, 20, 34, 0.92);
	border: 1px solid #2a62b8;
	border-radius: 4px;
	padding: 5px 8px;
	font-size: 11px;
	line-height: 1.4;
	color: #ddd;
	box-shadow: 0 4px 14px rgba(0, 0, 0, 0.5);
}
.ft-rows {
	display: grid;
	grid-template-columns: auto minmax(0, 1fr) auto;
	column-gap: 8px;
	margin-top: 2px;
}
.ft-hop { color: #8a8aa0; text-align: right; font-variant-numeric: tabular-nums; }
.ft-name { color: #b8c4d8; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.ft-value { color: #9f9; text-align: right; white-space: nowrap; font-variant-numeric: tabular-nums; }
.ft-value.bad { color: #ff6b6b; }
.ft-value.warn { color: #ffcf6b; }
.ft-value.muted { color: #888; }

/* ----- Notice that a live view was paused, where the pointer is ----- */
.pause-toast {
	position: absolute;
	z-index: 12;
	transform: translateX(-50%);
	pointer-events: none;
	display: flex;
	align-items: center;
	gap: 10px;
	padding: 7px 14px 7px 11px;
	border-radius: 6px;
	border: 1px solid #ffc36b;
	background: rgba(60, 36, 4, 0.96);
	color: #fff;
	font-size: 13px;
	line-height: 1.3;
	white-space: nowrap;
	box-shadow: 0 4px 18px rgba(0, 0, 0, 0.6), 0 0 0 3px rgba(208, 122, 16, 0.35);
	animation: toast-life 2.6s ease-out forwards;
}
.pause-icon {
	flex: none;
	width: 14px;
	height: 16px;
	border-left: 5px solid #ffc36b;
	border-right: 5px solid #ffc36b;
	box-sizing: border-box;
}
.toast-sub { display: block; font-size: 11px; color: #f0d8b0; }
@keyframes toast-life {
	0% { opacity: 0; transform: translateX(-50%) scale(0.9); }
	8% { opacity: 1; transform: translateX(-50%) scale(1); }
	75% { opacity: 1; }
	100% { opacity: 0; }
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
	position: fixed;
	z-index: 30;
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
.tip-row { color: #b8c4b8; font-size: 11px; margin-top: 4px; padding-top: 3px; border-top: 1px solid #3c3c50; }
.tip-row.lossy { color: #ff9a9a; }
.tip-row-label { color: #9a9aac; }
.tip-paused { color: #ffc36b; font-size: 11px; margin-top: 4px; padding-top: 3px; border-top: 1px solid #3c3c50; }
.swatch { display: inline-block; width: 9px; height: 9px; border-radius: 2px; margin-right: 5px; vertical-align: 0; }
</style>
