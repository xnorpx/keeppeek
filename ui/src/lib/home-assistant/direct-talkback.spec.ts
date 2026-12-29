import { afterEach, describe, expect, it, vi } from 'vitest';
import { DirectTalkbackController } from './direct-talkback';

type FakeTrack = {
	stop: ReturnType<typeof vi.fn>;
};

function makeFakeStream(trackCount = 1) {
	const tracks: FakeTrack[] = Array.from({ length: trackCount }, () => ({ stop: vi.fn() }));
	const stream = {
		getAudioTracks: () => tracks,
		getTracks: () => tracks
	} as unknown as MediaStream;
	return { stream, tracks };
}

function makeFakeTransceiver(replaceTrack = vi.fn(async () => undefined)) {
	return {
		sender: { replaceTrack }
	} as unknown as RTCRtpTransceiver;
}

const originalMediaDevices = Object.getOwnPropertyDescriptor(navigator, 'mediaDevices');

function setGetUserMedia(fn: (() => Promise<MediaStream>) | undefined): void {
	Object.defineProperty(navigator, 'mediaDevices', {
		value: fn ? { getUserMedia: fn } : undefined,
		configurable: true
	});
}

afterEach(() => {
	if (originalMediaDevices) {
		Object.defineProperty(navigator, 'mediaDevices', originalMediaDevices);
	} else {
		Object.defineProperty(navigator, 'mediaDevices', {
			value: undefined,
			configurable: true
		});
	}
});

describe('DirectTalkbackController', () => {
	it('rejects start before transceiver attachment, after close, or without getUserMedia', async () => {
		const controller = new DirectTalkbackController({
			startRpc: vi.fn(async () => undefined),
			stopRpc: vi.fn(async () => undefined),
			onStateChange: vi.fn()
		});

		await expect(controller.start('cam-1')).rejects.toThrow('live session is connected');

		controller.attachTransceiver(makeFakeTransceiver());
		setGetUserMedia(undefined);
		await expect(controller.start('cam-1')).rejects.toThrow('requires HTTPS');

		controller.close();
		await expect(controller.start('cam-1')).rejects.toThrow('live session is connected');
	});

	it('starts, ignores duplicate source start, switches sources cleanly, and stops with full teardown', async () => {
		const states: Array<string | null> = [];
		const startRpc = vi.fn(async () => undefined);
		const stopRpc = vi.fn(async () => undefined);
		const replaceTrack = vi.fn(async () => undefined);
		const first = makeFakeStream(1);
		const second = makeFakeStream(1);
		const getUserMedia = vi
			.fn()
			.mockResolvedValueOnce(first.stream)
			.mockResolvedValueOnce(second.stream);
		setGetUserMedia(getUserMedia);

		const controller = new DirectTalkbackController({
			startRpc,
			stopRpc,
			onStateChange: (sourceId) => states.push(sourceId)
		});
		controller.attachTransceiver(makeFakeTransceiver(replaceTrack));

		await controller.start('cam-1');
		await controller.start('cam-1');
		expect(controller.activeSourceId).toBe('cam-1');
		expect(getUserMedia).toHaveBeenCalledTimes(1);
		expect(startRpc).toHaveBeenCalledWith('cam-1');
		expect(replaceTrack).toHaveBeenCalledWith(first.tracks[0]);

		await controller.start('cam-2');
		expect(first.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(stopRpc).toHaveBeenCalledTimes(1);
		expect(controller.activeSourceId).toBe('cam-2');
		expect(startRpc).toHaveBeenCalledWith('cam-2');

		await controller.stop();
		expect(second.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(replaceTrack).toHaveBeenLastCalledWith(null);
		expect(stopRpc).toHaveBeenCalledTimes(2);
		expect(controller.activeSourceId).toBeNull();
		expect(states).toEqual(['cam-1', null, 'cam-2', null]);
	});

	it('tears down tracks and notifies stopRpc when startRpc fails or stream lacks an audio track', async () => {
		const states: Array<string | null> = [];
		const emptyStream = makeFakeStream(0);
		const validStream = makeFakeStream(1);
		setGetUserMedia(
			vi.fn().mockResolvedValueOnce(emptyStream.stream).mockResolvedValueOnce(validStream.stream)
		);
		const startRpc = vi.fn(async () => {
			throw new Error('camera talkback busy');
		});
		const stopRpc = vi.fn(async () => undefined);
		const replaceTrack = vi.fn(async () => undefined);

		const controller = new DirectTalkbackController({
			startRpc,
			stopRpc,
			onStateChange: (sourceId) => states.push(sourceId)
		});
		controller.attachTransceiver(makeFakeTransceiver(replaceTrack));

		await expect(controller.start('cam-1')).rejects.toThrow('did not provide an audio track');
		await expect(controller.start('cam-1')).rejects.toThrow('camera talkback busy');

		expect(validStream.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(replaceTrack).toHaveBeenLastCalledWith(null);
		expect(stopRpc).toHaveBeenCalledTimes(1);
		expect(controller.activeSourceId).toBeNull();
		expect(states).toEqual(['cam-1', null]);
	});

	it('stops leaked tracks when aborted during getUserMedia or startRpc', async () => {
		const states: Array<string | null> = [];
		const micRequested = Promise.withResolvers<void>();
		const micDeferred = Promise.withResolvers<MediaStream>();
		const micStream = makeFakeStream(1);
		const rpcStream = makeFakeStream(1);
		const rpcStarted = Promise.withResolvers<void>();
		const rpcDeferred = Promise.withResolvers<void>();
		const stopRpc = vi.fn(async () => undefined);
		const replaceTrack = vi.fn(async () => undefined);
		setGetUserMedia(
			vi
				.fn()
				.mockImplementationOnce(() => {
					micRequested.resolve();
					return micDeferred.promise;
				})
				.mockResolvedValueOnce(rpcStream.stream)
		);

		const controller = new DirectTalkbackController({
			startRpc: () => {
				rpcStarted.resolve();
				return rpcDeferred.promise;
			},
			stopRpc,
			onStateChange: (sourceId) => states.push(sourceId)
		});
		controller.attachTransceiver(makeFakeTransceiver(replaceTrack));

		const abortFirst = new AbortController();
		const pendingMic = controller.start('cam-1', abortFirst.signal);
		await micRequested.promise;
		abortFirst.abort();
		micDeferred.resolve(micStream.stream);
		await pendingMic;

		expect(micStream.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(controller.activeSourceId).toBeNull();

		const abortSecond = new AbortController();
		const pendingRpc = controller.start('cam-2', abortSecond.signal);
		await rpcStarted.promise;
		abortSecond.abort();
		rpcDeferred.resolve();
		await pendingRpc;

		expect(rpcStream.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(stopRpc).toHaveBeenCalledTimes(1);
		expect(controller.activeSourceId).toBeNull();
		expect(states).toEqual(['cam-2', null]);
	});

	it('handles server-initiated stop only for matching sources without invoking stopRpc', async () => {
		const states: Array<string | null> = [];
		const stream = makeFakeStream(1);
		setGetUserMedia(vi.fn(async () => stream.stream));
		const stopRpc = vi.fn(async () => undefined);
		const replaceTrack = vi.fn(async () => undefined);

		const controller = new DirectTalkbackController({
			startRpc: vi.fn(async () => undefined),
			stopRpc,
			onStateChange: (sourceId) => states.push(sourceId)
		});
		controller.attachTransceiver(makeFakeTransceiver(replaceTrack));

		await controller.start('cam-1');
		controller.handleServerStopped('cam-other');
		expect(controller.activeSourceId).toBe('cam-1');
		expect(stream.tracks[0]!.stop).not.toHaveBeenCalled();

		controller.handleServerStopped('cam-1');
		expect(controller.activeSourceId).toBeNull();
		expect(stream.tracks[0]!.stop).toHaveBeenCalledTimes(1);
		expect(replaceTrack).toHaveBeenLastCalledWith(null);
		expect(stopRpc).not.toHaveBeenCalled();
		expect(states).toEqual(['cam-1', null]);
	});
});
