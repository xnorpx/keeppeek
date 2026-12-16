import { expect, test, type Page } from '@playwright/test';
import { mockControlPeer, type ControlRequests } from './fixtures/control-peer';

// Pin browser timezone deterministically so Browser mode is verifiable on every OS/runner.
test.use({ timezoneId: 'Asia/Tokyo' });

const eveningStartMs = Date.parse('2026-08-18T22:00:00Z'); // 15:00 PDT / 07:00+1 JST
const eveningInstantMs = Date.parse('2026-08-19T02:00:00Z'); // 19:00 PDT (2026-08-18) / 11:00 JST (2026-08-19)
const eveningEndMs = Date.parse('2026-08-19T04:00:00Z'); // 21:00 PDT / 13:00+1 JST
const frozenNowMs = Date.parse('2026-08-19T12:00:00Z');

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
				encoding: 'h264',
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

async function installKeepMediaStub(page: Page, initialTimeZonePref?: 'utc' | 'site' | 'browser') {
	await page.addInitScript(
		({ nowMs, pref }) => {
			Date.now = () => nowMs;
			if (pref !== undefined && window.localStorage.getItem('keeppeek-display-timezone') === null) {
				window.localStorage.setItem('keeppeek-display-timezone', pref);
			}
			document.addEventListener(
				'error',
				(event) => {
					const target = event.target;
					if (target instanceof HTMLMediaElement) {
						event.preventDefault();
						event.stopImmediatePropagation();
					}
				},
				true
			);
			Object.defineProperty(HTMLMediaElement.prototype, 'play', {
				configurable: true,
				value() {
					queueMicrotask(() => this.dispatchEvent(new Event('loadeddata')));
					return Promise.resolve();
				}
			});
		},
		{ nowMs: frozenNowMs, pref: initialTimeZonePref }
	);
}

async function mockPacificKeepPeer(page: Page): Promise<ControlRequests> {
	return mockControlPeer(page, {
		cameras,
		health: {
			system: {
				timezone_name: 'America/Los_Angeles',
				timezone_offset_seconds: -25_200
			}
		},
		storedRanges: [
			{
				sourceId: 'front-door',
				streamId: 'main',
				startMs: eveningStartMs,
				endMs: eveningEndMs
			},
			{
				sourceId: 'front-door',
				streamId: 'sub',
				startMs: eveningStartMs,
				endMs: eveningEndMs
			}
		],
		storedEvents: [
			{
				sourceId: 'front-door',
				event: {
					id: 'evt-before-utc-midnight',
					source: 'camera',
					kind: 'person',
					start_time_ms: Date.parse('2026-08-18T23:30:00Z'), // 16:30 PDT
					end_time_ms: Date.parse('2026-08-18T23:30:10Z'),
					confidence: 0.92,
					bbox: null,
					zone: 'porch',
					thumbnail_url: null
				}
			},
			{
				sourceId: 'front-door',
				event: {
					id: 'evt-after-utc-midnight',
					source: 'camera',
					kind: 'vehicle',
					start_time_ms: Date.parse('2026-08-19T02:15:00Z'), // 19:15 PDT (still 2026-08-18 local!)
					end_time_ms: Date.parse('2026-08-19T02:15:10Z'),
					confidence: 0.88,
					bbox: null,
					zone: 'driveway',
					thumbnail_url: null
				}
			}
		]
	});
}

test('switches UTC, Site, and Browser on /keep without reloading media while keeping cross-UTC-midnight evening footage on one local day', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	await installKeepMediaStub(page);
	const requests = await mockPacificKeepPeer(page);

	await page.goto(`/keep?camera=front-door&date=2026-08-19&at=${eveningInstantMs}`);
	await expect.poll(() => requests.storedOpens.length).toBe(1);

	const pill = page.locator('[data-display-timezone-pill]');
	const player = page.locator('[data-keep-player]');
	const dateSelect = page.getByRole('combobox', { name: 'Recording date' });
	await expect(pill).toHaveAttribute('data-display-timezone', 'UTC');
	await expect(player).toHaveAttribute('data-recording-playhead-ms', String(eveningInstantMs));
	await expect(dateSelect).toHaveValue('2026-08-19');

	// Switch to Site (America/Los_Angeles): zero media reload, local date shifts to 2026-08-18.
	await pill.getByRole('button', { name: 'Site', exact: true }).click();
	await expect(pill).toHaveAttribute('data-display-timezone', 'America/Los_Angeles');
	await expect(pill.locator('[data-display-timezone-badge]')).toContainText('UTC-7');
	await expect(dateSelect).toHaveValue('2026-08-18');
	await expect(player).toHaveAttribute('data-recording-playhead-ms', String(eveningInstantMs));
	expect(requests.storedOpens).toHaveLength(1);

	// Switch to Browser (Asia/Tokyo): still zero media reload, local date shifts to 2026-08-19.
	await pill.getByRole('button', { name: 'Browser', exact: true }).click();
	await expect(pill).toHaveAttribute('data-display-timezone', 'Asia/Tokyo');
	await expect(pill.locator('[data-display-timezone-badge]')).toContainText('UTC+9');
	await expect(dateSelect).toHaveValue('2026-08-19');
	await expect(player).toHaveAttribute('data-recording-playhead-ms', String(eveningInstantMs));
	expect(requests.storedOpens).toHaveLength(1);
});

test('deep-link ?at=<ms> round-trips to the exact same recording instant across UTC and Site display time zones', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	await installKeepMediaStub(page, 'site');
	const requests = await mockPacificKeepPeer(page);

	await page.goto(`/keep?camera=front-door&at=${eveningInstantMs}`);
	await expect.poll(() => requests.storedOpens.length).toBe(1);
	expect(requests.storedOpens[0]?.timestampMs).toBe(eveningInstantMs);
	await expect(page.locator('[data-display-timezone-pill]')).toHaveAttribute(
		'data-display-timezone',
		'America/Los_Angeles'
	);
	const dateSelect = page.getByRole('combobox', { name: 'Recording date' });
	await expect(dateSelect).toHaveValue('2026-08-18');

	// Switch to UTC and reload the identical ?at=<ms> deep link.
	await page
		.locator('[data-display-timezone-pill]')
		.getByRole('button', { name: 'UTC', exact: true })
		.click();
	await expect(page.locator('[data-display-timezone-pill]')).toHaveAttribute(
		'data-display-timezone',
		'UTC'
	);
	await page.goto(`/keep?camera=front-door&at=${eveningInstantMs}`);
	await expect.poll(() => requests.storedOpens.length).toBe(2);
	expect(requests.storedOpens[1]?.timestampMs).toBe(eveningInstantMs);
	await expect(dateSelect).toHaveValue('2026-08-19');
});

test('switches UTC and Site on /events, loads evening events across UTC midnight under one local day, and keeps Jump-to-Keep canonical', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	await page.addInitScript((nowMs) => {
		Date.now = () => nowMs;
	}, frozenNowMs);
	const requests = await mockPacificKeepPeer(page);

	await page.goto('/events?date=2026-08-18');
	await expect(page.getByLabel('From (UTC)')).toBeVisible();
	await expect(page.getByLabel('To (UTC)')).toBeVisible();
	await expect(page.locator('[data-event-card]')).toHaveCount(1);
	await expect(
		page.locator('[data-event-card="front-door:evt-before-utc-midnight"]')
	).toBeVisible();

	const pill = page.locator('[data-display-timezone-pill]');
	await pill.getByRole('button', { name: 'Site', exact: true }).click();
	await expect(pill).toHaveAttribute('data-display-timezone', 'America/Los_Angeles');
	await expect(page.getByLabel(/From \(PDT \/ UTC-7\)/)).toBeVisible();
	await expect(page.getByLabel(/To \(PDT \/ UTC-7\)/)).toBeVisible();

	// Both events (16:30 PDT and 19:15 PDT = 02:15Z next day) now appear under local 2026-08-18!
	await expect(page.locator('[data-event-card]')).toHaveCount(2);
	await expect(page.locator('[data-event-card="front-door:evt-after-utc-midnight"]')).toBeVisible();
	await expect(
		page.locator('[data-event-card="front-door:evt-after-utc-midnight"] time')
	).toContainText('PDT / UTC-7');

	const siteQuery = requests.eventSearchQueries
		.filter((query) => !query.includePreviewKeyframes)
		.at(-1);
	expect(siteQuery?.startMs).toBe(Date.parse('2026-08-18T07:00:00Z'));
	expect(siteQuery?.endMs).toBe(Date.parse('2026-08-19T07:00:00Z'));

	await page.locator('[data-event-card="front-door:evt-after-utc-midnight"]').click();
	const jumpLink = page.getByRole('link', { name: 'Open at this moment' });
	await expect(jumpLink).toBeVisible();
	await expect(jumpLink).toHaveAttribute(
		'href',
		new RegExp(`at=${Date.parse('2026-08-19T02:15:00Z')}`)
	);
});

test('default today on /events follows UTC to Site at 01:00Z without locking onto tomorrow UTC date', async ({
	page
}) => {
	// 2026-08-19T01:00:00Z is 2026-08-19 in UTC, but 2026-08-18 18:00 PDT in America/Los_Angeles.
	const lateEveningNowMs = Date.parse('2026-08-19T01:00:00Z');
	await page.setViewportSize({ width: 1440, height: 840 });
	await page.addInitScript((nowMs) => {
		Date.now = () => nowMs;
	}, lateEveningNowMs);
	await mockControlPeer(page, {
		cameras,
		health: {
			system: {
				timezone_name: 'America/Los_Angeles',
				timezone_offset_seconds: -25_200
			}
		},
		storedEvents: [
			{
				sourceId: 'front-door',
				event: {
					id: 'evt-pdt-1630',
					source: 'camera',
					kind: 'person',
					start_time_ms: Date.parse('2026-08-18T23:30:00Z'), // 16:30 PDT on 2026-08-18
					end_time_ms: Date.parse('2026-08-18T23:30:10Z'),
					confidence: 0.91,
					bbox: null,
					zone: 'porch',
					thumbnail_url: null
				}
			},
			{
				sourceId: 'front-door',
				event: {
					id: 'evt-pdt-1730',
					source: 'camera',
					kind: 'vehicle',
					start_time_ms: Date.parse('2026-08-19T00:30:00Z'), // 17:30 PDT on 2026-08-18 / 00:30 UTC on 2026-08-19
					end_time_ms: Date.parse('2026-08-19T00:30:10Z'),
					confidence: 0.87,
					bbox: null,
					zone: 'driveway',
					thumbnail_url: null
				}
			}
		]
	});

	await page.goto('/events');
	const dateInput = page.getByLabel('Event date');
	const nextDayButton = page.getByRole('button', { name: 'Next day' });
	await expect(dateInput).toHaveValue('2026-08-19');
	await expect(nextDayButton).toBeDisabled();
	await expect(page.locator('[data-event-card]')).toHaveCount(1);
	await expect(page.locator('[data-event-card="front-door:evt-pdt-1730"]')).toBeVisible();

	// Switching UTC -> Site shifts default today from 2026-08-19 (UTC) to 2026-08-18 (PDT) and loads both events.
	const pill = page.locator('[data-display-timezone-pill]');
	await pill.getByRole('button', { name: 'Site', exact: true }).click();
	await expect(pill).toHaveAttribute('data-display-timezone', 'America/Los_Angeles');
	await expect(dateInput).toHaveValue('2026-08-18');
	await expect(nextDayButton).toBeDisabled();
	await expect(page.locator('[data-event-card]')).toHaveCount(2);
	await expect(page.locator('[data-event-card="front-door:evt-pdt-1630"]')).toBeVisible();
	await expect(page.locator('[data-event-card="front-door:evt-pdt-1730"]')).toBeVisible();

	// Cold reload in Site mode also resolves default today to 2026-08-18 without sticking on 2026-08-19.
	await page.goto('/events');
	await expect(pill).toHaveAttribute('data-display-timezone', 'America/Los_Angeles');
	await expect(dateInput).toHaveValue('2026-08-18');
	await expect(nextDayButton).toBeDisabled();
	await expect(page.locator('[data-event-card]')).toHaveCount(2);
});

test('keeps guest /share completely isolated from operator localStorage display time zone preferences', async ({
	page
}) => {
	const fixtureToken = 'A'.repeat(43);
	const sessionId = '00000000-0000-4000-8000-000000000585';
	await page.addInitScript(() => {
		window.localStorage.setItem('keeppeek-display-timezone', 'browser');
	});
	await page.route('**/guest/session*', async (route) => {
		await route.fulfill({
			json: {
				status: 'ready',
				session_id: sessionId,
				display_name: 'Evening gate clip',
				start_ms: Date.parse('2026-08-18T22:11:48Z'),
				end_ms: Date.parse('2026-08-18T22:12:48Z'),
				expires_at_ms: Date.parse('2026-08-19T18:00:00Z'),
				can_stream: true,
				can_download: false,
				bytes: 12_000_000,
				has_gaps: false
			}
		});
	});

	await page.goto(`/share#${fixtureToken}`);
	await expect(page.getByRole('heading', { name: 'Evening gate clip', exact: true })).toBeVisible();
	await expect(page.locator('[data-display-timezone-pill]')).toHaveCount(0);
	const bodyText = (await page.locator('main').textContent()) ?? '';
	expect(bodyText).toContain('18 Aug 2026, 22:11:48 UTC - 18 Aug 2026, 22:12:48 UTC');
	expect(bodyText).toContain('19 Aug 2026, 18:00:00 UTC');
	expect(bodyText).not.toContain('JST');
	expect(bodyText).not.toContain('UTC+9');
});
