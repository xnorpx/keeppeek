import { page, userEvent } from 'vitest/browser';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../../app.css';
import type { CameraSettingsUpdateResponse, CameraStreamProbeResult } from '$lib/types';

const mockState = vi.hoisted(() => ({
	events: [] as string[],
	updateCamera: vi.fn(async (): Promise<CameraSettingsUpdateResponse> => {
		mockState.events.push('updateCamera');
		return {
			camera: {
				id: '127.0.0.1',
				ip: '127.0.0.1',
				display_name: 'Demo Mirror (Local RTSP)',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: 'rtsp://127.0.0.1:44999/stream',
				sub_rtsp_url: 'rtsp://127.0.0.1:44863/stream',
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				health: 'healthy',
				model: null
			},
			restart_required: false,
			configuration_revision: 'rev-2'
		};
	}),
	close: vi.fn(async (): Promise<void> => {
		mockState.events.push('close');
	}),
	probeCameraStreams: vi.fn(async (): Promise<CameraStreamProbeResult> => ({
		main_rtsp_url: 'rtsp://127.0.0.1:44999/stream',
		sub_rtsp_url: 'rtsp://127.0.0.1:44863/stream',
		onvif_port: null,
		manufacturer: null,
		model: null,
		firmware_version: null,
		serial_number: null,
		hardware_id: null,
		profiles: [],
		streams: [
			{
				stream: 'main',
				verified: true,
				codec: 'h264',
				resolution: '640x360',
				declared_fps: 15,
				frames_received: 8,
				keyframe_received: true,
				elapsed_ms: 120,
				error: null
			},
			{
				stream: 'sub',
				verified: true,
				codec: 'h264',
				resolution: '640x360',
				declared_fps: 15,
				frames_received: 8,
				keyframe_received: true,
				elapsed_ms: 120,
				error: null
			}
		],
		onvif_error: null
	}))
}));

vi.mock('$app/navigation', () => ({ goto: vi.fn(async () => undefined) }));
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => ({ supports: () => false })
}));
vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		getCameraOnboardingDefaults: vi.fn(async () => ({
			username_configured: false,
			password_configured: false,
			networks: []
		})),
		getCameras: vi.fn(async () => []),
		getCameraSettings: vi.fn(async () => []),
		probeCameraStreams: mockState.probeCameraStreams,
		updateCamera: mockState.updateCamera,
		close: mockState.close
	})
}));

import AddCameraPage from './+page.svelte';

async function saveManualCamera(view: Awaited<ReturnType<typeof render>>): Promise<void> {
	await userEvent.fill(view.getByLabelText('Address or RTSP URL'), 'rtsp://127.0.0.1:44999/stream');
	await userEvent.fill(view.getByLabelText('Username'), 'admin');
	await userEvent.fill(view.getByLabelText('Password'), 'secret');
	await userEvent.click(view.getByRole('button', { name: 'Continue' }));
	await userEvent.click(view.getByRole('button', { name: 'Continue' }));
	await userEvent.fill(view.getByLabelText(/Recording stream/), 'rtsp://127.0.0.1:44999/stream');
	await userEvent.fill(view.getByLabelText(/Live stream/), 'rtsp://127.0.0.1:44863/stream');
	await userEvent.click(view.getByRole('button', { name: 'Verify streams' }));
	await expect
		.element(view.getByText('KeepPeek received authenticated video evidence.', { exact: true }))
		.toBeVisible();
	await userEvent.click(view.getByRole('button', { name: 'Continue' }));
	await userEvent.fill(view.getByLabelText('Camera name'), 'Demo Mirror (Local RTSP)');
	await userEvent.click(view.getByRole('button', { name: 'Continue' }));
	await userEvent.click(view.getByRole('button', { name: 'Save camera' }));
}

describe('Add camera wizard control session refresh', () => {
	beforeEach(() => {
		mockState.events.length = 0;
		mockState.updateCamera.mockClear();
		mockState.close.mockClear();
		mockState.close.mockImplementation(async () => {
			mockState.events.push('close');
		});
		mockState.probeCameraStreams.mockClear();
	});

	it('closes the control session before showing Camera saved so View fleet loads the new camera', async () => {
		await page.viewport(1440, 900);
		let releaseClose: (() => void) | undefined;
		mockState.close.mockImplementationOnce(
			() =>
				new Promise<void>((resolveClose) => {
					mockState.events.push('close-start');
					releaseClose = () => {
						mockState.events.push('close-end');
						resolveClose();
					};
				})
		);

		const view = await render(AddCameraPage);
		await saveManualCamera(view);

		await vi.waitFor(() => expect(mockState.events).toEqual(['updateCamera', 'close-start']));
		expect(view.container.querySelector('[aria-label="Camera saved"]')).toBeNull();

		releaseClose?.();
		await expect.element(view.getByRole('region', { name: 'Camera saved' })).toBeVisible();
		expect(mockState.events).toEqual(['updateCamera', 'close-start', 'close-end']);
	});

	it('still shows Camera saved when closing the stale control session fails', async () => {
		await page.viewport(1440, 900);
		mockState.close.mockRejectedValueOnce(new Error('peer already closed'));

		const view = await render(AddCameraPage);
		await saveManualCamera(view);

		await expect.element(view.getByRole('region', { name: 'Camera saved' })).toBeVisible();
		expect(mockState.updateCamera).toHaveBeenCalledTimes(1);
		expect(mockState.close).toHaveBeenCalledTimes(1);
	});
});
