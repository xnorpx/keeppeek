import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';
import { mixedCameras, mixedHealth, mockMixedHealth } from './fixtures/peek';

test('switches and persists one theme across Peek and Keep', async ({ page }) => {
	await mockMixedHealth(page);

	await page.goto('/');

	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect(page.locator('html')).toHaveClass(/dark/);
	const lightToggle = page.getByRole('button', { name: 'Switch to light theme' });
	await expect(lightToggle).toBeVisible();
	await lightToggle.click();

	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await expect(page.locator('html')).not.toHaveClass(/dark/);
	await expect(page.getByRole('button', { name: 'Switch to dark theme' })).toBeVisible();
	await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(239, 232, 218)');
	await expect(page.locator('[data-shell-rail]')).toHaveCSS(
		'background-color',
		'rgb(239, 232, 218)'
	);
	await expect(page.locator('[data-peek-camera="front-door"]')).toHaveCSS(
		'background-color',
		'rgb(10, 11, 12)'
	);
	await expect(page.locator('[data-peek-camera="back-yard"]')).toHaveCSS(
		'background-color',
		'rgb(248, 244, 236)'
	);
	await expect(
		page.locator('[data-peek-camera="back-yard"] [data-peek-camera-region="evidence"]')
	).toHaveCSS('color', 'rgb(28, 26, 22)');
	await expect(page.locator('[data-peek-camera="porch"]')).toHaveCSS(
		'border-color',
		'rgb(168, 115, 16)'
	);
	await expect
		.poll(() => page.evaluate(() => localStorage.getItem('keeppeek-theme')))
		.toBe('light');

	await page.getByRole('link', { name: 'Keep', exact: true }).click();
	await expect(page).toHaveTitle('Keep - KeepPeek');
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');

	await page.reload();
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await page.getByRole('button', { name: 'Switch to dark theme' }).click();
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect(page.locator('html')).toHaveClass(/dark/);
	await expect.poll(() => page.evaluate(() => localStorage.getItem('keeppeek-theme'))).toBe('dark');
});

test('applies persisted light roles before hydration without lightening video', async ({
	page
}) => {
	await page.addInitScript(() => localStorage.setItem('keeppeek-theme', 'light'));
	await mockMixedHealth(page);
	await page.goto('/', { waitUntil: 'domcontentloaded' });

	await expect(page.locator('html')).toHaveAttribute('data-theme-preference', 'light');
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await expect(page.locator('html')).not.toHaveClass(/dark/);
	await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(239, 232, 218)');
	await expect(page.locator('[data-peek-camera="front-door"]')).toHaveCSS(
		'background-color',
		'rgb(10, 11, 12)'
	);
	await expect(page.locator('[data-peek-camera="back-yard"]')).toHaveCSS(
		'background-color',
		'rgb(248, 244, 236)'
	);
});

test('selects Dark & White color scheme, preserves it across desktop toggle and reload, and keeps video dark and /share isolated', async ({
	page
}) => {
	await mockControlPeer(page, {
		cameras: mixedCameras,
		health: mixedHealth,
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: mixedCameras.length,
			storage: {
				medium_term_path: '/recordings/medium',
				long_term_path: '/recordings/long',
				recording_catalog_path: '/recordings/long/recordings.db',
				event_thumbnail_path: '/recordings/long/.event-thumbnails',
				event_thumbnail_max_mb: 1024,
				short_term_secs: 120,
				medium_term_secs: 1800,
				flush_interval_secs: 60,
				write_buffer_bytes: 8192,
				long_term_max_gb: 0,
				minimum_free_gb: 10,
				maximum_used_percent: null,
				warning_free_gb: 20,
				critical_free_gb: 10,
				cleanup_hysteresis_gb: 5
			},
			recording_estimate: {
				estimated_bitrate_bps: 8_576_000,
				bytes_per_day: 92_620_800_000,
				known_streams: 2,
				unknown_streams: 0,
				estimated_retention_days: 2
			}
		}
	});
	await page.goto('/settings#appearance');

	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'paper');

	const neutralRadio = page.getByRole('radio', { name: /Dark & White/i });
	await expect(neutralRadio).toBeVisible();
	await neutralRadio.click();

	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'neutral');
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(9, 9, 11)');

	await page.getByRole('button', { name: 'Switch to light theme' }).click();
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'neutral');
	await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(245, 246, 248)');

	await page.reload({ waitUntil: 'domcontentloaded' });
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'neutral');
	await expect(page.locator('body')).toHaveCSS('background-color', 'rgb(245, 246, 248)');

	await page.goto('/');
	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'neutral');
	await expect(page.locator('[data-peek-camera="front-door"]')).toHaveCSS(
		'background-color',
		'rgb(10, 11, 12)'
	);

	await page.goto('/share', { waitUntil: 'domcontentloaded' });
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect(page.locator('html')).toHaveAttribute('data-color-scheme', 'paper');
});
