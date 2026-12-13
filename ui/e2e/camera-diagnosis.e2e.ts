import { expect, test, type Page } from '@playwright/test';
import { mockControlPeer, type HealthFixture } from './fixtures/control-peer';
import { diagnosisHealth, diagnosisVisualHealth } from './fixtures/diagnosis';

const health: HealthFixture = diagnosisHealth;

async function mockDiagnosis(page: Page): Promise<string[]> {
	const writes: string[] = [];
	await mockControlPeer(page, { health });
	page.on('request', (request) => {
		const pathname = new URL(request.url()).pathname;
		if (request.method() !== 'GET' && pathname !== '/create' && pathname !== '/delete') {
			writes.push(`${request.method()} ${request.url()}`);
		}
	});
	return writes;
}

test('diagnoses a camera from server evidence without inventing outage history', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const writes = await mockDiagnosis(page);

	await page.goto('/system-health/camera/back-yard');

	await expect(page).toHaveTitle('Back Yard - KeepPeek');
	await expect(page.getByRole('link', { name: 'Health', exact: true })).toHaveAttribute(
		'aria-current',
		'page'
	);
	await expect(page.getByRole('heading', { name: 'Back Yard', exact: true })).toBeVisible();
	await expect(page.getByText('offline', { exact: true })).toBeVisible();
	await expect(page.getByText('192.0.2.83 · Reolink RLC-820A · main')).toBeVisible();

	const diagnosis = page.getByRole('region', {
		name: 'Camera transport is disconnected'
	});
	await expect(diagnosis).toContainText('Reason transport_disconnected');
	await expect(diagnosis).toContainText('TRANSPORT');
	await expect(diagnosis).toContainText('FRAMES');
	await expect(diagnosis).toContainText('DECODABLE');
	await expect(diagnosis).toContainText('RECORDING');
	await expect(diagnosis.getByText('MISSING', { exact: true })).toHaveCount(4);

	await expect(page.getByRole('button', { name: 'Retry now' })).toBeDisabled();
	await expect(page.getByRole('link', { name: 'Open camera page' })).toHaveAttribute(
		'href',
		'/camera?camera=back-yard'
	);
	await expect(page.getByRole('link', { name: 'Open 192.0.2.83' })).toHaveAttribute(
		'href',
		'http://192.0.2.83'
	);
	await expect(page.getByRole('button', { name: 'Test login' })).toBeEnabled();
	await expect(page.getByRole('link', { name: 'Review settings' })).toBeVisible();
	await expect(page.getByText('Test TCP', { exact: true })).toHaveCount(0);
	await expect(page.getByRole('link', { name: 'Open logs' })).toHaveAttribute(
		'href',
		'/settings/logs'
	);

	const summary = page.getByRole('complementary', { name: 'Diagnosis evidence summary' });
	await expect(summary.getByText('Drops', { exact: true }).locator('..')).toContainText(
		'Unavailable'
	);
	await expect(summary).toContainText('1 camera currently is healthy');
	await expect(summary).toContainText('1 camera other than this one is not healthy');
	await expect(summary).toContainText('Latest writer progress: Unavailable');
	await expect(page.getByText('2h 14m', { exact: true })).toHaveCount(0);
	await expect(page.getByText('27', { exact: true })).toHaveCount(0);
	await expect(page.locator('input[type="password"]')).toHaveCount(0);
	expect(writes).toEqual([]);
});

test('switches an advertised diagnosis transport through WebRTC control', async ({ page }) => {
	const controls = await mockControlPeer(page, {
		health: diagnosisVisualHealth,
		capabilityIds: ['keeppeek.runtime-config.v1'],
		cameraUpdateResult: {
			camera: {
				id: 'porch',
				ip: '192.168.1.59',
				display_name: 'Porch',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				health: 'degraded',
				model: null
			},
			restart_required: true
		}
	});
	await page.goto('/system-health/camera/porch');

	const action = page.getByRole('button', { name: 'Test TCP' });
	await expect(action).toBeEnabled();
	await action.click();

	await expect(page.getByRole('status')).toContainText(
		'Transport saved. Apply the pending restart'
	);
	await expect(
		page.getByRole('heading', { name: 'Review transport and ports', exact: true })
	).toBeVisible();
	expect(controls.cameraUpdates).toEqual([
		{
			ip: '192.168.1.59',
			update: {
				expected_configuration_revision: 'camera-configuration-revision-1',
				transport: 'tcp'
			}
		}
	]);
});

test('renders Board 26 mobile issue evidence without gap or retry history', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockDiagnosis(page);

	await page.goto('/system-health/camera/back-yard');

	const diagnosis = page.locator('[data-mobile-camera-diagnosis="issue"]');
	await expect(diagnosis).toBeVisible();
	await expect(diagnosis).toContainText('Camera transport is disconnected');
	await expect(diagnosis).toContainText('transport_disconnected');
	await expect(diagnosis).toContainText('Latest stream report');
	await expect(diagnosis).toContainText('Recording progress');
	await expect(diagnosis).toContainText('Unavailable');
	await expect(diagnosis).toContainText('Test the configured login');
	await expect(diagnosis.getByRole('button', { name: 'Test login' })).toBeEnabled();
	await expect(diagnosis).toContainText('Retry unavailable');
	await expect(diagnosis).not.toContainText('NO FOOTAGE SINCE');
	await expect(diagnosis).not.toContainText('18s');
	expect(
		await diagnosis.evaluate((element) =>
			Math.round(element.children[1].getBoundingClientRect().height)
		)
	).toBe(660);
	await expect(page.locator('[data-shell-mobile-nav]')).toHaveCount(0);
});

test('renders Board 26 current stream evidence and switches TCP through WebRTC', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const controls = await mockControlPeer(page, {
		health: diagnosisVisualHealth,
		capabilityIds: ['keeppeek.runtime-config.v1'],
		cameraUpdateResult: {
			camera: {
				id: 'porch',
				ip: '192.168.1.59',
				display_name: 'Porch',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				health: 'degraded',
				model: null
			},
			restart_required: true
		}
	});

	await page.goto('/system-health/camera/porch');

	const diagnosis = page.locator('[data-mobile-camera-diagnosis="stream"]');
	await expect(diagnosis).toContainText('184,000');
	await expect(diagnosis).toContainText('History unavailable');
	await expect(diagnosis).toContainText('NO CAUSAL CONFIDENCE');
	await expect(diagnosis).not.toContainText('LOSS 24H');
	await expect(diagnosis).not.toContainText('HIGH CONFIDENCE');
	const action = page.getByRole('button', { name: 'Test TCP transport' });
	await expect(action).toBeEnabled();
	await action.click();
	await expect(diagnosis).toContainText('Transport saved. Apply the pending restart');
	expect(controls.cameraUpdates).toEqual([
		{
			ip: '192.168.1.59',
			update: {
				expected_configuration_revision: 'camera-configuration-revision-1',
				transport: 'tcp'
			}
		}
	]);
	await expect(page.locator('[data-shell-mobile-nav]')).toHaveCount(0);
});

test('fits desktop camera diagnosis evidence within 1280x720 without right clipping', async ({
	page
}) => {
	await page.setViewportSize({ width: 1280, height: 720 });
	await mockDiagnosis(page);

	await page.goto('/system-health/camera/back-yard');

	const summary = page.getByRole('complementary', { name: 'Diagnosis evidence summary' });
	await expect(summary).toBeVisible();
	const summaryBox = await summary.boundingBox();
	expect(summaryBox).not.toBeNull();
	expect(summaryBox!.x + summaryBox!.width).toBeLessThanOrEqual(1280);
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
		true
	);
});

test('renders healthy camera mobile view without offline troubleshooting copy', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockControlPeer(page, {
		health: {
			...health,
			status: 'healthy',
			cameras: [
				{
					id: 'front-gate',
					ip: '192.0.2.10',
					name: 'Front Gate',
					manufacturer: 'Reolink',
					model: 'RLC-810A',
					transport: 'tcp',
					state: 'healthy',
					reason: 'healthy',
					detail: 'All required streams are reporting normally',
					lifecycle: 'running',
					configured_profiles: [{ stream: 'main' }],
					dimensions: {
						configured: true,
						transport_connected: true,
						frames_fresh: true,
						decodable: true,
						recording_requested: true,
						recording_progressing: true,
						fresh_video_streams: 1,
						decodable_video_streams: 1,
						recording_progress_age_ms: 400
					},
					streams: []
				}
			],
			issues: []
		}
	});

	await page.goto('/system-health/camera/front-gate');

	const diagnosis = page.locator('[data-mobile-camera-diagnosis="healthy"]');
	await expect(diagnosis).toBeVisible();
	await expect(diagnosis).toContainText('All required streams are reporting normally');
	await expect(diagnosis).toContainText('All other cameras are healthy');
	await expect(diagnosis).not.toContainText('Open the camera on the LAN');
	await expect(diagnosis).not.toContainText('0 cameras other than this one');
	await expect(diagnosis.getByRole('link', { name: 'Open camera page' })).toHaveAttribute(
		'href',
		'/camera?camera=front-gate'
	);
});

test('runs saved-credential login probe in desktop and mobile diagnosis for administrators', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const controls = await mockControlPeer(page, {
		health,
		capabilityIds: ['keeppeek.runtime-config.v1'],
		loginProbeResult: {
			source_id: 'back-yard',
			ok: false,
			method: 'onvif',
			failure_kind: 'auth_failed',
			summary: 'Saved credentials were rejected by the ONVIF service.',
			elapsed_ms: 31
		}
	});

	await page.goto('/system-health/camera/back-yard');
	const desktopDiagnosis = page.locator('[data-camera-diagnosis-body]');
	const desktopButton = desktopDiagnosis.getByRole('button', { name: 'Test login' });
	await expect(desktopButton).toBeEnabled();
	await desktopButton.click();
	await expect(desktopDiagnosis.locator('[data-login-probe-result="failed"]')).toContainText(
		'auth_failed'
	);
	await expect(desktopDiagnosis.locator('[data-login-probe-result="failed"]')).toContainText(
		'Saved credentials were rejected by the ONVIF service.'
	);
	expect(controls.loginProbes).toEqual(['back-yard']);

	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto('/system-health/camera/back-yard');
	const mobileDiagnosis = page.locator('[data-mobile-camera-diagnosis="issue"]');
	const mobileButton = mobileDiagnosis.getByRole('button', { name: 'Test login' });
	await expect(mobileButton).toBeEnabled();
	await mobileButton.click();
	await expect(mobileDiagnosis.locator('[data-login-probe-result="failed"]')).toContainText(
		'Saved credentials were rejected by the ONVIF service.'
	);
});
