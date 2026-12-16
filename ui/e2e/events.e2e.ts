import { expect, test } from '@playwright/test';
import type { CameraListItem, RecordingEvent } from '../src/lib/types';
import { mockControlPeer, type StoredEventFixture } from './fixtures/control-peer';
import {
	installEventPerformance,
	openBuiltEventsPage,
	readEventPerformance
} from './fixtures/event-performance';
import {
	eventDate,
	mockDenseEvents,
	mockEvents,
	mockEventsWithOlderFilteredMatch,
	mockEventsWithUnavailablePreview
} from './fixtures/events';

test('Board 10 browse restores URL filters and preserves mixed Event states', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	await mockEvents(page);
	await page.goto(`/events?type=person&date=${eventDate}`);

	await expect(page).toHaveTitle('Events - KeepPeek');
	await expect(page.getByRole('heading', { name: 'Events', exact: true })).toBeVisible();
	await expect(page.getByLabel('Event type filter')).toHaveValue('person');
	await expect(page.locator('[data-event-card]')).toHaveCount(2);
	await expect(page.locator('[data-event-card]').first().locator('time')).toContainText('UTC');
	await expect(page.getByText('0.94', { exact: true })).toBeVisible();
	await expect(page.getByText('0.42', { exact: true })).toBeVisible();

	await page.getByLabel('Minimum confidence').fill('0.8');
	await page.getByLabel('Minimum confidence').press('Tab');
	await expect(page).toHaveURL(/confidence=0.8/);
	await expect(page.locator('[data-event-card]')).toHaveCount(1);
	await page.getByRole('button', { name: 'Clear filters' }).click();
	await expect(page.locator('[data-event-card]')).toHaveCount(5);
	await expect(page.getByText('NO IMAGE', { exact: true })).toBeVisible();
	await expect(page.getByText('STORY', { exact: true })).toBeVisible();

	await page.getByLabel('Image filter').selectOption('without');
	await expect(page).toHaveURL(/image=without/);
	await expect(page.locator('[data-event-card]')).toHaveCount(1);
	await expect(page.locator('[data-event-card="front-door:motion-no-image"]')).toBeVisible();
	await page.getByRole('button', { name: 'Clear filters' }).click();
	await page.getByRole('searchbox', { name: 'Search events' }).fill('nothing-here');
	await expect(page.getByText('No events found.')).toBeVisible();
	await expect(
		page.getByText('No events found for matching “nothing-here” on 2026-08-18.')
	).toBeVisible();
	await page.getByRole('button', { name: 'Clear “nothing-here” · 5 results' }).click();
	await expect(page.locator('[data-event-card]')).toHaveCount(5);
	await expect(page).toHaveURL(new RegExp(`/events\\?date=${eventDate}$`));
});

test('sends UTC range and zone filters server-side with bounded text debounce', async ({
	page
}) => {
	const requests = await mockEvents(page);
	await page.goto(`/events?date=${eventDate}`);
	await expect(page.locator('[data-event-card]')).toHaveCount(5);

	await page.getByLabel('From (UTC)').fill('06:00');
	await page.getByLabel('From (UTC)').press('Tab');
	await page.getByLabel('To (UTC)').fill('07:00');
	await page.getByLabel('To (UTC)').press('Tab');
	await page.getByLabel('Zone', { exact: true }).fill('porch');
	await page.getByRole('searchbox', { name: 'Search events' }).fill('p');
	await page.getByRole('searchbox', { name: 'Search events' }).fill('pe');
	await page.getByRole('searchbox', { name: 'Search events' }).fill('person');

	await expect(page.locator('[data-event-card="front-door:person-high"]')).toBeVisible();
	await expect(page.locator('[data-event-card]')).toHaveCount(1);
	const query = requests.eventSearchQueries
		.filter((request) => !request.includePreviewKeyframes)
		.at(-1);
	expect(query?.startMs).toBe(Date.parse(`${eventDate}T06:00:00Z`));
	expect(query?.endMs).toBe(Date.parse(`${eventDate}T07:00:00Z`));
	expect(query?.zones).toEqual(['porch']);
	expect(query?.text).toBe('person');
	expect(query?.pageSize).toBe(18);
	await expect(page).toHaveURL(/from=06%3A00&to=07%3A00.*zone=porch.*q=person/);
});

test('bounds lazy preview concurrency and cancels media on route exit', async ({ page }) => {
	const releases: Array<() => void> = [];
	const gates = Array.from(
		{ length: 4 },
		() =>
			new Promise<void>((resolve) => {
				releases.push(resolve);
			})
	);
	const requests = await mockEvents(page, gates);
	await page.goto(`/events?date=${eventDate}`);

	await expect.poll(() => requests.eventMediaFetches.length).toBe(2);
	expect(requests.eventSearchQueries[0]?.includePreviewKeyframes).toBe(false);
	const previewQueries = requests.eventSearchQueries.filter(
		(query) => query.includePreviewKeyframes
	);
	expect(previewQueries).toHaveLength(0);
	expect(requests.maxConcurrentEventMedia).toBe(2);
	releases.shift()?.();
	await expect.poll(() => requests.eventMediaFetches.length).toBe(3);
	expect(requests.maxConcurrentEventMedia).toBe(2);

	await page.getByRole('link', { name: 'Cameras', exact: true }).click();
	await expect.poll(() => requests.cancelledEventMedia.length).toBeGreaterThan(0);
	for (const release of releases) release();
});

test('meets dense metadata-first DOM, transfer, and long-task budgets', async ({
	page
}, testInfo) => {
	await installEventPerformance(page);
	const requests = await mockDenseEvents(page);
	await openBuiltEventsPage(page, eventDate);
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	const viewGeometry = await page.evaluate(() => {
		const main = document.querySelector<HTMLElement>('[data-shell-main]');
		const results = document.querySelector<HTMLElement>('[data-event-results-scroll]');
		if (!main || !results) throw new Error('Event results viewport is unavailable');
		return {
			mainClientHeight: main.clientHeight,
			mainScrollHeight: main.scrollHeight,
			resultsClientHeight: results.clientHeight,
			resultsScrollHeight: results.scrollHeight
		};
	});
	expect(viewGeometry.mainScrollHeight).toBeLessThanOrEqual(viewGeometry.mainClientHeight + 1);
	expect(viewGeometry.resultsScrollHeight).toBeGreaterThan(viewGeometry.resultsClientHeight);

	expect(requests.eventSearchQueries).toHaveLength(1);
	expect(requests.eventSearchQueries[0]?.pageSize).toBe(18);
	expect(requests.storedTimelineQueries).toHaveLength(0);
	expect(requests.eventMediaFetches).toHaveLength(0);
	await page.locator('[data-event-results-scroll]').evaluate((element) => {
		element.scrollTop = element.scrollHeight;
	});
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	const metrics = await readEventPerformance(page);
	await testInfo.attach('event-performance.json', {
		body: JSON.stringify(metrics, null, 2),
		contentType: 'application/json'
	});
	const contendedRunner = Boolean(process.env.CI) || testInfo.config.workers > 1;
	const firstPageBudgetMs = contendedRunner ? 2_000 : 1_000;
	const longTaskBudgetMs = contendedRunner ? 150 : 50;
	expect(metrics.firstPageMs).toBeLessThan(firstPageBudgetMs);
	expect(metrics.eventCards).toBe(18);
	expect(metrics.activeObjectUrls).toBe(0);
	expect(metrics.maxLongTaskMs).toBeLessThanOrEqual(longTaskBudgetMs);
});

test('keeps Events render timing independent of delayed assertion polling', async ({ page }) => {
	await installEventPerformance(page);
	await mockDenseEvents(page);
	await openBuiltEventsPage(page, eventDate);
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	await expect(page.locator('[data-event-card]').last()).toBeVisible();
	const renderedByMs = await page.evaluate(
		() =>
			new Promise<number>((resolve) => {
				requestAnimationFrame(() => {
					requestAnimationFrame(() => {
						requestAnimationFrame(() => resolve(performance.now()));
					});
				});
			})
	);

	// Delay the metric consumer beyond the budget to reproduce a late assertion poll.
	await page.waitForTimeout(2_100);
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	const delayed = await readEventPerformance(page);
	const observedAtMs = await page.evaluate(() => performance.now());
	expect(observedAtMs - renderedByMs).toBeGreaterThan(2_000);
	expect(delayed.firstPageMs).toBeGreaterThan(0);
	expect(delayed.firstPageMs).toBeLessThanOrEqual(renderedByMs);
});

test('continues Events with an opaque server page token', async ({ page }) => {
	await mockEventsWithOlderFilteredMatch(page);
	await page.goto(`/events?date=${eventDate}`);

	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	await expect(page.getByText('1-18+', { exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Earlier events' }).click();

	await expect(page.locator('[data-event-card="front-door:older-person"]')).toBeVisible();
	await expect(page.getByText('19-19', { exact: true })).toBeVisible();
	await page.locator('[data-event-card="front-door:older-person"]').click();
	await page
		.getByRole('complementary', { name: 'Event detail' })
		.getByRole('link', { name: 'Open at this moment' })
		.click();
	await expect(page).toHaveURL(/\/keep\?/);
	await page.goBack();
	await expect(page).toHaveURL(/event=older-person&eventCamera=front-door/);
	await expect(page.getByRole('complementary', { name: 'Event detail' })).toBeVisible();
	await expect(page.getByText('19-19', { exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Close event detail', exact: true }).click();
	await page.getByRole('button', { name: 'Newer events' }).click();
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
});

test('recovers an expired continuation token from the newest page', async ({ page }) => {
	await mockEventsWithOlderFilteredMatch(
		page,
		[],
		'event search page token expired; restart the query'
	);
	await page.goto(`/events?date=${eventDate}`);
	await expect(page.locator('[data-event-card]')).toHaveCount(18);

	await page.getByRole('button', { name: 'Earlier events' }).click();

	await expect(
		page.getByText('Events changed while you were browsing. Refreshed from the newest page.')
	).toBeVisible();
	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	await expect(page.getByText('1-18+', { exact: true })).toBeVisible();
});

test('resolves a selected event outside the visible page with one exact query', async ({
	page
}) => {
	const requests = await mockEventsWithOlderFilteredMatch(page);
	await page.goto(`/events?date=${eventDate}&event=older-person&eventCamera=front-door`);

	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	await expect(page.getByRole('complementary', { name: 'Event detail' })).toBeVisible();
	await expect(page.getByText('19-19', { exact: true })).toHaveCount(0);
	const selectedQuery = requests.eventSearchQueries.find(
		(query) => query.eventIds[0] === 'older-person'
	);
	expect(selectedQuery?.eventIds).toEqual(['older-person']);
	expect(selectedQuery?.pageSize).toBe(1);
});

test('cancels an earlier Events search cleanly when the date changes', async ({ page }) => {
	let releaseEarlierSearch!: () => void;
	const earlierSearchGate = new Promise<void>((resolve) => {
		releaseEarlierSearch = resolve;
	});
	const requests = await mockEventsWithOlderFilteredMatch(page, [
		Promise.resolve(),
		earlierSearchGate
	]);
	await page.goto(`/events?date=${eventDate}`);

	await expect(page.locator('[data-event-card]')).toHaveCount(18);
	await page.getByRole('button', { name: 'Earlier events' }).click();
	await page.getByLabel('Event date').fill('2026-08-19');
	await page.getByLabel('Event date').press('Tab');
	releaseEarlierSearch();

	await expect(page).toHaveURL(/date=2026-08-19/);
	await expect(page.getByRole('alert')).toHaveCount(0);
	await expect(page.getByText('No events found.')).toBeVisible();
	await expect.poll(() => requests.cancelledEventSearchQueries.length).toBeGreaterThan(0);
});

test('refreshes today’s event metadata without clearing rendered results', async ({ page }) => {
	await page.clock.install();
	const camera = {
		id: 'front-door',
		ip: '192.0.2.1',
		name: 'Front Door',
		manufacturer: 'Reolink',
		model: 'RLC-811A',
		firmware_version: null,
		is_reolink: true,
		profiles: []
	} satisfies CameraListItem;
	const storedEvents: StoredEventFixture[] = [];
	const requests = await mockControlPeer(page, { cameras: [camera], storedEvents });
	const today = new Date().toISOString().slice(0, 10);
	await page.goto(`/events?date=${today}`);

	await expect(page.getByText('LIVE', { exact: true })).toBeVisible();
	await expect(page.getByText('No events found.', { exact: true })).toBeVisible();
	const initialQueryCount = requests.eventSearchQueries.length;
	storedEvents.push({
		sourceId: camera.id,
		event: {
			id: 'live-person',
			source: 'camera',
			kind: 'person',
			start_time_ms: Date.now() - 1_000,
			end_time_ms: null,
			confidence: 0.93,
			bbox: null,
			zone: 'porch',
			thumbnail_url: null
		} satisfies RecordingEvent
	});
	await page.clock.fastForward(5_000);
	await expect(page.locator('[data-event-card="front-door:live-person"]')).toBeVisible({
		timeout: 2_000
	});
	expect(requests.eventSearchQueries.length).toBeGreaterThan(initialQueryCount);
	const refresh = requests.eventSearchQueries.at(-1);
	expect(refresh?.pageSize).toBe(18);
	expect(refresh?.pageToken).toBe('');
	expect(refresh?.sourceIds).toEqual(['front-door']);
});

test('ends a failed preview cleanly and retries it from event detail', async ({ page }) => {
	await mockEventsWithUnavailablePreview(page);
	await page.goto(`/events?date=${eventDate}`);

	const card = page.locator('[data-event-card="front-door:person-high"]');
	await expect(card.getByLabel('Event image unavailable')).toBeVisible();
	await card.click();
	const detail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(detail.getByText('PREVIEW UNAVAILABLE', { exact: true })).toBeVisible();
	await detail.getByRole('button', { name: 'Retry preview' }).click();
	await expect(detail.getByText('PREVIEW UNAVAILABLE', { exact: true })).toBeVisible();
});

test('Board 10 detail restores its deep link and exposes only returned Event evidence', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	await mockEvents(page);
	await page.goto(`/events?date=${eventDate}&event=person-high&eventCamera=front-door`);

	await expect(page).toHaveTitle('Events - KeepPeek');
	const detail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(detail).toBeVisible();
	await expect(page).toHaveURL(/event=person-high&eventCamera=front-door/);
	await expect(detail.getByText('porch', { exact: true })).toBeVisible();
	await expect(detail.getByText('0.300, 0.200, 0.250, 0.500', { exact: true })).toBeVisible();
	await expect(detail.getByText('Camera event source', { exact: true })).toBeVisible();
	await expect(detail.getByText('REVISION 1', { exact: true })).toBeVisible();
	await expect(detail.getByText('front-door', { exact: true })).toBeVisible();
	await expect(detail.getByText('Not reported by REST API', { exact: true })).toHaveCount(1);
	await expect(detail.getByText('ONE THUMBNAIL URL', { exact: true })).toHaveCount(0);
	const evidenceSection = detail.getByRole('region', { name: 'Event API evidence' });
	const evidenceMetrics = await evidenceSection.evaluate((section) => {
		const rect = section.getBoundingClientRect();
		const lastRow = section.lastElementChild?.lastElementChild?.getBoundingClientRect();
		return {
			sectionBottom: rect.bottom,
			lastRowBottom: lastRow?.bottom ?? 0,
			scrollHeight: section.scrollHeight,
			clientHeight: section.clientHeight
		};
	});
	expect(evidenceMetrics.scrollHeight).toBeLessThanOrEqual(evidenceMetrics.clientHeight + 1);
	expect(evidenceMetrics.lastRowBottom).toBeLessThanOrEqual(evidenceMetrics.sectionBottom + 1);
	await expect(
		detail
			.locator('[data-capability-gate][data-capability="keeppeek.media-export.v1"]')
			.filter({ hasText: 'Export this moment' })
	).toBeVisible();
	await expect(
		detail
			.locator('[data-capability-gate][data-capability="keeppeek.bookmarks.v1"]')
			.filter({ hasText: 'Bookmark' })
	).toBeVisible();
	await expect(detail.getByRole('link', { name: 'Open at this moment' })).toHaveAttribute(
		'href',
		/\/keep\?camera=front-door&date=2026-08-18&at=\d+/
	);
	await page.reload();
	await expect(page.getByRole('complementary', { name: 'Event detail' })).toBeVisible();
	await page.keyboard.press('Escape');
	await expect(page).not.toHaveURL(/event=/);
	await page.locator('[data-event-card="front-door:person-high"]').click();
	await page.goBack();
	await expect(page.getByRole('complementary', { name: 'Event detail' })).toHaveCount(0);
	await expect(page).toHaveURL(new RegExp(`/events\\?date=${eventDate}$`));
	await page.locator('[data-event-card="front-door:person-high"]').click();
	const expectedTimestampMs = Date.parse('2026-08-18T06:37:23Z');
	await page
		.getByRole('complementary', { name: 'Event detail' })
		.getByRole('link', { name: 'Open at this moment' })
		.click();
	await expect(page).toHaveURL(
		(url) =>
			url.pathname === '/keep' &&
			url.searchParams.get('camera') === 'front-door' &&
			url.searchParams.get('stream') === 'main' &&
			url.searchParams.get('date') === eventDate &&
			url.searchParams.get('at') === String(expectedTimestampMs)
	);
	await expect(page.getByRole('region', { name: 'Recorded video player' })).toHaveAttribute(
		'data-recording-playhead-ms',
		String(expectedTimestampMs)
	);
	await page.goBack();
	await expect(page.getByRole('complementary', { name: 'Event detail' })).toBeVisible();
	await expect(page).toHaveURL(/event=person-high&eventCamera=front-door/);
});

test('exports an event with bounded context and preserves its return route', async ({
	page
}, testInfo) => {
	const eventTimestampMs = Date.parse('2026-08-18T06:37:23Z');
	const rangeStartMs = eventTimestampMs - 15_000;
	const rangeEndMs = eventTimestampMs + 20_000;
	const requests = await mockEvents(page, [], {
		capabilityIds: ['keeppeek.media-export.v1'],
		exportJobs: [
			{
				jobId: 'event-export',
				status: 'ready',
				sourceId: 'front-door',
				streamId: 'main',
				requestedStartMs: rangeStartMs,
				requestedEndMs: rangeEndMs,
				eventId: 'person-high'
			}
		]
	});
	await page.goto(`/events?date=${eventDate}&event=person-high&eventCamera=front-door`);

	const detail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(detail.locator('[data-event-export-status="ready"]')).toHaveText(/Already exported/);
	expect(await detail.evaluate((element) => element.scrollWidth <= element.clientWidth)).toBe(true);
	await expect(detail.locator('[data-capability="keeppeek.bookmarks.v1"]')).toBeInViewport();
	await testInfo.attach('event-export-marker.png', {
		body: await detail.screenshot(),
		contentType: 'image/png'
	});
	await detail.getByRole('link', { name: 'Export event' }).click();
	await expect(page).toHaveURL(/\/keep\?/);
	const panel = page.locator('[data-keep-export]');
	await expect(panel).toHaveAttribute('data-export-start-ms', String(rangeStartMs));
	await expect(panel).toHaveAttribute('data-export-end-ms', String(rangeEndMs));
	await expect(page.getByRole('link', { name: 'Back to event' })).toHaveAttribute(
		'href',
		new RegExp(`/events\\?date=${eventDate}.*event=person-high.*eventCamera=front-door`)
	);
	await expect(page.getByText('A matching export is already ready')).toBeVisible();
	await testInfo.attach('event-export-draft.png', {
		body: await panel.screenshot(),
		contentType: 'image/png'
	});
	await page.getByRole('button', { name: 'Create fresh export' }).click();
	const create = requests.exportJobs.find((request) => request.action === 'create');
	expect(create).toMatchObject({
		sourceId: 'front-door',
		streamId: 'main',
		startMs: rangeStartMs,
		endMs: rangeEndMs,
		eventId: 'person-high'
	});
});

test('opens event export actions from context click and touch hold', async ({ page }, testInfo) => {
	await mockEvents(page, [], { capabilityIds: ['keeppeek.media-export.v1'] });
	await page.goto(`/events?date=${eventDate}`);
	const card = page.locator('[data-event-card="front-door:person-high"]');
	const menu = page.getByRole('menu', { name: 'Event actions' });

	await card.click({ button: 'right', position: { x: 80, y: 80 } });
	await expect(menu).toBeVisible();
	await testInfo.attach('event-context-actions.png', {
		body: await menu.screenshot(),
		contentType: 'image/png'
	});
	await expect(menu.getByRole('menuitem', { name: 'Export event' })).toHaveAttribute(
		'href',
		/\/keep\?camera=front-door&date=2026-08-18&at=\d+&event=person-high&stream=main&mode=export/
	);
	await page.getByRole('button', { name: 'Close event actions' }).click();

	await card.dispatchEvent('pointerdown', {
		pointerType: 'touch',
		clientX: 80,
		clientY: 80
	});
	await expect(menu).toBeVisible();
	await card.dispatchEvent('pointerup', { pointerType: 'touch', clientX: 80, clientY: 80 });
	await menu.getByRole('menuitem', { name: 'Export event' }).click();
	await expect(page.locator('[data-keep-export]')).toHaveAttribute(
		'data-export-start-ms',
		String(Date.parse('2026-08-18T06:37:08Z'))
	);
});

test('keeps mixed Event cards and detail usable at the authored mobile viewport', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockEvents(page);
	await page.goto(`/events?date=${eventDate}`);

	await expect(page.locator('[data-event-card]')).toHaveCount(5);
	expect(
		await page
			.locator('[data-event-card]')
			.evaluateAll((cards) => cards.every((card) => card.scrollHeight <= card.clientHeight + 1))
	).toBe(true);
	await expect(page.getByLabel('Event filters')).toBeVisible();
	await expect(page.getByLabel('From (UTC)')).toBeHidden();
	const filterToggle = page.getByRole('button', { name: /Filters/ });
	await expect(filterToggle).toBeInViewport();
	await expect(page.locator('[data-event-card]').first()).toBeInViewport();
	await expect
		.poll(async () => {
			const bounds = await filterToggle.boundingBox();
			return bounds
				? [Math.round(bounds.width >= 44 ? 44 : bounds.width), Math.round(bounds.height)]
				: null;
		})
		.toEqual([44, 44]);
	await filterToggle.click();
	await expect(page.getByLabel('From (UTC)')).toBeVisible();
	await page.locator('[data-event-card="front-door:motion-no-image"]').click();
	const detail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(detail).toBeVisible();
	await expect(detail.getByText('NO IMAGE', { exact: true })).toBeVisible();
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
	await page.getByRole('button', { name: 'Close event detail', exact: true }).click();
	await expect(page.locator('[data-event-card]')).toHaveCount(5);
});

test('pins and unpins a retention-protected recording from Event detail across reloads', async ({
	page
}) => {
	await mockEvents(page, [], {
		capabilityIds: ['keeppeek.bookmarks.v1', 'keeppeek.media-export.v1']
	});
	await page.goto(`/events?date=${eventDate}&event=person-high&eventCamera=front-door`);

	const detail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(detail).toBeVisible();
	const pinButton = detail.getByRole('button', { name: 'Protect recording from retention' });
	await expect(pinButton).toBeVisible();
	await expect(pinButton).toContainText('Pin recording');
	await pinButton.click();

	await expect(detail.locator('[data-retention-pin-status="protected"]')).toContainText(
		'Protected from retention'
	);
	const unpinButton = detail.getByRole('button', { name: 'Remove retention protection' });
	await expect(unpinButton).toBeVisible();
	await expect(unpinButton).toContainText('Unpin recording');

	await page.reload();
	const reloadedDetail = page.getByRole('complementary', { name: 'Event detail' });
	await expect(reloadedDetail.locator('[data-retention-pin-status="protected"]')).toContainText(
		'Protected from retention'
	);

	await reloadedDetail.getByRole('button', { name: 'Remove retention protection' }).click();
	await expect(reloadedDetail.locator('[data-retention-pin-status="protected"]')).toHaveCount(0);
	const repinButton = reloadedDetail.getByRole('button', {
		name: 'Protect recording from retention'
	});
	await expect(repinButton).toBeEnabled();
	await expect(repinButton).toContainText('Pin recording');
	await repinButton.click();
	await expect(reloadedDetail.locator('[data-retention-pin-status="protected"]')).toContainText(
		'Protected from retention'
	);
});
