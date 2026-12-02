<template>
	<div class="card" role="link" tabindex="0" @click="onClick" @keydown.enter="$emit('open')" v-on="gesture.handlers">
		<div class="head">
			<span class="dot" :style="{ background: dotColor }" :title="dotTitle"></span>
			<span class="name" @pointerenter="onNameEnter" @pointerleave="$emit('nameLeave')">{{ config.displayName }}</span>
			<span class="summary" :title="summaryTitle">
				<span v-if="latencyText" class="lat">{{ latencyText }}</span>
				<span v-if="lossText" class="loss" :class="{ some: summary && summary.lost > 0 }">{{ lossText }}</span>
				<span v-if="!latencyText && !lossText" class="muted">{{ statusText }}</span>
			</span>
		</div>
		<div ref="box" class="wf" @mousemove="onMove" @mouseleave="tip = null">
			<canvas ref="canvas"></canvas>
			<div v-if="placeholder" class="wf-msg">{{ placeholder }}</div>
		</div>
		<Teleport to="body">
			<div v-if="tip" class="wf-tip" :style="tipStyle">
				<div v-if="tip.group" class="tip-group">{{ tip.group }}</div>
				<div class="tip-title">{{ tip.title }}</div>
				<div class="tip-time">{{ tip.time }}</div>
				<div class="tip-value" :class="tip.cls">{{ tip.value }}</div>
			</div>
		</Teleport>
	</div>
</template>

<script>
import { WaterfallView, waterfalls, healthCss } from '@/library/Waterfall';
import dataStore from '@/library/DataStore';
import { formatColumnRange, formatSpan } from '@/library/format';
import { usePingStore } from '@/stores/ping';
import { menuGesture } from '@/library/menuGesture';

/**
 * A running configuration on the overview page: its name, a one-line summary and its waterfall (see Waterfall.js).
 * Clicking it opens the configuration's full graph; right-click or a long press opens its menu (emitted as `menu`), and
 * pointing at the name shows its summary (`nameEnter` with the name's rectangle, then `nameLeave`).
 */
export default {
	name: 'WaterfallCard',
	props: {
		config: { type: Object, required: true },
		status: { type: Object, required: true },
	},
	emits: ['open', 'menu', 'nameEnter', 'nameLeave'],
	setup()
	{
		return { store: usePingStore() };
	},
	created()
	{
		this.gesture = menuGesture((x, y) =>
		{
			this.tip = null;
			this.$emit('nameLeave');
			this.$emit('menu', { x, y });
		});
	},
	data()
	{
		return { summary: null, tip: null, hasSessions: false };
	},
	computed: {
		channel() { return 'cfg:' + this.config.guid; },
		latencyText()
		{
			const s = this.summary;
			if (!s || s.dests === 0) return '';
			if (s.avg == null) return s.recentN > 0 ? 'no reply' : '';
			return Math.round(s.avg) + ' ms';
		},
		lossText()
		{
			const s = this.summary;
			if (!s || s.n === 0) return '';
			const pct = s.lost / s.n * 100;
			return (pct === 0 ? '0' : pct < 0.1 ? '<0.1' : pct < 10 ? pct.toFixed(1) : Math.round(pct)) + '% loss';
		},
		summaryTitle()
		{
			const s = this.summary;
			if (!s) return '';
			const span = formatSpan(s.spanMs);
			return `Recent round trip time to the destination${s.dests > 1 ? ' (the slowest of them)' : ''}, and loss over the last ${span}: ${s.lost.toLocaleString()} of ${s.n.toLocaleString()} pings`;
		},
		statusText() { return this.status.starting ? 'Starting…' : this.status.status; },
		dotColor()
		{
			const s = this.summary;
			if (!s || (s.avg == null && !s.recentN)) return '#555';
			if (s.overdue || s.avg == null) return healthCss(this.config, null, 1);
			return healthCss(this.config, s.avg, s.recentLoss);
		},
		dotTitle()
		{
			const s = this.summary;
			if (!s || (s.avg == null && !s.recentN)) return 'No recent results yet';
			if (s.overdue) return 'Replies are overdue';
			if (s.avg == null) return 'The destination is not answering';
			return s.recentLoss > 0 ? `Recent loss: ${Math.round(s.recentLoss * 100)}%` : 'Recent pings answered';
		},
		placeholder()
		{
			if (!this.store.connected) return 'Not connected';
			if (!this.hasSessions) return this.status.loading ? 'Loading saved data…' : 'Starting…';
			return '';
		},
		tipStyle()
		{
			const t = this.tip;
			if (!t) return {};
			const w = 300, x = Math.min(t.x + 14, window.innerWidth - w - 8);
			const y = t.y + 18 + 90 > window.innerHeight ? t.y - 90 : t.y + 18;
			return { left: Math.max(4, x) + 'px', top: Math.max(4, y) + 'px', maxWidth: w + 'px' };
		},
	},
	watch: {
		config(cfg) { this.view?.setConfig(cfg); },
	},
	mounted()
	{
		this.unsubscribe = this.store.subscribe(this.channel);
		this.view = new WaterfallView(this.$refs.canvas, this.channel, (summary) => this.onDrawn(summary));
		this.view.setConfig(this.config);
		waterfalls.add(this.view);
		this.resizeObserver = new ResizeObserver(entries => this.measure(entries[entries.length - 1]));
		try { this.resizeObserver.observe(this.$refs.box, { box: 'device-pixel-content-box' }); }
		catch { this.resizeObserver.observe(this.$refs.box); }
		this.measure(null);
	},
	beforeUnmount()
	{
		this.resizeObserver?.disconnect();
		this.view?.destroy();
		this.view = null;
		if (this.unsubscribe) this.unsubscribe();
		this.unsubscribe = null;
	},
	methods: {
		onClick()
		{
			if (!this.gesture.recentlyOpened()) this.$emit('open');
		},
		onNameEnter(e)
		{
			if (e.pointerType === 'mouse') this.$emit('nameEnter', e.currentTarget.getBoundingClientRect());
		},
		measure(entry)
		{
			const box = this.$refs.box;
			if (!box || !this.view) return;
			const dpr = window.devicePixelRatio || 1;
			let W = Math.round(box.clientWidth * dpr);
			const dev = entry && entry.devicePixelContentBoxSize && entry.devicePixelContentBoxSize[0];
			if (dev && Math.abs(dev.inlineSize - W) <= 1) W = dev.inlineSize;
			this.view.setWidth(W, dpr);
		},
		onDrawn(summary)
		{
			const prev = this.summary;
			if (!prev || prev.n !== summary.n || prev.lost !== summary.lost || prev.avg !== summary.avg || prev.overdue !== summary.overdue
				|| prev.recentLoss !== summary.recentLoss || prev.recentN !== summary.recentN || prev.spanMs !== summary.spanMs || prev.dests !== summary.dests)
				this.summary = summary;
			const has = dataStore.getSessions(this.channel).length > 0;
			if (has !== this.hasSessions) this.hasSessions = has;
			if (this.tip && this.lastPointer) this.updateTip(this.lastPointer);
		},
		onMove(e)
		{
			this.lastPointer = { clientX: e.clientX, clientY: e.clientY };
			this.updateTip(this.lastPointer);
		},
		updateTip(p)
		{
			const v = this.view;
			const rect = this.$refs.canvas.getBoundingClientRect();
			const hit = v && v.hit(p.clientX - rect.left, p.clientY - rect.top);
			if (!hit)
			{
				this.tip = null;
				return;
			}
			const d = v.describe(hit);
			let value, cls = '';
			if (d.n === 0) value = 'No results';
			else if (d.avg == null)
			{
				value = d.silent ? `${d.n === 1 ? 'No reply' : `No replies to ${d.n} pings`} (this router does not answer pings)` : d.n === 1 ? 'Lost' : `All ${d.n} pings lost`;
				cls = d.silent ? '' : 'bad';
			}
			else
			{
				value = d.n - d.lost === 1 ? `${d.max} ms` : `${Math.round(d.avg)} ms average (${d.min}–${d.max} ms, ${d.n - d.lost} replies)`;
				if (d.lost > 0)
				{
					value += ` · ${d.lost} of ${d.n} lost`;
					cls = 'bad';
				}
			}
			this.tip = {
				x: p.clientX, y: p.clientY, group: d.group, title: d.title, value, cls,
				time: formatColumnRange(d.startMs, d.endMs, d.endMs - d.startMs),
			};
		},
	},
};
</script>

<style scoped>
.card {
	background: #15151d;
	border: 1px solid #262634;
	border-radius: 4px;
	padding: 4px 6px 6px;
	cursor: pointer;
	min-width: 0;
	outline: none;
	/* A long press opens the card's menu, not the browser's. */
	-webkit-touch-callout: none;
	-webkit-user-select: none;
	user-select: none;
}
.card:hover { border-color: #3d4a6a; background: #181822; }
.card:focus-visible { border-color: #5a7ac0; }

.head {
	display: flex;
	align-items: center;
	gap: 6px;
	height: 18px;
	margin-bottom: 3px;
	font-size: 12px;
	white-space: nowrap;
}
.dot { width: 8px; height: 8px; border-radius: 50%; flex-shrink: 0; }
.name { min-width: 0; flex: 0 1 auto; margin-right: auto; overflow: hidden; text-overflow: ellipsis; color: #d4d6e4; }
.summary { flex-shrink: 0; display: flex; gap: 8px; color: #a8acc0; font-variant-numeric: tabular-nums; }
.loss.some { color: #ff8080; }
.muted { color: #7c7c8c; }

.wf { position: relative; min-height: 20px; line-height: 0; }
.wf canvas { display: block; }
.wf-msg {
	position: absolute;
	inset: 0;
	display: flex;
	align-items: center;
	justify-content: center;
	font-size: 11.5px;
	line-height: 1.2;
	color: #7c7c8c;
}
</style>

<style>
/* The tooltip is teleported to the body, outside the card's scoped styles. */
.wf-tip {
	position: fixed;
	z-index: 1500;
	pointer-events: none;
	background: rgba(20, 20, 30, 0.96);
	border: 1px solid #3a3a50;
	border-radius: 4px;
	padding: 5px 9px;
	font-size: 12px;
	line-height: 1.45;
	color: #dcdce6;
	box-shadow: 0 4px 14px rgba(0, 0, 0, 0.5);
}
.wf-tip .tip-group { color: #8f93aa; font-size: 11px; }
.wf-tip .tip-title { color: #f0f0f8; overflow-wrap: anywhere; }
.wf-tip .tip-time { color: #9a9eb4; }
.wf-tip .tip-value.bad { color: #ff8a8a; }
</style>
