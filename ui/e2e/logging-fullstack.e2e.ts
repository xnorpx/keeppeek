import { expect, test } from '@playwright/test';

const skipsRealWebRtcOnWindowsCi = process.platform === 'win32' && Boolean(process.env.CI);

test('streams a real tracing event through the server into headless Chromium', async ({ page }) => {
	test.skip(
		skipsRealWebRtcOnWindowsCi,
		'Windows CI does not establish the real WebRTC control channel used by this full-stack test.'
	);
	await page.goto('/settings/logs');

	await expect(page.getByRole('heading', { name: 'Logs' })).toBeVisible();
	await expect(page.getByText('connected', { exact: true })).toBeVisible();
	// Shared Playwright shards can emit more than the 1,000-entry replay tail before this test runs.
	await expect(page.getByText(/^[1-9]\d* shown$/)).toBeVisible();

	const filter = 'info,keeppeek=debug,logging_fullstack=trace';
	await page.getByLabel('Server capture filter').fill(filter);
	await page.getByRole('button', { name: 'Save filter' }).click();

	await expect(page.getByText(`Active: ${filter}`)).toBeVisible();
	await expect(page.getByText('reloaded log filter', { exact: true }).last()).toBeVisible();
	await expect(page.getByText('keeppeek::logging', { exact: true }).last()).toBeVisible();
});
