<template>
	<div class="reorder">
		<p class="hint">
			Drag a configuration by its handle <span class="hint-handle">⠿</span> to move it (or focus the handle and use the
			arrow keys).  The overview keeps this order, both for the running configurations and for those that are not running.
		</p>
		<div ref="list" class="rlist" :class="{ dragging: !!drag, settling }">
			<div v-for="(c, i) in items" :key="c.guid" :ref="el => setRow(c.guid, el)" class="ritem"
				:class="{ lifted: drag && drag.index === i }" :style="rowStyle(i)">
				<span class="handle" role="button" tabindex="0" :aria-label="`Move ${c.displayName}`" title="Drag to move (or use the arrow keys)"
					@pointerdown="onDown($event, i)" @keydown="onKey($event, i)">⠿</span>
				<span class="dot" :class="{ on: statusOf(c.guid).isRunning }" :title="statusOf(c.guid).isRunning ? 'Running' : 'Not running'"></span>
				<span class="text">
					<span class="name">{{ c.displayName }}</span>
					<span class="hosts">{{ hostsText(c) }}</span>
				</span>
			</div>
		</div>
	</div>
</template>

<script>
import { haptic } from '@/library/haptics';
import { hostsLine } from '@/library/configSummary';

/** How close (CSS px) to the top or bottom of the scrolling area a dragged row scrolls it, and how fast (px per frame at the edge). */
const EDGE_PX = 48;
const EDGE_SPEED = 14;

/**
 * Every configuration in one list, to put them in order by dragging their handles.  Only the handle starts a drag, so a
 * touchscreen still scrolls the list anywhere else.  Each drop emits the new order (a list of guids).
 */
export default {
	name: 'ReorderList',
	props: {
		configurations: { type: Array, required: true },
		statusOf: { type: Function, required: true },
		/** The element that scrolls the list (auto-scrolled while dragging near its edges). */
		scroller: { type: Function, default: null },
	},
	emits: ['reorder'],
	data()
	{
		return {
			/** { index, target, dy, gap }: the row being dragged, the slot it would drop into, and its offset (CSS px). */
			drag: null,
			/** The dropped row's offset from its new slot, animated to 0 (FLIP), and no other transitions meanwhile. */
			settle: null,
			settling: false,
		};
	},
	computed: {
		items() { return this.configurations; },
	},
	created()
	{
		this.rows = new Map();
	},
	beforeUnmount()
	{
		this.endDrag();
	},
	methods: {
		hostsText(c) { return hostsLine(c); },
		setRow(guid, el)
		{
			if (el) this.rows.set(guid, el);
			else this.rows.delete(guid);
		},
		rowStyle(i)
		{
			const d = this.drag;
			if (this.settle && this.items[i].guid === this.settle.guid) return { transform: `translateY(${this.settle.dy}px)`, zIndex: 2 };
			if (!d) return null;
			if (i === d.index) return { transform: `translateY(${d.dy}px)` };
			if (d.target < d.index && i >= d.target && i < d.index) return { transform: `translateY(${d.gap}px)` };
			if (d.target > d.index && i > d.index && i <= d.target) return { transform: `translateY(${-d.gap}px)` };
			return null;
		},

		// ----- Dragging -----

		onDown(e, i)
		{
			if (this.drag || (e.pointerType === 'mouse' && e.button !== 0)) return;
			e.preventDefault();
			const handle = e.currentTarget;
			try { handle.setPointerCapture(e.pointerId); } catch { /* the pointer is gone already */ }
			// Each row's top and middle as laid out now (rows keep their layout while dragging: only transforms move).
			const els = this.items.map(c => this.rows.get(c.guid));
			const rects = els.map(el => el.getBoundingClientRect());
			const gap = rects.length > 1 ? rects[1].top - rects[0].bottom : 0;
			this.geom = {
				mids: rects.map(r => r.top + r.height / 2),
				gap: rects[i].height + gap,
				startY: e.clientY,
				startScroll: this.scroller?.()?.scrollTop || 0,
				pointerId: e.pointerId,
				touch: e.pointerType !== 'mouse',
				handle,
				lastY: e.clientY,
			};
			this.drag = { index: i, target: i, dy: 0, gap: this.geom.gap };
			if (this.geom.touch) haptic('grab');
			this.onMove = (ev) => { if (ev.pointerId === this.geom.pointerId) { this.geom.lastY = ev.clientY; this.update(); } };
			this.onUp = (ev) => { if (ev.pointerId === this.geom.pointerId) this.finish(ev.type !== 'pointercancel'); };
			handle.addEventListener('pointermove', this.onMove);
			handle.addEventListener('pointerup', this.onUp);
			handle.addEventListener('pointercancel', this.onUp);
			this.raf = requestAnimationFrame(() => this.autoScroll());
		},
		/** Moves the dragged row to the pointer and works out the slot it is over. */
		update()
		{
			const g = this.geom, d = this.drag;
			if (!g || !d) return;
			const scroll = (this.scroller?.()?.scrollTop || 0) - g.startScroll;
			const dy = g.lastY - g.startY + scroll;
			const center = g.mids[d.index] + dy;
			let target = d.index;
			for (let j = 0; j < g.mids.length; j++)
			{
				if (j < d.index && center < g.mids[j]) target--;
				else if (j > d.index && center > g.mids[j]) target++;
			}
			if (target !== d.target && g.touch) haptic('tick');
			this.drag = { ...d, dy, target };
		},
		autoScroll()
		{
			this.raf = 0;
			const g = this.geom, sc = this.scroller?.();
			if (!g || !this.drag) return;
			if (sc)
			{
				const r = sc.getBoundingClientRect();
				let v = 0;
				if (g.lastY < r.top + EDGE_PX) v = -EDGE_SPEED * Math.min(1, (r.top + EDGE_PX - g.lastY) / EDGE_PX);
				else if (g.lastY > r.bottom - EDGE_PX) v = EDGE_SPEED * Math.min(1, (g.lastY - (r.bottom - EDGE_PX)) / EDGE_PX);
				if (v !== 0)
				{
					const before = sc.scrollTop;
					sc.scrollTop += v;
					if (sc.scrollTop !== before) this.update();
				}
			}
			this.raf = requestAnimationFrame(() => this.autoScroll());
		},
		finish(commit)
		{
			const d = this.drag, g = this.geom;
			this.endDrag();
			if (!d) return;
			if (!commit || d.target === d.index)
			{
				this.animateSettle(this.items[d.index].guid, d.dy);
				return;
			}
			// Where the row is now, relative to the slot it drops into: it glides the rest of the way.
			const slotOffset = (d.target - d.index) * g.gap;
			const guid = this.items[d.index].guid;
			const order = this.items.map(c => c.guid);
			order.splice(d.index, 1);
			order.splice(d.target, 0, guid);
			if (g.touch) haptic('drop');
			this.$emit('reorder', order);
			this.animateSettle(guid, d.dy - slotOffset);
		},
		endDrag()
		{
			const g = this.geom;
			if (g)
			{
				g.handle.removeEventListener('pointermove', this.onMove);
				g.handle.removeEventListener('pointerup', this.onUp);
				g.handle.removeEventListener('pointercancel', this.onUp);
				try { g.handle.releasePointerCapture(g.pointerId); } catch { /* released already */ }
			}
			if (this.raf) cancelAnimationFrame(this.raf);
			this.raf = 0;
			this.geom = null;
			this.drag = null;
		},
		/** Shows a row `dy` px from its slot without a transition (everything else jumps to its new place), then glides it in. */
		animateSettle(guid, dy)
		{
			this.settling = true;
			this.settle = { guid, dy };
			this.$nextTick(() =>
			{
				// Lay out the jump first, or the browser sees only the end state and nothing glides.
				void this.$refs.list?.offsetHeight;
				this.settling = false;
				this.settle = null;
			});
		},

		// ----- Keyboard -----

		onKey(e, i)
		{
			const to = e.key === 'ArrowUp' ? i - 1 : e.key === 'ArrowDown' ? i + 1 : e.key === 'Home' ? 0 : e.key === 'End' ? this.items.length - 1 : null;
			if (to === null) return;
			e.preventDefault();
			if (to < 0 || to >= this.items.length || to === i) return;
			const order = this.items.map(c => c.guid);
			const [guid] = order.splice(i, 1);
			order.splice(to, 0, guid);
			this.$emit('reorder', order);
			this.$nextTick(() => this.rows.get(guid)?.querySelector('.handle')?.focus());
		},
	},
};
</script>

<style scoped>
.reorder { max-width: 720px; }
.hint { margin: 2px 2px 12px; color: #8a8ea4; line-height: 1.5; }
.hint-handle { color: #c8cce0; }

.rlist { display: flex; flex-direction: column; gap: 6px; }
.ritem {
	position: relative;
	display: flex;
	align-items: center;
	gap: 10px;
	min-height: 44px;
	padding: 0 10px 0 0;
	background: #15151d;
	border: 1px solid #262634;
	border-radius: 4px;
	transition: transform 160ms ease;
}
.rlist.dragging .ritem { user-select: none; -webkit-user-select: none; }
.rlist.settling .ritem { transition: none; }
.ritem.lifted {
	z-index: 2;
	transition: none;
	background: #1d1d2a;
	border-color: #5a7ac0;
	box-shadow: 0 6px 20px rgba(0, 0, 0, 0.55);
}

.handle {
	align-self: stretch;
	display: flex;
	align-items: center;
	justify-content: center;
	width: 44px;
	flex-shrink: 0;
	font-size: 20px;
	color: #8a8ea4;
	cursor: grab;
	/* The handle alone takes over touches; the rest of the row scrolls the page as usual. */
	touch-action: none;
	user-select: none;
	-webkit-user-select: none;
	-webkit-touch-callout: none;
	border-radius: 3px 0 0 3px;
	outline: none;
}
.handle:hover { color: #d0d4ec; background: #1e1e2a; }
.handle:focus-visible { color: #fff; background: #2a3450; }
.ritem.lifted .handle { cursor: grabbing; color: #fff; }
.rlist.dragging, .rlist.dragging .handle { cursor: grabbing; }

.dot { width: 8px; height: 8px; border-radius: 50%; background: #444452; flex-shrink: 0; }
.dot.on { background: #4caf50; }
.text { min-width: 0; flex: 1; display: flex; flex-direction: column; padding: 4px 0; }
.name { color: #d4d6e4; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.hosts { color: #7c7c8c; font-size: 12px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
</style>
