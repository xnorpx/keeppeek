import { expect, test } from '@playwright/test';
import type { CameraHealth, CameraListItem, CameraSettings } from '../src/lib/types';
import { mockControlPeer } from './fixtures/control-peer';

function fixtureCamera(id: string, ip: string, name: string): CameraListItem {
	return {
		id,
		ip,
		name,
		manufacturer: 'Test Camera',
		model: 'RTSP Test Camera',
		firmware_version: 'test-camera',
		serial_number: id.toUpperCase(),
		hardware_id: 'rtsp-test',
		hostname: id,
		mac_address: '02:00:00:00:00:41',
		is_reolink: false,
		backend: 'retina',
		transport: 'tcp',
		web_url: `http://${ip}`,
		ports: { http: 80, https: null, rtsp: 554, onvif: 8000 },
		capabilities: {
			ptz: false,
			audio: true,
			events: true,
			recording: true,
			analytics: false,
			imaging: false,
			two_way_audio: false
		},
		profiles: [
			{
				name: 'main',
				stream: 'main',
				encoding: 'h264',
				resolution: '1920x1080',
				framerate: 25,
				bitrate_kbps: 4_000,
				gop: 25,
				h264_profile: 'high',
				audio: { encoding: 'aac', sample_rate: 16_000, bitrate_kbps: 64 }
			},
			{
				name: 'sub',
				stream: 'sub',
				encoding: 'h264',
				resolution: '640x360',
				framerate: 15,
				bitrate_kbps: 600,
				gop: 15,
				h264_profile: 'baseline',
				audio: null
			}
		]
	};
}

function fixtureSettings(camera: CameraListItem, revision: string): CameraSettings {
	return {
		id: camera.id,
		ip: camera.ip,
		display_name: camera.name,
		manufacturer_override: null,
		username_configured: true,
		password_configured: true,
		onvif_port: camera.ports?.onvif ?? null,
		http_port: camera.ports?.http ?? null,
		main_rtsp_url: `rtsp://${camera.ip}:554/main`,
		sub_rtsp_url: `rtsp://${camera.ip}:554/sub`,
		uid_configured: false,
		backend: 'retina',
		transport: 'tcp',
		record_generic_motion_events: false,
		recording_mode: 'event-boost',
		event_recording_duration_secs: 60,
		health: 'healthy',
		model: camera.model,
		configuration_revision: revision
	};
}

function fixtureHealth(camera: CameraListItem): CameraHealth {
	return {
		id: camera.id,
		ip: camera.ip,
		name: camera.name ?? camera.id,
		manufacturer: camera.manufacturer,
		model: camera.model,
		firmware_version: camera.firmware_version,
		backend: 'retina',
		transport: 'tcp',
		state: 'healthy',
		lifecycle: 'connected',
		last_error: null,
		configured_profiles: camera.profiles,
		streams: []
	};
}

test('confirms removal from /camera with Cancel focus restore, 409/503 recovery, and /cameras navigation', async ({
	page
}, testInfo) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const frontDoor = fixtureCamera('front-door', '192.0.2.41', 'Front Door');
	const courtyard = fixtureCamera('courtyard', '192.0.2.42', 'Courtyard');
	const browserErrors: string[] = [];
	page.on('console', (message) => {
		if (message.type() === 'error') browserErrors.push(message.text());
	});
	page.on('pageerror', (error) => browserErrors.push(error.message));

	const controls = await mockControlPeer(page, {
		cameras: [frontDoor, courtyard],
		health: { cameras: [fixtureHealth(frontDoor), fixtureHealth(courtyard)] },
		cameraSettings: [fixtureSettings(frontDoor, 'rev-1'), fixtureSettings(courtyard, 'rev-1')],
		cameraConfigurationRevision: 'rev-1',
		cameraRemoveConflictRevision: 'rev-2',
		cameraRemoveErrors: [
			'camera stop could not be confirmed; retry removal after its workers retire'
		]
	});

	await page.goto('/camera?camera=front-door');
	const trigger = page.locator('[data-remove-camera-trigger]');
	await expect(trigger).toBeVisible();
	await trigger.click();

	const dialog = page.locator('[data-remove-camera-dialog]');
	await expect(dialog).toBeVisible();
	await expect(dialog.getByRole('heading', { name: 'Remove Front Door?' })).toBeVisible();
	await expect(dialog.getByText('192.0.2.41', { exact: true })).toBeVisible();
	await expect(
		dialog.getByText(
			'Active streaming, ingest, and recording for this camera will stop immediately.'
		)
	).toBeVisible();
	await expect(dialog.getByText(/camera_ingest\.sources/)).toBeVisible();
	await expect(dialog.getByText(/config\.toml/)).toBeVisible();
	await expect(
		dialog.getByText('Existing recordings and event history on disk will not be deleted.')
	).toBeVisible();
	await expect(dialog.getByRole('button', { name: 'Cancel' })).toBeFocused();
	await dialog.screenshot({ path: testInfo.outputPath('remove-camera-dialog.png') });

	await dialog.getByRole('button', { name: 'Close remove camera confirmation' }).click();
	await expect(dialog).toHaveCount(0);
	expect(controls.removedCameras).toEqual([]);
	await expect(trigger).toBeFocused();

	await trigger.click();
	await expect(dialog).toBeVisible();
	await dialog.getByRole('button', { name: 'Cancel' }).click();
	await expect(dialog).toHaveCount(0);
	expect(controls.removedCameras).toEqual([]);
	await expect(trigger).toBeFocused();

	await trigger.click();
	await expect(dialog).toBeVisible();
	await dialog.getByRole('button', { name: 'Remove camera', exact: true }).click();

	await expect(dialog.getByRole('alert')).toContainText(
		'camera configuration changed before removal; reload current values before retrying'
	);
	await expect(dialog.getByRole('button', { name: 'Retry removal' })).toBeVisible();

	await dialog.getByRole('button', { name: 'Retry removal' }).click();
	await expect(dialog.getByRole('alert')).toHaveText(
		'camera stop could not be confirmed; retry removal after its workers retire'
	);

	await dialog.getByRole('button', { name: 'Retry removal' }).click();
	await expect(page).toHaveURL(/\/cameras$/);
	await expect(page.getByText('1 OF 1 SOURCES', { exact: true })).toBeVisible();
	await expect(page.locator('[data-fleet-row="front-door"]')).toHaveCount(0);
	await expect(page.locator('[data-fleet-row="courtyard"]')).toBeVisible();

	expect(controls.removedCameras).toEqual([
		{ ip: '192.0.2.41', expectedConfigurationRevision: 'rev-1' },
		{ ip: '192.0.2.41', expectedConfigurationRevision: 'rev-2' },
		{ ip: '192.0.2.41', expectedConfigurationRevision: 'rev-2' }
	]);
	expect(browserErrors).toEqual([]);
});

test('removes a camera row immediately on /cameras and supports mobile /camera settings mode', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 840 });
	const frontDoor = fixtureCamera('front-door', '192.0.2.41', 'Front Door');
	const courtyard = fixtureCamera('courtyard', '192.0.2.42', 'Courtyard');

	const controls = await mockControlPeer(page, {
		cameras: [frontDoor, courtyard],
		health: { cameras: [fixtureHealth(frontDoor), fixtureHealth(courtyard)] },
		cameraSettings: [fixtureSettings(frontDoor, 'rev-1'), fixtureSettings(courtyard, 'rev-1')],
		cameraConfigurationRevision: 'rev-1'
	});

	await page.goto('/cameras');
	await expect(page.getByText('2 OF 2 SOURCES', { exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Remove Front Door', exact: true }).click();

	const dialog = page.locator('[data-remove-camera-dialog]');
	await expect(dialog).toBeVisible();
	await expect(dialog.getByRole('heading', { name: 'Remove Front Door?' })).toBeVisible();
	await dialog.getByRole('button', { name: 'Remove camera', exact: true }).click();

	await expect(dialog).toHaveCount(0);
	await expect(page.getByText('1 OF 1 SOURCES', { exact: true })).toBeVisible();
	await expect(page.locator('[data-fleet-row="front-door"]')).toHaveCount(0);
	await expect(page.locator('[data-fleet-row="courtyard"]')).toBeVisible();
	expect(controls.removedCameras).toEqual([
		{ ip: '192.0.2.41', expectedConfigurationRevision: 'rev-1' }
	]);

	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto('/cameras');
	const mobileRowRemove = page.getByRole('button', { name: 'Remove Courtyard', exact: true });
	await expect(mobileRowRemove).toBeVisible();
	const mobileRemoveBox = await mobileRowRemove.boundingBox();
	expect(mobileRemoveBox).not.toBeNull();
	expect(mobileRemoveBox!.width).toBeGreaterThanOrEqual(44);
	expect(mobileRemoveBox!.height).toBeGreaterThanOrEqual(44);

	await page.goto('/camera?camera=courtyard');
	await page.getByRole('button', { name: 'Settings', exact: true }).click();
	const mobileTrigger = page.locator('[data-remove-camera-trigger]');
	await expect(mobileTrigger).toBeVisible();
	await mobileTrigger.click();
	await expect(dialog).toBeVisible();
	await expect(dialog.getByRole('heading', { name: 'Remove Courtyard?' })).toBeVisible();
});

test('hides camera removal triggers across /cameras and /camera for non-administrators', async ({
	page
}) => {
	const frontDoor = fixtureCamera('front-door', '192.0.2.41', 'Front Door');
	await mockControlPeer(page, {
		accessRole: 'user',
		cameras: [frontDoor],
		health: { cameras: [fixtureHealth(frontDoor)] },
		cameraSettings: [fixtureSettings(frontDoor, 'rev-1')]
	});

	await page.goto('/cameras');
	await expect(page).toHaveURL(/\/$/);
	await expect(page.getByRole('heading', { name: 'Dashboard' })).toBeVisible();
	await expect(page.locator('[data-fleet-remove]')).toHaveCount(0);
	await expect(page.getByRole('button', { name: /^Remove / })).toHaveCount(0);

	await page.goto('/camera?camera=front-door');
	await expect(page.getByRole('heading', { name: 'Front Door' })).toBeVisible();
	await expect(page.locator('[data-remove-camera-trigger]')).toHaveCount(0);
	await expect(page.getByRole('button', { name: /^Remove / })).toHaveCount(0);
});
