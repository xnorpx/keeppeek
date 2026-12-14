import type { Page } from 'playwright';
import type { DemoNarrationManifest } from '../src/lib/server/storybook/demo-narration';
import type { DemoAction, DemoMetadata, DemoViewport } from '../src/lib/storybook/demo';

export type Point = {
	x: number;
	y: number;
};

export type ElementBox = {
	x: number;
	y: number;
	width: number;
	height: number;
};

export type CameraFocusTransform = {
	scale: number;
	translateX: number;
	translateY: number;
	transformCss: string;
};

export type ResolvedDemoAction = {
	index: number;
	action: DemoAction;
	resolvedAtMs: number;
};

const MAX_BEZIER_STEPS = 120;
const MAX_BEZIER_ARC_PX = 48;
const DEFAULT_BEZIER_ARC_INTENSITY = 0.14;
const DEFAULT_CURSOR_GLIDE_MS = 280;
const DEFAULT_TYPE_DELAY_MS = 48;
const MIN_TYPE_DELAY_MS = 15;
const MAX_TYPE_DELAY_MS = 250;
const DEFAULT_FOCUS_DURATION_MS = 520;
const MAX_RETINA_WIDTH = 1_920;
const MAX_RETINA_HEIGHT = 1_080;
const RETINA_DEVICE_SCALE_MAX = 2;
const VOICE_LED_ACTION_TAIL_MS = 500;
const ACTION_DRIFT_LIMIT_MS = 1_200;

// Chromium screencast emits 1x CSS pixels unless the browser launches with forced scale factor.
export const RETINA_CHROMIUM_LAUNCH_ARGS = ['--force-device-scale-factor=2'] as const;

export function easeInOutCubic(progress: number): number {
	const clamped = Math.max(0, Math.min(1, progress));
	return clamped < 0.5 ? 4 * clamped * clamped * clamped : 1 - Math.pow(-2 * clamped + 2, 3) / 2;
}

export function computeRemainingStepWaitMs(
	startedAtMs: number,
	targetElapsedMs: number,
	nowMs: number
): number {
	return Math.max(0, startedAtMs + targetElapsedMs - nowMs);
}

export function sampleCubicBezierPath(
	from: Point,
	to: Point,
	steps: number,
	arcIntensity = DEFAULT_BEZIER_ARC_INTENSITY
): Point[] {
	if (!Number.isInteger(steps) || steps < 1 || steps > MAX_BEZIER_STEPS) {
		throw new Error(`steps must be an integer between 1 and ${MAX_BEZIER_STEPS}`);
	}
	const dx = to.x - from.x;
	const dy = to.y - from.y;
	const distance = Math.hypot(dx, dy);
	if (distance < 0.5) {
		return Array.from({ length: steps + 1 }, () => ({ x: to.x, y: to.y }));
	}

	const arcOffset = Math.min(MAX_BEZIER_ARC_PX, distance * Math.max(0, arcIntensity));
	const normalX = -dy / distance;
	const normalY = dx / distance;
	const c1: Point = {
		x: from.x + dx * 0.28 + normalX * arcOffset,
		y: from.y + dy * 0.28 + normalY * arcOffset
	};
	const c2: Point = {
		x: from.x + dx * 0.74 + normalX * (arcOffset * 0.45),
		y: from.y + dy * 0.74 + normalY * (arcOffset * 0.45)
	};

	const points: Point[] = [];
	for (let step = 0; step <= steps; step += 1) {
		const t = easeInOutCubic(step / steps);
		const inv = 1 - t;
		const x =
			inv * inv * inv * from.x +
			3 * inv * inv * t * c1.x +
			3 * inv * t * t * c2.x +
			t * t * t * to.x;
		const y =
			inv * inv * inv * from.y +
			3 * inv * inv * t * c1.y +
			3 * inv * t * t * c2.y +
			t * t * t * to.y;
		points.push({ x: Math.round(x * 100) / 100, y: Math.round(y * 100) / 100 });
	}
	return points;
}

export function computeTypingDelaysMs(text: string, baseDelayMs = DEFAULT_TYPE_DELAY_MS): number[] {
	if (!Number.isFinite(baseDelayMs) || baseDelayMs <= 0) {
		throw new Error('baseDelayMs must be a positive number');
	}
	const delays: number[] = [];
	for (let index = 0; index < text.length; index += 1) {
		const char = text[index]!;
		const previous = index > 0 ? text[index - 1] : '';
		const cadenceOffset = ((index * 17) % 5) * 4 - 8;
		let delay = baseDelayMs + cadenceOffset;
		if (char === previous) delay -= 10;
		if (/[.\-/:@_\s]/.test(char)) delay += 36;
		delays.push(Math.round(Math.max(MIN_TYPE_DELAY_MS, Math.min(MAX_TYPE_DELAY_MS, delay))));
	}
	return delays;
}

export function computeCameraFocusTransform(
	viewport: DemoViewport,
	targetBox: ElementBox | null,
	scale: number
): CameraFocusTransform {
	if (!Number.isFinite(scale) || scale < 1 || scale > 4) {
		throw new Error('Camera focus scale must be between 1 and 4');
	}
	if (scale <= 1.001 || targetBox === null) {
		return {
			scale: 1,
			translateX: 0,
			translateY: 0,
			transformCss: 'translate3d(0px, 0px, 0px) scale(1)'
		};
	}

	const centerX = targetBox.x + targetBox.width / 2;
	const centerY = targetBox.y + targetBox.height / 2;
	const rawTranslateX = viewport.width / 2 - centerX * scale;
	const rawTranslateY = viewport.height / 2 - centerY * scale;
	const minTranslateX = viewport.width * (1 - scale);
	const minTranslateY = viewport.height * (1 - scale);
	const translateX = Math.round(Math.max(minTranslateX, Math.min(0, rawTranslateX)) * 100) / 100;
	const translateY = Math.round(Math.max(minTranslateY, Math.min(0, rawTranslateY)) * 100) / 100;
	const roundedScale = Math.round(scale * 1_000) / 1_000;

	return {
		scale: roundedScale,
		translateX,
		translateY,
		transformCss: `translate3d(${translateX}px, ${translateY}px, 0px) scale(${roundedScale})`
	};
}

export function invertCameraFocusBox(
	renderedBox: ElementBox,
	transform: Pick<CameraFocusTransform, 'scale' | 'translateX' | 'translateY'>
): ElementBox {
	if (transform.scale <= 1.001) return { ...renderedBox };
	return {
		x: (renderedBox.x - transform.translateX) / transform.scale,
		y: (renderedBox.y - transform.translateY) / transform.scale,
		width: renderedBox.width / transform.scale,
		height: renderedBox.height / transform.scale
	};
}

function roundEven(value: number): number {
	const rounded = Math.max(2, Math.round(value));
	return rounded % 2 === 0 ? rounded : rounded - 1;
}

export function resolveRetinaCaptureSize(viewport: DemoViewport): DemoViewport {
	if (viewport.width <= 0 || viewport.height <= 0) {
		throw new Error('Demo viewport dimensions must be positive');
	}
	if (viewport.width >= MAX_RETINA_WIDTH || viewport.height >= MAX_RETINA_HEIGHT) {
		return { width: roundEven(viewport.width), height: roundEven(viewport.height) };
	}
	const scale = Math.min(
		RETINA_DEVICE_SCALE_MAX,
		MAX_RETINA_WIDTH / viewport.width,
		MAX_RETINA_HEIGHT / viewport.height
	);
	return {
		width: roundEven(viewport.width * scale),
		height: roundEven(viewport.height * scale)
	};
}

export function resolveActionSchedule(
	actions: readonly DemoAction[],
	beats?: Readonly<Record<string, number>>
): ResolvedDemoAction[] {
	const resolved: ResolvedDemoAction[] = [];
	let previousAtMs = 0;
	let previousBeatMs = 0;

	for (const [index, action] of actions.entries()) {
		let resolvedAtMs = action.atMs;
		if (beats !== undefined && action.beat !== undefined) {
			const beatTimestampMs = beats[action.beat];
			if (beatTimestampMs === undefined || !Number.isFinite(beatTimestampMs)) {
				throw new Error(
					`Action ${index} (${action.kind}) references missing narration beat "${action.beat}"`
				);
			}
			if (index > 0 && beatTimestampMs < previousBeatMs) {
				throw new Error(
					`Resolved action ${index} (${beatTimestampMs}ms) occurs before action ${index - 1} (${previousBeatMs}ms)`
				);
			}
			previousBeatMs = beatTimestampMs;
			// Natural TTS cadence can place two ordered beats closer than a previous action's offsetMs tail.
			resolvedAtMs = Math.max(previousAtMs, Math.round(beatTimestampMs + (action.offsetMs ?? 0)));
		} else if (index > 0 && resolvedAtMs < previousAtMs) {
			throw new Error(
				`Resolved action ${index} (${resolvedAtMs}ms) occurs before action ${index - 1} (${previousAtMs}ms)`
			);
		}
		previousAtMs = resolvedAtMs;
		resolved.push({ index, action, resolvedAtMs });
	}
	return resolved;
}

export function resolveVoiceLedDurationMs(
	demo: DemoMetadata,
	manifest?: DemoNarrationManifest
): number {
	if (manifest?.mode !== 'continuous' || manifest.audio === undefined) {
		return demo.durationMs;
	}
	const schedule = resolveActionSchedule(demo.actions, manifest.beats);
	let lastActionEndMs = 0;
	for (const entry of schedule) {
		const extraMs =
			entry.action.kind === 'pointer-drag'
				? entry.action.durationMs + (entry.action.holdAfterMs ?? 0)
				: entry.action.kind === 'type'
					? entry.action.value.length * (entry.action.charDelayMs ?? DEFAULT_TYPE_DELAY_MS)
					: 0;
		lastActionEndMs = Math.max(lastActionEndMs, entry.resolvedAtMs + extraMs);
	}
	return Math.max(manifest.audio.durationMs, lastActionEndMs + VOICE_LED_ACTION_TAIL_MS);
}

const DIRECTOR_OVERLAY_CSS = `
[data-keeppeek-director-overlay] {
	position: fixed;
	inset: 0;
	pointer-events: none;
	z-index: 2147483640;
	overflow: hidden;
}
[data-keeppeek-director-cursor] {
	position: fixed;
	top: 0;
	left: 0;
	width: 20px;
	height: 20px;
	opacity: 0;
	transform: translate3d(-40px, -40px, 0);
	filter: drop-shadow(0 4px 10px rgba(0, 0, 0, 0.35));
	will-change: transform, opacity;
	transition: opacity 140ms ease;
}
[data-keeppeek-director-ripple] {
	position: fixed;
	top: 0;
	left: 0;
	width: 28px;
	height: 28px;
	margin-left: -14px;
	margin-top: -14px;
	border-radius: 9999px;
	border: 1px solid rgba(248, 250, 252, 0.6);
	opacity: 0;
	transform: translate3d(-40px, -40px, 0) scale(0.25);
	will-change: transform, opacity;
}
[data-keeppeek-director-lower-third] {
	position: fixed;
	left: 28px;
	bottom: 26px;
	display: inline-flex;
	align-items: center;
	gap: 10px;
	padding: 8px 14px;
	border-radius: 9999px;
	border: 1px solid rgba(148, 163, 184, 0.18);
	background: rgba(9, 13, 22, 0.84);
	backdrop-filter: blur(12px);
	color: #f8fafc;
	font-family: var(--font-sans, system-ui, -apple-system, sans-serif);
	opacity: 0;
	transform: translate3d(0, 8px, 0);
	transition: opacity 240ms cubic-bezier(0.16, 1, 0.3, 1), transform 240ms cubic-bezier(0.16, 1, 0.3, 1);
}
[data-keeppeek-director-lower-third][data-visible="true"] {
	opacity: 1;
	transform: translate3d(0, 0, 0);
}
[data-keeppeek-director-dot] {
	width: 6px;
	height: 6px;
	border-radius: 9999px;
	background: #38bdf8;
	flex-shrink: 0;
}
[data-keeppeek-director-badge] {
	font-family: var(--font-mono, ui-monospace, monospace);
	font-size: 11px;
	font-weight: 500;
	letter-spacing: 0.09em;
	text-transform: uppercase;
	color: #cbd5e1;
}
[data-keeppeek-director-headline] {
	font-size: 13px;
	font-weight: 500;
	color: #f8fafc;
	padding-left: 10px;
	border-left: 1px solid rgba(148, 163, 184, 0.22);
}
`;

export async function installDemoDirectorOverlay(page: Page): Promise<void> {
	await page.evaluate((styles) => {
		if (document.querySelector('[data-keeppeek-director-overlay]')) return;
		const styleTag = document.createElement('style');
		styleTag.dataset.keeppeekDirectorStyles = 'true';
		styleTag.textContent = styles;
		document.head.append(styleTag);

		const overlay = document.createElement('div');
		overlay.dataset.keeppeekDirectorOverlay = 'true';
		overlay.innerHTML = `
			<div data-keeppeek-director-ripple="true"></div>
			<div data-keeppeek-director-cursor="true">
				<svg width="20" height="20" viewBox="0 0 20 20" fill="none" xmlns="http://www.w3.org/2000/svg">
					<path d="M3 2.5L16.2 10.1L10.3 11.4L7.4 17.2L3 2.5Z" fill="#0b0f17" stroke="#f8fafc" stroke-width="1.5" stroke-linejoin="round"/>
				</svg>
			</div>
			<div data-keeppeek-director-lower-third="true" data-visible="false">
				<span data-keeppeek-director-dot="true"></span>
				<span data-keeppeek-director-badge="true"></span>
				<span data-keeppeek-director-headline="true" hidden></span>
			</div>
		`;
		document.body.append(overlay);
	}, DIRECTOR_OVERLAY_CSS);
}

export type DemoDirector = {
	moveCursorTo: (x: number, y: number, durationMs?: number) => Promise<void>;
	clickSelector: (selector: string) => Promise<void>;
	selectSelector: (selector: string, value: string) => Promise<void>;
	humanType: (selector: string, value: string, charDelayMs?: number) => Promise<void>;
	focusCamera: (selector: string | undefined, scale: number, durationMs?: number) => Promise<void>;
	showLowerThird: (
		badge: string,
		headline: string | undefined,
		durationMs: number
	) => Promise<void>;
	smoothScroll: (selector: string, behavior?: 'smooth' | 'instant') => Promise<void>;
	dragSelector: (
		selector: string,
		deltaX: number,
		deltaY: number,
		durationMs: number,
		holdAfterMs?: number,
		steps?: number
	) => Promise<void>;
	resetCamera: (durationMs?: number) => Promise<void>;
};

async function setOverlayCursor(page: Page, point: Point): Promise<void> {
	await page.evaluate(({ x, y }) => {
		const element = document.querySelector<HTMLElement>('[data-keeppeek-director-cursor]');
		if (!element) return;
		element.style.opacity = '1';
		element.style.transform = `translate3d(${x}px, ${y}px, 0)`;
	}, point);
}

async function triggerOverlayRipple(page: Page, point: Point): Promise<void> {
	await page.evaluate(({ x, y }) => {
		const ripple = document.querySelector<HTMLElement>('[data-keeppeek-director-ripple]');
		if (!ripple) return;
		ripple.animate(
			[
				{ opacity: 0.7, transform: `translate3d(${x}px, ${y}px, 0) scale(0.25)` },
				{ opacity: 0, transform: `translate3d(${x}px, ${y}px, 0) scale(1)` }
			],
			{ duration: 360, easing: 'cubic-bezier(0.16, 1, 0.3, 1)', fill: 'forwards' }
		);
	}, point);
}

async function showOverlayLowerThird(
	page: Page,
	badge: string,
	headline: string | undefined,
	durationMs: number
): Promise<void> {
	await page.evaluate(
		({ badgeText, headlineText, holdMs }) => {
			const container = document.querySelector<HTMLElement>('[data-keeppeek-director-lower-third]');
			const badgeEl = document.querySelector<HTMLElement>('[data-keeppeek-director-badge]');
			const headlineEl = document.querySelector<HTMLElement>('[data-keeppeek-director-headline]');
			if (!container || !badgeEl || !headlineEl) return;
			badgeEl.textContent = badgeText;
			if (headlineText) {
				headlineEl.textContent = headlineText;
				headlineEl.hidden = false;
			} else {
				headlineEl.textContent = '';
				headlineEl.hidden = true;
			}
			container.dataset.visible = 'true';
			const existingTimer = Number(container.dataset.hideTimer ?? '0');
			if (existingTimer > 0) window.clearTimeout(existingTimer);
			const timer = window.setTimeout(() => {
				container.dataset.visible = 'false';
			}, holdMs);
			container.dataset.hideTimer = String(timer);
		},
		{ badgeText: badge, headlineText: headline ?? '', holdMs: durationMs }
	);
}

async function applyStageCameraTransform(
	page: Page,
	transformCss: string,
	transitionMs: number
): Promise<void> {
	await page.evaluate(
		({ css, ms }) => {
			const stage =
				document.querySelector<HTMLElement>('[data-paper-scenario]') ??
				document.querySelector<HTMLElement>('#app') ??
				document.body;
			stage.style.transformOrigin = '0 0';
			stage.style.willChange = 'transform';
			stage.style.transition = `transform ${ms}ms cubic-bezier(0.22, 1, 0.36, 1)`;
			stage.style.transform = css;
		},
		{ css: transformCss, ms: transitionMs }
	);
}

async function resolveTargetCenter(
	page: Page,
	selector: string
): Promise<{ center: Point; box: ElementBox }> {
	const locator = page.locator(selector);
	await locator.waitFor({ state: 'visible', timeout: 5_000 });
	const box = await locator.boundingBox();
	if (!box) throw new Error(`Unable to resolve bounding box for selector: ${selector}`);
	return { box, center: { x: box.x + box.width / 2, y: box.y + box.height / 2 } };
}

export function createDemoDirector(page: Page, viewport: DemoViewport): DemoDirector {
	let cursor: Point = { x: Math.round(viewport.width * 0.5), y: Math.round(viewport.height * 0.5) };
	let cursorVisible = false;
	let cameraTransform: CameraFocusTransform = computeCameraFocusTransform(viewport, null, 1);

	const moveCursorTo = async (x: number, y: number, durationMs = DEFAULT_CURSOR_GLIDE_MS) => {
		const target: Point = { x, y };
		if (!cursorVisible) {
			cursorVisible = true;
			cursor = { x: Math.max(24, x - 90), y: Math.max(24, y - 50) };
			await setOverlayCursor(page, cursor);
		}
		const steps = Math.max(6, Math.min(28, Math.round(durationMs / 16)));
		const path = sampleCubicBezierPath(cursor, target, steps);
		const startedAt = performance.now();
		for (let index = 1; index < path.length; index += 1) {
			const point = path[index]!;
			await page.mouse.move(point.x, point.y);
			await setOverlayCursor(page, point);
			// Pace against wall clock so CDP roundtrips do not stack on top of durationMs.
			const remainingMs = computeRemainingStepWaitMs(
				startedAt,
				(durationMs * index) / steps,
				performance.now()
			);
			if (remainingMs >= 4) await page.waitForTimeout(remainingMs);
		}
		cursor = target;
	};

	const focusCamera = async (
		selector: string | undefined,
		scale: number,
		durationMs = DEFAULT_FOCUS_DURATION_MS
	) => {
		let layoutBox: ElementBox | null = null;
		if (scale > 1.001 && selector !== undefined) {
			const { box } = await resolveTargetCenter(page, selector);
			layoutBox = invertCameraFocusBox(box, cameraTransform);
		}
		cameraTransform = computeCameraFocusTransform(viewport, layoutBox, scale);
		await applyStageCameraTransform(page, cameraTransform.transformCss, durationMs);
	};

	return {
		moveCursorTo,
		async clickSelector(selector) {
			const { center } = await resolveTargetCenter(page, selector);
			await moveCursorTo(center.x, center.y);
			await triggerOverlayRipple(page, center);
			await page.locator(selector).click();
		},
		async selectSelector(selector, value) {
			const { center } = await resolveTargetCenter(page, selector);
			await moveCursorTo(center.x, center.y);
			await triggerOverlayRipple(page, center);
			await page.locator(selector).selectOption(value);
		},
		async humanType(selector, value, charDelayMs) {
			const { center } = await resolveTargetCenter(page, selector);
			await moveCursorTo(center.x, center.y);
			await triggerOverlayRipple(page, center);
			const locator = page.locator(selector);
			await locator.click();
			await locator.fill('');
			const delays = computeTypingDelaysMs(value, charDelayMs);
			const typingStartedAt = performance.now();
			let targetElapsedMs = 0;
			for (let index = 0; index < value.length; index += 1) {
				await page.keyboard.type(value[index]!, { delay: 0 });
				targetElapsedMs += delays[index]!;
				const remainingMs = computeRemainingStepWaitMs(
					typingStartedAt,
					targetElapsedMs,
					performance.now()
				);
				if (remainingMs >= 4) await page.waitForTimeout(remainingMs);
			}
		},
		focusCamera,
		showLowerThird: (badge, headline, durationMs) =>
			showOverlayLowerThird(page, badge, headline, durationMs),
		async smoothScroll(selector, behavior = 'smooth') {
			const locator = page.locator(selector);
			await locator.waitFor({ state: 'attached', timeout: 5_000 });
			await locator.evaluate((element, scrollBehavior) => {
				element.scrollIntoView({ behavior: scrollBehavior, block: 'center', inline: 'nearest' });
			}, behavior);
			if (behavior === 'smooth') await page.waitForTimeout(260);
		},
		async dragSelector(selector, deltaX, deltaY, durationMs, holdAfterMs, steps = 20) {
			const { center } = await resolveTargetCenter(page, selector);
			await moveCursorTo(center.x, center.y, 200);
			await triggerOverlayRipple(page, center);
			await page.mouse.down();
			const dragStartedAt = performance.now();
			for (let step = 1; step <= steps; step += 1) {
				const point = {
					x: center.x + (deltaX * step) / steps,
					y: center.y + (deltaY * step) / steps
				};
				await page.mouse.move(point.x, point.y);
				await setOverlayCursor(page, point);
				const remainingMs = computeRemainingStepWaitMs(
					dragStartedAt,
					(durationMs * step) / steps,
					performance.now()
				);
				if (remainingMs >= 4) await page.waitForTimeout(remainingMs);
			}
			cursor = { x: center.x + deltaX, y: center.y + deltaY };
			if (holdAfterMs) await page.waitForTimeout(holdAfterMs);
			await page.mouse.up();
		},
		resetCamera: (durationMs = DEFAULT_FOCUS_DURATION_MS) => focusCamera(undefined, 1, durationMs)
	};
}

export async function waitUntilDemoTimestamp(
	page: Page,
	demoStartAt: number,
	targetMs: number
): Promise<void> {
	const remainingMs = targetMs - (performance.now() - demoStartAt);
	if (remainingMs > 0) await page.waitForTimeout(remainingMs);
}

export async function performDirectorAction(options: {
	page: Page;
	director: DemoDirector;
	entry: ResolvedDemoAction;
	demoStartAt: number;
	scenarioId: string;
}): Promise<void> {
	const { page, director, entry, demoStartAt, scenarioId } = options;
	const { action, index, resolvedAtMs } = entry;
	await waitUntilDemoTimestamp(page, demoStartAt, resolvedAtMs);
	const startDriftMs = Math.round(performance.now() - demoStartAt - resolvedAtMs);
	if (startDriftMs > ACTION_DRIFT_LIMIT_MS) {
		throw new Error(
			`${scenarioId} action ${index} (${action.kind}) started ${startDriftMs}ms late past ${resolvedAtMs}ms`
		);
	}

	switch (action.kind) {
		case 'click':
			await director.clickSelector(action.selector);
			break;
		case 'fill':
			await director.clickSelector(action.selector);
			await page.locator(action.selector).fill(action.value);
			break;
		case 'select':
			await director.selectSelector(action.selector, action.value);
			break;
		case 'press':
			if (action.selector) await page.locator(action.selector).press(action.key);
			else await page.keyboard.press(action.key);
			break;
		case 'pointer-drag':
			await director.dragSelector(
				action.selector,
				action.deltaX,
				action.deltaY,
				action.durationMs,
				action.holdAfterMs,
				action.steps
			);
			break;
		case 'type':
			await director.humanType(action.selector, action.value, action.charDelayMs);
			break;
		case 'focus-camera':
			await director.focusCamera(action.selector, action.scale, action.durationMs);
			break;
		case 'lower-third':
			await director.showLowerThird(action.badge, action.headline, action.durationMs);
			break;
		case 'scroll':
			await director.smoothScroll(action.selector, action.behavior);
			break;
		case 'wait-beat':
			break;
	}
}
