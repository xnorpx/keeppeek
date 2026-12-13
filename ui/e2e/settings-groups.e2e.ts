import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';

const config = {
	host: '0.0.0.0',
	port: 3000,
	camera_count: 2,
	storage: {
		medium_term_path: '/recordings',
		long_term_path: '/recordings',
		recording_catalog_path: '/recordings/recordings.db',
		event_thumbnail_path: '/recordings/.event-thumbnails',
		event_thumbnail_max_mb: 1024,
		short_term_secs: 120,
		medium_term_secs: 1800,
		flush_interval_secs: 60,
		write_buffer_bytes: 1_048_576,
		long_term_max_gb: 2048
	},
	recording_estimate: {
		estimated_bitrate_bps: 8_000_000,
		bytes_per_day: 86_400_000_000,
		known_streams: 2,
		unknown_streams: 0,
		estimated_retention_days: 25.4
	}
};

test('prunes the unimplemented Groups stub from live Settings', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const writes: string[] = [];
	page.on('request', (request) => {
		const pathname = new URL(request.url()).pathname;
		if (request.method() !== 'GET' && pathname !== '/create' && pathname !== '/delete') {
			writes.push(`${request.method()} ${request.url()}`);
		}
	});
	await mockControlPeer(page, {
		runtimeConfiguration: config,
		health: {
			system: { disks: [] },
			storage: { long_term_max_bytes: 2_199_023_255_552, catalog: null }
		}
	});

	await page.goto('/settings#groups');

	await expect(page.getByRole('region', { name: 'Storage & retention' })).toBeVisible();
	await expect(page.locator('#groups')).toHaveCount(0);
	await expect(page.getByRole('region', { name: 'Groups & two-way audio' })).toHaveCount(0);
	await expect(page.getByText('Group directory unavailable')).toHaveCount(0);
	await expect(page.getByText('GENERATED TYPES · NO RUNTIME HANDLER')).toHaveCount(0);
	await expect(
		page.getByRole('navigation', { name: 'Settings sections' }).getByRole('link', {
			name: 'Groups',
			exact: true
		})
	).toHaveCount(0);
	expect(writes).toEqual([]);
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('excludes Groups from live mobile Settings index and focused routes', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockControlPeer(page, {
		runtimeConfiguration: config,
		health: {
			system: { disks: [] },
			storage: { long_term_max_bytes: 2_199_023_255_552, catalog: null }
		}
	});

	await page.goto('/settings#groups');

	await expect(page.locator('[data-mobile-settings-index]')).toBeVisible();
	await expect(page.locator('[data-mobile-settings-focus]')).toHaveCount(0);
	await expect(
		page.getByRole('navigation', { name: 'Settings sections' }).getByRole('link', {
			name: /Groups/
		})
	).toHaveCount(0);
});
