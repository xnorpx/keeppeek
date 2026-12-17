import { expect, test, type Page } from '@playwright/test';
import { mockControlPeer, type MockControlPeerOptions } from './fixtures/control-peer';
import { defaultPeekWallPreferences, wallDisplayToWire } from '../src/lib/peek-wall-preferences';
import { mixedCameras, mixedHealth } from './fixtures/peek';
import { presentMockVideoFrame } from './fixtures/media';

const cameras = mixedCameras.slice(0, 3).map((camera) => ({
	...camera,
	profiles: [
		{ name: 'Sub', stream: 'sub' as const, encoding: 'h264', resolution: '640x360', framerate: 15 }
	]
}));

function mockWall(page: Page, options: MockControlPeerOptions = {}) {
	const sources = options.cameras ?? cameras;
	const tiles = sources.map((camera, index) => ({
		camera_id: camera.id,
		column: index === 0 ? 1 : 9,
		row: index === 2 ? 7 : 1,
		column_span: sources.length === 1 ? 12 : index === 0 ? 8 : 4,
		row_span: index === 0 ? 12 : 6,
		pinned: index === 0
	}));
	return mockControlPeer(page, {
		cameras: sources,
		health: mixedHealth,
		capabilityIds: ['keeppeek.peek-layouts.v1'],
		peekLayoutRegistry: {
			schema_version: 1,
			active_layout_id: 'default',
			layouts: [
				{
					id: 'default',
					name: 'All cameras',
					scope: 'shared',
					owner_id: 'server',
					activity_focus: true,
					display: wallDisplayToWire(defaultPeekWallPreferences()),
					tiles
				},
				{
					id: 'phone',
					name: 'Phone',
					scope: 'shared',
					owner_id: 'server',
					activity_focus: true,
					display: wallDisplayToWire({
						...defaultPeekWallPreferences(),
						gapPx: 12,
						cornerRadiusPx: 16
					}),
					tiles
				}
			]
		},
		...options
	});
}

test('retries refused wall media for an authorized User without administrator health access', async ({
	page
}) => {
	let allow = false;
	const controls = await mockWall(page, {
		cameras: cameras.slice(0, 1),
		accessRole: 'user',
		accessLocal: false,
		healthError: 'Administrator access required',
		mediaAdmissionError: () => (allow ? null : 'Stream capacity reached')
	});
	await page.goto('/');
	await expect.poll(() => controls.mediaSubscriptions.length).toBeGreaterThan(0);
	const refused = controls.mediaSubscriptions.length;
	const tile = page.locator('[data-peek-camera]').first();
	await expect(tile).toHaveAttribute('data-peek-admission', 'unavailable');
	allow = true;
	await expect
		.poll(() => controls.mediaSubscriptions.length, { timeout: 15000 })
		.toBeGreaterThan(refused);
	await expect(tile).toHaveAttribute('data-peek-admission', 'admitted');
});

test('saves appearance on the selected server dashboard and discards previews independently', async ({
	page
}) => {
	await page.addInitScript(
		(preferences) => {
			localStorage.setItem('keeppeek-peek-wall-preferences', JSON.stringify(preferences));
		},
		{ ...defaultPeekWallPreferences(), gapPx: 24, cornerRadiusPx: 24 }
	);
	const controls = await mockWall(page);
	await page.goto('/');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await expect(page.getByRole('spinbutton', { name: 'Gap (px)' })).toHaveValue('10');
	await page.getByRole('radio', { name: 'Hairline', exact: true }).check();
	const wall = page.locator('[data-peek-wall-content]');
	await expect(wall).toHaveCSS('gap', '2px');
	await expect(page.locator('[data-peek-camera]').first()).toHaveCSS('border-radius', '0px');
	expect(controls.peekLayoutUpdates).toEqual([]);
	await page.getByRole('spinbutton', { name: 'Gap (px)' }).fill('7');
	await page.getByRole('spinbutton', { name: 'Corner radius (px)' }).fill('18');
	await page.getByRole('button', { name: 'Save display settings' }).click();
	await expect.poll(() => controls.peekLayoutUpdates.length).toBe(1);
	expect(controls.peekLayoutUpdates[0].layouts).toEqual(
		expect.arrayContaining([
			expect.objectContaining({
				id: 'default',
				display: expect.objectContaining({ gap_px: 7, corner_radius_px: 18 })
			}),
			expect.objectContaining({
				id: 'phone',
				display: expect.objectContaining({ gap_px: 12, corner_radius_px: 16 })
			})
		])
	);
	await page.reload();
	await expect(wall).toHaveCSS('gap', '7px');
	await expect(page.locator('[data-peek-camera]').first()).toHaveCSS('border-radius', '18px');
	await page.getByRole('button', { name: 'Dashboard: All cameras' }).click();
	await page.getByRole('menuitemradio', { name: 'Phone' }).click();
	await expect(wall).toHaveCSS('gap', '12px');
	await expect(page.locator('[data-peek-camera]').first()).toHaveCSS('border-radius', '16px');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await page.getByRole('radio', { name: 'Flush', exact: true }).check();
	await expect(wall).toHaveCSS('gap', '0px');
	await page.getByRole('button', { name: 'Discard changes' }).click();
	await expect(wall).toHaveCSS('gap', '12px');
	await expect(page.getByRole('spinbutton', { name: 'Corner radius (px)' })).toHaveValue('16');
});

test('retains a rejected dashboard preview until it is explicitly discarded', async ({ page }) => {
	await mockWall(page, {
		peekLayoutSaveError: 'Dashboard changed on the server. Reload before saving.'
	});
	await page.goto('/');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await page.getByRole('spinbutton', { name: 'Gap (px)' }).fill('7');
	await page.getByRole('button', { name: 'Save display settings' }).click();
	await expect(page.getByRole('alert')).toContainText('Dashboard changed on the server');
	await expect(page.locator('[data-peek-wall-content]')).toHaveCSS('gap', '7px');
	await page.getByRole('button', { name: 'Discard changes' }).click();
	await expect(page.locator('[data-peek-wall-content]')).toHaveCSS('gap', '10px');
	await expect(page.getByRole('alert')).toHaveCount(0);
});

test('shared display settings are read-only for a User', async ({ page }) => {
	const controls = await mockWall(page, { accessRole: 'user', accessLocal: false });
	await page.goto('/');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await expect(page.getByText('Read-only dashboard')).toBeVisible();
	await expect(page.getByRole('slider', { name: 'Gap', exact: true })).toBeDisabled();
	await expect(page.getByRole('radio', { name: 'Continuous', exact: true })).toBeDisabled();
	expect(controls.peekLayoutUpdates).toEqual([]);
});

test('wall previews select the lowest compatible quality rank instead of a stream name', async ({
	page
}) => {
	const source = cameras[0];
	const controls = await mockWall(page, {
		cameras: [
			{
				...source,
				profiles: [
					{ ...source.profiles[0], name: 'Main', stream: 'main', quality_rank: 1 },
					{ ...source.profiles[0], quality_rank: 2 }
				]
			}
		],
		health: mixedHealth
	});
	await page.goto('/');
	await expect
		.poll(() => controls.mediaSubscriptions.map((subscription) => subscription.variantId))
		.toEqual(['main']);
});

test('wall does not request a codec the browser reports as unsupported', async ({ page }) => {
	const source = cameras[0];
	const controls = await mockWall(page, {
		cameras: [{ ...source, profiles: [{ ...source.profiles[0], encoding: 'h265' }] }],
		health: mixedHealth
	});
	await page.addInitScript(() => {
		Object.defineProperty(RTCRtpReceiver, 'getCapabilities', {
			configurable: true,
			value: () => ({ codecs: [{ mimeType: 'video/h264' }], headerExtensions: [] })
		});
	});
	await page.goto('/');
	await expect(page.getByText('No browser-compatible stream')).toBeVisible();
	expect(controls.mediaSubscriptions).toEqual([]);
});

async function expectSeparateTileEvidence(page: Page): Promise<void> {
	const overlaps = await page.locator('[data-peek-camera]').evaluateAll((tiles) =>
		tiles.flatMap((tile) => {
			const regions = [
				...tile.querySelectorAll(
					'[data-live-frame-freshness], [data-peek-camera-region="evidence"], [data-peek-camera-label]'
				)
			].map((element) => element.getBoundingClientRect());
			return regions.flatMap((bounds, index) =>
				regions
					.slice(index + 1)
					.flatMap((other) =>
						bounds.left < other.right &&
						bounds.right > other.left &&
						bounds.top < other.bottom &&
						bounds.bottom > other.top
							? [tile.getAttribute('data-peek-camera')]
							: []
					)
			);
		})
	);
	expect(overlaps).toEqual([]);
}

test('capacity and crop labels remain separate from mobile camera controls', async ({
	page
}, testInfo) => {
	await page.setViewportSize({ width: 320, height: 844 });
	await mockWall(page);
	await page.goto('/');
	await expect(page.locator('[data-peek-camera]')).toHaveCount(3);
	for (const video of await page.locator('[data-peek-camera] video').all()) {
		await presentMockVideoFrame(video);
	}
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await page.getByRole('radio', { name: 'Cover (cropped)' }).check();
	await page.getByRole('spinbutton', { name: 'Stream limit' }).fill('1');
	await page.keyboard.press('Tab');
	await page.keyboard.press('Escape');
	await expect(page.locator('[data-peek-admission="capacity"]')).toHaveCount(2);
	await expect(page.getByText('Stream limit reached')).toHaveCount(2);
	await expectSeparateTileEvidence(page);
	await page.screenshot({ path: testInfo.outputPath('wall-capacity-320.png') });
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await page.getByRole('spinbutton', { name: 'Stream limit' }).fill('');
	await page.keyboard.press('Tab');
	await page.keyboard.press('Escape');
	await expect(page.locator('[data-peek-admission="capacity"]')).toHaveCount(0);
	await expect(page.locator('[data-peek-admission="admitted"]')).toHaveCount(3);
});

for (const width of [320, 390, 768, 1440]) {
	test(`wall display preferences and geometry at ${width}px`, async ({ page }, testInfo) => {
		await page.setViewportSize({ width, height: 900 });
		const errors: string[] = [];
		page.on('pageerror', (error) => errors.push(error.message));
		const controls = await mockWall(page);
		await page.goto('/');
		await expect(page.locator('[data-peek-camera]')).toHaveCount(3);
		for (const video of await page.locator('[data-peek-camera] video').all()) {
			await presentMockVideoFrame(video);
		}
		await expect(page.locator('[data-peek-wall]')).toHaveAttribute('data-peek-wall-state', 'ready');
		await expect.poll(() => controls.mediaSubscriptions.length).toBeGreaterThan(0);
		const subscriptions = controls.mediaSubscriptions.length;
		await page.getByRole('button', { name: 'Wall display settings' }).click();
		await expect(page.locator('[data-popover-content]')).toBeInViewport({ ratio: 1 });
		await expect(page.getByRole('button', { name: 'Save display settings' })).toBeInViewport({
			ratio: 1
		});
		await expect(page.getByRole('button', { name: 'Discard changes', exact: true })).toBeInViewport(
			{
				ratio: 1
			}
		);
		await page.getByRole('radio', { name: '4:3', exact: true }).check();
		await page.getByRole('radio', { name: 'Cover (cropped)' }).check();
		await page.keyboard.press('Escape');
		const firstTile = page.locator('[data-peek-camera="front-door"]');
		await expect(firstTile).toHaveAttribute('data-peek-tile-shape', '4:3');
		await expect(firstTile.locator('video')).toHaveCSS('object-fit', 'cover');
		const frame = firstTile.locator('[data-live-media-frame]');
		await expect
			.poll(async () => {
				const bounds = await frame.boundingBox();
				return bounds ? Math.abs(bounds.width / bounds.height - 4 / 3) : Infinity;
			})
			.toBeLessThan(0.01);
		expect(controls.mediaSubscriptions).toHaveLength(subscriptions);
		expect(controls.peekLayoutUpdates).toEqual([]);
		const geometry = await page.evaluate(() => {
			const settings = document
				.querySelector<HTMLElement>('[data-peek-wall-settings]')!
				.getBoundingClientRect();
			const selector = document
				.querySelector<HTMLElement>('[data-peek-dashboard-switcher]')!
				.getBoundingClientRect();
			const frame = document.querySelector<HTMLElement>('[data-wall-settings-frame]')!;
			const selectorElement = document.querySelector<HTMLElement>(
				'[data-peek-dashboard-switcher]'
			)!;
			const overlappingCameraControls = [
				...document.querySelectorAll<HTMLElement>('[data-peek-camera] [data-peek-camera-label]')
			].filter((control) => {
				const bounds = control.getBoundingClientRect();
				return (
					bounds.left < settings.right &&
					bounds.right > settings.left &&
					bounds.top < settings.bottom &&
					bounds.bottom > settings.top
				);
			}).length;
			return {
				buttonFrameHeight: frame.getBoundingClientRect().height,
				selectorHeight: selector.height,
				buttonRadius: getComputedStyle(frame).borderRadius,
				selectorRadius: getComputedStyle(selectorElement).borderRadius,
				overlappingCameraControls,
				settingsRight: settings.right,
				selectorRight: selector.right,
				settingsLeft: settings.left,
				pageWidth: document.documentElement.clientWidth,
				scrollWidth: document.documentElement.scrollWidth
			};
		});
		expect(geometry.settingsRight).toBeLessThanOrEqual(width);
		expect(geometry.buttonFrameHeight).toBe(geometry.selectorHeight);
		expect(geometry.buttonRadius).toBe(geometry.selectorRadius);
		expect(geometry.overlappingCameraControls).toBe(0);
		expect(geometry.selectorRight).toBeLessThanOrEqual(geometry.settingsLeft);
		expect(geometry.scrollWidth).toBeLessThanOrEqual(geometry.pageWidth);
		await expectSeparateTileEvidence(page);
		await page.screenshot({ path: testInfo.outputPath(`wall-${width}.png`) });
		await page.getByRole('button', { name: 'Wall display settings' }).click();
		await page.getByRole('button', { name: 'Save display settings' }).click();
		await expect.poll(() => controls.peekLayoutUpdates.length).toBe(1);
		await page.reload();
		await expect(firstTile).toHaveAttribute('data-peek-tile-shape', '4:3');
		await expect(firstTile).toHaveAttribute('data-peek-media-fit', 'cover');
		await page.getByRole('button', { name: 'Wall display settings' }).click();
		await page.getByRole('radio', { name: 'Continuous', exact: true }).check();
		await expect(page.locator('[data-peek-wall]')).toHaveAttribute(
			'data-streaming-mode',
			'continuous'
		);
		await page.getByRole('button', { name: 'Reset wall settings' }).click();
		await expect(firstTile).toHaveAttribute('data-peek-tile-shape', '16:9');
		await expect(firstTile).toHaveAttribute('data-peek-media-fit', 'contain');
		await expect(page.locator('[data-peek-wall]')).toHaveAttribute('data-streaming-mode', 'smart');
		expect(errors).toEqual([]);
	});
}

test('wake lock follows user intent, visibility, and navigation without changing subscriptions', async ({
	page
}) => {
	await page.addInitScript(() => {
		const counts = { requests: 0, releases: 0 };
		Object.assign(window, { __peekWakeCounts: counts });
		Object.defineProperty(navigator, 'wakeLock', {
			configurable: true,
			value: {
				async request() {
					counts.requests += 1;
					const sentinel = new EventTarget() as EventTarget & {
						released: boolean;
						release(): Promise<void>;
					};
					sentinel.released = false;
					sentinel.release = async () => {
						if (sentinel.released) return;
						counts.releases += 1;
						sentinel.released = true;
						sentinel.dispatchEvent(new Event('release'));
					};
					return sentinel;
				}
			}
		});
	});
	const controls = await mockWall(page);
	const counts = () =>
		page.evaluate(() => {
			const snapshot = (
				window as Window & { __peekWakeCounts?: { requests: number; releases: number } }
			).__peekWakeCounts;
			if (!snapshot) throw new Error('Wake-lock fixture is unavailable');
			return snapshot;
		});
	await page.goto('/');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	expect(await counts()).toEqual({ requests: 0, releases: 0 });
	await expect.poll(() => controls.mediaSubscriptions.length).toBeGreaterThan(0);
	const subscriptions = controls.mediaSubscriptions.length;
	await page.getByRole('switch', { name: 'Keep display awake' }).check();
	await expect(page.locator('[data-wake-lock-state]')).toHaveAttribute(
		'data-wake-lock-state',
		'active'
	);
	expect(await counts()).toEqual({ requests: 1, releases: 0 });
	expect(controls.mediaSubscriptions).toHaveLength(subscriptions);
	await page.evaluate(() => {
		Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'hidden' });
		document.dispatchEvent(new Event('visibilitychange'));
	});
	await expect.poll(counts).toEqual({ requests: 1, releases: 1 });
	await expect.poll(() => controls.mediaUnsubscriptions.length).toBeGreaterThan(0);
	await page.evaluate(() => {
		Object.defineProperty(document, 'visibilityState', { configurable: true, value: 'visible' });
		document.dispatchEvent(new Event('visibilitychange'));
	});
	await expect.poll(counts).toEqual({ requests: 2, releases: 1 });
	await page.keyboard.press('Escape');
	await page.getByRole('link', { name: 'Keep', exact: true }).click();
	await expect.poll(counts).toEqual({ requests: 2, releases: 2 });
});

test('confirmed additional camera grants update the mounted Peek wall in place', async ({
	page
}) => {
	const [first, added] = cameras;
	const controls = await mockControlPeer(page, { cameras: [first], health: mixedHealth });
	await page.goto('/');
	const previous = page.locator(`[data-peek-camera="${first.id}"]`);
	await expect(previous).toBeVisible();
	const original = await previous.elementHandle();
	const granted = page.locator(`[data-peek-camera="${added.id}"]`);
	await expect(granted).toHaveCount(0);
	await controls.publishCapabilities([], [first, added]);
	await expect(granted).toBeVisible();
	await expect(granted.locator('[data-camera-id]')).toHaveAttribute('data-stream', 'sub');
	expect(await previous.evaluate((current, before) => current === before, original)).toBe(true);
});

test('filmstrip suppresses Queued badges on thumbnails and remains clickable when queued', async ({
	page
}) => {
	const controls = await mockWall(page, {
		cameras,
		health: mixedHealth,
		peekLayoutRegistry: {
			schema_version: 1,
			active_layout_id: 'default',
			layouts: [
				{
					id: 'default',
					name: 'All cameras',
					scope: 'shared',
					owner_id: 'server',
					activity_focus: true,
					display: wallDisplayToWire({ ...defaultPeekWallPreferences(), streamLimit: 1 }),
					tiles: cameras.map((camera, index) => ({
						camera_id: camera.id,
						column: index === 0 ? 1 : 9,
						row: index === 2 ? 7 : 1,
						column_span: index === 0 ? 8 : 4,
						row_span: index === 0 ? 12 : 6,
						pinned: index === 0
					}))
				}
			]
		}
	});
	await page.goto('/');
	await expect.poll(() => controls.mediaSubscriptions.length).toBeGreaterThan(0);

	await page.locator(`[data-peek-focus="${cameras[0].id}"]`).click();
	const focus = page.getByRole('region', { name: `${cameras[0].name} focus` });
	await expect(focus).toBeVisible();

	const queuedOption = focus.locator(
		`aside[aria-label="Camera filmstrip"] [data-focus-camera-option="${cameras[2].id}"]`
	);
	await expect(queuedOption).toBeVisible();
	await expect(queuedOption.locator(`[data-camera-id="${cameras[2].id}"]`)).toHaveAttribute(
		'data-status',
		'queued'
	);
	await expect(queuedOption).not.toContainText('Queued');
	await expect(queuedOption).not.toContainText('RESTORING');

	await queuedOption.getByRole('button', { name: `Focus ${cameras[2].name}` }).click();
	await expect(page.getByRole('region', { name: `${cameras[2].name} focus` })).toBeVisible();
});

test('wall states H.265 is not supported on Edge on Windows and recommends Chrome', async ({
	page
}) => {
	const source = cameras[0];
	const controls = await mockWall(page, {
		cameras: [{ ...source, profiles: [{ ...source.profiles[0], encoding: 'h265' }] }],
		health: mixedHealth
	});
	await page.addInitScript(() => {
		Object.defineProperty(navigator, 'userAgent', {
			configurable: true,
			value:
				'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/158.0.0.0 Safari/537.36 Edg/158.0.0.0'
		});
	});
	await page.goto('/');
	await expect(
		page.getByText('H.265 is not supported on Edge on Windows; use Chrome')
	).toBeVisible();
	expect(controls.mediaSubscriptions).toEqual([]);
});

test('admits all 9 cameras on the wall without audio mixing and enables audio only when focused', async ({
	page
}) => {
	await page.addInitScript(() => {
		Object.defineProperty(navigator, 'hardwareConcurrency', { configurable: true, value: 2 });
	});
	const base = cameras[0];
	const baseHealth = mixedHealth.cameras?.[0];
	if (!baseHealth) throw new Error('Expected fixture camera health entry');
	const nineCameras = Array.from({ length: 9 }, (_, index) => ({
		...base,
		id: `cam-${index + 1}`,
		ip: `192.0.2.${10 + index}`,
		name: `Camera ${index + 1}`,
		capabilities: {
			ptz: false,
			events: true,
			recording: true,
			analytics: false,
			imaging: false,
			two_way_audio: false,
			...base.capabilities,
			audio: true
		},
		profiles: [
			{
				name: 'Main',
				stream: 'main' as const,
				encoding: 'h264',
				resolution: '2560x1440',
				framerate: 25,
				audio: { encoding: 'opus', sample_rate: 48_000, bitrate_kbps: 64 }
			},
			{
				name: 'Sub',
				stream: 'sub' as const,
				encoding: 'h264',
				resolution: '640x360',
				framerate: 15,
				audio: { encoding: 'opus', sample_rate: 48_000, bitrate_kbps: 64 }
			}
		]
	}));
	const gridTiles = nineCameras.map((camera, index) => ({
		camera_id: camera.id,
		column: (index % 3) * 4 + 1,
		row: Math.floor(index / 3) * 4 + 1,
		column_span: 4,
		row_span: 4,
		pinned: index === 0
	}));
	const controls = await mockWall(page, {
		cameras: nineCameras,
		capabilityIds: ['keeppeek.peek-layouts.v1', 'keeppeek.live-audio-timing.v1'],
		health: {
			...mixedHealth,
			status: 'healthy',
			cameras: nineCameras.map((camera) => ({
				...baseHealth,
				id: camera.id
			}))
		},
		peekLayoutRegistry: {
			schema_version: 1,
			active_layout_id: 'default',
			layouts: [
				{
					id: 'default',
					name: 'All cameras',
					scope: 'shared',
					owner_id: 'server',
					activity_focus: true,
					display: wallDisplayToWire(defaultPeekWallPreferences()),
					tiles: gridTiles
				}
			]
		}
	});
	await page.goto('/');

	await expect(page.locator('[data-peek-camera]')).toHaveCount(9);
	for (const camera of nineCameras) {
		await expect(page.locator(`[data-peek-camera="${camera.id}"]`)).toHaveAttribute(
			'data-peek-admission',
			'admitted'
		);
	}
	await expect(page.getByText('Device stream budget reached')).toHaveCount(0);
	await expect(page.getByText('Stream limit reached')).toHaveCount(0);
	await expect.poll(() => controls.mediaSubscriptions.length).toBeGreaterThanOrEqual(9);
	expect(
		controls.mediaSubscriptions.filter((sub) => sub.subscriptionId.startsWith('audio-'))
	).toEqual([]);
	expect(
		await page.evaluate(() =>
			[...document.querySelectorAll('audio')].every(
				(element) => element.muted && element.srcObject === null
			)
		)
	).toBe(true);

	await page.locator(`[data-peek-focus="${nineCameras[0].id}"]`).click();
	const focus = page.getByRole('region', { name: `${nineCameras[0].name} focus` });
	await expect(focus).toBeVisible();
	await expect
		.poll(
			() =>
				controls.mediaSubscriptions.filter((sub) => sub.subscriptionId.startsWith('audio-')).length
		)
		.toBe(1);

	await page.keyboard.press('Escape');
	await expect(focus).toBeHidden();
	await expect
		.poll(() => controls.mediaUnsubscriptions.flat().some((id) => id.startsWith('audio-')))
		.toBe(true);
});

test('keeps broadcast talkback controls in the top toolbar with zero tile overlap across viewports', async ({
	page
}) => {
	const front = mixedCameras[0];
	const side = mixedCameras[1];
	await mockControlPeer(page, {
		cameras: [
			{
				...front,
				is_reolink: true,
				groupIds: ['cameras'],
				profiles: [
					{ name: 'Sub', stream: 'sub', encoding: 'h264', resolution: '640x360', framerate: 15 }
				],
				capabilities: { ...front.capabilities!, two_way_audio: true }
			},
			{
				...side,
				is_reolink: true,
				groupIds: ['garage'],
				profiles: [
					{ name: 'Sub', stream: 'sub', encoding: 'h264', resolution: '640x360', framerate: 15 }
				],
				capabilities: { ...side.capabilities!, two_way_audio: true }
			}
		],
		health: mixedHealth,
		accessLocal: false,
		accessRole: 'administrator'
	});

	for (const viewport of [
		{ width: 1440, height: 900 },
		{ width: 1280, height: 720 },
		{ width: 390, height: 844 }
	]) {
		await page.setViewportSize(viewport);
		if (viewport.width === 1440) {
			await page.goto('/');
		}
		const toolbarControls = page.locator('[data-peek-talkback-controls]');
		const firstTile = page.locator('[data-peek-wall-content] [data-peek-camera]').first();
		await expect(toolbarControls).toBeVisible();
		await expect(firstTile).toBeVisible();
		const targetSelect = toolbarControls.getByRole('combobox', {
			name: 'Broadcast talkback target'
		});
		await expect(targetSelect).toContainText('Cameras group');
		await expect(targetSelect.locator('option[value="cameras"]')).toHaveText('Cameras group');

		await expect
			.poll(() =>
				page.evaluate(() => {
					const controlsRect = document
						.querySelector('[data-peek-talkback-controls]')!
						.getBoundingClientRect();
					const tileRect = document
						.querySelector('[data-peek-wall-content] [data-peek-camera]')!
						.getBoundingClientRect();
					const overlap =
						controlsRect.left < tileRect.right &&
						controlsRect.right > tileRect.left &&
						controlsRect.top < tileRect.bottom &&
						controlsRect.bottom > tileRect.top;
					return {
						overlap,
						withinViewport:
							controlsRect.left >= 0 &&
							controlsRect.right <= window.innerWidth &&
							document.documentElement.scrollWidth <= window.innerWidth
					};
				})
			)
			.toEqual({ overlap: false, withinViewport: true });
	}
});

test('keeps Viewer open on first Escape when diagnostics popover is open and supports mute/fullscreen toggles', async ({
	page
}) => {
	await page.setViewportSize({ width: 1280, height: 800 });
	await mockControlPeer(page, {
		cameras: mixedCameras.map((camera) => ({
			...camera,
			capabilities: { ...camera.capabilities!, audio: true }
		})),
		health: mixedHealth
	});

	await page.goto('/viewer?camera=front-door');
	const focus = page.getByRole('region', { name: 'Front Door focus' });
	await expect(focus).toBeVisible();

	const muteButton = focus.getByRole('button', { name: 'Mute camera audio' });
	const fullscreenButton = focus.getByRole('button', { name: 'Enter fullscreen' });
	await expect(muteButton).toBeVisible();
	await expect(fullscreenButton).toBeVisible();
	await muteButton.click();
	await expect(focus.getByRole('button', { name: 'Unmute camera audio' })).toBeVisible();

	await focus.getByRole('button', { name: 'Front Door camera information' }).click();
	const diagnostics = page.locator('[data-web-rtc-diagnostics]');
	await expect(diagnostics).toBeVisible();

	await page.keyboard.press('Escape');
	await expect(diagnostics).toBeHidden();
	await expect(focus).toBeVisible();

	await page.keyboard.press('Escape');
	await expect(page).toHaveURL(/\/$/);
});

test('renders camera name and Standby on un-captured capacity-queued filmstrip thumbnails', async ({
	page
}) => {
	const subCameras = mixedCameras.slice(0, 3).map((camera) => ({
		...camera,
		profiles: [
			{
				name: 'Sub',
				stream: 'sub' as const,
				encoding: 'h264',
				resolution: '640x360',
				framerate: 15
			}
		]
	}));
	await mockWall(page, { cameras: subCameras });

	await page.goto('/');
	await page.getByRole('button', { name: 'Wall display settings' }).click();
	await page.getByRole('spinbutton', { name: 'Stream limit' }).fill('1');
	await page.keyboard.press('Tab');
	await page.keyboard.press('Escape');
	await page.getByRole('button', { name: `Focus ${subCameras[0].name} live view` }).click();
	const focus = page.getByRole('region', { name: 'Front Door focus' });
	const queuedOption = focus.locator(`[data-focus-camera-option="${subCameras[2].id}"]`);
	await expect(queuedOption).toBeVisible();
	await expect(queuedOption.locator(`[data-camera-id="${subCameras[2].id}"]`)).toHaveAttribute(
		'data-status',
		'queued'
	);
	await expect(queuedOption).toContainText(subCameras[2].name!);
	await expect(queuedOption).toContainText('Standby');
	await expect(queuedOption).not.toContainText('Queued');
	await expect(queuedOption).not.toContainText('RESTORING');
});
