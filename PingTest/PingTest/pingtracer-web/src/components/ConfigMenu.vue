<template>
	<Teleport to="body">
		<div ref="menu" class="cfg-menu" role="menu" :style="style" @keydown="onKey" @contextmenu.prevent>
			<div class="m-head">
				<div class="m-name">{{ config.displayName }}</div>
				<div class="m-hosts">{{ hosts }}</div>
			</div>
			<div class="m-sep"></div>
			<button class="m-item" role="menuitem" @click="act('open')"><span class="m-ico">⤢</span>Open graph</button>
			<button v-if="status.isRunning" class="m-item" role="menuitem" :disabled="!connected" @click="act('stop')"><span class="m-ico stop">■</span>Stop</button>
			<button v-else class="m-item" role="menuitem" :disabled="!connected || status.starting" @click="act('start')"><span class="m-ico start">▶</span>Start</button>
			<button class="m-item" role="menuitem" :disabled="!connected" @click="act('edit')"><span class="m-ico">✎</span>Edit configuration…</button>
			<div class="m-sep"></div>
			<button class="m-item" role="menuitem" @click="act('reorder')"><span class="m-ico">⇅</span>Reorder configurations…</button>
		</div>
	</Teleport>
</template>

<script>
import { hostsLine } from '@/library/configSummary';

/**
 * The context menu of a configuration on the overview (right-click, the menu key, or a long press).  Its header names the
 * configuration and its hosts, which a touchscreen has no tooltip to show.
 */
export default {
	name: 'ConfigMenu',
	props: {
		config: { type: Object, required: true },
		status: { type: Object, required: true },
		connected: { type: Boolean, default: true },
		/** Where it was opened (client coordinates). */
		x: { type: Number, required: true },
		y: { type: Number, required: true },
	},
	emits: ['open', 'start', 'stop', 'edit', 'reorder', 'close'],
	data()
	{
		return { style: { left: this.x + 'px', top: this.y + 'px', visibility: 'hidden' } };
	},
	computed: {
		hosts() { return hostsLine(this.config, 3); },
	},
	mounted()
	{
		this.place();
		this.$refs.menu.querySelector('button:not(:disabled)')?.focus({ preventScroll: true });
		this.onOutside = (e) => { if (!this.$refs.menu?.contains(e.target)) this.$emit('close'); };
		this.onAway = () => this.$emit('close');
		// Capture: a press elsewhere closes the menu before it does anything else (a card under it is not opened).
		document.addEventListener('pointerdown', this.onOutside, true);
		window.addEventListener('resize', this.onAway);
		window.addEventListener('blur', this.onAway);
		document.addEventListener('scroll', this.onAway, true);
	},
	beforeUnmount()
	{
		document.removeEventListener('pointerdown', this.onOutside, true);
		window.removeEventListener('resize', this.onAway);
		window.removeEventListener('blur', this.onAway);
		document.removeEventListener('scroll', this.onAway, true);
	},
	methods: {
		/** At the point it was opened, kept on screen. */
		place()
		{
			const el = this.$refs.menu;
			const w = el.offsetWidth, h = el.offsetHeight;
			const vw = window.innerWidth, vh = window.innerHeight;
			const left = Math.max(4, Math.min(this.x, vw - w - 4));
			const top = this.y + h + 4 <= vh ? this.y : Math.max(4, this.y - h);
			this.style = { left: left + 'px', top: top + 'px' };
		},
		act(what)
		{
			this.$emit(what);
			this.$emit('close');
		},
		onKey(e)
		{
			const items = [...this.$refs.menu.querySelectorAll('button:not(:disabled)')];
			const i = items.indexOf(document.activeElement);
			if (e.key === 'Escape') this.$emit('close');
			else if (e.key === 'ArrowDown') items[(i + 1) % items.length]?.focus();
			else if (e.key === 'ArrowUp') items[(i - 1 + items.length) % items.length]?.focus();
			else if (e.key === 'Home') items[0]?.focus();
			else if (e.key === 'End') items[items.length - 1]?.focus();
			else if (e.key === 'Tab') this.$emit('close');
			else return;
			e.preventDefault();
			e.stopPropagation();
		},
	},
};
</script>

<style scoped>
.cfg-menu {
	position: fixed;
	z-index: 1600;
	min-width: 210px;
	max-width: min(340px, calc(100vw - 8px));
	padding: 4px 0;
	background: #1b1b26;
	border: 1px solid #3a3a4c;
	border-radius: 5px;
	box-shadow: 0 8px 28px rgba(0, 0, 0, 0.6);
	font-size: 13px;
	color: #e0e0e0;
	user-select: none;
	-webkit-user-select: none;
}
.m-head { padding: 4px 12px 5px; }
.m-name { color: #f0f0f8; font-weight: 600; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.m-hosts { color: #8f93aa; font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.m-sep { height: 1px; margin: 4px 0; background: #2e2e3e; }
.m-item {
	display: flex;
	align-items: center;
	width: 100%;
	padding: 7px 14px 7px 10px;
	background: none;
	border: none;
	color: #e0e0e0;
	font-size: 13px;
	text-align: left;
	cursor: pointer;
	white-space: nowrap;
}
.m-item:hover:not(:disabled), .m-item:focus-visible { background: #2c2c40; outline: none; }
.m-item:disabled { opacity: 0.45; cursor: default; }
.m-ico { display: inline-block; width: 22px; text-align: center; margin-right: 6px; color: #b8bcd8; }
.m-ico.start { color: #8fe08f; }
.m-ico.stop { color: #ff9090; }
@media (pointer: coarse) {
	.m-item { padding: 11px 16px 11px 10px; font-size: 14px; }
}
</style>
