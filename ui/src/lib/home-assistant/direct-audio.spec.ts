import { create } from '@bufbuild/protobuf';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AudioDataFrameSchema } from '../proto/webrtc_pb';
import { maxAudioStreams } from './config';
import { DirectAudioManager } from './direct-audio';

const originalAudioContext = globalThis.AudioContext;
const originalAudioDecoder = globalThis.AudioDecoder;
const originalEncodedAudioChunk = globalThis.EncodedAudioChunk;

function restoreAudioGlobals(): void {
	Object.defineProperty(globalThis, 'AudioContext', {
		value: originalAudioContext,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'AudioDecoder', {
		value: originalAudioDecoder,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'EncodedAudioChunk', {
		value: originalEncodedAudioChunk,
		configurable: true,
		writable: true
	});
}

function installAudioDoubles(options?: {
	supported?: (config: AudioDecoderConfig) => boolean | Promise<boolean>;
	initialContextState?: AudioContextState;
}) {
	const contexts: FakeAudioContext[] = [];
	const decoders: FakeAudioDecoder[] = [];
	const startedSources: FakeBufferSource[] = [];

	class FakeBufferSource {
		buffer: unknown = null;
		onended: (() => void) | null = null;
		connect = vi.fn();
		disconnect = vi.fn();
		start = vi.fn(() => {
			startedSources.push(this);
		});
		stop = vi.fn();
	}

	class FakeAudioContext {
		state: AudioContextState = options?.initialContextState ?? 'running';
		currentTime = 1.0;
		destination = {};
		resume = vi.fn(async () => {
			this.state = 'running';
		});
		close = vi.fn(async () => {
			this.state = 'closed';
		});
		createBuffer(channels: number, frames: number, sampleRate: number) {
			const data = Array.from({ length: channels }, () => new Float32Array(frames));
			return {
				duration: frames / sampleRate,
				getChannelData: (index: number) => data[index]!
			};
		}
		createBufferSource() {
			return new FakeBufferSource();
		}
		constructor() {
			contexts.push(this);
		}
	}

	class FakeEncodedAudioChunk {
		readonly type: string;
		readonly timestamp: number;
		readonly duration: number;
		readonly data: Uint8Array;
		constructor(init: { type: string; timestamp: number; duration: number; data: Uint8Array }) {
			this.type = init.type;
			this.timestamp = init.timestamp;
			this.duration = init.duration;
			this.data = init.data;
		}
	}

	class FakeAudioDecoder {
		static isConfigSupported = vi.fn(async (config: AudioDecoderConfig) => {
			const supported = options?.supported ? await options.supported(config) : true;
			return { supported };
		});

		state: 'unconfigured' | 'configured' | 'closed' = 'unconfigured';
		configuredWith: AudioDecoderConfig | null = null;
		decodedChunks: FakeEncodedAudioChunk[] = [];
		closeCalls = 0;
		readonly #output: (data: AudioData) => void;

		constructor(init: { output: (data: AudioData) => void }) {
			this.#output = init.output;
			decoders.push(this);
		}

		configure(config: AudioDecoderConfig): void {
			this.configuredWith = config;
			this.state = 'configured';
		}

		decode(chunk: FakeEncodedAudioChunk): void {
			this.decodedChunks.push(chunk);
			const audioData = {
				numberOfChannels: 1,
				numberOfFrames: 1024,
				sampleRate: 48_000,
				timestamp: chunk.timestamp,
				copyTo: vi.fn(),
				close: vi.fn()
			} as unknown as AudioData;
			this.#output(audioData);
		}

		close(): void {
			this.closeCalls += 1;
			this.state = 'closed';
		}
	}

	Object.defineProperty(globalThis, 'AudioContext', {
		value: FakeAudioContext,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'AudioDecoder', {
		value: FakeAudioDecoder,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'EncodedAudioChunk', {
		value: FakeEncodedAudioChunk,
		configurable: true,
		writable: true
	});

	return { contexts, decoders, startedSources };
}

function makeMediaOptions(bindingId: string, codec = 'aac') {
	return {
		bindingId,
		codec,
		decoderConfig: new Uint8Array([0x11, 0x90]),
		sampleRateHz: 48_000,
		channelCount: 2
	};
}

function makeFrame(bindingId: string, frameId: bigint) {
	return create(AudioDataFrameSchema, {
		streamBindingId: bindingId,
		frameId,
		payload: new Uint8Array([1, 2, 3, 4])
	});
}

afterEach(() => {
	vi.useRealTimers();
	restoreAudioGlobals();
});

describe('DirectAudioManager', () => {
	it('primes a single AudioContext, resumes when suspended, and decodes frames deterministically', async () => {
		vi.useFakeTimers();
		const doubles = installAudioDoubles({ initialContextState: 'suspended' });
		const manager = new DirectAudioManager();

		manager.prime();
		expect(doubles.contexts).toHaveLength(1);
		expect(doubles.contexts[0]!.resume).toHaveBeenCalledTimes(1);
		await Promise.resolve();

		const configured = await manager.configureMediaData(makeMediaOptions('bind-1'));
		expect(configured).toBe(true);
		expect(doubles.contexts).toHaveLength(1);
		expect(doubles.decoders[0]!.configuredWith?.codec).toBe('mp4a.40.2');

		manager.pushAudioFrame(makeFrame('bind-1', 1n));
		expect(doubles.decoders[0]!.decodedChunks).toHaveLength(0);

		vi.advanceTimersByTime(80);
		expect(doubles.decoders[0]!.decodedChunks).toHaveLength(1);
		expect(doubles.startedSources).toHaveLength(1);

		manager.closeAll();
		expect(doubles.decoders[0]!.closeCalls).toBe(1);
		expect(doubles.contexts[0]!.close).toHaveBeenCalledTimes(1);
	});

	it('respects pre-configured mute state, toggles mute cleanly, and resumes context on unmute', async () => {
		vi.useFakeTimers();
		const doubles = installAudioDoubles({ initialContextState: 'running' });
		const manager = new DirectAudioManager();

		manager.setMuted('bind-1', true);
		expect(await manager.configureMediaData(makeMediaOptions('bind-1'))).toBe(true);

		manager.pushAudioFrame(makeFrame('bind-1', 1n));
		vi.advanceTimersByTime(100);
		expect(doubles.decoders[0]!.decodedChunks).toHaveLength(0);

		doubles.contexts[0]!.state = 'suspended';
		manager.setMuted('bind-1', false);
		expect(doubles.contexts[0]!.resume).toHaveBeenCalledTimes(1);
		await Promise.resolve();

		manager.pushAudioFrame(makeFrame('bind-1', 2n));
		vi.advanceTimersByTime(80);
		expect(doubles.decoders[0]!.decodedChunks).toHaveLength(1);

		manager.closeAll();
	});

	it('rejects duplicate bindings, enforces maxAudioStreams, and frees capacity on releaseBinding', async () => {
		const doubles = installAudioDoubles();
		const manager = new DirectAudioManager();

		for (let i = 0; i < maxAudioStreams; i += 1) {
			expect(await manager.configureMediaData(makeMediaOptions(`bind-${i}`))).toBe(true);
		}
		expect(await manager.configureMediaData(makeMediaOptions('bind-0'))).toBe(false);
		expect(await manager.configureMediaData(makeMediaOptions('bind-overflow'))).toBe(false);

		manager.releaseBinding('unknown-binding');
		manager.releaseBinding('bind-0');
		expect(doubles.decoders[0]!.closeCalls).toBe(1);
		expect(await manager.configureMediaData(makeMediaOptions('bind-replacement'))).toBe(true);

		manager.closeAll();
	});

	it('handles unsupported codec errors and closeAll races during async configure', async () => {
		const supportDeferred = Promise.withResolvers<boolean>();
		const doubles = installAudioDoubles({
			supported: async (config) => {
				if (config.codec === 'mp4a.40.99') return false;
				return supportDeferred.promise;
			}
		});
		const manager = new DirectAudioManager();

		expect(await manager.configureMediaData(makeMediaOptions('bad', 'mp4a.40.99'))).toBe(false);

		const pending = manager.configureMediaData(makeMediaOptions('raced'));
		manager.closeAll();
		supportDeferred.resolve(true);
		expect(await pending).toBe(false);
		expect(doubles.decoders.every((decoder) => decoder.state === 'closed')).toBe(true);

		expect(await manager.configureMediaData(makeMediaOptions('after-close'))).toBe(false);
		manager.prime();
		manager.pushAudioFrame(makeFrame('raced', 1n));
	});
});
