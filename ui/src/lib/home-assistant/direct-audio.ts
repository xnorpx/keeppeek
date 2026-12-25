import { AacAudioPlayback } from '../audio-playback';
import type { AudioDataFrame } from '../proto/webrtc_pb';
import { maxAudioStreams } from './config';

// Lazily creates a single AudioContext only when an AAC MediaData stream is actively configured.
export class DirectAudioManager {
	#context: AudioContext | null = null;
	#playbacks = new Map<string, AacAudioPlayback>();
	#muted = new Set<string>();
	#closed = false;

	prime(): void {
		if (this.#closed || typeof AudioContext === 'undefined') return;
		this.#context ??= new AudioContext();
		if (this.#context.state === 'suspended') {
			void this.#context.resume().catch(() => undefined);
		}
	}

	async configureMediaData(options: {
		bindingId: string;
		codec: string;
		decoderConfig: Uint8Array;
		sampleRateHz: number;
		channelCount: number;
	}): Promise<boolean> {
		if (this.#closed || this.#playbacks.has(options.bindingId)) return false;
		if (this.#playbacks.size >= maxAudioStreams) return false;
		let playback: AacAudioPlayback | null = null;
		try {
			this.#context ??= new AudioContext();
			if (this.#context.state === 'suspended') {
				void this.#context.resume().catch(() => undefined);
			}
			playback = new AacAudioPlayback(this.#context);
			playback.setMuted(this.#muted.has(options.bindingId));
			await playback.configure(
				options.codec,
				options.decoderConfig,
				options.sampleRateHz,
				options.channelCount
			);
			if (this.#closed) {
				playback.close();
				return false;
			}
			this.#playbacks.set(options.bindingId, playback);
			return true;
		} catch {
			playback?.close();
			return false;
		}
	}

	pushAudioFrame(frame: AudioDataFrame): void {
		if (this.#closed) return;
		const playback = this.#playbacks.get(frame.streamBindingId);
		if (!playback) return;
		if (this.#muted.has(frame.streamBindingId)) {
			playback.setMuted(true);
			return;
		}
		if (this.#context?.state === 'suspended') {
			void this.#context.resume().catch(() => undefined);
		}
		playback.push(frame);
	}

	setMuted(bindingId: string, muted: boolean): void {
		if (muted) this.#muted.add(bindingId);
		else this.#muted.delete(bindingId);
		const playback = this.#playbacks.get(bindingId);
		if (!playback) return;
		playback.setMuted(muted);
		if (!muted && this.#context?.state === 'suspended') {
			void this.#context.resume().catch(() => undefined);
		}
	}

	releaseBinding(bindingId: string): void {
		const playback = this.#playbacks.get(bindingId);
		if (!playback) return;
		playback.close();
		this.#playbacks.delete(bindingId);
		this.#muted.delete(bindingId);
	}

	closeAll(): void {
		this.#closed = true;
		for (const playback of this.#playbacks.values()) playback.close();
		this.#playbacks.clear();
		this.#muted.clear();
		const context = this.#context;
		this.#context = null;
		if (context) void context.close().catch(() => undefined);
	}
}
