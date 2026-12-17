import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';
import { mixedCameras, mixedHealth } from './fixtures/peek';
import { uiUpdateReloadGuardKey, uiVersionManifestPath } from '../src/lib/ui-version';

const cameras = mixedCameras.slice(0, 2).map((camera) => ({
	...camera,
	profiles: [
		{ name: 'Sub', stream: 'sub' as const, encoding: 'h264', resolution: '640x360', framerate: 15 }
	]
}));

test('reloads the live wall once when /_app/version.json advances and guards against loops', async ({
	page
}) => {
	let advertisedVersion: string | null = null;
	await page.route(`**${uiVersionManifestPath}`, async (route) => {
		if (advertisedVersion === null) {
			await route.continue();
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			headers: { 'Cache-Control': 'no-cache, no-store, must-revalidate' },
			body: JSON.stringify({ version: advertisedVersion })
		});
	});
	await mockControlPeer(page, { cameras, health: mixedHealth });
	await page.goto('/');
	await expect(page.locator('[data-peek-camera]')).toHaveCount(2);

	await page.evaluate(() => {
		(window as { __keeppeekBeforeReload?: boolean }).__keeppeekBeforeReload = true;
	});

	advertisedVersion = 'updated-build-999';
	await Promise.all([
		page.waitForEvent('load'),
		page.evaluate(() => {
			document.dispatchEvent(new Event('visibilitychange'));
		})
	]);

	await expect(page.locator('[data-peek-camera]')).toHaveCount(2);
	expect(
		await page.evaluate(
			() => (window as { __keeppeekBeforeReload?: boolean }).__keeppeekBeforeReload ?? null
		)
	).toBeNull();
	expect(
		await page.evaluate((key) => window.sessionStorage.getItem(key), uiUpdateReloadGuardKey)
	).toContain('->updated-build-999');

	// If a stale HTML shell persists after reloading once, stop looping and show the Reload banner.
	await page.evaluate(() => {
		document.dispatchEvent(new Event('visibilitychange'));
	});
	const banner = page.getByTestId('ui-update-banner');
	await expect(banner).toBeVisible();
	await expect(banner).toContainText('Hard-refresh this page');
	await expect(banner.getByRole('button', { name: 'Reload now' })).toBeVisible();
});

test('preserves active form input on update and shows the Reload now banner', async ({ page }) => {
	let advertisedVersion: string | null = null;
	await page.route(`**${uiVersionManifestPath}`, async (route) => {
		if (advertisedVersion === null) {
			await route.continue();
			return;
		}
		await route.fulfill({
			status: 200,
			contentType: 'application/json',
			headers: { 'Cache-Control': 'no-cache, no-store, must-revalidate' },
			body: JSON.stringify({ version: advertisedVersion })
		});
	});
	await mockControlPeer(page, { cameras, health: mixedHealth });
	await page.goto('/cameras');
	const search = page.getByRole('searchbox').first();
	await expect(search).toBeVisible();
	await search.click();
	await search.fill('unsaved filter draft');

	advertisedVersion = 'updated-build-editing-1000';
	await page.evaluate(() => {
		window.dispatchEvent(new Event('vite:preloadError', { cancelable: true }));
	});

	const banner = page.getByTestId('ui-update-banner');
	await expect(banner).toBeVisible();
	await expect(banner).toContainText('KeepPeek updated to a newer version');
	await expect(search).toHaveValue('unsaved filter draft');

	await Promise.all([
		page.waitForEvent('load'),
		banner.getByRole('button', { name: 'Reload now' }).click()
	]);
	await expect(page.getByRole('searchbox').first()).toBeVisible();
});
