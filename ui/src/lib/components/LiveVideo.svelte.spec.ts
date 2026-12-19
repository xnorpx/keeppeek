import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { create } from '@bufbuild/protobuf';
import {
	LiveQualityDiagnosticsSchema,
	LiveAudioTimingSchema,
	type LiveAudioTiming,
	LiveQualitySelectionReason,
	type LiveQualityDiagnostics
} from '$lib/proto/webrtc_pb';
import type { CameraAudioAssets, LivePeerTrack } from '$lib/stream-peer.svelte';
import '../../app.css';

const state = vi.hoisted(() => ({
	estimate: null as number | null,
	timing: undefined as LiveAudioTiming | undefined,
	cameraAudioAssets: {} as Record<string, CameraAudioAssets>,
	playQuickReply: vi.fn(),
	playChime: vi.fn(),
	forceStopTalkback: vi.fn(async () => undefined),
	quality: undefined as LiveQualityDiagnostics | undefined,
	announceFailure: false,
	talkbackError: null as string | null,
	talkbackTargetCameraId: null as string | null,
	requestedQuality: 'high' as 'auto' | 'high',
	trackOverride: null as (() => Partial<LivePeerTrack> | null) | null,
	noteTrackActivity: vi.fn(),
	recoverStalledTrack: vi.fn(async () => undefined)
}));

vi.mock('$lib/stream-peer-context', () => ({
	useLivePeer: () => ({
		track: () =>
			state.trackOverride?.() ?? {
				status: state.announceFailure ? 'live' : 'queued',
				subscribed: false,
				requestedQuality: state.requestedQuality,
				activeStream: 'main',
				estimatedBitrateBps: 123_000,
				liveQuality: state.quality,
				liveAudio: state.timing
			},
		startTalkback: async () => {
			throw new Error(
				'The live connection changed. Check whether the command ran before trying again.'
			);
		},
		attach: () => () => {},
		markPlaying: () => {},
		noteTrackActivity: state.noteTrackActivity,
		recoverStalledTrack: state.recoverStalledTrack,
		resumeAudioPlayback: async () => {},
		sessionId: 'session-network',
		canUseMicrophone: true,
		get talkbackError() {
			return state.talkbackError;
		},
		clearTalkbackError: () => {
			state.talkbackError = null;
		},
		get talkbackActive() {
			return state.talkbackTargetCameraId !== null;
		},
		isTalkbackActiveFor: (cameraId: string) => state.talkbackTargetCameraId === cameraId,
		cameraAudioAssets: state.cameraAudioAssets,
		playQuickReply: state.playQuickReply,
		playChime: state.playChime,
		forceStopTalkback: state.forceStopTalkback,
		get estimatedBitrateBps() {
			return state.estimate;
		},
		connectionState: 'new',
		iceConnectionState: 'new'
	})
}));

import LiveVideo from './LiveVideo.svelte';

it('plays advertised doorbell assets independently of microphone support', async () => {
	state.cameraAudioAssets['front-door'] = {
		twoWayAudio: false,
		quickReplies: [{ id: '2', label: 'Delivery' }],
		chimes: [{ id: 'hall', label: 'Hallway' }]
	};
	try {
		const { container } = await render(LiveVideo, { cameraId: 'front-door', stream: 'main' });
		expect(container.querySelector('[aria-label="Talk to front-door"]')).toBeNull();
		await page.getByLabelText('Play doorbell sound').click();
		await page.getByRole('button', { name: 'Delivery' }).click();
		await page.getByRole('button', { name: 'Hallway' }).click();
		expect(state.playQuickReply).toHaveBeenCalledWith('front-door', '2');
		expect(state.playChime).toHaveBeenCalledWith('front-door', 'hall');
	} finally {
		delete state.cameraAudioAssets['front-door'];
	}
});

describe('Live network estimate diagnostics', () => {
	it('separates saved and applied preview timing from queue pressure and browser jitter', async () => {
		state.timing = create(LiveAudioTimingSchema, {
			configuredOffsetMs: 20,
			appliedOffsetMs: -80,
			preview: true,
			heldVideoBytes: 1200,
			heldVideoFrames: 1,
			capacityDrops: 4n,
			expiredDrops: 2n
		});
		try {
			await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main',
				quality: 'high',
				class: 'h-64 w-full'
			});
			await page.getByRole('button', { name: 'WebRTC stream diagnostics' }).click();
			const dialog = page.getByRole('dialog', { name: 'WebRTC stream diagnostics' });
			for (const text of [
				'Video +80 ms',
				'Saved audio offset',
				'20 ms',
				'Video 1200 B',
				'4 capacity',
				'2 expired',
				'Jitter buffer'
			])
				await expect.element(dialog).toMatchTextContent(text);
		} finally {
			state.timing = undefined;
		}
	});

	it('announces interrupted focused commands beside the control', async () => {
		state.announceFailure = true;
		state.cameraAudioAssets['front-door'] = {
			twoWayAudio: true,
			quickReplies: [],
			chimes: []
		};
		try {
			const view = await render(LiveVideo, { props: { cameraId: 'front-door', stream: 'main' } });
			await page.getByRole('button', { name: 'Talk to front-door' }).click();
			await expect
				.poll(() => view.container.querySelector('p[role="status"]')?.textContent?.trim())
				.toBe('The live connection changed. Check whether the command ran before trying again.');
			await view.unmount();
		} finally {
			delete state.cameraAudioAssets['front-door'];
			state.announceFailure = false;
		}
	});
	it.each([
		[320, null, 'Unknown'],
		[390, 0, '0 bps'],
		[390, 8_000, '8 kbps'],
		[1280, 8_000_000, '8.0 Mbps']
	] as const)(
		'keeps the %ipx session estimate %s distinct from receive rate',
		async (width, estimate, label) => {
			await page.viewport(width, 844);
			state.estimate = estimate;
			state.quality = undefined;
			state.requestedQuality = 'high';
			const { container } = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main',
				quality: 'high',
				class: 'h-64 w-full'
			});
			const video = container.querySelector('video');
			await page.getByRole('button', { name: 'WebRTC stream diagnostics' }).click();
			const dialog = page.getByRole('dialog', { name: 'WebRTC stream diagnostics' });
			await expect.element(dialog).toBeVisible();
			const panel = document.querySelector<HTMLElement>('[data-web-rtc-diagnostics="front-door"]')!;
			const metric = panel.querySelector<HTMLElement>(
				'[data-web-rtc-metric="session-network-estimate"]'
			)!;
			expect(metric).not.toBeNull();
			expect(metric.textContent?.trim()).toBe(label);
			expect(metric.previousElementSibling?.textContent).toBe('Session network estimate');
			expect(
				panel.querySelector('[data-web-rtc-metric="receive-bitrate"]')?.textContent?.trim()
			).toBe('—');
			expect(panel.textContent).not.toContain('Server capacity');
			expect(container.querySelector('video')).toBe(video);
			expect(
				container.querySelector('[data-requested-quality]')?.getAttribute('data-requested-quality')
			).toBe('high');
			const bounds = panel.getBoundingClientRect();
			expect(bounds.left).toBeGreaterThanOrEqual(0);
			expect(bounds.right).toBeLessThanOrEqual(width);
			expect(metric.getBoundingClientRect().right).toBeLessThanOrEqual(bounds.right);
			await userEvent.keyboard('{Escape}');
			await expect
				.element(page.getByRole('button', { name: 'WebRTC stream diagnostics' }))
				.toHaveAttribute('aria-expanded', 'false');
			await expect
				.poll(() => document.querySelector('[data-web-rtc-diagnostics="front-door"]'))
				.toBeNull();
		}
	);

	it.each([
		{
			name: 'unknown estimate',
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'sub',
				selectionReason: LiveQualitySelectionReason.BANDWIDTH_UNKNOWN
			}),
			budget: 'Unknown',
			reason: 'Awaiting network estimate',
			active: 'Sub',
			pending: 'No change'
		},
		{
			name: 'zero allocation and keyframe handover',
			width: 390,
			quality: create(LiveQualityDiagnosticsSchema, {
				allocatedBitrateBps: 0n,
				activeVariantId: 'main',
				pendingVariantId: 'sub',
				selectionReason: LiveQualitySelectionReason.WAITING_KEYFRAME
			}),
			budget: '0 bps',
			reason: 'Waiting for keyframe',
			active: 'Main',
			pending: 'Sub'
		},
		{
			name: 'recovery hold',
			width: 390,
			quality: create(LiveQualityDiagnosticsSchema, {
				allocatedBitrateBps: 4_000_000n,
				activeVariantId: 'sub',
				selectionReason: LiveQualitySelectionReason.UPGRADE_HOLD
			}),
			budget: '4.0 Mbps',
			reason: 'Waiting for stable budget',
			active: 'Sub',
			pending: 'No change'
		},
		{
			name: 'manual High',
			manual: true,
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'main',
				selectionReason: LiveQualitySelectionReason.MANUAL
			}),
			budget: 'Not used for manual',
			reason: 'Manual quality choice',
			active: 'Main',
			pending: 'No change'
		},
		{
			name: 'manual pending keyframe',
			manual: true,
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'sub',
				pendingVariantId: 'main',
				selectionReason: LiveQualitySelectionReason.WAITING_KEYFRAME
			}),
			budget: 'Not used for manual',
			reason: 'Waiting for keyframe',
			active: 'Sub',
			pending: 'Main'
		},
		{
			name: 'single native variant',
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'sub',
				selectionReason: LiveQualitySelectionReason.SINGLE_VARIANT
			}),
			budget: 'Single variant',
			reason: 'Only one compatible variant',
			active: 'Sub',
			pending: 'No change'
		},
		{
			name: 'fixed delivery',
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				activeVariantId: 'main',
				selectionReason: LiveQualitySelectionReason.FIXED_DELIVERY
			}),
			budget: 'Fixed delivery',
			reason: 'Fixed delivery',
			active: 'Main',
			pending: 'No change'
		},
		{
			name: 'future telemetry',
			width: 320,
			quality: create(LiveQualityDiagnosticsSchema, {
				allocatedBitrateBps: 18_446_744_073_709_551_615n,
				activeVariantId: 'future',
				pendingVariantId: 'future',
				selectionReason: 999 as LiveQualitySelectionReason
			}),
			budget: 'Unknown',
			reason: 'Unavailable',
			active: 'Unavailable',
			pending: 'Unavailable'
		},
		{
			name: 'older server',
			width: 320,
			quality: undefined,
			budget: 'Unavailable',
			reason: 'Unavailable',
			active: 'Main',
			pending: 'No change'
		}
	])('shows $name without changing playback or overflowing $width px', async (scene) => {
		await page.viewport(scene.width, 844);
		state.estimate = null;
		state.quality = scene.quality;
		state.requestedQuality = 'manual' in scene && scene.manual ? 'high' : 'auto';
		const { container } = await render(LiveVideo, {
			cameraId: 'front-door',
			stream: 'main',
			quality: state.requestedQuality,
			class: 'h-64 w-full'
		});
		const video = container.querySelector('video');
		await page.getByRole('button', { name: 'WebRTC stream diagnostics' }).click();
		await expect
			.element(page.getByRole('dialog', { name: 'WebRTC stream diagnostics' }))
			.toBeVisible();
		const panel = document.querySelector<HTMLElement>('[data-web-rtc-diagnostics="front-door"]')!;
		for (const [metric, expected] of [
			['allocated-bitrate', scene.budget],
			['quality-reason', scene.reason],
			['active-stream', scene.active],
			['pending-stream', scene.pending]
		]) {
			const value = panel.querySelector<HTMLElement>(`[data-web-rtc-metric="${metric}"]`)!;
			expect(value).not.toBeNull();
			expect(value.textContent?.trim()).toBe(expected);
			expect(value.getBoundingClientRect().right).toBeLessThanOrEqual(scene.width);
		}
		expect(container.querySelector('video')).toBe(video);
		expect(
			container.querySelector('[data-requested-quality]')?.getAttribute('data-requested-quality')
		).toBe(state.requestedQuality);
		expect(panel.getBoundingClientRect().left).toBeGreaterThanOrEqual(0);
		expect(panel.getBoundingClientRect().right).toBeLessThanOrEqual(scene.width);
		const dialogBounds = panel.closest('[role="dialog"]')!.getBoundingClientRect();
		expect(dialogBounds.top).toBeGreaterThanOrEqual(0);
		expect(dialogBounds.bottom).toBeLessThanOrEqual(844);
	});
});

describe('Live frame readiness cover', () => {
	function canvasStream(color: string): MediaStream {
		const canvas = document.createElement('canvas');
		canvas.width = 64;
		canvas.height = 36;
		const context = canvas.getContext('2d')!;
		context.fillStyle = color;
		context.fillRect(0, 0, canvas.width, canvas.height);
		return canvas.captureStream(15);
	}

	it('covers video pixels until requestVideoFrameCallback fires and re-covers when stream changes', async () => {
		const firstStream = canvasStream('#00ff00');
		const secondStream = canvasStream('#0000ff');
		const currentTrack = $state<Partial<LivePeerTrack>>({
			status: 'live',
			subscribed: true,
			requestedQuality: 'low',
			activeStream: 'sub',
			stream: firstStream
		});
		state.trackOverride = () => currentTrack;
		const presented = vi.fn();
		try {
			const { container, unmount } = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'sub',
				class: 'h-48 w-80',
				onframepresented: presented
			});
			const video = container.querySelector('video')!;
			expect(container.querySelector('[data-live-frame-pending]')).not.toBeNull();
			const initialRect = video.getBoundingClientRect();
			expect(initialRect.width).toBeGreaterThan(0);
			expect(initialRect.height).toBeGreaterThan(0);

			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).toBeNull();
			expect(presented).toHaveBeenCalled();
			const readyRect = video.getBoundingClientRect();
			expect(readyRect.width).toBe(initialRect.width);
			expect(readyRect.height).toBe(initialRect.height);

			currentTrack.stream = secondStream;
			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).not.toBeNull();
			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).toBeNull();
			expect(video.getBoundingClientRect().width).toBe(initialRect.width);
			expect(video.getBoundingClientRect().height).toBe(initialRect.height);

			await unmount();
		} finally {
			state.trackOverride = null;
			for (const track of [...firstStream.getTracks(), ...secondStream.getTracks()]) track.stop();
		}
	});

	it.each(['loadeddata', 'timeupdate'] as const)(
		'clears the pending frame cover on %s when requestVideoFrameCallback is absent',
		async (eventName) => {
			const stream = new MediaStream();
			const currentTrack = $state<Partial<LivePeerTrack>>({
				status: 'live',
				subscribed: true,
				requestedQuality: 'low',
				activeStream: 'sub',
				stream
			});
			state.trackOverride = () => currentTrack;
			const originalDescriptor = Object.getOwnPropertyDescriptor(
				HTMLVideoElement.prototype,
				'requestVideoFrameCallback'
			);
			Object.defineProperty(HTMLVideoElement.prototype, 'requestVideoFrameCallback', {
				configurable: true,
				value: undefined
			});
			const presented = vi.fn();
			try {
				const { container, unmount } = await render(LiveVideo, {
					cameraId: 'front-door',
					stream: 'sub',
					class: 'h-48 w-80',
					onframepresented: presented
				});
				const video = container.querySelector('video')!;
				expect(container.querySelector('[data-live-frame-pending]')).not.toBeNull();
				Object.defineProperties(video, {
					videoWidth: { configurable: true, value: 640 },
					videoHeight: { configurable: true, value: 360 }
				});
				video.dispatchEvent(new Event(eventName));
				await expect.poll(() => container.querySelector('[data-live-frame-pending]')).toBeNull();
				expect(presented).toHaveBeenCalledWith({
					width: 640,
					height: 360,
					stream: 'sub',
					status: 'live'
				});
				await unmount();
			} finally {
				if (originalDescriptor) {
					Object.defineProperty(
						HTMLVideoElement.prototype,
						'requestVideoFrameCallback',
						originalDescriptor
					);
				}
				state.trackOverride = null;
			}
		}
	);

	it('makes queued and unavailable overlays pointer-events-none and suppresses Queued in filmstrip mode', async () => {
		state.trackOverride = () => ({
			status: 'queued',
			subscribed: false,
			requestedQuality: 'low',
			activeStream: 'sub',
			estimatedBitrateBps: null
		});
		try {
			const withOverlay = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'sub',
				class: 'h-24 w-44'
			});
			const queuedLabel = Array.from(withOverlay.container.querySelectorAll('span')).find(
				(el) => el.textContent?.trim() === 'Queued'
			);
			expect(queuedLabel).toBeTruthy();
			expect(queuedLabel?.parentElement?.className).toContain('pointer-events-none');
			await withOverlay.unmount();

			const filmstrip = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'sub',
				class: 'h-24 w-44',
				showQueuedOverlay: false,
				fallbackFrameUrl: 'data:image/gif;base64,R0lGODlhAQABAAAAACw='
			});
			const texts = Array.from(filmstrip.container.querySelectorAll('span')).map((el) =>
				el.textContent?.trim()
			);
			expect(texts).not.toContain('Queued');
			expect(texts).not.toContain('RESTORING');
			expect(filmstrip.container.querySelector('[data-peek-cached-frame]')).not.toBeNull();
			await filmstrip.unmount();
		} finally {
			state.trackOverride = null;
		}
	});

	it('layers freshly captured frozen frames above stale fallback frames when evicted', async () => {
		const canvas = document.createElement('canvas');
		canvas.width = 64;
		canvas.height = 36;
		const context = canvas.getContext('2d')!;
		context.fillStyle = '#00ff00';
		context.fillRect(0, 0, canvas.width, canvas.height);
		const stream = canvas.captureStream(15);
		const currentTrack = $state<Partial<LivePeerTrack>>({
			status: 'live',
			subscribed: true,
			requestedQuality: 'low',
			activeStream: 'sub',
			stream
		});
		state.trackOverride = () => currentTrack;
		try {
			const { container, unmount } = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'sub',
				class: 'h-24 w-44',
				showQueuedOverlay: false,
				fallbackFrameUrl: 'data:image/gif;base64,R0lGODlhAQABAAAAACw='
			});
			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).toBeNull();

			currentTrack.status = 'queued';
			currentTrack.subscribed = false;
			currentTrack.stream = undefined;

			await expect
				.poll(() =>
					Array.from(container.querySelectorAll('img')).find((img) =>
						img.getAttribute('src')?.startsWith('blob:')
					)
				)
				.toBeDefined();
			const cachedImg = container.querySelector<HTMLImageElement>('[data-peek-cached-frame]')!;
			const frozenImg = Array.from(container.querySelectorAll('img')).find((img) =>
				img.getAttribute('src')?.startsWith('blob:')
			)!;
			expect(Number(getComputedStyle(frozenImg).zIndex)).toBeGreaterThan(
				Number(getComputedStyle(cachedImg).zIndex)
			);
			await unmount();
		} finally {
			state.trackOverride = null;
			for (const track of stream.getTracks()) track.stop();
		}
	});

	it('keeps the frozen frame visible across resubscription and playing until a new frame paints', async () => {
		const liveStream = canvasStream('#00ff00');
		const emptyStream = new MediaStream();
		const currentTrack = $state<Partial<LivePeerTrack>>({
			status: 'live',
			subscribed: true,
			requestedQuality: 'low',
			activeStream: 'sub',
			stream: liveStream
		});
		state.trackOverride = () => currentTrack;
		try {
			const { container, unmount } = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'sub',
				class: 'h-24 w-44',
				showQueuedOverlay: false,
				standbyLabel: 'Garage',
				fallbackFrameUrl: 'data:image/gif;base64,R0lGODlhAQABAAAAACw='
			});
			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).toBeNull();

			currentTrack.status = 'queued';
			currentTrack.subscribed = false;
			currentTrack.stream = undefined;

			const findFrozen = () =>
				Array.from(container.querySelectorAll('img')).find((img) =>
					img.getAttribute('src')?.startsWith('blob:')
				);
			await expect.poll(findFrozen).toBeDefined();
			const capturedSrc = findFrozen()!.getAttribute('src');

			// Resubscribing marks status live before any new frame decodes; keep the frozen frame up.
			currentTrack.status = 'live';
			currentTrack.subscribed = true;
			currentTrack.stream = emptyStream;
			await expect.poll(() => container.querySelector('[data-live-frame-pending]')).not.toBeNull();
			expect(findFrozen()?.getAttribute('src')).toBe(capturedSrc);
			expect(container.querySelector('[data-live-filmstrip-standby]')).toBeNull();

			// Early playing events must not revoke the frozen frame before requestVideoFrameCallback.
			const videoEl = container.querySelector('video')!;
			videoEl.dispatchEvent(new Event('playing'));
			expect(findFrozen()?.getAttribute('src')).toBe(capturedSrc);

			// Evicting before a new frame decodes keeps the last valid frozen frame instead of Standby.
			currentTrack.status = 'queued';
			currentTrack.subscribed = false;
			currentTrack.stream = undefined;
			await expect.poll(() => videoEl.srcObject).toBeNull();
			expect(findFrozen()?.getAttribute('src')).toBe(capturedSrc);
			expect(container.querySelector('[data-live-filmstrip-standby]')).toBeNull();
			await unmount();
		} finally {
			state.trackOverride = null;
			for (const track of liveStream.getTracks()) track.stop();
		}
	});

	it('mutes and clears audio unless audioEnabled and track audio are both active', async () => {
		const context = new AudioContext();
		const destination = context.createMediaStreamDestination();
		const audioStream = destination.stream;
		const currentTrack = $state<Partial<LivePeerTrack>>({
			status: 'live',
			subscribed: true,
			requestedQuality: 'low',
			activeStream: 'sub',
			audioEnabled: true,
			audioStream
		});
		state.trackOverride = () => currentTrack;
		try {
			const overview = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'sub'
			});
			const overviewAudio = overview.container.querySelector<HTMLAudioElement>('audio')!;
			expect(overviewAudio.muted).toBe(true);
			expect(overviewAudio.srcObject).toBeNull();
			await overview.unmount();

			const focused = await render(LiveVideo, {
				cameraId: 'annke-15',
				stream: 'main',
				audioEnabled: true
			});
			const focusedAudio = focused.container.querySelector<HTMLAudioElement>('audio')!;
			await expect.poll(() => focusedAudio.srcObject).toBe(audioStream);
			expect(focusedAudio.muted).toBe(false);

			currentTrack.audioEnabled = false;
			await expect.poll(() => focusedAudio.srcObject).toBeNull();
			expect(focusedAudio.muted).toBe(true);
			await focused.unmount();
		} finally {
			state.trackOverride = null;
			for (const track of audioStream.getTracks()) track.stop();
			await context.close();
		}
	});

	it('scopes talkback active state per target, surfaces talkbackError, and enforces >=44px mobile controls in digitalZoom mode', async () => {
		state.cameraAudioAssets['front-door'] = {
			twoWayAudio: true,
			quickReplies: [],
			chimes: []
		};
		state.cameraAudioAssets['garden'] = {
			twoWayAudio: true,
			quickReplies: [],
			chimes: []
		};
		state.talkbackTargetCameraId = 'front-door';
		state.talkbackError = 'Camera speaker busy';
		try {
			await page.viewport(390, 844);
			const front = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main',
				digitalZoom: true
			});
			const garden = await render(LiveVideo, {
				cameraId: 'garden',
				stream: 'main',
				digitalZoom: true
			});
			expect(
				front.container.querySelector('[aria-label="Stop talkback to front-door"]')
			).not.toBeNull();
			expect(garden.container.querySelector('[aria-label="Talk to garden"]')).not.toBeNull();
			state.cameraAudioAssets['192.0.2.55'] = {
				twoWayAudio: true,
				quickReplies: [],
				chimes: []
			};
			const named = await render(LiveVideo, {
				cameraId: '192.0.2.55',
				cameraName: 'Patio Camera',
				stream: 'main',
				digitalZoom: true
			});
			expect(named.container.querySelector('[aria-label="Talk to Patio Camera"]')).not.toBeNull();
			await named.unmount();
			expect(front.container.querySelector('p[role="status"]')?.textContent?.trim()).toBe(
				'Camera speaker busy'
			);
			const talkButton = front.container
				.querySelector('[aria-label="Stop talkback to front-door"]')!
				.getBoundingClientRect();
			expect(talkButton.height).toBeGreaterThanOrEqual(44);
			expect(talkButton.width).toBeGreaterThanOrEqual(44);
			await front.unmount();
			await garden.unmount();
		} finally {
			delete state.cameraAudioAssets['front-door'];
			delete state.cameraAudioAssets['garden'];
			delete state.cameraAudioAssets['192.0.2.55'];
			state.talkbackTargetCameraId = null;
			state.talkbackError = null;
		}
	});

	it('shows camera standby and unavailable labels on un-captured filmstrip thumbnails', async () => {
		for (const [trackStatus, expectedLabel] of [
			['queued', 'Standby'],
			['unavailable', 'Unavailable']
		] as const) {
			state.trackOverride = () => ({
				status: trackStatus,
				subscribed: false,
				requestedQuality: 'auto',
				activeStream: 'sub',
				estimatedBitrateBps: null
			});
			try {
				const rendered = await render(LiveVideo, {
					cameraId: 'cam-3',
					stream: 'sub',
					standbyLabel: 'Backyard',
					showDiagnostics: false,
					showFreshness: false
				});
				const overlay = rendered.container.querySelector('[data-live-filmstrip-standby]');
				expect(overlay?.getAttribute('data-live-filmstrip-standby')).toBe(trackStatus);
				expect(overlay?.textContent).toContain('Backyard');
				expect(overlay?.textContent).toContain(expectedLabel);
				await rendered.unmount();
			} finally {
				state.trackOverride = null;
			}
		}
	});

	it('reports autoplay-blocked audio when play() rejects and clears it on pointerdown retry', async () => {
		const context = new AudioContext();
		const destination = context.createMediaStreamDestination();
		const audioStream = destination.stream;
		let rejectPlay = true;
		const playSpy = vi.spyOn(HTMLMediaElement.prototype, 'play').mockImplementation(function (
			this: HTMLMediaElement
		) {
			if (this.tagName === 'AUDIO' && rejectPlay) {
				return Promise.reject(new DOMException('Autoplay blocked', 'NotAllowedError'));
			}
			return Promise.resolve();
		});
		const blockedChanges: boolean[] = [];
		state.trackOverride = () => ({
			status: 'live',
			subscribed: true,
			requestedQuality: 'auto',
			activeStream: 'main',
			audioEnabled: true,
			audioStream
		});
		try {
			const view = await render(LiveVideo, {
				cameraId: 'cam-15',
				stream: 'main',
				audioEnabled: true,
				onaudioautoplayblocked: (blocked) => blockedChanges.push(blocked)
			});
			await expect.poll(() => blockedChanges.at(-1)).toBe(true);

			rejectPlay = false;
			const audio = view.container.querySelector<HTMLAudioElement>('audio')!;
			Object.defineProperty(audio, 'paused', { configurable: true, get: () => false });
			view.container
				.querySelector<HTMLElement>('[data-camera-id="cam-15"]')!
				.dispatchEvent(new PointerEvent('pointerdown', { bubbles: true }));
			await expect.poll(() => blockedChanges.at(-1)).toBe(false);
			await view.unmount();
		} finally {
			playSpy.mockRestore();
			state.trackOverride = null;
			for (const track of audioStream.getTracks()) track.stop();
			await context.close();
		}
	});

	it('uses theme-appropriate bg-ground stage framing in digitalZoom mode and keeps Camera info dl labels separated', async () => {
		await page.viewport(1440, 900);
		state.timing = create(LiveAudioTimingSchema, {
			configuredOffsetMs: 0,
			appliedOffsetMs: 0,
			preview: false,
			heldAudioBytes: 0,
			heldVideoBytes: 0,
			heldVideoFrames: 0,
			capacityDrops: 0n,
			expiredDrops: 0n
		});
		try {
			const view = await render(LiveVideo, {
				cameraId: 'cam-121',
				stream: 'main',
				digitalZoom: true,
				diagnosticsLabel: 'Deck',
				class: 'size-full'
			});
			const root = view.container.querySelector<HTMLElement>('[data-camera-id="cam-121"]')!;
			expect(root.className).toContain('bg-ground');
			expect(root.className).not.toContain('bg-video');

			await page.getByRole('button', { name: 'Deck camera information' }).click();
			const dialog = page.getByRole('dialog', { name: 'Deck camera information' });
			await expect.element(dialog).toBeVisible();
			const dl = document.querySelector<HTMLElement>('[data-web-rtc-diagnostics="cam-121"] dl')!;
			expect(dl.className).toContain('grid-cols-[auto_minmax(0,1fr)]');
			const dtLabels = [...dl.querySelectorAll('dt')];
			const resolutionDt = dtLabels.find((el) => el.textContent?.trim() === 'Resolution')!;
			const resolutionDd = resolutionDt.nextElementSibling as HTMLElement;
			expect(resolutionDt.getBoundingClientRect().right).toBeLessThan(
				resolutionDd.getBoundingClientRect().left + 1
			);
			const contentBounds = dialog.element().getBoundingClientRect();
			expect(contentBounds.height).toBeLessThanOrEqual(900 * 0.7 + 2);
			await view.unmount();
		} finally {
			state.timing = undefined;
		}
	});

	it('labels half-duplex talkback and triggers forceStopTalkback from alert banner', async () => {
		state.cameraAudioAssets['front-door'] = {
			twoWayAudio: true,
			talkbackDuplex: 'half',
			quickReplies: [],
			chimes: []
		};
		state.talkbackError = 'Talkback is already owned by another session';
		try {
			await page.viewport(1440, 900);
			const view = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main'
			});
			const talkBtn = view.container.querySelector(
				'[aria-label="Talk to front-door (half-duplex)"]'
			);
			expect(talkBtn).not.toBeNull();
			await page.getByRole('button', { name: 'Force stop' }).click();
			expect(state.forceStopTalkback).toHaveBeenCalledTimes(1);
			await view.unmount();

			// Unrelated talkback errors (such as quick-reply failures) should not show Force stop.
			state.talkbackError = 'Quick-reply clip failed on camera';
			const view2 = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main'
			});
			expect(view2.container.textContent).toContain('Quick-reply clip failed on camera');
			expect(
				Array.from(view2.container.querySelectorAll('button')).some((btn) =>
					btn.textContent?.includes('Force stop')
				)
			).toBe(false);
			await view2.unmount();
		} finally {
			state.talkbackError = null;
			delete state.cameraAudioAssets['front-door'];
		}
	});
});

describe('Live stream stall monitor', () => {
	it('nudges paused live video at >=6s and requests track recovery at >=12s', async () => {
		const stream = new MediaStream();
		state.noteTrackActivity.mockReset();
		state.recoverStalledTrack.mockReset();
		state.trackOverride = () => ({
			status: 'live',
			subscribed: true,
			stream,
			requestedQuality: 'high',
			activeStream: 'main'
		});
		const playSpy = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined);
		vi.useFakeTimers();
		try {
			const view = await render(LiveVideo, { cameraId: 'front-door', stream: 'main' });
			const videoEl = view.container.querySelector('video')!;
			Object.defineProperty(videoEl, 'paused', { configurable: true, get: () => true });
			const initialPlayCalls = playSpy.mock.calls.length;

			await vi.advanceTimersByTimeAsync(5_500);
			expect(playSpy.mock.calls.length).toBe(initialPlayCalls);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();

			await vi.advanceTimersByTimeAsync(1_000);
			expect(playSpy.mock.calls.length).toBe(initialPlayCalls + 1);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();

			await vi.advanceTimersByTimeAsync(6_000);
			expect(state.recoverStalledTrack).toHaveBeenCalledWith('front-door');
			await view.unmount();
		} finally {
			vi.useRealTimers();
			playSpy.mockRestore();
			state.trackOverride = null;
		}
	});

	it('notes activity on frames and suppresses stall recovery when suspended, active, or hidden', async () => {
		const stream = new MediaStream();
		state.noteTrackActivity.mockReset();
		state.recoverStalledTrack.mockReset();
		state.trackOverride = () => ({
			status: 'live',
			subscribed: true,
			stream,
			requestedQuality: 'high',
			activeStream: 'main'
		});
		const playSpy = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined);
		vi.useFakeTimers();
		try {
			const suspendedView = await render(LiveVideo, {
				cameraId: 'battery-cam',
				stream: 'main',
				suspensionReason: 'Sleeping to conserve battery'
			});
			await vi.advanceTimersByTimeAsync(15_000);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();
			await suspendedView.unmount();

			const activeView = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main'
			});
			const videoEl = activeView.container.querySelector('video')!;
			Object.defineProperty(videoEl, 'videoWidth', { configurable: true, get: () => 1280 });
			Object.defineProperty(videoEl, 'videoHeight', { configurable: true, get: () => 720 });
			await vi.advanceTimersByTimeAsync(8_000);
			videoEl.dispatchEvent(new Event('playing'));
			expect(state.noteTrackActivity).toHaveBeenCalledWith('front-door');
			await vi.advanceTimersByTimeAsync(8_000);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();

			const hiddenSpy = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
			await vi.advanceTimersByTimeAsync(15_000);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();
			hiddenSpy.mockRestore();
			await activeView.unmount();
		} finally {
			vi.useRealTimers();
			playSpy.mockRestore();
			state.trackOverride = null;
		}
	});

	it('rebaselines stall detection on stream reattach and keeps honest frameAgeSeconds across tab hide/show', async () => {
		const stream1 = new MediaStream();
		const stream2 = new MediaStream();
		const reactiveTrack = $state<{ current: Partial<LivePeerTrack> }>({
			current: {
				status: 'live',
				subscribed: true,
				stream: stream1,
				requestedQuality: 'high',
				activeStream: 'main'
			}
		});
		state.noteTrackActivity.mockReset();
		state.recoverStalledTrack.mockReset();
		state.trackOverride = () => reactiveTrack.current;
		const playSpy = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined);
		let visibility: DocumentVisibilityState = 'visible';
		const visibilitySpy = vi
			.spyOn(document, 'visibilityState', 'get')
			.mockImplementation(() => visibility);
		vi.useFakeTimers();
		try {
			const view = await render(LiveVideo, {
				cameraId: 'front-door',
				stream: 'main',
				showFreshness: true
			});
			const videoEl = view.container.querySelector('video')!;
			Object.defineProperty(videoEl, 'videoWidth', { configurable: true, get: () => 1280 });
			Object.defineProperty(videoEl, 'videoHeight', { configurable: true, get: () => 720 });

			// Frame arrives at t=1s, then stream drops / goes dark for 15s (lastPresentedFrameAt=1s).
			await vi.advanceTimersByTimeAsync(1_000);
			videoEl.dispatchEvent(new Event('playing'));
			reactiveTrack.current = {
				...reactiveTrack.current,
				status: 'connecting',
				subscribed: false,
				stream: null
			};
			await vi.advanceTimersByTimeAsync(15_000);

			// Switching tab hidden->visible must NOT reset frameAgeSeconds back to 0s.
			visibility = 'hidden';
			document.dispatchEvent(new Event('visibilitychange'));
			await vi.advanceTimersByTimeAsync(2_000);
			visibility = 'visible';
			document.dispatchEvent(new Event('visibilitychange'));
			await vi.advanceTimersByTimeAsync(500);
			expect(view.container.textContent).toContain('Frame 17s old');

			// Reattaching a new MediaStream gives a fresh 12s grace window (no false stall at 500ms or 5s).
			state.recoverStalledTrack.mockReset();
			reactiveTrack.current = {
				...reactiveTrack.current,
				status: 'live',
				subscribed: true,
				stream: stream2
			};
			await vi.advanceTimersByTimeAsync(5_000);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();

			await view.unmount();
		} finally {
			vi.useRealTimers();
			visibilitySpy.mockRestore();
			playSpy.mockRestore();
			state.trackOverride = null;
		}
	});

	it('suppresses stall recovery inside aria-hidden or inert wall containers', async () => {
		const stream = new MediaStream();
		state.recoverStalledTrack.mockReset();
		state.trackOverride = () => ({
			status: 'live',
			subscribed: true,
			stream,
			requestedQuality: 'low',
			activeStream: 'sub'
		});
		const playSpy = vi.spyOn(HTMLMediaElement.prototype, 'play').mockResolvedValue(undefined);
		const hiddenHost = document.createElement('div');
		hiddenHost.setAttribute('aria-hidden', 'true');
		document.body.append(hiddenHost);
		vi.useFakeTimers();
		try {
			const view = await render(LiveVideo, {
				target: hiddenHost,
				props: { cameraId: 'front-door', stream: 'sub' }
			});
			await vi.advanceTimersByTimeAsync(15_000);
			expect(state.recoverStalledTrack).not.toHaveBeenCalled();
			await view.unmount();
		} finally {
			vi.useRealTimers();
			hiddenHost.remove();
			playSpy.mockRestore();
			state.trackOverride = null;
		}
	});
});
