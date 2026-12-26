import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';

const jpeg = Buffer.from(
	'/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAUDBAQEAwUEBAQFBQUGBwwIBwcHBw8LCwkMEQ8SEhEPERETFhwXExQaFRERGCEYGh0dHx8fExciJCIeJBweHx7/2wBDAQUFBQcGBw4ICA4eFBEUHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh4eHh7/wAARCAABAAEDASIAAhEBAxEB/8QAHwAAAQUBAQEBAQEAAAAAAAAAAAECAwQFBgcICQoL/8QAtRAAAgEDAwIEAwUFBAQAAAF9AQIDAAQRBRIhMUEGE1FhByJxFDKBkaEII0KxwRVS0fAkM2JyggkKFhcYGRolJicoKSo0NTY3ODk6Q0RFRkdISUpTVFVWV1hZWmNkZWZnaGlqc3R1dnd4eXqDhIWGh4iJipKTlJWWl5iZmqKjpKWmp6ipqrKztLW2t7i5usLDxMXGx8jJytLT1NXW19jZ2uHi4+Tl5ufo6erx8vP09fb3+Pn6/8QAHwEAAwEBAQEBAQEBAQAAAAAAAAECAwQFBgcICQoL/8QAtREAAgECBAQDBAcFBAQAAQJ3AAECAxEEBSExBhJBUQdhcRMiMoEIFEKRobHBCSMzUvAVYnLRChYkNOEl8RcYGRomJygpKjU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3eHl6goOEhYaHiImKkpOUlZaXmJmaoqOkpaanqKmqsrO0tba3uLm6wsPExcbHyMnK0tPU1dbX2Nna4uPk5ebn6Onq8vP09fb3+Pn6/9oADAMBAAIRAxEAPwAooooA/9k=',
	'base64'
);

test('renders camera motion thumbnails in the recording timeline', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const cameras = [
		{
			id: 'camera-1',
			ip: '192.0.2.1',
			name: 'Front Door',
			manufacturer: 'Reolink',
			model: 'RLC-820A',
			firmware_version: null,
			is_reolink: true,
			profiles: []
		}
	];
	await page.addInitScript(() => {
		Object.defineProperty(HTMLMediaElement.prototype, 'play', {
			configurable: true,
			value() {
				this.dataset.playRequested = 'true';
				return Promise.resolve();
			}
		});
	});
	await mockControlPeer(page, {
		cameras,
		storedRanges: [
			{
				sourceId: 'camera-1',
				streamId: 'main',
				startMs: Date.UTC(2026, 7, 10),
				endMs: Date.UTC(2026, 7, 10, 0, 10)
			}
		],
		storedEvents: [
			{
				sourceId: 'camera-1',
				thumbnail: jpeg,
				event: {
					id: 'event-1',
					source: 'camera',
					kind: 'motion',
					start_time_ms: Date.UTC(2026, 7, 10, 0, 5),
					end_time_ms: Date.UTC(2026, 7, 10, 0, 5, 15),
					confidence: null,
					bbox: null,
					zone: null,
					thumbnail_url: null
				}
			}
		]
	});
	await page.goto('/keep?camera=camera-1&stream=main&date=2026-08-10');

	const event = page.getByRole('button', { name: 'Motion event at 00:05' });
	await expect(event).toBeVisible();
	await expect(event.locator('img')).toHaveAttribute('loading', 'lazy');
	await expect(event.locator('img')).toHaveAttribute('decoding', 'async');
	const cameraName = page.locator('[data-camera-name]');
	await expect(cameraName).toHaveText('Front Door');
	const [cameraNameBounds, playerBounds] = await Promise.all([
		cameraName.boundingBox(),
		cameraName.locator('..').boundingBox()
	]);
	expect(cameraNameBounds).not.toBeNull();
	expect(playerBounds).not.toBeNull();
	expect(
		playerBounds!.x + playerBounds!.width - cameraNameBounds!.x - cameraNameBounds!.width
	).toBe(12);
	await event.click();
	await expect(page.locator('video')).toHaveAttribute('data-play-requested', 'true');
	expect(await page.evaluate(() => document.documentElement.scrollWidth - innerWidth)).toBe(0);
});
