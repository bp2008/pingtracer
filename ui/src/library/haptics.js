/**
 * Haptic feedback for touch interactions (picking up and dropping an item, passing over a slot, opening a menu with a
 * long press).  Call it from the touch event's handler: browsers only allow it during a user gesture.
 *
 * - Android browsers: the Vibration API.
 * - iOS Safari (18 and later) has no Vibration API, but toggling an <input type="checkbox" switch> plays the system's
 *   selection tap, also when the toggle comes from clicking its label in script.  Older iOS ignores the attribute (the
 *   hidden checkbox just toggles silently).
 * - Elsewhere it does nothing.
 */

const PATTERNS = {
	/** An item picked up, or a menu opened by a long press. */
	grab: 14,
	/** A dragged item moved to another slot. */
	tick: 6,
	/** An item dropped into place. */
	drop: 22,
};

let iosLabel = null;

function iosTap()
{
	if (!iosLabel)
	{
		iosLabel = document.createElement('label');
		iosLabel.setAttribute('aria-hidden', 'true');
		iosLabel.style.cssText = 'position:fixed;left:-100px;top:0;width:1px;height:1px;overflow:hidden;opacity:0;pointer-events:none';
		const input = document.createElement('input');
		input.type = 'checkbox';
		input.setAttribute('switch', '');
		input.tabIndex = -1;
		iosLabel.appendChild(input);
		document.body.appendChild(iosLabel);
	}
	iosLabel.click();
}

/** Plays a haptic pattern ('grab', 'tick' or 'drop') if the device can. */
export function haptic(kind)
{
	try
	{
		if (typeof navigator.vibrate === 'function') navigator.vibrate(PATTERNS[kind] ?? 10);
		else if (/iP(hone|ad|od)/.test(navigator.userAgent) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1)) iosTap();
	}
	catch { /* not allowed now; feedback is optional */ }
}
