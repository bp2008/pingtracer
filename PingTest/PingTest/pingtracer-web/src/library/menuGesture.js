import { haptic } from './haptics';

/** How long a touch must stay down to open a menu (ms), and how far it may move meanwhile (CSS px). */
const LONG_PRESS_MS = 500;
const SLOP_PX = 10;

/**
 * One context-menu gesture for an element: right-click, the keyboard's menu key, or a long press on a touchscreen (iOS
 * Safari has no contextmenu event for that; Android has, and both are handled once).  `open(x, y)` gets the point to
 * show the menu at (client coordinates).  Bind the returned `handlers` to the element (v-on="…handlers"), and check `recentlyOpened()` in its
 * click handler: lifting the finger after a long press must not also click.
 */
export function menuGesture(open)
{
	let timer = 0, press = null, openedAt = 0;
	const cancel = () =>
	{
		clearTimeout(timer);
		timer = 0;
		press = null;
	};
	const fire = (x, y) =>
	{
		cancel();
		openedAt = Date.now();
		open(x, y);
	};
	const handlers = {
		pointerdown(e)
		{
			if (e.pointerType !== 'touch') return;
			cancel();
			press = { x: e.clientX, y: e.clientY };
			timer = setTimeout(() =>
			{
				if (!press) return;
				haptic('grab');
				fire(press.x, press.y);
			}, LONG_PRESS_MS);
		},
		pointermove(e)
		{
			if (press && Math.hypot(e.clientX - press.x, e.clientY - press.y) > SLOP_PX) cancel();
		},
		pointerup: cancel,
		pointercancel: cancel,
		contextmenu(e)
		{
			e.preventDefault();
			e.stopPropagation();
			if (Date.now() - openedAt < 1000) return; // the long press opened it already
			if (press) haptic('grab');
			let x = e.clientX, y = e.clientY;
			if (x === 0 && y === 0) // from the keyboard
			{
				const r = e.currentTarget.getBoundingClientRect();
				x = r.left + 16;
				y = r.top + Math.min(24, r.height / 2);
			}
			fire(x, y);
		},
	};
	return { handlers, recentlyOpened: () => Date.now() - openedAt < 700 };
}
