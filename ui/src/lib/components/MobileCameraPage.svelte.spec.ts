import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { AppearanceState } from '$lib/appearance-state.svelte';
import type { CameraHealth, CameraListItem } from '$lib/types';
import '../../app.css';

vi.mock('$lib/appearance-context', () => ({
	useOptionalAppearanceState: () => new AppearanceState()
}));

vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		track: () => null,
		attach: () => () => {},
		markPlaying: () => {},
		markUnavailable: () => {},
		resumeAudioPlayback: async () => {},
		sessionId: null,
		canUseMicrophone: false,
		talkbackError: null,
		clearTalkbackError: () => {},
		talkbackActive: false,
		isTalkbackActiveFor: () => false,
		cameraAudioAssets: {},
		estimatedBitrateBps: null,
		connectionState: 'new',
		iceConnectionState: 'new'
	})
}));

import MobileCameraPage from './MobileCameraPage.svelte';

const camera: CameraListItem = {
	id: '192.0.2.121',
	ip: '192.0.2.121',
	name: 'Deck',
	manufacturer: 'Reolink',
	model: 'RLC-820A',
	firmware_version: null,
	is_reolink: true,
	profiles: [
		{
			name: 'Sub',
			stream: 'sub',
			encoding: 'h264',
			resolution: '640x360',
			framerate: 15,
			bitrate_kbps: 512
		}
	]
};

const health: CameraHealth = {
	id: '192.0.2.121',
	ip: '192.0.2.121',
	name: 'Deck',
	manufacturer: 'Reolink',
	model: 'RLC-820A',
	firmware_version: null,
	state: 'healthy',
	lifecycle: 'running',
	configured_profiles: camera.profiles,
	streams: [
		{
			type: 'video_sub',
			codec: 'h264',
			resolution: '640x360',
			kbps: 500,
			fps: 15,
			frames: 100,
			keyframes: 10,
			drops: 0,
			errors: 0,
			reconnects: 0,
			updated_at_ms: 1_000,
			report_age_ms: 100
		}
	],
	last_error: null
};

describe('MobileCameraPage header and LIVE badge', () => {
	it('exposes a >=44px theme switcher in the header and keeps the LIVE badge out of the top-left timestamp corner', async () => {
		await page.viewport(390, 844);
		const view = await render(MobileCameraPage, {
			props: {
				camera,
				health,
				stream: 'sub',
				previewAvailable: true,
				commandTransportAvailable: true,
				mode: 'live'
			}
		});

		const themeButton = page.getByRole('button', { name: /Switch to (light|dark) theme/ });
		await expect.element(themeButton).toBeVisible();
		const themeRect = themeButton.element().getBoundingClientRect();
		expect(themeRect.width).toBeGreaterThanOrEqual(44);
		expect(themeRect.height).toBeGreaterThanOrEqual(44);

		const liveBadge = page.getByText('● LIVE', { exact: true }).element();
		const stage = liveBadge.closest('.relative')!;
		const stageRect = stage.getBoundingClientRect();
		expect(liveBadge.getBoundingClientRect().top).toBeGreaterThan(
			stageRect.top + stageRect.height / 2
		);
		await view.unmount();
	});

	it('hides LIVE overlay when preview is unavailable and shows Sleeping and Event-only for sleeping battery cameras', async () => {
		await page.viewport(390, 844);
		const sleepingHealth: CameraHealth = {
			...health,
			state: 'stopped',
			reason: 'battery_sleeping',
			dimensions: {
				configured: true,
				expected: true,
				configured_video_streams: 1,
				connected_video_streams: 0,
				reporting_video_streams: 0,
				fresh_video_streams: 0,
				decodable_video_streams: 0,
				configured_video_stream_ids: ['sub'],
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
				battery_last_seen_age_ms: 1_000,
				battery_wake_pending_age_ms: null,
				battery_sleeping: true
			},
			streams: []
		};
		const view = await render(MobileCameraPage, {
			props: {
				camera,
				health: sleepingHealth,
				stream: 'sub',
				previewAvailable: false,
				batterySleeping: true,
				recordingMode: 'event-only',
				commandTransportAvailable: true,
				mode: 'live'
			}
		});

		expect(view.container.textContent).not.toContain('● LIVE');
		expect(view.container.textContent).not.toContain('Live preview unavailable');
		expect(view.container.textContent).not.toContain('Server managed');
		expect(view.container.textContent).not.toContain('stopped');
		expect(view.container.textContent).toContain('Sleeping');
		expect(view.container.textContent).toContain('Event-only');
		await view.unmount();
	});
});
