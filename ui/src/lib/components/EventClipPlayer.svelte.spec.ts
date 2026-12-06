import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';

const clientMock = vi.hoisted(() => ({
	openStoredMedia: vi.fn()
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => clientMock
}));

import EventClipPlayer from './EventClipPlayer.svelte';

const createdUrls: string[] = [];

function mediaSourceUrl(): string {
	const url = URL.createObjectURL(new MediaSource());
	createdUrls.push(url);
	return url;
}

function fakePlayback(url = mediaSourceUrl(), anchorTimeMs = Date.UTC(2026, 0, 1, 12)) {
	let errorListener: ((message: string) => void) | undefined;
	return {
		id: 'stored-1',
		sourceId: 'argus-solar',
		streamId: 'main' as const,
		url,
		anchorTimeMs,
		initialOffsetSeconds: 0,
		error: null,
		onError: (listener: (message: string) => void) => {
			errorListener = listener;
			return () => {
				errorListener = undefined;
			};
		},
		observe: vi.fn(),
		close: vi.fn(async () => undefined),
		emitError: (message: string) => errorListener?.(message)
	};
}

describe('EventClipPlayer', () => {
	afterEach(() => {
		clientMock.openStoredMedia.mockReset();
		vi.useRealTimers();
		while (createdUrls.length > 0) {
			URL.revokeObjectURL(createdUrls.pop()!);
		}
	});

	it('opens stored media with exact event span, falls back to sub, and calls onended', async () => {
		const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);
		const endMs = startMs + 14_000;
		const playback = fakePlayback(mediaSourceUrl(), startMs);
		clientMock.openStoredMedia
			.mockRejectedValueOnce(new Error('main unavailable'))
			.mockResolvedValueOnce(playback);

		const onended = vi.fn();
		const { container, unmount } = await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: startMs,
			endTimeMs: endMs,
			muted: true,
			onended
		});

		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalledTimes(2));
		expect(clientMock.openStoredMedia).toHaveBeenNthCalledWith(
			1,
			expect.objectContaining({
				sourceId: 'argus-solar',
				streamId: 'main',
				timestampMs: startMs,
				endTimeMs: endMs,
				playing: true
			})
		);
		expect(clientMock.openStoredMedia).toHaveBeenNthCalledWith(
			2,
			expect.objectContaining({
				sourceId: 'argus-solar',
				streamId: 'sub',
				timestampMs: startMs,
				endTimeMs: endMs,
				playing: true
			})
		);

		await tick();
		const video = container.querySelector<HTMLVideoElement>('video')!;
		expect(video).not.toBeNull();
		video.dispatchEvent(new Event('ended'));
		expect(onended).toHaveBeenCalledTimes(1);

		await unmount();
		await vi.waitFor(() => expect(playback.close).toHaveBeenCalledTimes(1));
	});

	it('pads point events, enforces maxPlayDurationMs, and calls onunavailable when streams fail', async () => {
		const pointStartMs = Date.UTC(2026, 0, 1, 12, 0, 10);
		const playback = fakePlayback(mediaSourceUrl(), pointStartMs - 3_000);
		clientMock.openStoredMedia.mockResolvedValueOnce(playback);
		const onended = vi.fn();
		vi.useFakeTimers();

		await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: pointStartMs,
			endTimeMs: null,
			maxPlayDurationMs: 5_000,
			onended
		});

		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalledTimes(1));
		expect(clientMock.openStoredMedia).toHaveBeenCalledWith(
			expect.objectContaining({
				timestampMs: pointStartMs - 3_000,
				endTimeMs: pointStartMs + 15_000
			})
		);
		await vi.advanceTimersByTimeAsync(5_000);
		expect(onended).toHaveBeenCalledTimes(1);

		clientMock.openStoredMedia.mockReset();
		clientMock.openStoredMedia.mockRejectedValue(new Error('missing clip'));
		const onunavailable = vi.fn();
		await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: Date.UTC(2025, 0, 1, 0, 0, 0),
			endTimeMs: Date.UTC(2025, 0, 1, 0, 0, 12),
			onunavailable
		});
		await vi.waitFor(() => expect(onunavailable).toHaveBeenCalledTimes(1));
	});

	it('closes main and retries sub when main fails asynchronously before presentation', async () => {
		const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);
		const endMs = startMs + 10_000;
		const mainPlayback = fakePlayback(mediaSourceUrl(), startMs);
		const subPlayback = { ...fakePlayback(mediaSourceUrl(), startMs), streamId: 'sub' as const };
		clientMock.openStoredMedia
			.mockResolvedValueOnce(mainPlayback)
			.mockResolvedValueOnce(subPlayback);
		const onunavailable = vi.fn();
		const onended = vi.fn();

		const { container, unmount } = await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: startMs,
			endTimeMs: endMs,
			onunavailable,
			onended
		});

		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalledTimes(1));
		mainPlayback.emitError('H.265 MediaSource unsupported');

		await vi.waitFor(() => expect(mainPlayback.close).toHaveBeenCalledTimes(1));
		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalledTimes(2));
		expect(onunavailable).not.toHaveBeenCalled();

		await tick();
		container.querySelector('video')!.dispatchEvent(new Event('ended'));
		expect(onended).toHaveBeenCalledTimes(1);

		await unmount();
		await vi.waitFor(() => expect(subPlayback.close).toHaveBeenCalledTimes(1));
	});

	it('pauses at clipWindow end and resets finished on seeked and play for native replay', async () => {
		const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);
		const endMs = startMs + 5_000;
		const playback = fakePlayback(mediaSourceUrl(), startMs);
		clientMock.openStoredMedia.mockResolvedValueOnce(playback);
		const onended = vi.fn();

		const { container } = await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: startMs,
			endTimeMs: endMs,
			controls: true,
			onended
		});

		await vi.waitFor(() => expect(container.querySelector('video')).not.toBeNull());
		const video = container.querySelector('video')!;
		let currentTime = 0;
		let paused = false;
		const pauseSpy = vi.fn(() => {
			paused = true;
		});
		Object.defineProperty(video, 'currentTime', {
			configurable: true,
			get: () => currentTime,
			set: (value: number) => {
				currentTime = value;
			}
		});
		Object.defineProperty(video, 'paused', { configurable: true, get: () => paused });
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_CURRENT_DATA
		});
		video.pause = pauseSpy;

		currentTime = 4.9;
		video.dispatchEvent(new Event('timeupdate'));
		expect(onended).toHaveBeenCalledTimes(1);
		expect(pauseSpy).toHaveBeenCalledTimes(1);

		currentTime = 1.0;
		video.dispatchEvent(new Event('seeked'));
		paused = false;
		video.dispatchEvent(new Event('play'));
		currentTime = 2.0;
		video.dispatchEvent(new Event('timeupdate'));
		expect(playback.observe).toHaveBeenLastCalledWith(2.0);
	});

	it('falls back to sub on video element error and finishes with ended after presentation', async () => {
		const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);
		const endMs = startMs + 10_000;
		const mainPlayback = fakePlayback(mediaSourceUrl(), startMs);
		const subPlayback = { ...fakePlayback(mediaSourceUrl(), startMs), streamId: 'sub' as const };
		clientMock.openStoredMedia
			.mockResolvedValueOnce(mainPlayback)
			.mockResolvedValueOnce(subPlayback);
		const onunavailable = vi.fn();
		const onended = vi.fn();

		const { container } = await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: startMs,
			endTimeMs: endMs,
			onunavailable,
			onended
		});

		await vi.waitFor(() => expect(container.querySelector('video')).not.toBeNull());
		container.querySelector('video')!.dispatchEvent(new Event('error'));
		await vi.waitFor(() => expect(mainPlayback.close).toHaveBeenCalledTimes(1));
		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalledTimes(2));
		expect(onunavailable).not.toHaveBeenCalled();

		await tick();
		const subVideo = container.querySelector('video')!;
		subVideo.dispatchEvent(new Event('loadeddata'));
		subVideo.dispatchEvent(new Event('error'));
		expect(onended).toHaveBeenCalledTimes(1);
		expect(onunavailable).not.toHaveBeenCalled();
	});

	it('waits until video.buffered is populated before latching initialOffsetApplied', async () => {
		const startMs = Date.UTC(2026, 0, 1, 12, 0, 0);
		const endMs = startMs + 10_000;
		const playback = { ...fakePlayback(mediaSourceUrl(), startMs), initialOffsetSeconds: 0.5 };
		clientMock.openStoredMedia.mockResolvedValueOnce(playback);

		const { container } = await render(EventClipPlayer, {
			sourceId: 'argus-solar',
			startTimeMs: startMs,
			endTimeMs: endMs
		});

		await vi.waitFor(() => expect(container.querySelector('video')).not.toBeNull());
		const video = container.querySelector('video')!;
		let currentTime = 0;
		let bufferedLength = 0;
		Object.defineProperty(video, 'currentTime', {
			configurable: true,
			get: () => currentTime,
			set: (value: number) => {
				currentTime = value;
			}
		});
		Object.defineProperty(video, 'readyState', {
			configurable: true,
			value: HTMLMediaElement.HAVE_METADATA
		});
		Object.defineProperty(video, 'duration', { configurable: true, value: 10 });
		Object.defineProperty(video, 'buffered', {
			configurable: true,
			get: () => ({
				length: bufferedLength,
				start: () => 2.2,
				end: () => 5.0
			})
		});

		video.dispatchEvent(new Event('loadedmetadata'));
		expect(currentTime).toBe(0.5);

		bufferedLength = 1;
		video.dispatchEvent(new Event('progress'));
		expect(currentTime).toBe(2.2);
	});
});
