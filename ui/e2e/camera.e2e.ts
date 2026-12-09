import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';
import type {
	CameraCatalogCamera,
	CameraHealth,
	CameraListItem,
	CameraSettings
} from '../src/lib/types';

const CCTV_DATABASE_CAMERA_URL = 'https://www.cctv-database.com/camera/annke-fcd800-i91et/';

function catalogReference(camera: CameraListItem): CameraCatalogCamera {
	return {
		id: 'test-camera-rtsp',
		brand: camera.manufacturer ?? 'Test Camera',
		model: camera.model ?? 'RTSP Test Camera',
		aliases: [],
		camera_type: 'camera',
		resolution_label: null,
		megapixels: null,
		sensor: null,
		field_of_view: null,
		night_vision: null,
		ip_rating: null,
		ik_rating: null,
		two_way_audio: null,
		release_year: null,
		community_notes_count: 0,
		protocols: ['onvif', 'rtsp'],
		codecs: ['h264'],
		streams: [],
		sources: [CCTV_DATABASE_CAMERA_URL],
		stream_hints: null
	};
}

function streamHealth(id: string, backend: string, transport: string): CameraHealth {
	return {
		id,
		ip: id === 'fake-retina' ? '192.0.2.41' : '192.0.2.42',
		name: id === 'fake-retina' ? 'Fake Retina' : 'Fake Reo-Proto',
		manufacturer: id === 'fake-retina' ? 'Test Camera' : 'Reolink',
		model: id === 'fake-retina' ? 'RTSP Test Camera' : 'RLC-Test',
		firmware_version: 'test-camera',
		backend,
		transport,
		state: 'healthy',
		lifecycle: 'connected',
		last_error: null,
		configured_profiles: [],
		streams: [
			{
				type: 'video_main',
				codec: id === 'fake-retina' ? 'h264' : 'h265',
				resolution: id === 'fake-retina' ? '1920x1080' : '3840x2160',
				fps: 25,
				expected_fps: 25,
				kf_fps: 1,
				kbps: 4_000,
				max_frame_kb: 512,
				frames: 12_500,
				bytes: 2_000_000_000,
				keyframes: 500,
				gap_avg_ms: 40,
				jitter_p99_ms: 6,
				drops: 0,
				errors: 0,
				reconnects: 2,
				updated_at_ms: Date.now(),
				report_age_ms: 120
			},
			{
				type: 'audio',
				codec: 'aac',
				fps: 15.6,
				kbps: 64,
				max_frame_kb: 0.4,
				frames: 156,
				bytes: 64_000,
				updated_at_ms: Date.now(),
				report_age_ms: 120
			}
		]
	};
}

function mobilePtzCamera(): { camera: CameraListItem; health: CameraHealth } {
	const health = streamHealth('fake-reo-proto', 'reo-proto', 'tcp');
	return {
		health,
		camera: {
			id: 'fake-reo-proto',
			ip: health.ip,
			name: 'Front Door',
			manufacturer: 'Reolink',
			model: 'RLC-Test',
			firmware_version: 'test-camera',
			serial_number: 'REO-0001',
			hardware_id: 'reo-test',
			hostname: 'front-door',
			mac_address: '02:00:00:00:00:42',
			is_reolink: true,
			backend: 'reo-proto',
			transport: 'tcp',
			web_url: 'http://192.0.2.42',
			ports: { http: 80, https: null, rtsp: 554, onvif: 8000 },
			capabilities: {
				ptz: true,
				audio: true,
				events: true,
				recording: true,
				analytics: true,
				imaging: true,
				two_way_audio: true
			},
			profiles: [
				{
					name: 'mainStream',
					stream: 'main',
					encoding: 'h265',
					resolution: '3840x2160',
					framerate: 15,
					bitrate_kbps: 18_400,
					gop: 30,
					h264_profile: null,
					audio: { encoding: 'aac', sample_rate: 16_000, bitrate_kbps: 64 }
				},
				{
					name: 'subStream',
					stream: 'sub',
					encoding: 'h264',
					resolution: '640x360',
					framerate: 15,
					bitrate_kbps: 600,
					gop: 30,
					h264_profile: 'baseline',
					audio: null
				}
			]
		}
	};
}

function configuredCamera(camera: CameraListItem): CameraSettings {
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
		uid_configured: true,
		backend: camera.backend === 'retina' ? 'retina' : 'reo-proto',
		transport: camera.transport === 'udp' ? 'udp' : 'tcp',
		record_generic_motion_events: false,
		recording_mode: 'event-boost',
		event_recording_duration_secs: 60,
		health: 'healthy',
		model: camera.model
	};
}

test('shows fake Retina UDP configuration and live stream observations', async ({ page }) => {
	const health = streamHealth('fake-retina', 'retina', 'udp');
	const camera: CameraListItem = {
		id: 'fake-retina',
		ip: health.ip,
		name: health.name,
		manufacturer: health.manufacturer,
		model: health.model,
		firmware_version: health.firmware_version,
		serial_number: 'RETINA-0001',
		hardware_id: 'rtsp-test',
		hostname: 'fake-retina',
		mac_address: '02:00:00:00:00:41',
		is_reolink: false,
		backend: 'retina',
		transport: 'udp',
		web_url: 'http://192.0.2.41',
		ports: { http: 80, https: null, rtsp: 554, onvif: 8000 },
		capabilities: {
			ptz: false,
			audio: true,
			events: false,
			recording: false,
			analytics: false,
			imaging: false,
			two_way_audio: false
		},
		profiles: [
			{
				name: 'Main',
				stream: 'main',
				encoding: 'h264',
				resolution: '1920x1080',
				framerate: 25,
				bitrate_kbps: 4096,
				gop: 25,
				h264_profile: 'baseline',
				audio: { encoding: 'aac', sample_rate: 48_000, bitrate_kbps: 128 }
			}
		]
	};
	await mockControlPeer(page, {
		cameras: [camera],
		health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
		cameraCatalogSearchResults: [catalogReference(camera)],
		motionDetection: { supported: false, controllable: false, enabled: null, error: null }
	});
	await page.goto('/camera?camera=fake-retina');

	await expect(page.getByRole('heading', { name: 'Fake Retina' })).toBeVisible();
	await expect(page.getByText('retina', { exact: true })).toBeVisible();
	await expect(page.getByText('udp', { exact: true })).toBeVisible();
	await expect(page.getByText('Known service ports', { exact: true })).toBeVisible();
	await expect(page.getByText('HTTP 80 · RTSP 554 · ONVIF 8000', { exact: true })).toBeVisible();
	await expect(page.getByText('Main video', { exact: true })).toBeVisible();
	await expect(page.getByText('1920x1080', { exact: true })).toBeVisible();
	await expect(page.getByText('Profile baseline', { exact: true })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'PTZ', exact: true })).toHaveCount(0);
	await expect(page.getByText('512 kB', { exact: true })).toBeVisible();
	await expect(page.getByText('2', { exact: true })).toBeVisible();
	const audioRow = page.getByRole('row', { name: /Audio aac.*15\.6.*400 B.*N\/A/ });
	await expect(audioRow).toBeVisible();
	await expect(
		page.getByText('The camera UI link works only from a device on the same network as the camera.')
	).toBeVisible();
	await expect(page.getByRole('link', { name: 'Open camera UI' })).toHaveAttribute(
		'href',
		'http://192.0.2.41'
	);
	await expect(
		page.getByRole('link', { name: 'Open Test Camera RTSP Test Camera on CCTV Database' })
	).toHaveAttribute('href', CCTV_DATABASE_CAMERA_URL);

	await page.setViewportSize({ width: 390, height: 844 });
	await expect(
		page.getByRole('link', { name: 'Open Test Camera RTSP Test Camera on CCTV Database' })
	).toHaveAttribute('href', CCTV_DATABASE_CAMERA_URL);
});

test('saves and restores a camera manufacturer override', async ({ page }) => {
	const health = { ...streamHealth('fake-retina', 'retina', 'tcp'), manufacturer: 'ONVIF' };
	const camera = (): CameraListItem => ({
		id: 'fake-retina',
		ip: health.ip,
		name: health.name,
		manufacturer: 'ONVIF',
		model: health.model,
		firmware_version: health.firmware_version,
		serial_number: 'RETINA-0001',
		hardware_id: 'rtsp-test',
		hostname: 'fake-retina',
		mac_address: '02:00:00:00:00:41',
		is_reolink: false,
		backend: 'retina',
		transport: 'tcp',
		web_url: 'http://192.0.2.41',
		ports: { http: 80, https: null, rtsp: 554, onvif: 8000 },
		capabilities: {
			ptz: false,
			audio: true,
			events: false,
			recording: false,
			analytics: false,
			imaging: false,
			two_way_audio: false
		},
		profiles: []
	});
	const controls = await mockControlPeer(page, {
		cameras: [camera()],
		health: { cameras: [health] },
		motionDetection: { supported: false, controllable: false, enabled: null, error: null }
	});
	await page.goto('/camera?camera=fake-retina');
	await page.getByRole('button', { name: 'Edit manufacturer' }).click();
	await page.getByRole('textbox', { name: 'Manufacturer' }).fill('Hikvision');
	await page.getByRole('button', { name: 'Save manufacturer' }).click();
	await expect(page.getByText('Hikvision', { exact: true })).toBeVisible();

	await page.getByRole('button', { name: 'Use camera-reported manufacturer' }).click();
	await expect(page.getByText('ONVIF', { exact: true })).toBeVisible();
	await expect(controls.manufacturer).toEqual([
		{ sourceId: 'fake-retina', manufacturer: 'Hikvision' },
		{ sourceId: 'fake-retina', manufacturer: null }
	]);
});

test('edits this camera configuration without replacing untouched credentials', async ({
	page
}) => {
	const { camera, health } = mobilePtzCamera();
	const settings = configuredCamera(camera);
	const updatedSettings = {
		...settings,
		display_name: 'Front entrance',
		transport: 'udp' as const,
		recording_mode: 'main' as const
	};
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
		cameraSettings: [settings],
		cameraUpdateResult: { camera: updatedSettings, restart_required: true },
		motionDetection: { supported: true, controllable: true, enabled: true, error: null }
	});
	await page.goto(`/camera?camera=${camera.id}`);

	await page.getByRole('button', { name: 'Edit settings' }).click();
	const editor = page.locator('[data-camera-configuration-editor]');
	await expect(editor.getByRole('heading', { name: 'Edit camera settings' })).toBeVisible();
	await expect(editor.getByLabel('Username')).toHaveAttribute(
		'placeholder',
		'Configured · enter to replace'
	);
	await editor.getByLabel('Display name').fill('Front entrance');
	await editor.getByLabel('Transport').selectOption('udp');
	await editor.getByLabel('Recording mode').selectOption('main');
	await editor.getByRole('button', { name: 'Save camera settings' }).click();

	await expect(page.getByText('Camera settings saved. Restart KeepPeek')).toBeVisible();
	await expect(editor).toHaveCount(0);
	await expect.poll(() => controls.cameraUpdates).toHaveLength(1);
	const submitted = controls.cameraUpdates[0];
	expect(submitted?.ip).toBe(camera.ip);
	expect(submitted?.update).toMatchObject({
		display_name: 'Front entrance',
		transport: 'udp',
		recording_mode: 'main',
		record_generic_motion_events: false
	});
	expect(submitted?.update).not.toHaveProperty('username');
	expect(submitted?.update).not.toHaveProperty('password');
});

test('preserves the camera draft and reloads current values after a revision conflict', async ({
	page
}) => {
	const { camera, health } = mobilePtzCamera();
	const settings = configuredCamera(camera);
	const currentSettings = { ...settings, display_name: 'Server name' };
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
		cameraSettingsSequence: [[settings], [currentSettings]],
		cameraConfigurationRevision: 'camera-revision-1',
		cameraUpdateConflictRevision: 'camera-revision-2',
		motionDetection: { supported: true, controllable: true, enabled: true, error: null }
	});
	await page.goto(`/camera?camera=${camera.id}`);

	await page.getByRole('button', { name: 'Edit settings' }).click();
	const editor = page.locator('[data-camera-configuration-editor]');
	await editor.getByLabel('Display name').fill('Unsaved local name');
	await editor.getByRole('button', { name: 'Save camera settings' }).click();

	await expect(editor.getByRole('alert')).toContainText(
		'camera configuration changed after this editor was opened'
	);
	await expect(editor.getByRole('alert')).toContainText('current revision camera-revision-2');
	await expect(editor.getByLabel('Display name')).toHaveValue('Unsaved local name');
	expect(controls.cameraUpdates).toHaveLength(1);
	expect(controls.cameraUpdates[0]?.update.expected_configuration_revision).toBe(
		'camera-revision-1'
	);
});

test('Board 7 operates Reo-Proto PTZ over WebRTC and updates its motion setting', async ({
	page
}) => {
	const health = streamHealth('fake-reo-proto', 'reo-proto', 'tcp');
	const motion = { supported: true, controllable: true, enabled: true, error: null };
	const camera: CameraListItem = {
		id: 'fake-reo-proto',
		ip: health.ip,
		name: health.name,
		manufacturer: health.manufacturer,
		model: health.model,
		firmware_version: health.firmware_version,
		serial_number: 'REO-0001',
		hardware_id: 'reo-test',
		hostname: 'fake-reo-proto',
		mac_address: '02:00:00:00:00:42',
		is_reolink: true,
		backend: 'reo-proto',
		transport: 'tcp',
		web_url: 'http://192.0.2.42',
		ports: { http: 80, https: null, rtsp: null, onvif: 8000 },
		capabilities: {
			ptz: true,
			audio: true,
			events: true,
			recording: true,
			analytics: true,
			imaging: true,
			two_way_audio: true
		},
		profiles: [
			{
				name: 'mainStream',
				stream: 'main',
				encoding: 'h265',
				resolution: '3840x2160',
				framerate: 25,
				bitrate_kbps: 8192,
				gop: 50,
				h264_profile: null,
				audio: { encoding: 'aac', sample_rate: 16_000, bitrate_kbps: 64 }
			}
		]
	};
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
		motionDetection: motion,
		ptzPresets: [{ id: 7, name: 'Gate' }]
	});
	await page.goto('/camera?camera=fake-reo-proto');

	await expect(page.getByRole('heading', { name: 'Fake Reo-Proto' })).toBeVisible();
	await expect(page.getByText('reo-proto', { exact: true })).toBeVisible();
	await expect(page.getByText('tcp', { exact: true })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'PTZ', exact: true })).toBeVisible();
	for (const name of [
		'Tilt up',
		'Pan left',
		'Stop PTZ',
		'Pan right',
		'Tilt down',
		'Zoom out',
		'Zoom in'
	]) {
		await expect(page.getByRole('button', { name })).toBeEnabled();
	}
	const gatePreset = page.getByRole('button', { name: 'Gate', exact: true });
	await expect(gatePreset).toBeVisible();
	const panRight = page.getByRole('button', { name: 'Pan right' });
	await panRight.hover();
	await page.mouse.down();
	await expect
		.poll(() => controls.ptz)
		.toContainEqual({
			sourceId: 'fake-reo-proto',
			action: 'continuous',
			pan: 1,
			tilt: 0,
			zoom: 0
		});
	await page.mouse.up();
	await expect
		.poll(() => controls.ptz.filter((request) => request.action === 'stop'))
		.toHaveLength(1);
	await gatePreset.click();
	await expect
		.poll(() => controls.ptz)
		.toContainEqual({ sourceId: 'fake-reo-proto', action: 'gotoPreset', presetId: 7 });
	const tiltUp = page.getByRole('button', { name: 'Tilt up' });
	await tiltUp.press('Space');
	await expect
		.poll(() => controls.ptz)
		.toContainEqual({
			sourceId: 'fake-reo-proto',
			action: 'continuous',
			pan: 0,
			tilt: 1,
			zoom: 0
		});
	await expect
		.poll(() => controls.ptz.filter((request) => request.action === 'stop'))
		.toHaveLength(2);
	const motionSwitch = page.getByRole('switch', { name: 'Enabled' });
	await expect(motionSwitch).toBeChecked();
	await motionSwitch.uncheck();
	await expect
		.poll(() => controls.motion)
		.toEqual([{ sourceId: 'fake-reo-proto', enabled: false }]);
	await expect(motionSwitch).not.toBeChecked();
	await expect(page.getByText('Disabled', { exact: true }).first()).toBeVisible();
	await page.setViewportSize({ width: 390, height: 844 });
	await page.getByRole('button', { name: 'PTZ', exact: true }).click();
	await expect(page.getByRole('heading', { name: 'Fake Reo-Proto · PTZ' })).toBeVisible();
	await expect(panRight).toBeEnabled();
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

const liveCameraId = '127.0.0.1';
const skipsH264DecodeOnWindowsCi = process.platform === 'win32' && Boolean(process.env.CI);

test('renders native Camera preview with fail-closed PTZ evidence', async ({ page }) => {
	test.skip(
		skipsH264DecodeOnWindowsCi,
		'Windows CI browsers do not expose decoded H.264 frames for this WebRTC stream.'
	);
	const browserErrors: string[] = [];
	page.on('console', (message) => {
		if (message.type() === 'error') browserErrors.push(message.text());
	});
	page.on('pageerror', (cause) => browserErrors.push(cause.message));
	let ptzRequests = 0;
	page.on('request', (request) => {
		if (new URL(request.url()).pathname.toLocaleLowerCase().startsWith('/ptz')) ptzRequests += 1;
	});
	await page.goto(`/camera?camera=${liveCameraId}`);

	await expect(page.getByRole('navigation', { name: 'Camera sections' })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'Live preview' })).toBeVisible();
	const liveView = page.locator(`[data-camera-id="${liveCameraId}"]`);
	await expect(liveView).toHaveAttribute('data-status', 'live', { timeout: 30_000 });
	await expect(liveView.locator('canvas')).toHaveCount(0);
	const video = liveView.locator('video');
	await expect(video).toBeVisible();
	await expect
		.poll(
			() =>
				video.evaluate((element) => {
					const media = element as HTMLVideoElement;
					return `${media.videoWidth}x${media.videoHeight}:${media.getVideoPlaybackQuality().totalVideoFrames}`;
				}),
			{ timeout: 30_000 }
		)
		.toMatch(/^640x360:[1-9]\d*$/);

	await expect(page.getByRole('heading', { name: 'PTZ', exact: true })).toHaveCount(0);
	await page.getByRole('button', { name: 'Test connection' }).click();
	await expect(page.getByText(/^Connection verified · /)).toBeVisible();
	expect(ptzRequests).toBe(0);
	expect(browserErrors).toEqual([]);
});

test('keeps Camera preview and PTZ evidence usable at the authored mobile viewport', async ({
	page
}) => {
	test.skip(
		skipsH264DecodeOnWindowsCi,
		'Windows CI browsers do not expose decoded H.264 frames for this WebRTC stream.'
	);
	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto(`/camera?camera=${liveCameraId}`);

	await expect(page.getByRole('navigation', { name: 'Camera sections' })).toBeHidden();
	await expect(page.locator(`[data-camera-id="${liveCameraId}"]`)).toHaveAttribute(
		'data-status',
		'live',
		{ timeout: 30_000 }
	);
	await expect(page.getByRole('heading', { name: 'PTZ', exact: true })).toHaveCount(0);
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('renders Board 24 mobile live camera without fabricated recent events or audio controls', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const { camera, health } = mobilePtzCamera();
	await mockControlPeer(page, {
		cameras: [camera],
		health: {
			cameras: [{ ...health, name: camera.name ?? camera.id, configured_profiles: camera.profiles }]
		},
		motionDetection: { supported: true, controllable: true, enabled: true, error: null },
		ptzPresets: [{ id: 7, name: 'Front step' }]
	});

	await page.goto('/camera?camera=fake-reo-proto');

	const mobile = page.locator('[data-mobile-camera-page="live"]');
	await expect(mobile).toBeVisible();
	await expect(mobile).toContainText('Recent event evidence unavailable');
	await expect(mobile.getByRole('button', { name: 'PTZ', exact: true })).toBeEnabled();
	await expect(mobile.getByRole('button', { name: 'Talk', exact: true })).toBeEnabled();
	await expect(mobile.getByRole('button', { name: 'Listen', exact: true })).toBeEnabled();
	await expect(page.locator('[data-shell-mobile-nav]')).toHaveCount(0);
});

test('renders Board 24 mobile PTZ through the shared WebRTC control owner', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const { camera, health } = mobilePtzCamera();
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		health: {
			cameras: [{ ...health, name: camera.name ?? camera.id, configured_profiles: camera.profiles }]
		},
		motionDetection: { supported: true, controllable: true, enabled: true, error: null },
		ptzPresets: [{ id: 7, name: 'Front step' }]
	});
	await page.goto('/camera?camera=fake-reo-proto');
	await page.getByRole('button', { name: 'PTZ', exact: true }).click();

	const mobile = page.locator('[data-mobile-camera-page="ptz"]');
	const panRight = mobile.getByRole('button', { name: 'Pan right' });
	await panRight.hover();
	await page.mouse.down();
	await expect
		.poll(() => controls.ptz)
		.toContainEqual({
			sourceId: 'fake-reo-proto',
			action: 'continuous',
			pan: 1,
			tilt: 0,
			zoom: 0
		});
	await page.mouse.up();
	await mobile.getByRole('button', { name: 'Front step', exact: true }).click();
	await expect
		.poll(() => controls.ptz)
		.toContainEqual({ sourceId: 'fake-reo-proto', action: 'gotoPreset', presetId: 7 });
});

test('renders Board 24 mobile settings as the editable per-camera owner', async ({ page }) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const { camera, health } = mobilePtzCamera();
	const settings = configuredCamera(camera);
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		cameraSettings: [settings],
		health: {
			cameras: [{ ...health, name: camera.name ?? camera.id, configured_profiles: camera.profiles }]
		},
		motionDetection: { supported: true, controllable: true, enabled: true, error: null }
	});
	await page.goto('/camera?camera=fake-reo-proto');
	await page.getByRole('button', { name: 'Settings', exact: true }).click();

	const editor = page.locator('[data-camera-configuration-editor]');
	await expect(editor.getByRole('heading', { name: 'Edit camera settings' })).toBeVisible();
	await expect(editor.getByLabel('Display name')).toHaveValue('Front Door');
	await expect(editor.getByLabel('Username')).toHaveAttribute(
		'placeholder',
		'Configured · enter to replace'
	);
	await expect(editor.getByLabel('Recording mode')).toHaveValue('event-boost');
	await expect(editor.getByRole('button', { name: 'Save camera settings' })).toBeEnabled();
	expect(controls.cameraUpdates).toEqual([]);
});

for (const pending of ['settled', 'accepted', 'denied'] as const) {
	test(`clears a ${pending} listener preview when navigating away from and back to the camera`, async ({
		page
	}) => {
		const { camera, health } = mobilePtzCamera();
		const cameras = [camera, { ...camera, id: 'garage', name: 'Garage', ip: '192.0.2.88' }];
		let release!: (error: string | null) => void;
		const gate = new Promise<string | null>((resolve) => {
			release = resolve;
		});
		let held = false;
		const controls = await mockControlPeer(page, {
			mediaAdmissionError: (subscription) => {
				if (pending === 'settled' || held || subscription.liveAudioPreviewOffsetMs !== 80)
					return null;
				held = true;
				return gate;
			},
			cameras,
			capabilityIds: ['keeppeek.live-audio-timing.v1'],
			cameraSettings: cameras.map((item) => ({ ...configuredCamera(item), live_audio: {} })),
			health: {
				cameras: cameras.map((item) => ({
					...health,
					id: item.id,
					ip: item.ip,
					name: item.name!,
					configured_profiles: item.profiles
				}))
			}
		});
		await page.goto(`/camera?camera=${camera.id}`);
		const editor = page.getByRole('region', { name: 'Live audio synchronization' });
		await editor.getByLabel('Preview stream').selectOption('main');
		await expect(editor.getByLabel('Preview offset (ms)')).toHaveAttribute('inputmode', 'text');
		await editor.getByLabel('Preview offset (ms)').fill('80');
		await editor.getByRole('button', { name: 'Apply preview' }).click();
		if (pending === 'settled') await expect(editor.getByText(/Active preview/)).toBeVisible();
		else await expect.poll(() => held).toBe(true);
		const admittedPreviews = controls.mediaSubscriptions.filter(
			(request) => request.previewOffsetMs === 80
		).length;
		expect(admittedPreviews).toBe(pending === 'settled' ? 2 : 1);
		// A SvelteKit same-route navigation keeps the component mounted, as does browser Back.
		const link = await page.evaluateHandle(() => {
			const anchor = document.createElement('a');
			anchor.href = '/camera?camera=garage';
			anchor.textContent = 'Open Garage';
			document.body.append(anchor);
			return anchor;
		});
		await link.click();
		await expect(page).toHaveURL(/camera=garage$/);
		await expect(page.getByRole('heading', { name: 'Garage', exact: true }).first()).toBeVisible();
		await expect(editor.getByRole('button', { name: 'Reset preview' })).toBeDisabled();
		await page.goBack();
		await expect(page).toHaveURL(new RegExp(`camera=${camera.id}$`));
		await expect(
			page.getByRole('heading', { name: camera.name!, exact: true }).first()
		).toBeVisible();
		await expect(editor.getByRole('button', { name: 'Reset preview' })).toBeDisabled();
		release(pending === 'denied' ? 'preview admission failed' : null);
		await editor.getByLabel('Preview offset (ms)').fill('-35');
		await editor.getByRole('button', { name: 'Apply preview' }).click();
		await expect(editor.getByText(/Active preview.*35/)).toBeVisible();
		const oldRequests = controls.mediaSubscriptions.filter(
			(request) => request.previewOffsetMs === 80
		);
		// An accepted in-flight video request can still finish its single audio handoff.
		expect(oldRequests.length).toBeLessThanOrEqual(pending === 'denied' ? 1 : 2);
		await editor.getByRole('button', { name: 'Reset preview' }).click();
		await expect(editor.getByRole('button', { name: 'Reset preview' })).toBeDisabled();
	});
}

test('drops a listener preview during offline health and returns with saved timing', async ({
	page
}) => {
	const { camera, health } = mobilePtzCamera();
	const current = { ...health, configured_profiles: camera.profiles };
	const controls = await mockControlPeer(page, {
		cameras: [camera],
		capabilityIds: ['keeppeek.live-audio-timing.v1'],
		cameraSettings: [{ ...configuredCamera(camera), live_audio: {} }],
		health: { cameras: [current] }
	});
	await page.goto(`/camera?camera=${camera.id}`);
	const editor = page.getByRole('region', { name: 'Live audio synchronization' });
	await editor.getByLabel('Preview offset (ms)').fill('90');
	await editor.getByRole('button', { name: 'Apply preview' }).click();
	await expect(editor.getByText(/Active preview/)).toBeVisible();
	const before = controls.mediaSubscriptions.filter(
		(request) => request.previewOffsetMs === 90
	).length;
	const healthy = current.state;
	current.state = 'offline';
	await expect(editor.getByRole('button', { name: 'Apply preview' })).toHaveCount(0, {
		timeout: 12000
	});
	current.state = healthy;
	await expect(editor.getByRole('button', { name: 'Apply preview' })).toBeEnabled({
		timeout: 12000
	});
	await expect(editor.getByRole('button', { name: 'Reset preview' })).toBeDisabled();
	expect(
		controls.mediaSubscriptions.filter((request) => request.previewOffsetMs === 90)
	).toHaveLength(before);
});

for (const { width, reset } of [
	{ width: 320, reset: false },
	{ width: 1440, reset: true }
]) {
	test(`saves and reloads live timing with recorded offsets preserved at ${width}px`, async ({
		page
	}) => {
		await page.setViewportSize({ width, height: 900 });
		const { camera, health } = mobilePtzCamera();
		const settings = {
			...configuredCamera(camera),
			recorded_audio: { default_offset_ms: -250, main_offset_ms: 200 },
			live_audio: { default_offset_ms: 60, main_offset_ms: 25 }
		};
		const offsets = reset ? {} : { default_offset_ms: -80, main_offset_ms: 0 };
		const controls = await mockControlPeer(page, {
			cameras: [camera],
			capabilityIds: ['keeppeek.live-audio-timing.v1'],
			cameraSettings: [settings],
			cameraConfigurationRevision: 'camera-revision-1',
			cameraUpdateResult: {
				camera: { ...settings, live_audio: offsets },
				restart_required: false,
				configuration_revision: 'camera-revision-2'
			},
			health: { cameras: [{ ...health, configured_profiles: camera.profiles }] }
		});

		await page.goto(`/camera?camera=${camera.id}`);
		if (width < 768) await page.getByRole('button', { name: 'Settings', exact: true }).click();
		const live = page.locator('[data-live-audio-settings]');
		const recorded = page.locator('[data-recorded-audio-settings]');
		const mode = (field: string) => live.getByLabel(`${field} mode`, { exact: true });
		const offset = (field: string) => live.getByLabel(`${field} offset (ms)`, { exact: true });
		await expect(offset('Camera default')).toHaveValue('60');
		await expect(offset('Main stream')).toHaveAttribute('inputmode', 'text');
		const recordedBox = await recorded.boundingBox();
		const liveBox = await live.boundingBox();
		expect(liveBox!.y - (recordedBox!.y + recordedBox!.height)).toBeGreaterThan(0);
		if (reset) {
			await mode('Camera default').selectOption('inherit');
			await mode('Main stream').selectOption('inherit');
		} else {
			await offset('Camera default').fill('-80');
			await offset('Main stream').fill('0');
		}
		await live.getByRole('button', { name: 'Save live timing' }).click();
		await expect(live.getByText('Live timing saved.', { exact: true })).toBeVisible();
		expect(controls.cameraUpdates).toEqual([
			{
				ip: camera.ip,
				update: { expected_configuration_revision: 'camera-revision-1', live_audio: offsets }
			}
		]);
		await page.reload();
		if (width < 768) await page.getByRole('button', { name: 'Settings', exact: true }).click();
		await expect(mode('Camera default')).toHaveValue(reset ? 'inherit' : 'custom');
		await expect(mode('Main stream')).toHaveValue(reset ? 'inherit' : 'custom');
		await expect(mode('Sub stream')).toHaveValue('inherit');
		await expect(offset('Camera default')).toHaveValue(reset ? '0' : '-80');
		await expect(offset('Main stream')).toHaveValue('0');
		await expect(live.getByRole('button', { name: 'Save live timing' })).toBeDisabled();
		await expect(recorded.getByLabel('Camera default offset (ms)', { exact: true })).toHaveValue(
			'-250'
		);
		await expect(recorded.getByLabel('Main stream offset (ms)', { exact: true })).toHaveValue(
			'200'
		);
	});
}

for (const width of [320, 390, 1440]) {
	test(`saves only recorded audio timing and reloads at ${width}px`, async ({ page }) => {
		await page.setViewportSize({ width, height: 900 });
		const { camera, health } = mobilePtzCamera();
		const settings = {
			...configuredCamera(camera),
			recorded_audio: { default_offset_ms: 250, main_offset_ms: 0 }
		};
		const saved = { ...settings, recorded_audio: { default_offset_ms: 400, main_offset_ms: 0 } };
		const controls = await mockControlPeer(page, {
			cameras: [camera],
			cameraSettings: [settings],
			cameraConfigurationRevision: 'camera-revision-1',
			cameraUpdateResult: {
				camera: saved,
				restart_required: false,
				configuration_revision: 'camera-revision-2'
			},
			health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
			motionDetection: { supported: true, controllable: true, enabled: true, error: null }
		});
		await page.goto(`/camera?camera=${camera.id}`);
		if (width < 768) await page.getByRole('button', { name: 'Settings', exact: true }).click();
		const audio = page.locator('[data-recorded-audio-settings]');
		await expect(audio.getByLabel('Camera default offset (ms)', { exact: true })).toHaveValue(
			'250'
		);
		await expect(audio.getByLabel('Sub stream mode', { exact: true })).toHaveValue('inherit');
		await expect(audio.getByLabel('Main stream offset (ms)', { exact: true })).toHaveValue('0');
		await audio.getByLabel('Camera default offset (ms)', { exact: true }).fill('400');
		await audio.getByRole('button', { name: 'Save recorded timing', exact: true }).click();
		await expect(audio.getByRole('status')).toContainText('Recorded timing saved');
		await expect.poll(() => controls.cameraUpdates).toHaveLength(1);
		const update = controls.cameraUpdates[0]!.update;
		expect(Object.keys(update).sort()).toEqual([
			'expected_configuration_revision',
			'recorded_audio'
		]);
		expect(update).toEqual({
			expected_configuration_revision: 'camera-revision-1',
			recorded_audio: { default_offset_ms: 400, main_offset_ms: 0 }
		});
		await page.reload();
		if (width < 768) await page.getByRole('button', { name: 'Settings', exact: true }).click();
		await expect(audio.getByLabel('Camera default offset (ms)', { exact: true })).toHaveValue(
			'400'
		);
		await expect(audio.getByLabel('Main stream offset (ms)', { exact: true })).toHaveValue('0');
		await expect(
			audio.getByRole('button', { name: 'Save recorded timing', exact: true })
		).toBeDisabled();
		expect(
			await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)
		).toBe(true);
		await audio.screenshot({ path: test.info().outputPath('recorded-audio-camera.png') });
	});
}

for (const width of [320, 1440]) {
	test(`saves and reloads event-only pre-recording at ${width}px`, async ({ page }) => {
		await page.setViewportSize({ width, height: 900 });
		const { camera, health } = mobilePtzCamera();
		const settings = configuredCamera(camera);
		const saved = {
			...settings,
			recording_mode: 'event-only' as const,
			event_pre_recording_duration_secs: 30,
			event_recording_stream: 'sub' as const
		};
		const errors: string[] = [];
		page.on('pageerror', (error) => errors.push(error.message));
		page.on('console', (message) => {
			if (message.type() === 'error') errors.push(message.text());
		});
		const controls = await mockControlPeer(page, {
			cameras: [camera],
			capabilityIds: ['keeppeek.recording.pre-roll.v1'],
			health: { cameras: [{ ...health, configured_profiles: camera.profiles }] },
			cameraSettingsSequence: [[settings], [saved]],
			cameraUpdateResult: { camera: saved, restart_required: true },
			motionDetection: { supported: true, controllable: true, enabled: true, error: null }
		});
		await page.goto(`/camera?camera=${camera.id}`);
		await page
			.getByRole('button', { name: width < 768 ? 'Settings' : 'Edit settings', exact: true })
			.click();
		const editor = page.locator('[data-camera-configuration-editor]');
		await editor.getByLabel('Recording mode').selectOption('event-only');
		await editor.getByLabel('Pre-recording duration (seconds)').fill('31');
		await editor.getByRole('button', { name: 'Save camera settings' }).click();
		await expect(editor.getByRole('alert')).toBeFocused();
		expect(controls.cameraUpdates).toHaveLength(0);
		await page.screenshot({ path: test.info().outputPath('event-pre-recording-validation.png') });
		await editor.locator('[data-event-recording-fields]').screenshot({
			path: test.info().outputPath('event-pre-recording-invalid-fields.png')
		});
		await editor.getByLabel('Pre-recording duration (seconds)').fill('30');
		await editor.getByLabel('Pre-recording duration (seconds)').press('Tab');
		await expect(editor.getByLabel('Event recording stream')).toBeFocused();
		await editor.getByLabel('Event recording stream').selectOption('sub');
		await editor.getByRole('button', { name: 'Save camera settings' }).click();
		await expect.poll(() => controls.cameraUpdates).toHaveLength(1);
		expect(controls.cameraUpdates[0]?.update).toMatchObject({
			recording_mode: 'event-only',
			event_pre_recording_duration_secs: 30,
			event_recording_stream: 'sub'
		});
		await page.reload();
		await page
			.getByRole('button', { name: width < 768 ? 'Settings' : 'Edit settings', exact: true })
			.click();
		await expect(editor.getByLabel('Recording mode')).toHaveValue('event-only');
		await expect(editor.getByLabel('Pre-recording duration (seconds)')).toHaveValue('30');
		await expect(editor.getByLabel('Event recording stream')).toHaveValue('sub');
		expect(
			await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)
		).toBe(true);
		expect(errors).toEqual([]);
		const recording = editor.getByRole('region', { name: 'Recording', exact: true });
		await recording.screenshot({
			path: test.info().outputPath('event-pre-recording-enabled.png')
		});
		await editor.getByLabel('Recording mode').selectOption('event-boost');
		await editor.getByLabel('Pre-recording duration (seconds)').fill('0');
		await expect(recording).toContainText('0 disables pre-recording');
		await recording.screenshot({
			path: test.info().outputPath('event-pre-recording-disabled.png')
		});
	});
}

test('collapses desktop PTZ column when PTZ is unavailable and renders header label without overlapping video', async ({
	page
}) => {
	await page.setViewportSize({ width: 1280, height: 800 });
	const { camera, health } = mobilePtzCamera();
	const nonPtzCamera: CameraListItem = {
		...camera,
		id: 'side-path',
		name: 'Side Path',
		capabilities: { ...camera.capabilities!, ptz: false }
	};
	await mockControlPeer(page, {
		cameras: [nonPtzCamera],
		health: { cameras: [{ ...health, id: nonPtzCamera.id, configured_profiles: camera.profiles }] }
	});

	await page.goto(`/camera?camera=${nonPtzCamera.id}`);
	const overview = page.locator('[data-desktop-camera-page] #overview');
	await expect(overview.locator('header')).toContainText('Side Path');
	await expect(overview.locator('.bg-video > span')).toHaveCount(0);
	await expect(overview.getByRole('button', { name: 'Pan left' })).toHaveCount(0);
});

test('shows accurate live H265 metadata, non-primary disabled PTZ, Listen toggle, and detail sections on mobile', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const { camera, health } = mobilePtzCamera();
	const nonPtzCamera: CameraListItem = {
		...camera,
		id: 'deck-mobile',
		name: 'Deck',
		capabilities: { ...camera.capabilities!, ptz: false, two_way_audio: false, audio: true }
	};
	await mockControlPeer(page, {
		cameras: [nonPtzCamera],
		health: {
			cameras: [{ ...health, id: nonPtzCamera.id, configured_profiles: nonPtzCamera.profiles }]
		}
	});

	await page.goto(`/camera?camera=${nonPtzCamera.id}`);
	const mobile = page.locator('[data-mobile-camera-page="live"]');
	await expect(mobile).toBeVisible();
	await expect(mobile).toContainText('3840x2160 · H265');

	const ptzButton = mobile.getByRole('button', { name: 'PTZ', exact: true });
	await expect(ptzButton).toBeDisabled();
	const ptzBadgeBg = await ptzButton
		.locator('span')
		.first()
		.evaluate((el) => getComputedStyle(el).backgroundColor);
	expect(ptzBadgeBg).not.toBe('rgb(227, 90, 31)');

	await expect(mobile.getByRole('button', { name: 'Talk', exact: true })).toBeDisabled();

	const listenButton = mobile.getByRole('button', { name: 'Listen', exact: true });
	await expect(listenButton).toBeEnabled();
	await expect(listenButton).toHaveAttribute('aria-pressed', 'true');
	await listenButton.click();
	await expect(listenButton).toHaveAttribute('aria-pressed', 'false');

	await expect(mobile.locator('#mobile-camera-details #connection')).toBeVisible();
	await expect(mobile.locator('#mobile-camera-details #advanced')).toBeVisible();
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
		true
	);
});
