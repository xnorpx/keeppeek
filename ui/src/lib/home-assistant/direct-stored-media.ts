import type {
	StoredMediaFragment,
	StoredMediaInitialization,
	StoredMediaMessage,
	StoredMediaState
} from '../proto/webrtc_pb';
import { protoTimestampMs } from './direct-events';

const maxChunkCount = 256;
const maxFragmentBytes = 8 * 1024 * 1024;
const maxAppendQueue = 64;
const maxBufferBehindSeconds = 30;
const defaultMimeType = 'video/mp4; codecs="avc1.640028"';

export type TimelineCoverageRange = {
	startMs: number;
	endMs: number;
};

export type TimelineEventMarker = {
	eventId: string;
	sourceId: string;
	eventType: string;
	startMs: number;
	endMs: number | null;
	confidence: number | null;
	zone: string | null;
};

export type TimelineQueryData = {
	ranges: TimelineCoverageRange[];
	events: TimelineEventMarker[];
};

export type StoredPlaybackStatus = {
	status: 'opening' | 'playing' | 'paused' | 'scrubbing' | 'ended' | 'error';
	currentTimeMs: number;
	playbackRate: number;
	url: string | null;
	message: string | null;
};

export function mergeCoverageRanges(
	ranges: readonly TimelineCoverageRange[],
	gapToleranceMs = 2_000
): TimelineCoverageRange[] {
	const valid = ranges.filter(
		(range) =>
			Number.isFinite(range.startMs) && Number.isFinite(range.endMs) && range.endMs > range.startMs
	);
	if (valid.length <= 1) return valid.map((range) => ({ ...range }));
	const sorted = [...valid].sort((left, right) => left.startMs - right.startMs);
	const merged: TimelineCoverageRange[] = [{ ...sorted[0]! }];
	for (let index = 1; index < sorted.length; index += 1) {
		const next = sorted[index]!;
		const current = merged[merged.length - 1]!;
		if (next.startMs <= current.endMs + gapToleranceMs) {
			current.endMs = Math.max(current.endMs, next.endMs);
		} else {
			merged.push({ ...next });
		}
	}
	return merged;
}

type ChunkAssembly = {
	chunkCount: number;
	chunks: Map<number, Uint8Array>;
	bytes: number;
	contentType?: string;
	startMs?: number;
};

function mergeChunks(assembly: ChunkAssembly): Uint8Array | null {
	if (assembly.chunks.size !== assembly.chunkCount) return null;
	const merged = new Uint8Array(assembly.bytes);
	let offset = 0;
	for (let index = 0; index < assembly.chunkCount; index += 1) {
		const chunk = assembly.chunks.get(index);
		if (!chunk) return null;
		merged.set(chunk, offset);
		offset += chunk.byteLength;
	}
	return merged;
}

export type DirectStoredPlaybackCallbacks = {
	onStatus: (status: StoredPlaybackStatus) => void;
	onCloseRpc: () => Promise<void>;
};

// Minimal bounded MSE player for one focused camera's fMP4 stored-media stream.
export class DirectStoredPlayback {
	readonly storedMediaId: string;
	#callbacks: DirectStoredPlaybackCallbacks;
	#mediaSource: MediaSource | null = null;
	#sourceBuffer: SourceBuffer | null = null;
	#url: string | null = null;
	#mimeType: string | null = null;
	#initId: bigint | null = null;
	#initBytes: Uint8Array | null = null;
	#generation = 0n;
	#anchorTimeMs = 0;
	#currentTimeMs = 0;
	#playbackRate = 1;
	#status: StoredPlaybackStatus['status'] = 'opening';
	#message: string | null = null;
	#initAssemblies = new Map<string, ChunkAssembly>();
	#fragmentAssemblies = new Map<string, ChunkAssembly>();
	#queue: Uint8Array[] = [];
	#lastMediaTimeSeconds = 0;
	#closed = false;

	constructor(
		storedMediaId: string,
		initialTimeMs: number,
		callbacks: DirectStoredPlaybackCallbacks
	) {
		this.storedMediaId = storedMediaId;
		this.#anchorTimeMs = initialTimeMs;
		this.#currentTimeMs = initialTimeMs;
		this.#callbacks = callbacks;
		if (typeof MediaSource !== 'undefined' && typeof URL.createObjectURL === 'function') {
			this.#mediaSource = new MediaSource();
			this.#url = URL.createObjectURL(this.#mediaSource);
			this.#mediaSource.addEventListener('sourceopen', () => this.tryCreateBuffer());
		}
		this.emit();
	}

	get url(): string | null {
		return this.#url;
	}

	get anchorTimeMs(): number {
		return this.#anchorTimeMs;
	}

	get currentTimeMs(): number {
		return this.#currentTimeMs;
	}

	applyState(state: StoredMediaState): void {
		if (this.#closed || state.storedMediaId !== this.storedMediaId) return;
		if (this.#generation !== 0n && state.generation < this.#generation) return;
		const generationChanged = state.generation !== this.#generation;
		if (generationChanged) {
			this.#generation = state.generation;
			this.#queue = [];
			this.#fragmentAssemblies.clear();
			this.resetBuffer();
			if (this.#initBytes) this.enqueue(this.#initBytes);
		}
		const anchor = protoTimestampMs(state.fragmentTime) ?? protoTimestampMs(state.requestedTime);
		if (anchor !== null) {
			this.#anchorTimeMs = anchor;
			if (generationChanged) this.#currentTimeMs = anchor;
		}
		if (Number.isFinite(state.playbackRate) && state.playbackRate > 0) {
			this.#playbackRate = state.playbackRate;
		}
		if (state.status === 2) this.#status = 'ended';
		else if (state.mode === 2) this.#status = 'scrubbing';
		else this.#status = state.playing ? 'playing' : 'paused';
		this.#message = null;
		this.emit();
	}

	handleMessage(message: StoredMediaMessage): void {
		if (this.#closed) return;
		if (message.message.case === 'initialization') {
			this.handleInitialization(message.message.value);
		} else if (message.message.case === 'fragment') {
			this.handleFragment(message.message.value);
		}
	}

	updateMediaTime(currentTimeSeconds: number): void {
		if (this.#closed || !Number.isFinite(currentTimeSeconds) || currentTimeSeconds < 0) return;
		this.#lastMediaTimeSeconds = currentTimeSeconds;
		this.#currentTimeMs = this.#anchorTimeMs + Math.round(currentTimeSeconds * 1000);
		this.trimOldBuffer();
		this.emit();
	}

	setError(message: string): void {
		if (this.#closed) return;
		this.#status = 'error';
		this.#message = message;
		this.emit();
	}

	async close(): Promise<void> {
		if (this.#closed) return;
		this.#closed = true;
		this.#queue = [];
		this.#initAssemblies.clear();
		this.#fragmentAssemblies.clear();
		this.#sourceBuffer = null;
		this.#mediaSource = null;
		if (this.#url) {
			URL.revokeObjectURL(this.#url);
			this.#url = null;
		}
		await this.#callbacks.onCloseRpc().catch(() => undefined);
	}

	private handleInitialization(init: StoredMediaInitialization): void {
		if (init.storedMediaId !== this.storedMediaId) return;
		if (this.#generation !== 0n && init.generation < this.#generation) return;
		const key = `${init.generation}:${init.initializationId}`;
		const merged = this.accumulateChunk(
			this.#initAssemblies,
			key,
			init.chunkIndex,
			init.chunkCount,
			init.payload,
			init.contentType
		);
		if (!merged) return;
		this.#initId = init.initializationId;
		this.#initBytes = merged;
		this.#mimeType = init.contentType || defaultMimeType;
		this.tryCreateBuffer();
		this.enqueue(merged);
	}

	private handleFragment(fragment: StoredMediaFragment): void {
		if (fragment.storedMediaId !== this.storedMediaId) return;
		if (this.#generation !== 0n && fragment.generation < this.#generation) return;
		if (this.#initId !== null && fragment.initializationId !== this.#initId) return;
		const startMs = protoTimestampMs(fragment.startTime) ?? undefined;
		const key = `${fragment.generation}:${fragment.sequence}`;
		const merged = this.accumulateChunk(
			this.#fragmentAssemblies,
			key,
			fragment.chunkIndex,
			fragment.chunkCount,
			fragment.payload,
			undefined,
			startMs
		);
		if (!merged) return;
		if (startMs !== undefined && this.#queue.length === 0 && this.#lastMediaTimeSeconds === 0) {
			this.#anchorTimeMs = startMs;
		}
		this.enqueue(merged);
	}

	private accumulateChunk(
		store: Map<string, ChunkAssembly>,
		key: string,
		chunkIndex: number,
		chunkCount: number,
		payload: Uint8Array,
		contentType?: string,
		startMs?: number
	): Uint8Array | null {
		if (chunkCount === 0 || chunkCount > maxChunkCount || chunkIndex >= chunkCount) return null;
		let assembly = store.get(key);
		if (!assembly) {
			if (store.size >= 16) {
				const oldest = store.keys().next().value;
				if (oldest !== undefined) store.delete(oldest);
			}
			assembly = { chunkCount, chunks: new Map(), bytes: 0, contentType, startMs };
			store.set(key, assembly);
		}
		if (assembly.chunks.has(chunkIndex)) return null;
		const nextBytes = assembly.bytes + payload.byteLength;
		if (nextBytes > maxFragmentBytes) {
			store.delete(key);
			return null;
		}
		assembly.chunks.set(chunkIndex, payload);
		assembly.bytes = nextBytes;
		const merged = mergeChunks(assembly);
		if (merged) store.delete(key);
		return merged;
	}

	private tryCreateBuffer(): void {
		if (!this.#mediaSource || this.#sourceBuffer || this.#mediaSource.readyState !== 'open') return;
		const mime = this.#mimeType ?? defaultMimeType;
		try {
			if (typeof MediaSource.isTypeSupported === 'function' && !MediaSource.isTypeSupported(mime)) {
				this.setError('This browser cannot play the recorded video format.');
				return;
			}
			const buffer = this.#mediaSource.addSourceBuffer(mime);
			buffer.mode = 'sequence';
			buffer.addEventListener('updateend', () => this.flushQueue());
			this.#sourceBuffer = buffer;
			this.flushQueue();
		} catch {
			this.setError('Recorded video buffer could not be initialized.');
		}
	}

	private resetBuffer(): void {
		const buffer = this.#sourceBuffer;
		if (!buffer || buffer.updating) return;
		try {
			if (buffer.buffered.length > 0) {
				buffer.remove(0, buffer.buffered.end(buffer.buffered.length - 1));
			}
			this.#lastMediaTimeSeconds = 0;
		} catch {
			// Ignore reset errors on transitioning buffers.
		}
	}

	private trimOldBuffer(): void {
		const buffer = this.#sourceBuffer;
		if (!buffer || buffer.updating || buffer.buffered.length === 0) return;
		const cutoff = this.#lastMediaTimeSeconds - maxBufferBehindSeconds;
		const start = buffer.buffered.start(0);
		if (cutoff > start + 5) {
			try {
				buffer.remove(start, cutoff);
			} catch {
				// Ignore transient MSE trim failures.
			}
		}
	}

	private enqueue(bytes: Uint8Array): void {
		if (this.#queue.length >= maxAppendQueue) this.#queue.shift();
		this.#queue.push(bytes);
		this.flushQueue();
	}

	private flushQueue(): void {
		const buffer = this.#sourceBuffer;
		if (!buffer || buffer.updating || this.#queue.length === 0 || this.#closed) return;
		const next = this.#queue.shift();
		if (!next) return;
		try {
			buffer.appendBuffer(next as BufferSource);
		} catch {
			this.setError('Recorded video buffer filled or failed to decode.');
		}
	}

	private emit(): void {
		if (this.#closed) return;
		this.#callbacks.onStatus({
			status: this.#status,
			currentTimeMs: this.#currentTimeMs,
			playbackRate: this.#playbackRate,
			url: this.#url,
			message: this.#message
		});
	}
}
