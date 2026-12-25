export type TalkbackCallbacks = {
	startRpc: (sourceId: string) => Promise<void>;
	stopRpc: () => Promise<void>;
	onStateChange: (sourceId: string | null) => void;
};

// Coordinates one sendonly microphone track with guaranteed teardown on stop, abort, or close.
export class DirectTalkbackController {
	#transceiver: RTCRtpTransceiver | null = null;
	#callbacks: TalkbackCallbacks;
	#stream: MediaStream | null = null;
	#activeSourceId: string | null = null;
	#generation = 0;
	#closed = false;

	constructor(callbacks: TalkbackCallbacks) {
		this.#callbacks = callbacks;
	}

	attachTransceiver(transceiver: RTCRtpTransceiver): void {
		this.#transceiver = transceiver;
	}

	get activeSourceId(): string | null {
		return this.#activeSourceId;
	}

	async start(sourceId: string, signal?: AbortSignal): Promise<void> {
		if (this.#closed || !this.#transceiver) {
			throw new Error('Talkback is unavailable until the live session is connected.');
		}
		if (this.#activeSourceId === sourceId) return;
		await this.stop();
		if (this.#closed || signal?.aborted) return;
		if (!navigator.mediaDevices?.getUserMedia) {
			throw new Error('Microphone access requires HTTPS in this browser.');
		}
		const generation = ++this.#generation;
		const stream = await navigator.mediaDevices.getUserMedia({
			audio: {
				echoCancellation: true,
				noiseSuppression: true,
				autoGainControl: true
			}
		});
		const track = stream.getAudioTracks()[0];
		if (!track || this.#closed || signal?.aborted || generation !== this.#generation) {
			stream.getTracks().forEach((item) => item.stop());
			if (!track) throw new Error('The microphone did not provide an audio track.');
			return;
		}
		this.#stream = stream;
		this.#activeSourceId = sourceId;
		this.#callbacks.onStateChange(sourceId);
		try {
			await this.#transceiver.sender.replaceTrack(track);
			if (generation !== this.#generation) {
				stream.getTracks().forEach((item) => item.stop());
				return;
			}
			if (this.#closed || signal?.aborted) {
				await this.stop();
				return;
			}
			await this.#callbacks.startRpc(sourceId);
			if (generation !== this.#generation) {
				stream.getTracks().forEach((item) => item.stop());
				return;
			}
			if (this.#closed || signal?.aborted) {
				await this.stop();
			}
		} catch (error) {
			if (generation === this.#generation) {
				await this.stop();
			} else {
				stream.getTracks().forEach((item) => item.stop());
			}
			throw error;
		}
	}

	async stop(): Promise<void> {
		this.#generation += 1;
		const hadActive = this.#activeSourceId !== null || this.#stream !== null;
		this.#releaseTracks();
		const previousSource = this.#activeSourceId;
		this.#activeSourceId = null;
		if (previousSource !== null) this.#callbacks.onStateChange(null);
		if (hadActive && this.#transceiver) {
			await this.#transceiver.sender.replaceTrack(null).catch(() => undefined);
		}
		if (previousSource !== null) {
			await this.#callbacks.stopRpc().catch(() => undefined);
		}
	}

	handleServerStopped(sourceId?: string): void {
		if (sourceId && this.#activeSourceId !== sourceId) return;
		this.#generation += 1;
		this.#releaseTracks();
		void this.#transceiver?.sender.replaceTrack(null).catch(() => undefined);
		if (this.#activeSourceId !== null) {
			this.#activeSourceId = null;
			this.#callbacks.onStateChange(null);
		}
	}

	close(): void {
		this.#closed = true;
		this.#generation += 1;
		this.#releaseTracks();
		this.#transceiver = null;
		if (this.#activeSourceId !== null) {
			this.#activeSourceId = null;
			this.#callbacks.onStateChange(null);
		}
	}

	#releaseTracks(): void {
		const stream = this.#stream;
		this.#stream = null;
		if (!stream) return;
		for (const track of stream.getTracks()) track.stop();
	}
}
