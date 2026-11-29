<template>
	<div ref="box" class="layout">
		<div v-for="r in geometry.panes" :key="r.pane.id" class="slot" :style="slotStyle(r)">
			<PingPane :pane="r.pane" />
		</div>
		<div v-for="d in geometry.dividers" :key="d.key" class="divider" :class="[d.dir, { dragging: dragKey === d.key }]"
			:style="dividerStyle(d)" title="Drag to resize" @pointerdown="startDrag($event, d)"></div>
	</div>
</template>

<script>
import PingPane from '@/components/PingPane.vue';
import { useLayoutStore } from '@/stores/layout';

/** Width (CSS px) of the gap between panes. */
const GAP = 5;
/** Width (CSS px) of the grab area of a border. */
const GRAB = 9;
/** Smallest size (CSS px) a pane may be dragged down to. */
const MIN_PANE_PX = 140;

/**
 * Lays out the panes of the layout tree (see stores/layout.js).  The panes are rendered flat, each positioned from the
 * tree, so splitting or closing a pane never re-creates the others (their graphs keep their zoom and position).
 */
export default {
	name: 'LayoutView',
	components: { PingPane },
	setup()
	{
		return { layout: useLayoutStore() };
	},
	data()
	{
		return { dragKey: null };
	},
	computed: {
		/** Every pane's rectangle and every border, in fractions of the whole layout. */
		geometry()
		{
			const panes = [], dividers = [];
			const visit = (node, x, y, w, h) =>
			{
				if (node.type === 'pane')
				{
					panes.push({ pane: node, x, y, w, h });
					return;
				}
				const row = node.dir === 'row';
				let pos = 0;
				node.children.forEach((child, i) =>
				{
					const size = node.sizes[i];
					if (row) visit(child, x + pos * w, y, size * w, h);
					else visit(child, x, y + pos * h, w, size * h);
					pos += size;
					if (i < node.children.length - 1)
						dividers.push({ key: node.id + ':' + i, splitId: node.id, index: i, dir: node.dir, split: { x, y, w, h }, at: row ? x + pos * w : y + pos * h });
				});
			};
			visit(this.layout.root, 0, 0, 1, 1);
			// Panes in a stable order, so moving the layout around does not reorder (and re-create) their elements.
			panes.sort((a, b) => (a.pane.id < b.pane.id ? -1 : 1));
			return { panes, dividers };
		},
	},
	methods: {
		slotStyle(r)
		{
			const e = 1e-6, half = GAP / 2;
			const l = r.x > e ? half : 0, t = r.y > e ? half : 0;
			const rr = r.x + r.w < 1 - e ? half : 0, b = r.y + r.h < 1 - e ? half : 0;
			return {
				left: `calc(${r.x * 100}% + ${l}px)`,
				top: `calc(${r.y * 100}% + ${t}px)`,
				width: `calc(${r.w * 100}% - ${l + rr}px)`,
				height: `calc(${r.h * 100}% - ${t + b}px)`,
			};
		},
		dividerStyle(d)
		{
			const s = d.split;
			if (d.dir === 'row')
				return { left: `calc(${d.at * 100}% - ${GRAB / 2}px)`, width: GRAB + 'px', top: s.y * 100 + '%', height: s.h * 100 + '%' };
			return { top: `calc(${d.at * 100}% - ${GRAB / 2}px)`, height: GRAB + 'px', left: s.x * 100 + '%', width: s.w * 100 + '%' };
		},
		startDrag(e, d)
		{
			if (e.button !== 0) return;
			e.preventDefault();
			const el = e.currentTarget;
			el.setPointerCapture(e.pointerId);
			const box = this.$refs.box.getBoundingClientRect();
			const horizontal = d.dir === 'row';
			const total = (horizontal ? box.width * d.split.w : box.height * d.split.h) || 1;
			const minFraction = Math.min(0.45, Math.max(0.02, MIN_PANE_PX / total));
			const f = this.layout.find(d.splitId);
			if (!f) return;
			const sizes = f.node.sizes;
			let last = horizontal ? e.clientX : e.clientY;
			this.dragKey = d.key;
			const move = (ev) =>
			{
				const pos = horizontal ? ev.clientX : ev.clientY;
				if (pos === last) return;
				const before = sizes[d.index];
				this.layout.resize(d.splitId, d.index, (pos - last) / total, minFraction);
				// Count only the movement that was applied, so the border stays under the pointer at the limits.
				last += (sizes[d.index] - before) * total;
			};
			const end = () =>
			{
				this.dragKey = null;
				el.removeEventListener('pointermove', move);
				el.removeEventListener('pointerup', end);
				el.removeEventListener('pointercancel', end);
			};
			el.addEventListener('pointermove', move);
			el.addEventListener('pointerup', end);
			el.addEventListener('pointercancel', end);
		},
	},
};
</script>

<style scoped>
.layout {
	position: relative;
	flex: 1;
	min-height: 0;
	background: #2a2a38;
}
.slot {
	position: absolute;
	display: flex;
	background: #000;
}
.divider {
	position: absolute;
	z-index: 20;
	touch-action: none;
}
.divider.row { cursor: col-resize; }
.divider.column { cursor: row-resize; }
.divider::after {
	content: '';
	position: absolute;
	inset: 0;
	margin: auto;
	background: transparent;
}
.divider.row::after { width: 3px; }
.divider.column::after { height: 3px; }
.divider:hover::after, .divider.dragging::after { background: #4a6ea8; }
</style>
