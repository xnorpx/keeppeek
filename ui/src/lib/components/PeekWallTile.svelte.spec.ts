import { tick } from 'svelte';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { CameraHealth, CameraListItem } from '$lib/types';
import '../../app.css';

const controlClientMock = vi.hoisted(() => ({
	openStoredMedia: vi.fn()
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => controlClientMock
}));

vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		track: () => ({ status: 'queued', subscribed: false }),
		attach: () => () => {},
		markPlaying: () => {},
		sessionId: null,
		estimatedBitrateBps: null,
		connectionState: 'new',
		iceConnectionState: 'new'
	})
}));

import PeekCameraTile from './PeekCameraTile.svelte';

const camera: CameraListItem = {
	id: 'front',
	name: 'Front camera with a long location name',
	ip: '192.0.2.1',
	manufacturer: null,
	model: null,
	firmware_version: null,
	is_reolink: false,
	capabilities: {
		ptz: false,
		audio: false,
		events: false,
		recording: true,
		analytics: false,
		imaging: false,
		two_way_audio: false
	},
	profiles: []
};

describe('Peek wall tile presentation', () => {
	it.each(['16:9', '4:3', 'native'] as const)(
		'keeps %s geometry independent from media fit',
		async (tileShape) => {
			const { container, rerender } = await render(PeekCameraTile, {
				camera,
				stream: 'sub',
				tileShape,
				mediaFit: 'contain',
				onfocus: () => {}
			});
			const video = container.querySelector<HTMLVideoElement>('video')!;
			const tile = container.querySelector<HTMLElement>('[data-peek-camera]')!;
			expect(tile.dataset.peekTileShape).toBe(tileShape);
			expect(getComputedStyle(video).objectFit).toBe('contain');
			await rerender({ mediaFit: 'cover' });
			expect(container.querySelector('video')).toBe(video);
			expect(getComputedStyle(video).objectFit).toBe('cover');
			expect(container.textContent).toContain('Cropped');
		}
	);

	it.each([
		[1_080, 1_920],
		[3_840, 480]
	])('latches native %ix%i metadata through quality changes', async (width, height) => {
		const { container, rerender } = await render(PeekCameraTile, {
			camera,
			stream: 'sub',
			tileShape: 'native',
			onfocus: () => {}
		});
		const video = container.querySelector<HTMLVideoElement>('video')!;
		const tile = container.querySelector<HTMLElement>('[data-peek-camera]')!;
		expect(tile.style.getPropertyValue('--peek-tile-ratio')).toBe(String(16 / 9));
		Object.defineProperties(video, {
			videoWidth: { configurable: true, value: width },
			videoHeight: { configurable: true, value: height }
		});
		video.dispatchEvent(new Event('loadedmetadata'));
		await tick();
		expect(tile.style.getPropertyValue('--peek-tile-ratio')).toBe(String(width / height));
		await rerender({ stream: 'main' });
		Object.defineProperties(video, {
			videoWidth: { configurable: true, value: 1_920 },
			videoHeight: { configurable: true, value: 1_080 }
		});
		video.dispatchEvent(new Event('resize'));
		await tick();
		expect(tile.style.getPropertyValue('--peek-tile-ratio')).toBe(String(width / height));
	});

	it('shows admission and frame evidence instead of a connection spinner', async () => {
		const { container } = await render(PeekCameraTile, {
			camera,
			stream: 'sub',
			admission: 'capacity',
			onfocus: () => {}
		});
		expect(container.textContent).toContain('Device stream budget reached');
		expect(container.textContent).toContain('No frame received');
		expect(container.textContent).not.toContain('CONNECTING');
		expect(container.textContent).not.toContain('Queued');
	});

	it('dynamically connects and disconnects visibility observers as onvisibilitychange toggles', async () => {
		const disconnects: Array<ReturnType<typeof vi.fn>> = [];
		const observedNodes: Element[] = [];
		function TrackingObserver(this: {
			disconnect: ReturnType<typeof vi.fn>;
			observe: (node: Element) => void;
			unobserve: ReturnType<typeof vi.fn>;
			takeRecords: () => IntersectionObserverEntry[];
		}) {
			this.disconnect = vi.fn();
			this.observe = vi.fn((node: Element) => {
				observedNodes.push(node);
			});
			this.unobserve = vi.fn();
			this.takeRecords = () => [];
			disconnects.push(this.disconnect);
		}
		vi.stubGlobal('IntersectionObserver', TrackingObserver);
		try {
			const onvisibility = vi.fn();
			const { rerender, unmount } = await render(PeekCameraTile, {
				camera,
				stream: 'sub',
				onfocus: () => {}
			});
			expect(observedNodes).toHaveLength(0);

			await rerender({ onvisibilitychange: onvisibility });
			expect(observedNodes.length).toBeGreaterThan(0);
			const activeObservers = disconnects.length;
			expect(activeObservers).toBeGreaterThan(0);

			await rerender({ onvisibilitychange: undefined });
			for (const disconnect of disconnects.slice(0, activeObservers)) {
				expect(disconnect).toHaveBeenCalledTimes(1);
			}
			await unmount();
		} finally {
			vi.unstubAllGlobals();
		}
	});

	it('renders sleeping battery state without a video element and invokes toggle callbacks', async () => {
		const sleepingHealth: CameraHealth = {
			id: 'front',
			ip: '192.0.2.1',
			name: 'Argus Solar',
			manufacturer: null,
			model: null,
			firmware_version: null,
			backend: 'reo-proto',
			transport: 'udp',
			state: 'stopped',
			reason: 'battery_sleeping',
			reason_codes: ['battery_sleeping'],
			detail: 'Battery camera is registered and sleeping',
			lifecycle: null,
			last_error: null,
			configured_profiles: [],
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
				battery_registered: null,
				battery_last_seen_age_ms: null,
				battery_wake_pending_age_ms: null,
				battery_sleeping: true
			},
			streams: []
		};
		const onToggle = vi.fn();
		const onFocus = vi.fn();
		const { container, rerender } = await render(PeekCameraTile, {
			camera,
			health: sleepingHealth,
			stream: 'sub',
			batteryCamera: true,
			batterySleeping: true,
			fallbackFrameUrl: 'data:image/jpeg;base64,/9j/4AAQ',
			onbatterysleeptoggle: onToggle,
			onfocus: onFocus
		});

		expect(container.querySelector('video')).toBeNull();
		expect(container.querySelector('[data-peek-battery-sleeping="true"]')).not.toBeNull();
		expect(container.querySelector('[data-peek-sleeping-frame]')).not.toBeNull();
		expect(container.textContent).toContain('SLEEPING');
		expect(container.querySelector('[data-peek-focus="front"]')).not.toBeNull();

		const wakeButton = container.querySelector<HTMLButtonElement>(
			'[data-peek-battery-toggle="front"]'
		)!;
		expect(wakeButton.textContent).toContain('Wake');
		expect(wakeButton.getAttribute('aria-pressed')).toBeNull();
		wakeButton.click();
		expect(onToggle).toHaveBeenCalledWith('front');

		await rerender({ batterySleeping: false });
		expect(container.querySelector('video')).not.toBeNull();
		const sleepButton = container.querySelector<HTMLButtonElement>(
			'[data-peek-battery-toggle="front"]'
		)!;
		expect(sleepButton.textContent).toContain('Sleep');
		expect(sleepButton.getAttribute('aria-pressed')).toBeNull();
		sleepButton.click();
		expect(onToggle).toHaveBeenCalledTimes(2);
	});

	it('plays active event clips inline on a sleeping tile and returns to sleeping when ended', async () => {
		controlClientMock.openStoredMedia.mockReset();
		controlClientMock.openStoredMedia.mockResolvedValue({
			id: 'clip-1',
			sourceId: 'front',
			streamId: 'main',
			url: 'blob:battery-event-clip',
			anchorTimeMs: Date.UTC(2026, 0, 1, 12, 0, 0),
			initialOffsetSeconds: 0,
			error: null,
			onError: () => () => {},
			observe: vi.fn(),
			close: vi.fn(async () => undefined)
		});
		const onClipEnded = vi.fn();
		const eventClip = {
			eventId: 'ftp-clip-1',
			eventType: 'person',
			startTimeMs: Date.UTC(2026, 0, 1, 12, 0, 0),
			endTimeMs: Date.UTC(2026, 0, 1, 12, 0, 12)
		};
		const { container, rerender } = await render(PeekCameraTile, {
			camera,
			stream: 'sub',
			batteryCamera: true,
			batterySleeping: true,
			fallbackFrameUrl: 'data:image/jpeg;base64,/9j/4AAQ',
			activeEventClip: eventClip,
			oneventclipended: onClipEnded,
			onfocus: vi.fn()
		});

		expect(container.querySelector('[data-peek-battery-event-clip="ftp-clip-1"]')).not.toBeNull();
		expect(container.textContent).toContain('EVENT · PERSON');
		await vi.waitFor(() => expect(container.querySelector('video')).not.toBeNull());

		container.querySelector('video')!.dispatchEvent(new Event('ended'));
		expect(onClipEnded).toHaveBeenCalledWith('front', 'ftp-clip-1', undefined);

		await rerender({ activeEventClip: null });
		expect(container.querySelector('[data-peek-battery-event-clip]')).toBeNull();
		expect(container.querySelector('[data-peek-battery-sleeping="true"]')).not.toBeNull();
	});

	it('does not paint starting or degraded overlays over a sleeping battery tile', async () => {
		const startingWhileSleeping: CameraHealth = {
			id: 'front',
			ip: '192.0.2.1',
			name: 'Argus Solar',
			manufacturer: null,
			model: null,
			firmware_version: null,
			backend: 'reo-proto',
			transport: 'udp',
			state: 'starting',
			reason: 'battery_sleeping',
			detail: 'Starting background wake',
			lifecycle: null,
			last_error: null,
			configured_profiles: [],
			streams: []
		};
		const { container, rerender } = await render(PeekCameraTile, {
			camera,
			health: startingWhileSleeping,
			stream: 'sub',
			batteryCamera: true,
			batterySleeping: true,
			onfocus: vi.fn()
		});

		expect(container.querySelector('[data-peek-camera-region="evidence"]')).toBeNull();

		await rerender({
			health: { ...startingWhileSleeping, state: 'degraded', detail: '15% frames dropped' }
		});
		expect(container.querySelector('[data-peek-camera-region="evidence"]')).toBeNull();
	});

	it.each(['degraded', 'stale'] as const)(
		'uses a dark scrim behind %s evidence text so white text stays legible over bright video frames',
		async (state) => {
			const health: CameraHealth = {
				id: 'front',
				ip: '192.0.2.1',
				name: 'Front Porch',
				manufacturer: null,
				model: null,
				firmware_version: null,
				backend: 'reo-proto',
				transport: 'udp',
				state,
				reason: 'ingress_drops',
				detail: '14% of frames dropped',
				lifecycle: null,
				last_error: null,
				configured_profiles: [],
				streams: []
			};
			const { container } = await render(PeekCameraTile, {
				camera,
				health,
				stream: 'sub',
				onfocus: vi.fn()
			});

			const evidence = container.querySelector<HTMLElement>('[data-peek-camera-region="evidence"]');
			expect(evidence).not.toBeNull();
			const style = getComputedStyle(evidence!);
			expect(style.color).toBe('rgb(255, 255, 255)');
			const bg = style.backgroundColor;
			const alphaMatch =
				/\/\s*([\d.]+)\s*\)$/.exec(bg) ?? /rgba\([^,]+,[^,]+,[^,]+,\s*([\d.]+)\s*\)/.exec(bg);
			const alpha = alphaMatch ? Number(alphaMatch[1]) : 1;
			expect(bg).toMatch(/^(?:rgba?\(\s*0,\s*0,\s*0|oklab\(\s*0\s+0\s+0|color\(srgb\s+0\s+0\s+0)/);
			expect(alpha).toBeGreaterThanOrEqual(0.55);
		}
	);
});
