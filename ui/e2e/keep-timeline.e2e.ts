import { expect, test, type Page } from '@playwright/test';
import { mockControlPeer, type ControlRequests } from './fixtures/control-peer';

const date = '2026-08-10';
const dayStartMs = Date.parse(`${date}T00:00:00Z`);
const newestMs = dayStartMs + 6 * 60 * 60_000 + 40 * 60_000;
const jpeg = Buffer.from(
	'/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAUDBAQEAwUEBAQFBQUGBwwIBwcHBw8LCwkMEQ8SEhEPERETFhwXExQaFRERGCEYGh0dHx8fExciJCIeJBweHx7/2wBDAQUFBQcGBw4ICA4eFBEUHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh7/wAARCAABAAEDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwAooooA/9k=',
	'base64'
);

async function mockKeepTimeline(
	page: Page,
	options: {
		storedOpenGates?: readonly Promise<void>[];
		storedBucketedRanges?: readonly {
			sourceId: string;
			streamId: 'main' | 'sub';
			startMs: number;
			endMs: number;
		}[];
		storedEvents?: NonNullable<Parameters<typeof mockControlPeer>[1]>['storedEvents'];
		storedSeekError?: string;
		storedCommitPlaybackError?: string;
		mainEncoding?: string;
		emitLoadedData?: boolean;
	} = {}
): Promise<ControlRequests> {
	const cameras = [
		{
			id: 'front-door',
			ip: '192.0.2.1',
			name: 'Front Door',
			manufacturer: 'Reolink',
			model: 'RLC-811A',
			firmware_version: null,
			is_reolink: true,
			profiles: [
				{
					name: 'Main',
					stream: 'main' as const,
					encoding: options.mainEncoding ?? 'h264',
					resolution: '3840x2160',
					framerate: 25
				},
				{
					name: 'Sub',
					stream: 'sub' as const,
					encoding: 'h264',
					resolution: '640x360',
					framerate: 15
				}
			]
		}
	];
	await page.addInitScript(
		({ frozenNowMs, emitLoadedData }) => {
			Date.now = () => frozenNowMs;
			document.addEventListener(
				'error',
				(event) => {
					const target = event.target;
					if (
						target instanceof HTMLMediaElement &&
						target.dataset.keeppeekIntentionalError !== 'true'
					) {
						event.preventDefault();
						event.stopImmediatePropagation();
					}
				},
				true
			);
			Object.defineProperty(HTMLMediaElement.prototype, 'play', {
				configurable: true,
				value() {
					this.dataset.playRequested = 'true';
					this.dataset.playRequestedSource = this.getAttribute('src') ?? '';
					if (emitLoadedData) {
						queueMicrotask(() => this.dispatchEvent(new Event('loadeddata')));
					}
					return Promise.resolve();
				}
			});
		},
		{ frozenNowMs: newestMs, emitLoadedData: options.emitLoadedData ?? true }
	);
	return mockControlPeer(page, {
		cameras,
		storedOpenGates: options.storedOpenGates,
		storedSeekError: options.storedSeekError,
		storedCommitPlaybackError: options.storedCommitPlaybackError,
		storedRanges: [
			{
				sourceId: 'front-door',
				streamId: 'main',
				startMs: dayStartMs + 6 * 60 * 60_000,
				endMs: dayStartMs + 6 * 60 * 60_000 + 10 * 60_000
			},
			{
				sourceId: 'front-door',
				streamId: 'main',
				startMs: dayStartMs + 6 * 60 * 60_000 + 15 * 60_000,
				endMs: newestMs
			},
			{
				sourceId: 'front-door',
				streamId: 'sub',
				startMs: dayStartMs + 6 * 60 * 60_000,
				endMs: newestMs
			}
		],
		storedBucketedRanges: options.storedBucketedRanges,
		storedEvents: options.storedEvents ?? [
			{
				sourceId: 'front-door',
				thumbnail: jpeg,
				event: {
					id: 'event-1',
					source: 'camera',
					kind: 'person',
					start_time_ms: newestMs - 60_000,
					end_time_ms: newestMs - 55_000,
					confidence: 0.91,
					bbox: null,
					zone: null,
					thumbnail_url: null
				}
			},
			{
				sourceId: 'front-door',
				event: {
					id: 'event-2',
					source: 'keeppeek',
					kind: 'motion',
					start_time_ms: newestMs - 70_000,
					end_time_ms: null,
					confidence: null,
					bbox: null,
					zone: null,
					thumbnail_url: null
				}
			}
		]
	});
}

async function dispatchIntentionalMediaError(video: ReturnType<Page['locator']>): Promise<void> {
	await video.evaluate((element) => {
		const media = element as HTMLVideoElement;
		media.dataset.keeppeekIntentionalError = 'true';
		media.dispatchEvent(new Event('error'));
		delete media.dataset.keeppeekIntentionalError;
	});
}

test('defaults to the compatible H.264 main stream and autoplays when no stream is requested', async ({
	page
}) => {
	await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&date=${date}`);

	await expect(page).toHaveURL(new RegExp(`stream=main`));
	await expect(page.locator('video')).toHaveAttribute('data-play-requested', 'true');
});

test('queues autoplay until metadata from the previous recording is gone', async ({ page }) => {
	const controls = await mockKeepTimeline(page);
	await page.addInitScript(() => {
		Object.defineProperties(HTMLMediaElement.prototype, {
			readyState: { configurable: true, get: () => HTMLMediaElement.HAVE_METADATA },
			currentSrc: { configurable: true, get: () => location.origin + '/previous-recording' }
		});
	});
	await page.goto(`/keep?camera=front-door&date=${date}`);
	await expect.poll(() => controls.storedOpens.map((open) => open.streamId)).toEqual(['main']);
	const video = page.locator('video');
	await expect(video).toHaveAttribute('src', /^blob:/);
	await video.evaluate((element) => element.dispatchEvent(new Event('loadedmetadata')));
	await expect(video).not.toHaveAttribute('data-play-requested', 'true');
	await video.evaluate((element) => {
		Object.defineProperties(element, {
			readyState: { configurable: true, value: HTMLMediaElement.HAVE_NOTHING },
			currentSrc: { configurable: true, value: '' }
		});
		element.dispatchEvent(new Event('durationchange'));
	});
	await expect(video).toHaveAttribute('data-play-requested', 'true');
});

test('discovers and selects the newest indexed day without waiting on a slow day scan', async ({
	page
}) => {
	await page.addInitScript(() => {
		const state = window as Window & { __keepFirstSegmentMs?: number[] };
		state.__keepFirstSegmentMs = [];
		window.addEventListener('keeppeek:timeline-performance', (event) => {
			const detail = (event as CustomEvent<{ name: string; durationMs?: number }>).detail;
			if (detail.name === 'KeepFirstSegment' && detail.durationMs !== undefined) {
				state.__keepFirstSegmentMs?.push(detail.durationMs);
			}
		});
	});
	const requests = await mockKeepTimeline(page);
	await page.goto('/keep?camera=front-door&stream=main');

	await expect(page).toHaveURL(new RegExp(`date=${date}`));
	await expect(page.locator('video')).toBeVisible();
	expect(requests.storedTimelineQueries.some((query) => query.startMs === 0)).toBe(true);
	await expect
		.poll(() =>
			page.evaluate(
				() => (window as Window & { __keepFirstSegmentMs?: number[] }).__keepFirstSegmentMs ?? []
			)
		)
		.toHaveLength(1);
	const [firstSegmentMs] = await page.evaluate(
		() => (window as Window & { __keepFirstSegmentMs?: number[] }).__keepFirstSegmentMs ?? []
	);
	expect(firstSegmentMs).toBeLessThan(1_000);
});

test('explains a known codec fallback before opening the compatible substream', async ({
	page
}) => {
	const requests = await mockKeepTimeline(page, { mainEncoding: 'h265' });
	await page.goto(`/keep?camera=front-door&date=${date}`);

	await expect(page).toHaveURL(new RegExp(`stream=sub`));
	await expect(page.getByRole('status')).toContainText(
		'Main uses h265, which this browser cannot decode. Playing Sub instead.'
	);

	await expect(page.locator('[data-keep-player]')).toHaveAttribute(
		'data-recording-rejected-variants',
		'main:h265'
	);
	await expect.poll(() => requests.storedOpens.map((request) => request.streamId)).toEqual(['sub']);
});

test('persists a recorded quality preference and reapplies it without an explicit stream', async ({
	page
}) => {
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&date=${date}`);
	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId))
		.toEqual(['main']);

	await page.getByLabel('Quality').selectOption('low');
	await expect(page).toHaveURL(new RegExp('stream=sub'));
	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId))
		.toEqual(['main', 'sub']);
	await page.locator('video').evaluate((element) => {
		const video = element as HTMLVideoElement;
		video.muted = true;
		video.dispatchEvent(new Event('volumechange'));
		video.playbackRate = 2;
		video.dispatchEvent(new Event('ratechange'));
		video.dispatchEvent(new Event('pause'));
	});
	await expect
		.poll(() =>
			page.evaluate(() => {
				const value = localStorage.getItem('keeppeek-playback-preferences');
				return value ? JSON.parse(value) : null;
			})
		)
		.toMatchObject({
			version: 1,
			recorded: { cameras: { 'front-door': 'low' } },
			media: { muted: true, playbackRate: 2, playing: false }
		});

	await page.goto(`/keep?camera=front-door&date=${date}`);
	await expect(page.getByLabel('Quality')).toHaveValue('low');
	await expect(page).toHaveURL(new RegExp('stream=sub'));
	await expect.poll(() => requests.storedOpens.at(-1)?.streamId).toBe('sub');
	const reloadedVideo = page.locator('video');
	await expect(reloadedVideo).toHaveJSProperty('muted', true);
	await expect(reloadedVideo).toHaveJSProperty('playbackRate', 2);
	await expect(reloadedVideo).not.toHaveAttribute('data-play-requested', 'true');
});

test('tries one visible compatible fallback after startup failure', async ({ page }) => {
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&date=${date}`);

	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId))
		.toEqual(['main']);
	await dispatchIntentionalMediaError(page.locator('video'));
	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId))
		.toEqual(['main', 'sub']);
	await expect(page.locator('[data-keep-player]')).toHaveAttribute(
		'data-recording-fallback-variant',
		'sub'
	);
	await expect(page.getByText(/Playing Sub instead\./)).toHaveCount(0);

	await dispatchIntentionalMediaError(page.locator('video'));
	await expect(page.getByRole('alert')).toContainText('The compatible fallback also failed.');
	expect(requests.storedOpens.map((request) => request.streamId)).toEqual(['main', 'sub']);
});

test('starts one visible fallback within the bounded startup deadline', async ({ page }) => {
	const requests = await mockKeepTimeline(page, { emitLoadedData: false });
	await page.goto(`/keep?camera=front-door&date=${date}`);
	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId))
		.toEqual(['main']);
	await expect(page.locator('[data-keep-player]')).toHaveAttribute(
		'data-recording-startup-phase',
		'metadata'
	);

	await expect
		.poll(() => requests.storedOpens.map((request) => request.streamId), { timeout: 5_000 })
		.toEqual(['main', 'sub']);
	await expect(page.locator('[data-keep-player]')).toHaveAttribute(
		'data-recording-fallback-variant',
		'sub'
	);
	await expect(page.getByText(/Playing Sub instead\./)).toHaveCount(0);
});

test('aborts and closes a stored open when the route changes', async ({ page }) => {
	let releaseOpen!: () => void;
	const openGate = new Promise<void>((resolve) => {
		releaseOpen = resolve;
	});
	const requests = await mockKeepTimeline(page, { storedOpenGates: [openGate] });
	await page.goto(`/keep?camera=front-door&date=${date}`);
	await expect.poll(() => requests.storedOpens.length).toBe(1);
	const storedMediaId = requests.storedOpens[0]!.storedMediaId;

	await page.getByRole('link', { name: 'Dashboard', exact: true }).click();
	await expect(page).toHaveURL(/\/$/);
	releaseOpen();
	await expect.poll(() => requests.storedCloses).toContain(storedMediaId);
});

test('loads timeline metadata as soon as the primary frame is ready', async ({ page }) => {
	await page.addInitScript(() => {
		const state = window as Window & { __keeppeekTimelineEvents?: string[] };
		state.__keeppeekTimelineEvents = [];
		window.addEventListener('keeppeek:timeline-performance', (event) => {
			state.__keeppeekTimelineEvents?.push((event as CustomEvent<{ name: string }>).detail.name);
		});
	});
	await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const video = page.locator('video');
	await expect(video).toBeVisible();
	await video.dispatchEvent('loadeddata');
	await expect
		.poll(
			() =>
				page.evaluate(() =>
					(
						window as Window & { __keeppeekTimelineEvents?: string[] }
					).__keeppeekTimelineEvents?.includes('TimelineQueryStarted')
				),
			{ timeout: 1_000 }
		)
		.toBe(true);
});

test('uses exact recording ranges when a bucketed event falls inside a real gap', async ({
	page
}) => {
	const gapStartMs = dayStartMs + 6 * 60 * 60_000 + 10 * 60_000;
	const gapEndMs = dayStartMs + 6 * 60 * 60_000 + 15 * 60_000;
	const requests = await mockKeepTimeline(page, {
		storedBucketedRanges: [
			{
				sourceId: 'front-door',
				streamId: 'main',
				startMs: dayStartMs + 6 * 60 * 60_000,
				endMs: newestMs
			}
		],
		storedEvents: [
			{
				sourceId: 'front-door',
				event: {
					id: 'gap-person',
					source: 'camera',
					kind: 'person',
					start_time_ms: gapStartMs + 60_000,
					end_time_ms: null,
					confidence: 0.9,
					bbox: null,
					zone: null,
					thumbnail_url: null
				}
			}
		]
	});
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);
	await page.locator('video').dispatchEvent('loadeddata');

	await page.getByRole('button', { name: /person event/i }).click();
	await expect.poll(() => requests.storedSeeks.at(-1)?.timestampMs).toBe(gapEndMs);
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
});

test('preserves an event gap with one bounded exact-range query until explicit navigation', async ({
	page
}) => {
	const gapTimestampMs = dayStartMs + 6 * 60 * 60_000 + 12 * 60_000;
	const nextRecordingMs = dayStartMs + 6 * 60 * 60_000 + 15 * 60_000;
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}&at=${gapTimestampMs}`);

	await expect(page.getByRole('alert')).toContainText('No recording covers this exact moment');
	await expect(page.locator('video')).toHaveCount(0);
	expect(requests.storedOpens).toHaveLength(0);
	expect(
		requests.storedTimelineQueries.filter(
			(query) =>
				query.includeAvailability &&
				query.startMs === gapTimestampMs - 5 * 60_000 &&
				query.endMs === gapTimestampMs + 5 * 60_000
		)
	).toHaveLength(1);
	await page.getByRole('button', { name: 'Next recording', exact: true }).click();
	await expect
		.poll(() => requests.storedOpens.map((request) => request.timestampMs))
		.toEqual([nextRecordingMs]);
});

test('does not expand or open unrelated footage for an unavailable event timestamp', async ({
	page
}) => {
	const unavailableTimestampMs = dayStartMs + 2 * 60 * 60_000;
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}&at=${unavailableTimestampMs}`);

	await expect(page.getByRole('alert')).toContainText(
		'No retained recording is available near this moment'
	);
	expect(
		requests.storedTimelineQueries.filter(
			(query) =>
				query.includeAvailability &&
				query.startMs === unavailableTimestampMs - 5 * 60_000 &&
				query.endMs === unavailableTimestampMs + 5 * 60_000
		)
	).toHaveLength(1);
	expect(requests.storedOpens).toHaveLength(0);
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
});

test('clears the cold-seek overlay when an exact stored seek is rejected', async ({ page }) => {
	await mockKeepTimeline(page, { storedSeekError: 'stored media timestamp is unavailable' });
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const video = page.locator('video');
	await expect(video).toHaveAttribute('data-play-requested', 'true');
	const original = await video.getAttribute('src');
	await video.evaluate((element) => {
		element.removeAttribute('data-play-requested');
	});
	const newestRange = page.locator(`[data-timeline-availability][data-end-ms="${newestMs}"]`);
	await newestRange.click();
	await expect(page.getByText('No indexed footage is available at that exact time.')).toBeVisible();
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
	await video.dispatchEvent('loadedmetadata');
	await expect(video).toHaveAttribute('src', original!);
	await expect(video).not.toHaveAttribute('data-play-requested', 'true');
	await expect(page.getByRole('button', { name: 'Play recording', exact: true })).toBeVisible();
});

test('coalesces rapid timeline drag samples onto one stored-media cursor', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const playhead = page.getByRole('button', { name: /Playback position at/i });
	const bounds = await playhead.boundingBox();
	if (!bounds) throw new Error('Timeline playhead has no bounds');
	const pointerX = bounds.x + bounds.width / 2;
	const pointerY = bounds.y + bounds.height / 2;
	const dragStartedAt = performance.now();
	await page.mouse.move(pointerX, pointerY);
	await page.mouse.down();
	await page.mouse.move(pointerX, pointerY + 120, { steps: 30 });
	await page.mouse.up();
	const dragElapsedMs = performance.now() - dragStartedAt;

	await expect.poll(() => requests.storedSeeks.length).toBeGreaterThan(0);
	const cursorIds = new Set([
		...requests.storedOpens.map((request) => request.storedMediaId),
		...requests.storedSeeks.map((request) => request.storedMediaId)
	]);
	expect(cursorIds.size).toBe(1);
	expect(requests.storedOpens).toHaveLength(1);
	expect(requests.storedSeeks.length).toBeLessThanOrEqual(Math.ceil(dragElapsedMs / 50) + 1);
});

test('Board 4 renders the newest-at-top timeline with explicit gaps and live follow', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	const requests = await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const timeline = page.getByRole('region', { name: 'Recording timeline', exact: true });
	await expect(timeline).toHaveAttribute('data-timeline-zoom', '6h');
	await expect(timeline).toHaveAttribute('data-timeline-following', 'true');
	const shellGeometry = await page.locator('[data-shell-main]').evaluate((element) => ({
		clientHeight: element.clientHeight,
		scrollHeight: element.scrollHeight
	}));
	expect(shellGeometry.scrollHeight).toBeLessThanOrEqual(shellGeometry.clientHeight + 1);
	await expect(page.locator('video')).toHaveAttribute('data-play-requested', 'true');
	await expect(timeline.getByText('LIVE', { exact: true })).toBeVisible();
	await expect(timeline.locator('[data-timeline-availability]')).toHaveCount(2);
	const gapStartMs = dayStartMs + 6 * 60 * 60_000 + 10 * 60_000;
	const gapEndMs = dayStartMs + 6 * 60 * 60_000 + 15 * 60_000;
	const gap = timeline.locator(
		`[data-timeline-gap][data-start-ms="${gapStartMs}"][data-end-ms="${gapEndMs}"]`
	);
	await expect(gap).toBeVisible();
	const newestRange = timeline.locator(`[data-timeline-availability][data-end-ms="${newestMs}"]`);
	const olderRange = timeline.locator(
		`[data-timeline-availability][data-start-ms="${dayStartMs + 6 * 60 * 60_000}"]`
	);
	await expect
		.poll(async () => {
			const [newestBounds, olderBounds] = await Promise.all([
				newestRange.boundingBox(),
				olderRange.boundingBox()
			]);
			return newestBounds !== null && olderBounds !== null && newestBounds.y < olderBounds.y;
		})
		.toBe(true);
	await expect(timeline.getByRole('button', { name: /person event/i })).toContainText('+1');
	await timeline.getByRole('button', { name: 'Motion', exact: true }).click();
	await expect(timeline.getByRole('button', { name: /motion event/i })).toBeVisible();
	await expect(timeline.getByRole('button', { name: /person event/i })).toHaveCount(0);
	await timeline.getByRole('button', { name: 'All', exact: true }).click();
	await expect(timeline.getByRole('button', { name: /person event/i })).toContainText('+1');

	await timeline.getByTitle('Zoom timeline in').click();
	await expect(timeline).toHaveAttribute('data-timeline-zoom', '1h');
	const viewport = page.getByRole('region', { name: 'Recording timeline scroll viewport' });
	const scrollControl = timeline.getByRole('button', { name: /scroll recording timeline/i });
	await expect(viewport).toHaveCSS('cursor', 'default');
	const viewportBounds = await viewport.boundingBox();
	if (!viewportBounds) throw new Error('Recording timeline viewport has no bounds');
	const seekCount = requests.storedSeeks.length;
	const initialScrollTop = await viewport.evaluate((element) => element.scrollTop);
	await page.mouse.move(
		viewportBounds.x + viewportBounds.width / 2,
		viewportBounds.y + viewportBounds.height / 2
	);
	await page.mouse.wheel(0, 180);
	await expect
		.poll(() => viewport.evaluate((element) => element.scrollTop))
		.toBeGreaterThan(initialScrollTop);
	await expect(scrollControl).toBeFocused();
	await expect(timeline).toHaveAttribute('data-timeline-following', 'false');
	const wheelScrollTop = await viewport.evaluate((element) => element.scrollTop);
	await page.keyboard.press('ArrowDown');
	await expect
		.poll(() => viewport.evaluate((element) => element.scrollTop))
		.toBeGreaterThan(wheelScrollTop);
	expect(requests.storedSeeks).toHaveLength(seekCount);
	await expect(timeline.getByRole('button', { name: 'Back to live' })).toBeVisible();
	await timeline.getByRole('button', { name: 'Back to live' }).click();
	await expect(timeline).toHaveAttribute('data-timeline-following', 'true');
	await expect(page.locator('video')).toHaveAttribute('data-play-requested', 'true');
});

test('keeps one compact command row and a narrow timeline without shell scrolling', async ({
	page
}) => {
	await page.setViewportSize({ width: 1188, height: 624 });
	await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);
	await expect(page.locator('[data-keep-command-bar]')).toBeVisible();
	await expect(page.getByRole('region', { name: 'Recording timeline', exact: true })).toBeVisible();

	const geometry = () =>
		page.evaluate(() => {
			const main = document.querySelector<HTMLElement>('[data-shell-main]');
			const commandBar = document.querySelector<HTMLElement>('[data-keep-command-bar]');
			const content = document.querySelector<HTMLElement>('[data-keep-view-content]');
			const timeline = document.querySelector<HTMLElement>(
				'section[aria-label="Recording timeline"]'
			);
			const player = document.querySelector<HTMLElement>(
				'section[aria-label="Recorded video player"]'
			);
			const playbackControls = document.querySelector<HTMLElement>(
				'[aria-label="Playback controls"]'
			);
			if (!main || !commandBar || !content || !player || !playbackControls) {
				throw new Error('Keep view geometry is unavailable');
			}
			return {
				mainClientHeight: main.clientHeight,
				mainScrollHeight: main.scrollHeight,
				command: commandBar.getBoundingClientRect().toJSON(),
				commandClientWidth: commandBar.clientWidth,
				commandScrollWidth: commandBar.scrollWidth,
				commandDirection: getComputedStyle(commandBar).flexDirection,
				content: content.getBoundingClientRect().toJSON(),
				player: player.getBoundingClientRect().toJSON(),
				playbackControls: playbackControls.getBoundingClientRect().toJSON(),
				timeline: timeline?.getBoundingClientRect().toJSON() ?? null
			};
		});

	for (const [index, viewport] of [
		{ width: 1188, height: 624 },
		{ width: 1024, height: 768 }
	].entries()) {
		await page.setViewportSize(viewport);
		await expect(
			page.getByRole('region', { name: 'Recording timeline', exact: true })
		).toBeVisible();
		const bounds = await geometry();
		expect(bounds.mainScrollHeight).toBeLessThanOrEqual(bounds.mainClientHeight + 1);
		expect(bounds.command.height).toBeLessThanOrEqual(40);
		expect(bounds.command.bottom).toBeLessThanOrEqual(bounds.content.top + 1);
		expect(bounds.command.left).toBeCloseTo(bounds.content.left, 0);
		expect(bounds.commandScrollWidth).toBeLessThanOrEqual(bounds.commandClientWidth);
		expect(bounds.commandDirection).toBe('row');
		expect(bounds.player.bottom).toBeLessThanOrEqual(bounds.content.bottom + 1);
		expect(bounds.playbackControls.bottom).toBeLessThanOrEqual(bounds.content.bottom + 1);
		if (index === 0) {
			expect(bounds.timeline?.width).toBeLessThanOrEqual(288);
		}
	}
	await expect(page.getByRole('region', { name: 'Recording timeline', exact: true })).toBeVisible();
});

test('contains the Paper timeline lanes at the authored mobile viewport', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	await expect(page.getByRole('region', { name: 'Recording timeline', exact: true })).toBeVisible();
	await expect(page.locator('[data-timeline-gap]')).toHaveCount(2);
	await expect
		.poll(async () => {
			const [timelineBounds, cardBounds] = await Promise.all([
				page.getByRole('region', { name: 'Recording timeline', exact: true }).boundingBox(),
				page.getByRole('button', { name: /person event/i }).boundingBox()
			]);
			return (
				timelineBounds !== null &&
				cardBounds !== null &&
				cardBounds.x >= timelineBounds.x &&
				cardBounds.x + cardBounds.width <= timelineBounds.x + timelineBounds.width
			);
		})
		.toBe(true);
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
	const touchTargets = [
		page.getByRole('button', { name: 'Timeline', exact: true }),
		page.getByRole('button', { name: 'Stories', exact: true }),
		page.getByRole('button', { name: 'Swimlanes', exact: true }),
		page.getByRole('button', { name: 'Export', exact: true }),
		page.getByRole('button', { name: /^Camera and date,/ }),
		page.getByRole('button', { name: 'Playback options', exact: true }),
		page.getByRole('button', { name: 'Back 10 seconds' }),
		page.getByRole('button', { name: 'Forward 10 seconds' }),
		page.getByRole('button', { name: 'Zoom timeline out' }),
		page.getByRole('button', { name: 'Zoom timeline in' })
	];
	for (const target of touchTargets) {
		const bounds = await target.boundingBox();
		const label = (await target.getAttribute('title')) ?? (await target.textContent()) ?? 'control';
		expect(bounds).not.toBeNull();
		expect(bounds!.width, label).toBeGreaterThanOrEqual(44);
		expect(bounds!.height, label).toBeGreaterThanOrEqual(44);
	}
	await page.getByRole('button', { name: /^Camera and date,/ }).click();
	for (const name of [/^Previous camera,/, /^Next camera,/]) {
		const bounds = await page.getByRole('button', { name }).boundingBox();
		expect(bounds).not.toBeNull();
		expect(bounds!.width, String(name)).toBeGreaterThanOrEqual(44);
		expect(bounds!.height, String(name)).toBeGreaterThanOrEqual(44);
	}
});

for (const playAfterSeek of [true, false]) {
	test(`preserves a ${playAfterSeek ? 'Play' : 'Pause'} pressed before the cold seek is ready`, async ({
		page
	}) => {
		let releaseSeek!: () => void;
		const response = new Promise<void>((resolve) => {
			releaseSeek = resolve;
		});
		await mockKeepTimeline(page, { storedOpenGates: [Promise.resolve(), response] });
		await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);
		const video = page.locator('video');
		await expect(video).toHaveAttribute('data-play-requested', 'true');
		const oldSource = await video.getAttribute('src');
		const playButton = page.getByRole('button', { name: 'Play recording', exact: true });
		const pauseButton = page.getByRole('button', { name: 'Pause recording', exact: true });
		if (playAfterSeek) await pauseButton.click();
		await page.getByRole('slider', { name: 'Recording position', exact: true }).press('ArrowRight');
		await expect(page.locator('[data-cold-seek]')).toBeVisible();
		try {
			await (playAfterSeek ? playButton : pauseButton).click();
			await expect(video).toHaveAttribute('src', oldSource!);
		} finally {
			releaseSeek();
		}
		await expect.poll(() => video.getAttribute('src')).not.toBe(oldSource);
		const replacement = await video.getAttribute('src');
		await video.dispatchEvent('loadedmetadata');
		if (playAfterSeek) {
			await expect(video).toHaveAttribute('data-play-requested-source', replacement!);
			await expect(pauseButton).toBeVisible();
		} else {
			await expect(playButton).toBeVisible();
			await expect(video).not.toHaveAttribute('data-play-requested-source', replacement!);
		}
	});
}

test('names a cold seek after 400ms while preserving the current frame', async ({ page }) => {
	let releaseColdSeek!: () => void;
	const coldSeekGate = new Promise<void>((resolve) => {
		releaseColdSeek = resolve;
	});
	await mockKeepTimeline(page, { storedOpenGates: [Promise.resolve(), coldSeekGate] });
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const video = page.locator('video');
	await expect(video).toBeVisible();
	const currentSource = await video.getAttribute('src');
	const olderRange = page.locator(
		`[data-timeline-availability][data-start-ms="${dayStartMs + 6 * 60 * 60_000}"]`
	);
	await olderRange.click();
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
	await expect(page.locator('[data-cold-seek]')).toBeVisible();
	await expect(page.locator('[data-cold-seek]')).toContainText('Opening indexed recording');
	await expect(page.locator('[data-cold-seek]')).toContainText(
		'The current frame stays until the requested recording arrives'
	);
	await expect(video).toHaveAttribute('src', currentSource!);

	releaseColdSeek();
	await expect.poll(() => video.getAttribute('src')).not.toBe(currentSource);
	await video.dispatchEvent('loadeddata');
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
});

test('falls back once when the media element rejects playback during a cold seek', async ({
	page
}) => {
	let releaseColdSeek!: () => void;
	const coldSeekGate = new Promise<void>((resolve) => {
		releaseColdSeek = resolve;
	});
	await mockKeepTimeline(page, { storedOpenGates: [Promise.resolve(), coldSeekGate] });
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const video = page.locator('video');
	const currentSource = await video.getAttribute('src');
	const olderRange = page.locator(
		`[data-timeline-availability][data-start-ms="${dayStartMs + 6 * 60 * 60_000}"]`
	);
	await olderRange.click();
	await expect(page.locator('[data-cold-seek]')).toBeVisible();

	await dispatchIntentionalMediaError(video);
	releaseColdSeek();
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
	await expect(page.locator('[data-keep-player]')).toHaveAttribute(
		'data-recording-fallback-variant',
		'sub'
	);
	await expect(page.getByText(/Playing Sub instead\./)).toHaveCount(0);
	await expect.poll(() => video.getAttribute('src')).not.toBe(currentSource);
});

test('sizes quality selector cleanly next to refresh without overlap at desktop width', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await mockKeepTimeline(page);
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const qualitySelect = page.locator('#recorded-quality');
	const refreshButton = page.locator('[data-keep-refresh]');
	await qualitySelect.selectOption('main');
	await expect(qualitySelect).toHaveValue('main');
	const [qualityBox, refreshBox] = await Promise.all([
		qualitySelect.boundingBox(),
		refreshButton.boundingBox()
	]);
	expect(qualityBox).not.toBeNull();
	expect(refreshBox).not.toBeNull();
	expect(qualityBox!.x + qualityBox!.width).toBeLessThanOrEqual(refreshBox!.x + 0.5);
});

test('clears scrubbing and surfaces an error without pageerror when commitPlayback rejects after scrub', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	const pageErrors: Error[] = [];
	page.on('pageerror', (error) => pageErrors.push(error));
	await mockKeepTimeline(page, { storedCommitPlaybackError: 'Stored playback cursor expired.' });
	await page.goto(`/keep?camera=front-door&stream=main&date=${date}`);

	const playhead = page.getByRole('button', { name: /Playback position at/i });
	await expect(playhead).toBeVisible();
	const bounds = await playhead.boundingBox();
	if (!bounds) throw new Error('Timeline playhead has no bounds');
	const pointerX = bounds.x + bounds.width / 2;
	const pointerY = bounds.y + bounds.height / 2;
	await page.mouse.move(pointerX, pointerY);
	await page.mouse.down();
	await page.mouse.move(pointerX, pointerY + 100, { steps: 10 });
	await page.mouse.up();

	await expect(page.getByText('Stored playback cursor expired.')).toBeVisible();
	await expect(page.locator('[data-cold-seek]')).toHaveCount(0);
	expect(pageErrors).toEqual([]);
});
