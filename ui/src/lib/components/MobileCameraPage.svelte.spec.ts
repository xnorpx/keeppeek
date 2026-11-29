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
	id: '192.168.137.121',
	ip: '192.168.137.121',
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
	id: '192.168.137.121',
	ip: '192.168.137.121',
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
});
