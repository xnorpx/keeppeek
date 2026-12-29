import {
	maxAudioStreams,
	maxSources,
	parseEndpoint,
	type CardConfig,
	type CardSource
} from './config';
import type { CardLiveEvent } from './direct-events';
import type { SnapshotResult, VideoTileStats } from './direct-peer';
import type { StoredPlaybackStatus, TimelineQueryData } from './direct-stored-media';

export type CameraAudioAsset = { id: string; label: string };
export type CameraCapabilities = {
	audio: boolean;
	twoWayAudio: boolean;
	talkbackDuplex: 'half' | 'full' | 'unspecified';
	quickReplies: readonly CameraAudioAsset[];
	chimes: readonly CameraAudioAsset[];
	ptz: {
		supported: boolean;
		continuous: boolean;
		relative: boolean;
		presets: boolean;
		zoom: boolean;
	};
	privacyActive: boolean;
	hasRecording: boolean;
};

export type SourceChoice = {
	source_id: string;
	title: string;
	available: boolean;
	capabilities?: CameraCapabilities;
};

export type StreamState = {
	status: 'connecting' | 'live' | 'unavailable';
	stream: MediaStream | null;
	message: string | null;
	mid?: string | null;
	activeVariant?: string | null;
};

export type AudioStreamState = {
	status: 'connecting' | 'live' | 'unavailable';
	stream: MediaStream | null;
	delivery: 'rtp' | 'mediaData' | null;
	bindingId?: string | null;
};

export type SessionSnapshot = {
	status: 'connecting' | 'ready' | 'reconnecting' | 'error' | 'closed';
	message: string | null;
	cameras: readonly SourceChoice[];
	streams: ReadonlyMap<string, StreamState>;
	audioStreams?: ReadonlyMap<string, AudioStreamState>;
	events?: readonly CardLiveEvent[];
	isAdmin?: boolean;
	talkbackSourceId?: string | null;
	serverVersion?: string | null;
	compatibilityNotice?: string | null;
};

export type TimelinePlaybackHandle = {
	seek: (timestampMs: number) => Promise<void>;
	scrub: (timestampMs: number) => Promise<void>;
	setPlaying: (playing: boolean) => Promise<void>;
	setRate: (rate: number) => Promise<void>;
	refill: (playbackTimeMs: number) => Promise<void>;
	updateMediaTime: (currentTimeSeconds: number) => void;
	close: () => Promise<void>;
};

export type PtzMovement = { pan: number; tilt: number; zoom: number };
export type PtzPresetChoice = { id: number; name: string };

export type SessionAdapter = {
	configure: (sources: readonly CardSource[]) => void;
	setAudioSources?: (sourceIds: readonly string[]) => void;
	setAudioMuted?: (sourceId: string, muted: boolean) => void;
	setEventSources?: (sourceIds: readonly string[]) => void;
	queryTimeline?: (sourceId: string, startMs: number, endMs: number) => Promise<TimelineQueryData>;
	openTimelinePlayback?: (
		sourceId: string,
		timestampMs: number,
		endTimeMs: number,
		playbackRate: number,
		onstatus: (status: StoredPlaybackStatus) => void
	) => Promise<TimelinePlaybackHandle | null>;
	startTalkback?: (sourceId: string, signal?: AbortSignal) => Promise<void>;
	stopTalkback?: () => Promise<void>;
	playQuickReply?: (sourceId: string, assetId: string) => Promise<void>;
	playChime?: (sourceId: string, assetId: string) => Promise<void>;
	ptzContinuous?: (sourceId: string, movement: PtzMovement) => Promise<void>;
	ptzStop?: (sourceId: string) => Promise<void>;
	listPtzPresets?: (sourceId: string) => Promise<PtzPresetChoice[]>;
	gotoPtzPreset?: (sourceId: string, presetId: number) => Promise<void>;
	captureSnapshot?: (sourceId: string, maxDimension?: number) => Promise<SnapshotResult | null>;
	getVideoStats?: (key: string) => Promise<VideoTileStats | null>;
	retry: () => void;
	close: () => Promise<void>;
};

export type SessionFactory = (
	config: Pick<CardConfig, 'endpoint' | 'token'>,
	onchange: (snapshot: SessionSnapshot) => void
) => SessionAdapter;

export type CardLease = {
	release: () => Promise<void>;
	retry: () => void;
	updateSources: (sources: readonly CardSource[]) => void;
	updateAudioSources: (sourceIds: readonly string[]) => void;
	updateEventSources: (sourceIds: readonly string[]) => void;
	queryTimeline: (sourceId: string, startMs: number, endMs: number) => Promise<TimelineQueryData>;
	openTimelinePlayback: (
		sourceId: string,
		timestampMs: number,
		endTimeMs: number,
		playbackRate: number,
		onstatus: (status: StoredPlaybackStatus) => void
	) => Promise<TimelinePlaybackHandle | null>;
	setAudioMuted: (sourceId: string, muted: boolean) => void;
	startTalkback: (sourceId: string, signal?: AbortSignal) => Promise<void>;
	stopTalkback: () => Promise<void>;
	playQuickReply: (sourceId: string, assetId: string) => Promise<void>;
	playChime: (sourceId: string, assetId: string) => Promise<void>;
	ptzContinuous: (sourceId: string, movement: PtzMovement) => Promise<void>;
	ptzStop: (sourceId: string) => Promise<void>;
	listPtzPresets: (sourceId: string) => Promise<PtzPresetChoice[]>;
	gotoPtzPreset: (sourceId: string, presetId: number) => Promise<void>;
	captureSnapshot: (sourceId: string, maxDimension?: number) => Promise<SnapshotResult | null>;
	getVideoStats: (key: string) => Promise<VideoTileStats | null>;
};

type Consumer = {
	sources: readonly CardSource[];
	audioSourceIds: readonly string[];
	eventSourceIds: readonly string[];
	notify: (snapshot: SessionSnapshot) => void;
};

type Entry = {
	session: SessionAdapter;
	consumers: Set<Consumer>;
	talkbackOwner: Consumer | null;
	snapshot: SessionSnapshot;
};

export function sourceKey(source: Pick<CardSource, 'source_id' | 'quality'>): string {
	return JSON.stringify([source.source_id, source.quality]);
}

function desiredSources(consumers: Iterable<Consumer>): CardSource[] {
	const sources = new Map<string, CardSource>();
	for (const consumer of consumers) {
		for (const source of consumer.sources) sources.set(sourceKey(source), source);
	}
	if (sources.size > maxSources) {
		throw new Error(`A shared KeepPeek connection supports at most ${maxSources} live sources.`);
	}
	return [...sources.values()];
}

function desiredAudioSources(consumers: Iterable<Consumer>): string[] {
	const ids = new Set<string>();
	for (const consumer of consumers) {
		for (const id of consumer.audioSourceIds) ids.add(id);
	}
	return [...ids].slice(0, maxAudioStreams);
}

function desiredEventSources(consumers: Iterable<Consumer>): string[] {
	const ids = new Set<string>();
	for (const consumer of consumers) {
		for (const id of consumer.eventSourceIds) ids.add(id);
	}
	return [...ids].slice(0, maxSources);
}

export class KeepPeekConnectionManager {
	#entries = new Map<string, Entry>();
	#closing = new Map<string, Promise<void>>();
	#pending = 0;
	#factory: SessionFactory;

	constructor(factory: SessionFactory) {
		this.#factory = factory;
	}

	async acquire(
		config: Pick<CardConfig, 'endpoint' | 'token' | 'sources'>,
		notify: Consumer['notify'],
		signal?: AbortSignal
	): Promise<CardLease> {
		if (this.#pending >= 64) throw new Error('Too many cards are connecting.');
		this.#pending += 1;
		try {
			const endpoint = parseEndpoint(config.endpoint);
			const fingerprint = await crypto.subtle.digest(
				'SHA-256',
				new TextEncoder().encode(config.token)
			);
			const identity = JSON.stringify([endpoint, Array.from(new Uint8Array(fingerprint))]);
			await this.#closing.get(identity);
			if (signal?.aborted) throw new Error('Card was removed before connecting.');
			return this.attach(identity, { ...config, endpoint }, notify);
		} finally {
			this.#pending -= 1;
		}
	}

	private attach(
		identity: string,
		config: Pick<CardConfig, 'endpoint' | 'token' | 'sources'>,
		notify: Consumer['notify']
	): CardLease {
		let entry = this.#entries.get(identity);
		const consumer: Consumer = {
			sources: config.sources,
			audioSourceIds: [],
			eventSourceIds: [],
			notify
		};
		if (entry && entry.consumers.size >= 64) {
			throw new Error('A connection supports at most 64 cards.');
		}
		const sources = desiredSources([...(entry?.consumers ?? []), consumer]);
		if (!entry) {
			if (this.#entries.size + this.#closing.size >= 8) {
				throw new Error('A dashboard supports at most 8 KeepPeek connection identities.');
			}
			entry = this.createEntry(config);
			this.#entries.set(identity, entry);
		}
		const ownedEntry = entry;
		entry.consumers.add(consumer);
		notify(entry.snapshot);
		entry.session.configure(sources);
		return this.buildLease(identity, ownedEntry, consumer);
	}

	private buildLease(identity: string, ownedEntry: Entry, consumer: Consumer): CardLease {
		let released = false;
		const session = ownedEntry.session;
		const isReleased = () => released;
		return {
			updateSources: (nextSources) => {
				if (released) return;
				const next = desiredSources(
					[...ownedEntry.consumers].map((current) =>
						current === consumer ? { ...current, sources: nextSources } : current
					)
				);
				consumer.sources = nextSources;
				session.configure(next);
			},
			updateAudioSources: (sourceIds) => {
				if (released) return;
				consumer.audioSourceIds = [...sourceIds].slice(0, maxAudioStreams);
				session.setAudioSources?.(desiredAudioSources(ownedEntry.consumers));
			},
			updateEventSources: (sourceIds) => {
				if (released) return;
				consumer.eventSourceIds = [...sourceIds].slice(0, maxSources);
				session.setEventSources?.(desiredEventSources(ownedEntry.consumers));
			},
			...this.buildLeaseControls(ownedEntry, consumer, session, isReleased),
			retry: () => {
				if (!released) session.retry();
			},
			release: async () => {
				if (released) return;
				released = true;
				await this.release(identity, ownedEntry, consumer);
			}
		};
	}

	private buildLeaseControls(
		ownedEntry: Entry,
		consumer: Consumer,
		session: SessionAdapter,
		isReleased: () => boolean
	): Omit<
		CardLease,
		'updateSources' | 'updateAudioSources' | 'updateEventSources' | 'retry' | 'release'
	> {
		return {
			queryTimeline: (sourceId, startMs, endMs) =>
				isReleased() || !session.queryTimeline
					? Promise.resolve({ ranges: [], events: [] })
					: session.queryTimeline(sourceId, startMs, endMs),
			openTimelinePlayback: (sourceId, timestampMs, endTimeMs, playbackRate, onstatus) =>
				isReleased() || !session.openTimelinePlayback
					? Promise.resolve(null)
					: session.openTimelinePlayback(sourceId, timestampMs, endTimeMs, playbackRate, onstatus),
			setAudioMuted: (sourceId, muted) => {
				if (!isReleased()) session.setAudioMuted?.(sourceId, muted);
			},
			startTalkback: (sourceId, signal) => {
				if (isReleased() || !session.startTalkback) return Promise.resolve();
				ownedEntry.talkbackOwner = consumer;
				return session.startTalkback(sourceId, signal);
			},
			stopTalkback: () => {
				if (isReleased() || !session.stopTalkback || ownedEntry.talkbackOwner !== consumer) {
					return Promise.resolve();
				}
				ownedEntry.talkbackOwner = null;
				return session.stopTalkback();
			},
			playQuickReply: (sourceId, assetId) =>
				isReleased() || !session.playQuickReply
					? Promise.resolve()
					: session.playQuickReply(sourceId, assetId),
			playChime: (sourceId, assetId) =>
				isReleased() || !session.playChime
					? Promise.resolve()
					: session.playChime(sourceId, assetId),
			ptzContinuous: (sourceId, movement) =>
				isReleased() || !session.ptzContinuous
					? Promise.resolve()
					: session.ptzContinuous(sourceId, movement),
			ptzStop: (sourceId) =>
				isReleased() || !session.ptzStop ? Promise.resolve() : session.ptzStop(sourceId),
			listPtzPresets: (sourceId) =>
				isReleased() || !session.listPtzPresets
					? Promise.resolve([])
					: session.listPtzPresets(sourceId),
			gotoPtzPreset: (sourceId, presetId) =>
				isReleased() || !session.gotoPtzPreset
					? Promise.resolve()
					: session.gotoPtzPreset(sourceId, presetId),
			captureSnapshot: (sourceId, maxDimension) =>
				isReleased() || !session.captureSnapshot
					? Promise.resolve(null)
					: session.captureSnapshot(sourceId, maxDimension),
			getVideoStats: (key) =>
				isReleased() || !session.getVideoStats ? Promise.resolve(null) : session.getVideoStats(key)
		};
	}

	private async release(identity: string, entry: Entry, consumer: Consumer): Promise<void> {
		entry.consumers.delete(consumer);
		if (entry.talkbackOwner === consumer) {
			entry.talkbackOwner = null;
			void entry.session.stopTalkback?.().catch(() => undefined);
		}
		if (entry.consumers.size > 0) {
			entry.session.configure(desiredSources(entry.consumers));
			entry.session.setAudioSources?.(desiredAudioSources(entry.consumers));
			entry.session.setEventSources?.(desiredEventSources(entry.consumers));
			return;
		}
		this.#entries.delete(identity);
		// Start close synchronously so pagehide dispatches keepalive DELETE before unload.
		let closing: Promise<void>;
		try {
			closing = Promise.resolve(entry.session.close());
		} catch (error) {
			closing = Promise.reject(error);
		}
		this.#closing.set(identity, closing);
		try {
			await closing;
		} finally {
			this.#closing.delete(identity);
		}
	}

	private createEntry(config: Pick<CardConfig, 'endpoint' | 'token'>): Entry {
		const consumers = new Set<Consumer>();
		const entry: Entry = {
			consumers,
			talkbackOwner: null,
			snapshot: {
				status: 'connecting',
				message: null,
				cameras: [],
				streams: new Map()
			} as SessionSnapshot,
			session: this.#factory(config, (snapshot) => {
				entry.snapshot = snapshot;
				for (const consumer of consumers) consumer.notify(snapshot);
			})
		};
		return entry;
	}
}
