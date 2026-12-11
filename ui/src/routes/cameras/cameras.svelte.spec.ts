import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import { ConfigurationRequestError } from '$lib/configuration-error';
import { ConfigurationErrorCode } from '$lib/proto/webrtc_pb';
import type { CameraListItem, CameraSettings, ServerHealthResponse } from '$lib/types';

const mockState = vi.hoisted(() => ({
	accessRole: null as 'administrator' | 'user' | null,
	cameras: [] as CameraListItem[],
	health: null as ServerHealthResponse | null,
	settings: [] as CameraSettings[],
	removeCamera: vi.fn(async (_ip: string, _expectedRevision?: string): Promise<void> => undefined)
}));

vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => ({ supports: () => true })
}));
vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		onAccessState: vi.fn(
			(
				listener: (state: {
					status: string;
					session: { role: 'administrator' | 'user' } | null;
				}) => void
			) => {
				listener({
					status: 'authenticated',
					session: mockState.accessRole ? { role: mockState.accessRole } : null
				});
				return () => {};
			}
		),
		getCameras: vi.fn(async () => mockState.cameras),
		getHealth: vi.fn(async () => mockState.health),
		getCameraSettings: vi.fn(async () => mockState.settings),
		removeCamera: mockState.removeCamera,
		searchEventMetadata: vi.fn(async () => ({ hits: [] }))
	})
}));
vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		configure: vi.fn(async () => undefined)
	})
}));

import CamerasPage from './+page.svelte';

describe('Cameras fleet page battery and codec presentation', () => {
	it('excludes sleeping battery cameras from Not healthy, shows SLEEPING and Event-only, and omits unknown codecs', async () => {
		await page.viewport(1440, 900);
		mockState.cameras = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				name: 'Argus Solar',
				manufacturer: 'Reolink',
				model: 'Argus',
				firmware_version: null,
				is_reolink: true,
				backend: 'reo-proto',
				transport: 'udp',
				profiles: [
					{
						name: 'mainStream',
						stream: 'main',
						encoding: 'h264',
						resolution: null,
						framerate: null
					},
					{
						name: 'subStream',
						stream: 'sub',
						encoding: 'h264',
						resolution: null,
						framerate: null
					}
				]
			},
			{
				id: 'front-gate',
				ip: '192.0.2.10',
				name: 'Front Gate',
				manufacturer: 'Dahua',
				model: 'IPC-HDW',
				firmware_version: null,
				is_reolink: false,
				backend: 'retina',
				transport: 'tcp',
				profiles: [
					{
						name: 'main',
						stream: 'main',
						encoding: 'h264',
						resolution: '1920x1080',
						framerate: 25
					}
				]
			}
		];
		mockState.settings = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				display_name: 'Argus Solar',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: true,
				backend: 'reo-proto',
				transport: 'udp',
				record_generic_motion_events: false,
				recording_mode: 'event-only',
				event_recording_duration_secs: 15,
				health: 'stopped',
				model: 'Argus'
			}
		];
		mockState.health = {
			status: 'healthy',
			health_contract_version: 1,
			generated_at_ms: Date.UTC(2026, 10, 29, 6, 0, 0),
			uptime_seconds: 600,
			version: '0.1.32',
			totals: {
				configured_cameras: 2,
				connected_cameras: 1,
				fresh_cameras: 1,
				decodable_cameras: 1,
				recording_requested_cameras: 1,
				recording_cameras: 1,
				unknown_cameras: 0,
				configured_video_streams: 3,
				connected_video_streams: 1,
				fresh_video_streams: 1,
				decodable_video_streams: 1,
				recording_requested_video_streams: 1,
				recording_video_streams: 1,
				ingress_fps: 25,
				ingress_bitrate_bps: 2_000_000,
				frames: 10_000,
				keyframes: 200,
				drops: 0,
				errors: 0,
				reconnects: 0
			},
			system: {} as ServerHealthResponse['system'],
			storage: {} as ServerHealthResponse['storage'],
			webrtc: {} as ServerHealthResponse['webrtc'],
			cameras: [
				{
					id: 'argus-solar',
					ip: '192.0.2.35',
					name: 'Argus Solar',
					manufacturer: 'Reolink',
					model: 'Argus',
					firmware_version: null,
					backend: 'reo-proto',
					transport: 'udp',
					state: 'stopped',
					reason: 'battery_sleeping',
					reason_codes: ['battery_sleeping'],
					detail: 'Battery camera is registered and sleeping',
					lifecycle: null,
					last_error: null,
					configured_profiles: [
						{
							name: 'mainStream',
							stream: 'main',
							encoding: null,
							resolution: null,
							framerate: null,
							bitrate_kbps: null,
							gop: null,
							h264_profile: null,
							audio: null
						},
						{
							name: 'subStream',
							stream: 'sub',
							encoding: null,
							resolution: null,
							framerate: null,
							bitrate_kbps: null,
							gop: null,
							h264_profile: null,
							audio: null
						}
					],
					dimensions: {
						configured: true,
						expected: true,
						configured_video_streams: 2,
						connected_video_streams: 0,
						reporting_video_streams: 0,
						fresh_video_streams: 0,
						decodable_video_streams: 0,
						configured_video_stream_ids: ['main', 'sub'],
						connected_video_stream_ids: [],
						reporting_video_stream_ids: [],
						fresh_video_stream_ids: [],
						decodable_video_stream_ids: [],
						transport_connected: false,
						latest_report_at_ms: null,
						report_age_ms: null,
						frames_fresh: false,
						decodable: false,
						recent_reconnects: 0,
						recent_drops: 0,
						recent_errors: 0,
						recording_requested: false,
						recording_video_streams: 0,
						recording_streams_progressing: 0,
						recording_video_stream_ids: [],
						recording_progressing_stream_ids: [],
						recording_progressing: null,
						recording_progress_age_ms: null,
						session_duration_ms: null,
						recorded_main_duration_ms: 0,
						recorded_sub_duration_ms: 0,
						recorded_total_duration_ms: 0,
						battery_configured: true,
						battery_registered: true,
						battery_last_seen_age_ms: 5_000,
						battery_wake_pending_age_ms: null,
						battery_sleeping: true
					},
					streams: []
				},
				{
					id: 'front-gate',
					ip: '192.0.2.10',
					name: 'Front Gate',
					manufacturer: 'Dahua',
					model: 'IPC-HDW',
					firmware_version: null,
					backend: 'retina',
					transport: 'tcp',
					state: 'healthy',
					lifecycle: 'connected',
					last_error: null,
					configured_profiles: [
						{
							name: 'mainStream',
							stream: 'main',
							encoding: null,
							resolution: null,
							framerate: null,
							bitrate_kbps: null,
							gop: null,
							h264_profile: null,
							audio: null
						},
						{
							name: 'subStream',
							stream: 'sub',
							encoding: null,
							resolution: null,
							framerate: null,
							bitrate_kbps: null,
							gop: null,
							h264_profile: null,
							audio: null
						}
					],
					dimensions: {
						configured: true,
						expected: true,
						configured_video_streams: 1,
						connected_video_streams: 1,
						reporting_video_streams: 1,
						fresh_video_streams: 1,
						decodable_video_streams: 1,
						configured_video_stream_ids: ['main'],
						connected_video_stream_ids: ['main'],
						reporting_video_stream_ids: ['main'],
						fresh_video_stream_ids: ['main'],
						decodable_video_stream_ids: ['main'],
						transport_connected: true,
						latest_report_at_ms: 1,
						report_age_ms: 20,
						frames_fresh: true,
						decodable: true,
						recent_reconnects: 0,
						recent_drops: 0,
						recent_errors: 0,
						recording_requested: true,
						recording_video_streams: 1,
						recording_streams_progressing: 1,
						recording_video_stream_ids: ['main'],
						recording_progressing_stream_ids: ['main'],
						recording_progressing: true,
						recording_progress_age_ms: 20,
						session_duration_ms: 10_000,
						recorded_main_duration_ms: 10_000,
						recorded_sub_duration_ms: 0,
						recorded_total_duration_ms: 10_000,
						battery_configured: false,
						battery_registered: null,
						battery_last_seen_age_ms: null,
						battery_wake_pending_age_ms: null,
						battery_sleeping: null
					},
					streams: [
						{
							type: 'video_main',
							codec: 'h264',
							resolution: '1920x1080',
							fps: 25,
							expected_fps: 25,
							kbps: 2000,
							updated_at_ms: 1,
							report_age_ms: 20
						}
					]
				}
			],
			issues: []
		};

		const view = await render(CamerasPage);

		const unhealthyButton = page.getByRole('button', { name: /Not healthy/ });
		await expect.element(unhealthyButton).toBeVisible();
		expect((await unhealthyButton.element()).textContent).toContain('0');

		const argusRow = view.container.querySelector<HTMLElement>('[data-fleet-row="argus-solar"]')!;
		expect(argusRow.textContent).toContain('SLEEPING');
		expect(argusRow.textContent).not.toContain('STOPPED');
		expect(argusRow.textContent).not.toContain('Diagnose');
		expect(argusRow.textContent).toContain('Event-only');
		expect(argusRow.textContent).not.toContain('Disabled');
		expect(argusRow.textContent).toContain('MAIN');
		expect(argusRow.textContent).toContain('SUB');
		expect(argusRow.textContent).not.toContain('H264');
		expect(argusRow.textContent).not.toContain('UNKNOWN');

		await userEvent.click(unhealthyButton);
		await expect.element(page.getByText('No cameras match the current filters.')).toBeVisible();
		expect(view.container.querySelector('[data-fleet-row="argus-solar"]')).toBeNull();

		await view.unmount();
	});

	it('does not show Event-only when health evidence is unavailable', async () => {
		await page.viewport(1440, 900);
		mockState.cameras = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				name: 'Argus Solar',
				manufacturer: 'Reolink',
				model: 'Argus',
				firmware_version: null,
				is_reolink: true,
				backend: 'reo-proto',
				transport: 'udp',
				profiles: []
			}
		];
		mockState.settings = [
			{
				id: 'argus-solar',
				ip: '192.0.2.35',
				display_name: 'Argus Solar',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: true,
				backend: 'reo-proto',
				transport: 'udp',
				record_generic_motion_events: false,
				recording_mode: 'event-only',
				event_recording_duration_secs: 15,
				health: 'unknown',
				model: 'Argus'
			}
		];
		mockState.health = null;

		const view = await render(CamerasPage);
		await expect.element(page.getByRole('button', { name: /Not healthy/ })).toBeVisible();
		const argusRow = view.container.querySelector<HTMLElement>('[data-fleet-row="argus-solar"]')!;
		expect(argusRow.textContent).not.toContain('Event-only');
		expect(argusRow.textContent).toContain('Not reported');

		await view.unmount();
	});

	it('hides row removal for viewers and confirms row removal with 409/503 recovery for administrators', async () => {
		await page.viewport(1440, 900);
		mockState.cameras = [
			{
				id: 'front-door',
				ip: '192.0.2.10',
				name: 'Front Door',
				manufacturer: 'Dahua',
				model: 'IPC-HDW',
				firmware_version: null,
				is_reolink: false,
				backend: 'retina',
				transport: 'tcp',
				profiles: []
			},
			{
				id: 'porch',
				ip: '192.0.2.11',
				name: 'Porch',
				manufacturer: 'Reolink',
				model: 'RLC-811A',
				firmware_version: null,
				is_reolink: true,
				backend: 'reo-proto',
				transport: 'tcp',
				profiles: []
			}
		];
		mockState.settings = [
			{
				id: 'front-door',
				ip: '192.0.2.10',
				configuration_revision: 'rev-1',
				display_name: 'Front Door',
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
				recording_mode: 'main',
				event_recording_duration_secs: 60,
				health: 'healthy',
				model: 'IPC-HDW'
			},
			{
				id: 'porch',
				ip: '192.0.2.11',
				configuration_revision: 'rev-1',
				display_name: 'Porch',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: false,
				backend: 'reo-proto',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'sub',
				event_recording_duration_secs: 60,
				health: 'healthy',
				model: 'RLC-811A'
			}
		];
		mockState.health = null;
		mockState.removeCamera.mockReset();

		mockState.accessRole = 'user';
		const viewerView = await render(CamerasPage);
		await expect.element(page.getByText('2 OF 2 SOURCES', { exact: true })).toBeVisible();
		expect(viewerView.container.querySelector('[data-fleet-remove]')).toBeNull();
		await viewerView.unmount();

		mockState.accessRole = 'administrator';
		mockState.removeCamera
			.mockRejectedValueOnce(
				new ConfigurationRequestError('configuration changed before removal', {
					code: ConfigurationErrorCode.CONFLICT,
					currentRevision: 'rev-2',
					issues: []
				})
			)
			.mockRejectedValueOnce(
				new Error('camera stop could not be confirmed; retry removal after its workers retire')
			)
			.mockImplementationOnce(async (ip: string) => {
				mockState.cameras = mockState.cameras.filter((camera) => camera.ip !== ip);
				mockState.settings = mockState.settings.filter((setting) => setting.ip !== ip);
			});

		const adminView = await render(CamerasPage);
		const removePorch = page.getByRole('button', { name: 'Remove Porch' });
		await expect.element(removePorch).toBeVisible();
		await removePorch.click();
		const dialog = page.getByRole('dialog');
		await dialog.getByRole('button', { name: 'Cancel' }).click();
		await expect.element(dialog).not.toBeInTheDocument();
		expect(mockState.removeCamera).not.toHaveBeenCalled();
		expect(document.activeElement).toBe(removePorch.element());

		await removePorch.click();
		mockState.settings = mockState.settings.map((setting) => ({
			...setting,
			configuration_revision: 'rev-2'
		}));
		await dialog.getByRole('button', { name: 'Remove camera' }).click();
		await expect
			.element(dialog.getByRole('alert'))
			.toHaveTextContent(
				'configuration changed before removal (current revision rev-2) Latest configuration loaded — review and confirm removal again.'
			);
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(1, '192.0.2.11', 'rev-1');

		await dialog.getByRole('button', { name: 'Retry removal' }).click();
		await expect
			.element(dialog.getByRole('alert'))
			.toHaveTextContent(
				'camera stop could not be confirmed; retry removal after its workers retire'
			);
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(2, '192.0.2.11', 'rev-2');

		await dialog.getByRole('button', { name: 'Retry removal' }).click();
		expect(mockState.removeCamera).toHaveBeenNthCalledWith(3, '192.0.2.11', 'rev-2');
		await expect.element(dialog).not.toBeInTheDocument();
		await expect.element(page.getByText('1 OF 1 SOURCES', { exact: true })).toBeVisible();
		expect(adminView.container.querySelector('[data-fleet-row="porch"]')).toBeNull();
		await adminView.unmount();
	});
});
