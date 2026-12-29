import { afterEach, describe, expect, it, vi } from 'vitest';
import type { EncodedEventKeyframe } from './control-client';
import { decodeEventKeyframeBitmap, decodeEventKeyframePreview } from './event-keyframe-preview';

type FakeFrame = {
	displayWidth: number;
	displayHeight: number;
	closed: boolean;
	close: ReturnType<typeof vi.fn>;
};

function makeMedia(overrides: Partial<EncodedEventKeyframe> = {}): EncodedEventKeyframe {
	return {
		contentType: 'video/h264',
		codec: 'avc1.42E01E',
		width: 640,
		height: 360,
		decoderConfig: new Uint8Array([1, 66, 0, 30]),
		nalLengthSize: 4,
		payload: new Uint8Array([0, 0, 0, 1, 0x65]),
		...overrides
	};
}

function makeFakeFrame(width = 640, height = 360): FakeFrame {
	const frame: FakeFrame = {
		displayWidth: width,
		displayHeight: height,
		closed: false,
		close: vi.fn(() => {
			frame.closed = true;
		})
	};
	return frame;
}

const originalVideoDecoder = globalThis.VideoDecoder;
const originalEncodedVideoChunk = globalThis.EncodedVideoChunk;
const originalOffscreenCanvas = globalThis.OffscreenCanvas;
const originalCreateImageBitmap = globalThis.createImageBitmap;
const originalCreateObjectURL = URL.createObjectURL;

let activeCleanups: Array<() => void> = [];

function restoreGlobals(): void {
	for (const cleanup of activeCleanups) cleanup();
	activeCleanups = [];
	Object.defineProperty(globalThis, 'VideoDecoder', {
		value: originalVideoDecoder,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'EncodedVideoChunk', {
		value: originalEncodedVideoChunk,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'OffscreenCanvas', {
		value: originalOffscreenCanvas,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'createImageBitmap', {
		value: originalCreateImageBitmap,
		configurable: true,
		writable: true
	});
	URL.createObjectURL = originalCreateObjectURL;
}

type FakeDecoderHandle = {
	state: 'unconfigured' | 'configured' | 'closed';
	configureCalls: VideoDecoderConfig[];
	decodeCalls: number;
	closeCalls: number;
};

type FakeCanvasHandle = {
	width: number;
	height: number;
};

function installWebCodecsDoubles(options?: {
	isConfigSupported?: (config: VideoDecoderConfig) => Promise<{ supported: boolean }>;
	onDecode?: (
		instance: FakeDecoderHandle,
		chunk: { data: Uint8Array },
		emit: (frame: FakeFrame) => void,
		fail: (error: Error) => void
	) => void;
	onFlush?: (instance: FakeDecoderHandle) => Promise<void>;
	onConvertToBlob?: (canvas: FakeCanvasHandle) => Promise<Blob>;
}) {
	const instances: FakeVideoDecoder[] = [];
	const canvases: FakeOffscreenCanvas[] = [];
	const emittedFrames: FakeFrame[] = [];
	const supportCalls: VideoDecoderConfig[] = [];

	class FakeEncodedVideoChunk {
		readonly type: string;
		readonly timestamp: number;
		readonly data: Uint8Array;
		constructor(init: { type: string; timestamp: number; data: Uint8Array }) {
			this.type = init.type;
			this.timestamp = init.timestamp;
			this.data = init.data;
		}
	}

	class FakeVideoDecoder {
		static isConfigSupported = vi.fn(async (config: VideoDecoderConfig) => {
			supportCalls.push(config);
			if (options?.isConfigSupported) return options.isConfigSupported(config);
			return { supported: true };
		});

		state: 'unconfigured' | 'configured' | 'closed' = 'unconfigured';
		configureCalls: VideoDecoderConfig[] = [];
		decodeCalls = 0;
		closeCalls = 0;
		readonly #init: {
			output: (frame: FakeFrame) => void;
			error: (error: Error) => void;
		};

		constructor(init: { output: (frame: FakeFrame) => void; error: (error: Error) => void }) {
			this.#init = init;
			instances.push(this);
		}

		configure(config: VideoDecoderConfig): void {
			this.configureCalls.push(config);
			this.state = 'configured';
		}

		decode(chunk: FakeEncodedVideoChunk): void {
			this.decodeCalls += 1;
			if (options?.onDecode) {
				options.onDecode(
					this,
					chunk,
					(frame) => {
						emittedFrames.push(frame);
						this.#init.output(frame);
					},
					(error) => this.#init.error(error)
				);
				return;
			}
			const width = this.configureCalls.at(-1)?.codedWidth ?? 640;
			const height = this.configureCalls.at(-1)?.codedHeight ?? 360;
			const frame = makeFakeFrame(width, height);
			emittedFrames.push(frame);
			this.#init.output(frame);
		}

		async flush(): Promise<void> {
			if (options?.onFlush) return options.onFlush(this);
		}

		close(): void {
			this.closeCalls += 1;
			this.state = 'closed';
		}
	}

	class FakeOffscreenCanvas {
		width: number;
		height: number;
		drawImage = vi.fn();
		constructor(width: number, height: number) {
			this.width = width;
			this.height = height;
			canvases.push(this);
		}
		getContext() {
			return { drawImage: this.drawImage };
		}
		async convertToBlob(): Promise<Blob> {
			if (options?.onConvertToBlob) return options.onConvertToBlob(this);
			return new Blob([new Uint8Array([1, 2, 3])], { type: 'image/jpeg' });
		}
	}

	Object.defineProperty(globalThis, 'VideoDecoder', {
		value: FakeVideoDecoder,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'EncodedVideoChunk', {
		value: FakeEncodedVideoChunk,
		configurable: true,
		writable: true
	});
	Object.defineProperty(globalThis, 'OffscreenCanvas', {
		value: FakeOffscreenCanvas,
		configurable: true,
		writable: true
	});
	const createImageBitmapMock = vi.fn(async (frame: FakeFrame) => ({
		width: frame.displayWidth,
		height: frame.displayHeight,
		close: vi.fn()
	}));
	Object.defineProperty(globalThis, 'createImageBitmap', {
		value: createImageBitmapMock,
		configurable: true,
		writable: true
	});
	let blobCounter = 0;
	URL.createObjectURL = vi.fn(() => `blob:preview-${++blobCounter}`);

	activeCleanups.push(() => {
		for (const instance of instances) {
			if (instance.state !== 'closed') instance.close();
		}
	});

	return {
		instances,
		canvases,
		emittedFrames,
		supportCalls,
		createImageBitmapMock,
		FakeVideoDecoder
	};
}

afterEach(() => {
	vi.useRealTimers();
	restoreGlobals();
});

describe('event-keyframe-preview', () => {
	it('rejects when WebCodecs VideoDecoder or createImageBitmap is unavailable', async () => {
		Object.defineProperty(globalThis, 'VideoDecoder', {
			value: undefined,
			configurable: true,
			writable: true
		});
		await expect(decodeEventKeyframePreview(makeMedia())).rejects.toThrow(
			'WebCodecs VideoDecoder is unavailable.'
		);

		Object.defineProperty(globalThis, 'createImageBitmap', {
			value: undefined,
			configurable: true,
			writable: true
		});
		await expect(decodeEventKeyframeBitmap(makeMedia())).rejects.toThrow(
			'ImageBitmap decoding is unavailable.'
		);
	});

	it('serializes concurrent decodes, reuses decoder and canvas for matching configs, and reconfigures on FNV config changes', async () => {
		const order: string[] = [];
		const firstDecodeStarted = Promise.withResolvers<void>();
		const firstFlush = Promise.withResolvers<void>();
		let decodeIndex = 0;
		const doubles = installWebCodecsDoubles({
			onDecode(_instance, _chunk, emit) {
				const current = ++decodeIndex;
				order.push(`decode-${current}`);
				if (current === 1) firstDecodeStarted.resolve();
				emit(makeFakeFrame(current === 3 ? 1280 : 640, current === 3 ? 720 : 360));
			},
			async onFlush() {
				if (decodeIndex === 1) await firstFlush.promise;
				order.push(`flush-${decodeIndex}`);
			}
		});

		const configA = makeMedia({
			codec: 'avc1.serial.a',
			decoderConfig: new Uint8Array([1, 2, 3, 4])
		});
		const configB = makeMedia({
			codec: 'avc1.serial.a',
			decoderConfig: new Uint8Array([1, 2, 3, 5])
		});
		const configLarge = makeMedia({
			codec: 'avc1.serial.a',
			width: 1280,
			height: 720,
			decoderConfig: new Uint8Array([1, 2, 3, 4])
		});

		const firstPromise = decodeEventKeyframePreview(configA);
		const secondPromise = decodeEventKeyframePreview(configA);
		const thirdPromise = decodeEventKeyframePreview(configLarge);

		await firstDecodeStarted.promise;
		expect(order).toEqual(['decode-1']);

		firstFlush.resolve();
		const [url1, url2, url3] = await Promise.all([firstPromise, secondPromise, thirdPromise]);

		expect(url1).toBe('blob:preview-1');
		expect(url2).toBe('blob:preview-2');
		expect(url3).toBe('blob:preview-3');
		expect(order).toEqual(['decode-1', 'flush-1', 'decode-2', 'flush-2', 'decode-3', 'flush-3']);
		expect(doubles.instances).toHaveLength(1);
		expect(doubles.instances[0]!.configureCalls).toHaveLength(2);
		expect(doubles.canvases).toHaveLength(2);
		expect(doubles.emittedFrames.every((frame) => frame.closed)).toBe(true);

		const bitmap = await decodeEventKeyframeBitmap(configB);
		expect(bitmap.width).toBe(640);
		expect(doubles.instances).toHaveLength(1);
		expect(doubles.instances[0]!.configureCalls).toHaveLength(3);
	});

	it('evicts oldest support-cache entries beyond 32 keys and clears negative cache entries', async () => {
		let allowUnsupported = false;
		const doubles = installWebCodecsDoubles({
			async isConfigSupported(config) {
				if (config.codec === 'avc1.flaky') {
					return { supported: allowUnsupported };
				}
				if (config.codec === 'avc1.throws') {
					throw new Error('probe failed');
				}
				return { supported: true };
			}
		});

		await expect(decodeEventKeyframePreview(makeMedia({ codec: 'avc1.flaky' }))).rejects.toThrow(
			'Browser cannot decode avc1.flaky event previews.'
		);
		allowUnsupported = true;
		await expect(decodeEventKeyframePreview(makeMedia({ codec: 'avc1.flaky' }))).resolves.toMatch(
			/^blob:preview-/
		);

		await expect(decodeEventKeyframePreview(makeMedia({ codec: 'avc1.throws' }))).rejects.toThrow(
			'Browser cannot decode avc1.throws event previews.'
		);

		const firstCodec = 'avc1.lru.0';
		for (let index = 0; index <= 32; index += 1) {
			await decodeEventKeyframePreview(makeMedia({ codec: `avc1.lru.${index}` }));
		}
		const countBeforeRequery = doubles.supportCalls.filter((c) => c.codec === firstCodec).length;
		await decodeEventKeyframePreview(makeMedia({ codec: firstCodec }));
		const countAfterRequery = doubles.supportCalls.filter((c) => c.codec === firstCodec).length;

		expect(countBeforeRequery).toBe(1);
		expect(countAfterRequery).toBe(2);
	});

	it('resets the reusable decoder after decoder error callback or decode timeout and recovers on next decode', async () => {
		let mode: 'error' | 'timeout' | 'ok' = 'error';
		const timeoutStarted = Promise.withResolvers<void>();
		const doubles = installWebCodecsDoubles({
			onDecode(_instance, _chunk, emit, fail) {
				if (mode === 'error') {
					fail(new Error('hardware decoder crashed'));
					return;
				}
				if (mode === 'timeout') {
					timeoutStarted.resolve();
					return;
				}
				emit(makeFakeFrame(640, 360));
			}
		});

		await expect(
			decodeEventKeyframePreview(makeMedia({ codec: 'avc1.reset.test' }))
		).rejects.toThrow('hardware decoder crashed');
		expect(doubles.instances).toHaveLength(1);
		expect(doubles.instances[0]!.state).toBe('closed');

		mode = 'timeout';
		vi.useFakeTimers();
		const timedOutPromise = decodeEventKeyframePreview(makeMedia({ codec: 'avc1.reset.test' }));
		const caughtTimeout = timedOutPromise.catch((cause: unknown) => cause);
		await timeoutStarted.promise;
		vi.advanceTimersByTime(2_000);
		const timeoutError = await caughtTimeout;
		vi.useRealTimers();

		expect(timeoutError).toBeInstanceOf(Error);
		expect((timeoutError as Error).message).toBe('Event keyframe decoder produced no frame.');
		expect(doubles.instances).toHaveLength(2);
		expect(doubles.instances[1]!.state).toBe('closed');

		mode = 'ok';
		const recoveredUrl = await decodeEventKeyframePreview(makeMedia({ codec: 'avc1.reset.test' }));
		expect(recoveredUrl).toMatch(/^blob:preview-/);
		expect(doubles.instances).toHaveLength(3);
	});
});
