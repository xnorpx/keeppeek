import { create } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import {
	StoredMediaMessageSchema,
	StoredMediaMode,
	StoredMediaStateSchema,
	StoredMediaStatus
} from '../proto/webrtc_pb';
import {
	DirectStoredPlayback,
	mergeCoverageRanges,
	type StoredPlaybackStatus
} from './direct-stored-media';

describe('DirectStoredPlayback and coverage helpers', () => {
	it('merges overlapping and near-adjacent coverage ranges', () => {
		expect(
			mergeCoverageRanges([
				{ startMs: 10_000, endMs: 20_000 },
				{ startMs: 21_500, endMs: 30_000 },
				{ startMs: 50_000, endMs: 60_000 },
				{ startMs: 15_000, endMs: 25_000 }
			])
		).toEqual([
			{ startMs: 10_000, endMs: 30_000 },
			{ startMs: 50_000, endMs: 60_000 }
		]);
	});

	it('tracks playback state transitions, media clock, and close cleanup', async () => {
		const statuses: StoredPlaybackStatus[] = [];
		const onCloseRpc = vi.fn(async () => undefined);
		const player = new DirectStoredPlayback('tlp-1', 100_000, {
			onStatus: (status) => statuses.push(status),
			onCloseRpc
		});
		player.applyState(
			create(StoredMediaStateSchema, {
				storedMediaId: 'tlp-1',
				generation: 1n,
				status: StoredMediaStatus.ACTIVE,
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 2,
				requestedTime: { seconds: 100n, nanos: 0 },
				fragmentTime: { seconds: 100n, nanos: 0 }
			})
		);
		expect(statuses.at(-1)).toMatchObject({
			status: 'playing',
			playbackRate: 2,
			currentTimeMs: 100_000
		});
		player.updateMediaTime(5.5);
		expect(player.currentTimeMs).toBe(105_500);

		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'initialization',
					value: {
						storedMediaId: 'tlp-1',
						generation: 1n,
						initializationId: 1n,
						contentType: 'video/mp4; codecs="avc1.640028"',
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([1, 2, 3])
					}
				}
			})
		);
		await player.close();
		expect(onCloseRpc).toHaveBeenCalledTimes(1);
	});

	it('triggers refill near end of delivered buffer and resets cleanly across generations', async () => {
		const onRefill = vi.fn();
		const player = new DirectStoredPlayback('tlp-2', 100_000, {
			onStatus: () => undefined,
			onCloseRpc: async () => undefined,
			onRefill
		});
		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'fragment',
					value: {
						storedMediaId: 'tlp-2',
						generation: 1n,
						initializationId: 1n,
						sequence: 1n,
						startTime: { seconds: 100n, nanos: 0 },
						duration: { seconds: 10n, nanos: 0 },
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([4, 5, 6])
					}
				}
			})
		);
		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'initialization',
					value: {
						storedMediaId: 'tlp-2',
						generation: 1n,
						initializationId: 1n,
						contentType: 'video/mp4; codecs="avc1.640028"',
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([1, 2, 3])
					}
				}
			})
		);
		player.applyState(
			create(StoredMediaStateSchema, {
				storedMediaId: 'tlp-2',
				generation: 1n,
				status: StoredMediaStatus.ACTIVE,
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				requestedTime: { seconds: 100n, nanos: 0 },
				fragmentTime: { seconds: 100n, nanos: 0 }
			})
		);
		player.updateMediaTime(8);
		expect(onRefill).toHaveBeenCalledTimes(1);
		expect(onRefill).toHaveBeenCalledWith(108_000);

		player.applyState(
			create(StoredMediaStateSchema, {
				storedMediaId: 'tlp-2',
				generation: 2n,
				status: StoredMediaStatus.ACTIVE,
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				requestedTime: { seconds: 200n, nanos: 0 },
				fragmentTime: { seconds: 200n, nanos: 0 }
			})
		);
		expect(player.currentTimeMs).toBe(200_000);
		await player.close();
	});

	it('waits for new generation init across codec change when fragment arrives first', async () => {
		const onRefill = vi.fn();
		const player = new DirectStoredPlayback('tlp-3', 100_000, {
			onStatus: () => undefined,
			onCloseRpc: async () => undefined,
			onRefill
		});
		player.applyState(
			create(StoredMediaStateSchema, {
				storedMediaId: 'tlp-3',
				generation: 1n,
				status: StoredMediaStatus.ACTIVE,
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				requestedTime: { seconds: 100n, nanos: 0 },
				fragmentTime: { seconds: 100n, nanos: 0 }
			})
		);
		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'initialization',
					value: {
						storedMediaId: 'tlp-3',
						generation: 1n,
						initializationId: 1n,
						contentType: 'video/mp4; codecs="avc1.640028"',
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([1, 2, 3])
					}
				}
			})
		);
		player.applyState(
			create(StoredMediaStateSchema, {
				storedMediaId: 'tlp-3',
				generation: 2n,
				status: StoredMediaStatus.ACTIVE,
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				requestedTime: { seconds: 200n, nanos: 0 },
				fragmentTime: { seconds: 200n, nanos: 0 }
			})
		);
		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'fragment',
					value: {
						storedMediaId: 'tlp-3',
						generation: 2n,
						initializationId: 1n,
						sequence: 1n,
						startTime: { seconds: 200n, nanos: 0 },
						duration: { seconds: 10n, nanos: 0 },
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([7, 8, 9])
					}
				}
			})
		);
		player.updateMediaTime(8);
		expect(onRefill).not.toHaveBeenCalled();

		player.handleMessage(
			create(StoredMediaMessageSchema, {
				message: {
					case: 'initialization',
					value: {
						storedMediaId: 'tlp-3',
						generation: 2n,
						initializationId: 1n,
						contentType: 'video/mp4; codecs="hev1.1.6.L120.90"',
						chunkIndex: 0,
						chunkCount: 1,
						payload: new Uint8Array([4, 5, 6])
					}
				}
			})
		);
		player.updateMediaTime(8);
		expect(onRefill).toHaveBeenCalledTimes(1);
		expect(onRefill).toHaveBeenCalledWith(208_000);
		await player.close();
	});
});
