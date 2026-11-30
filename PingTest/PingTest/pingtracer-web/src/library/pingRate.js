/**
 * A configuration's ping rate is `pingIntervalMs`: milliseconds between pings, or 0 while paused (the configuration keeps
 * running but sends no pings).  The editor sets it with PingTracer 2.x's rate slider, or as a number of milliseconds.
 *
 * The slider runs from -10 to 10, as in PingTracer 2.x: n > 0 sends n pings per second (an interval of 1000 / n ms,
 * rounded down), n < 0 sends one ping every -n seconds, and the middle, 0, is paused.
 */
export const SLIDER_MIN = -10;
export const SLIDER_MAX = 10;
/** The range of an interval entered in milliseconds (and of any interval but 0): 100 ms to one day. */
export const MIN_INTERVAL_MS = 100;
export const MAX_INTERVAL_MS = 86_400_000;

/** The interval of a slider position (0: paused). */
export function sliderToIntervalMs(pos)
{
	if (pos > 0) return Math.max(MIN_INTERVAL_MS, Math.floor(1000 / pos));
	if (pos < 0) return -pos * 1000;
	return 0;
}

/** The label beside the slider, worded as in PingTracer 2.x. */
export function sliderLabel(pos)
{
	if (pos > 0) return pos + ' ping' + (pos === 1 ? '' : 's') + '/sec';
	if (pos < 0) return -pos + ' sec/ping';
	return '0 pings/sec (paused)';
}

/**
 * The slider position for an interval: the position with exactly that interval (1000 ms is "1 ping/sec", not "1 sec/ping"),
 * otherwise the nearest one.  0 (paused) for an interval of 0.
 */
export function intervalMsToSlider(ms)
{
	if (!(ms > 0)) return 0;
	let best = 1, bestDist = Infinity;
	for (let pos = SLIDER_MAX; pos >= SLIDER_MIN; pos--)
	{
		if (pos === 0) continue;
		const dist = Math.abs(Math.log(sliderToIntervalMs(pos) / ms));
		if (dist < bestDist) { best = pos; bestDist = dist; }
	}
	return best;
}

/** True if the slider can set this interval exactly. */
export function isSliderInterval(ms)
{
	return ms === 0 || sliderToIntervalMs(intervalMsToSlider(ms)) === ms;
}

/** True if `ms` may be entered as an interval: a whole number of milliseconds from 100 to one day. */
export function isValidIntervalMs(ms)
{
	return Number.isInteger(ms) && ms >= MIN_INTERVAL_MS && ms <= MAX_INTERVAL_MS;
}

/** Describes an interval as a rate in the slider's words, e.g. "4 pings/sec", "1 ping/sec", "2.5 sec/ping", "paused". */
export function describeIntervalMs(ms)
{
	if (!(ms > 0)) return 'paused';
	if (ms < 1000) return `${+(1000 / ms).toFixed(1)} pings/sec`;
	if (ms === 1000) return '1 ping/sec';
	const units = [[86_400_000, 'day'], [3_600_000, 'hr'], [60_000, 'min'], [1000, 'sec']];
	const [size, unit] = units.find(([size]) => ms >= size);
	return `${+(ms / size).toFixed(2)} ${unit}/ping`;
}
