import { describe, expect, it, vi } from 'vitest';
import type {
	EventMetadataSearchOptions,
	StoredTimelineQueryOptions,
	StoredTimelineResult
} from './control-client';
import {
	mergeTimelineIntervals,
	subtractTimelineIntervals,
	TimelineRepository
} from './timeline-repository.svelte';

const emptyResult: StoredTimelineResult = { ranges: [], events: [] };

describe('TimelineRepository', () => {
	it('merges adjacent coverage and subtracts cached interiors', () => {
		expect(
			mergeTimelineIntervals([
				{ startMs: 20, endMs: 30 },
				{ startMs: 0, endMs: 10 },
				{ startMs: 10, endMs: 25 }
			])
		).toEqual([{ startMs: 0, endMs: 30 }]);
		expect(
			subtractTimelineIntervals(
				[{ startMs: 0, endMs: 100 }],
				[
					{ startMs: 10, endMs: 20 },
					{ startMs: 30, endMs: 70 }
				]
			)
		).toEqual([
			{ startMs: 0, endMs: 10 },
			{ startMs: 20, endMs: 30 },
			{ startMs: 70, endMs: 100 }
		]);
	});

	it('publishes pages immediately and queries only missing aligned windows', async () => {
		const calls: StoredTimelineQueryOptions[] = [];
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push(options);
					const page: StoredTimelineResult = {
						ranges: [
							{
								sourceId: 'front-door',
								streamId: 'main',
								startMs: options.startMs,
								endMs: options.endMs
							}
						],
						events: []
					};
					options.onPage?.(page);
					return page;
				}
			)
		};
		const repository = new TimelineRepository(client);

		await repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 110,
			endMs: 190,
			bucketMs: 50,
			prefetchMs: 10
		});
		expect(calls.map(({ startMs, endMs }) => [startMs, endMs])).toEqual([[100, 200]]);
		expect(repository.ranges).toHaveLength(1);

		await repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 150,
			endMs: 240,
			bucketMs: 50,
			prefetchMs: 10
		});
		expect(calls.map(({ startMs, endMs }) => [startMs, endMs])).toEqual([
			[100, 200],
			[200, 250]
		]);
	});

	it('loads availability before a bounded event metadata page', async () => {
		const timelineCalls: StoredTimelineQueryOptions[] = [];
		const eventCalls: EventMetadataSearchOptions[] = [];
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					timelineCalls.push(options);
					const result: StoredTimelineResult = {
						ranges: [{ sourceId: 'front-door', streamId: 'main', startMs: 100, endMs: 200 }],
						events: []
					};
					options.onPage?.(result);
					return result;
				}
			),
			searchEventMetadata: vi.fn(async (options: EventMetadataSearchOptions) => {
				eventCalls.push(options);
				return {
					hits: [
						{
							eventId: 'person-1',
							revision: 1,
							sourceId: 'front-door',
							eventType: 'person',
							origin: 'camera' as const,
							startMs: 150,
							endMs: null,
							confidence: 0.9,
							bbox: null,
							zone: null,
							text: null,
							hasImageAttachment: true,
							canonicalAttachment: {
								id: 'thumbnail',
								type: 'thumbnail',
								content_type: 'image/jpeg',
								byte_length: 12,
								ordinal: 0,
								timestamp_ms: 150
							},
							attachments: [
								{
									id: 'thumbnail',
									type: 'thumbnail',
									content_type: 'image/jpeg',
									byte_length: 12,
									ordinal: 0,
									timestamp_ms: 150
								}
							],
							imageAvailability: 'available' as const,
							iconKey: 'person' as const,
							rejectedIconKey: null,
							bboxAttachmentId: null,
							previewStartMs: 145,
							previewEndMs: 160,
							keyframes: [],
							keyframesTruncated: false
						}
					],
					nextPageToken: '',
					candidatesTruncated: false
				};
			})
		};
		const repository = new TimelineRepository(client);

		await repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			bucketMs: 10,
			prefetchMs: 0
		});

		expect(timelineCalls[0]?.includeEvents).toBe(false);
		expect(eventCalls[0]).toMatchObject({
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			pageSize: 128
		});
		expect(repository.events[0]?.attachments).toHaveLength(1);
	});

	it('uses prefetch hysteresis instead of querying each crossed bucket', async () => {
		const calls: Array<[number, number]> = [];
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push([options.startMs, options.endMs]);
					return { ranges: [], events: [] };
				}
			)
		};
		const repository = new TimelineRepository(client);
		const window = {
			sourceIds: ['front-door'],
			startMs: 1_000,
			endMs: 1_100,
			bucketMs: 10,
			prefetchMs: 100
		};

		await repository.loadWindow(window);
		await repository.loadWindow({ ...window, startMs: 1_010, endMs: 1_110 });
		expect(calls).toEqual([[900, 1_200]]);

		await repository.loadWindow({ ...window, startMs: 1_060, endMs: 1_160 });
		expect(calls).toEqual([
			[900, 1_200],
			[1_200, 1_260]
		]);
	});

	it('clamps aligned prefetch to the selected recording day', async () => {
		const calls: Array<[number, number]> = [];
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push([options.startMs, options.endMs]);
					return emptyResult;
				}
			)
		};
		const repository = new TimelineRepository(client);

		await repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			bucketMs: 50,
			prefetchMs: 1_000,
			minimumMs: 75,
			maximumMs: 225
		});

		expect(calls).toEqual([[75, 225]]);
	});

	it('cancels the previous generation when the source changes', async () => {
		const signals: AbortSignal[] = [];
		const client = {
			queryStoredTimeline: (options: StoredTimelineQueryOptions) => {
				signals.push(options.signal!);
				return new Promise<StoredTimelineResult>((resolve, reject) => {
					options.signal?.addEventListener('abort', () =>
						reject(new DOMException('cancelled', 'AbortError'))
					);
					if (options.sourceIds.includes('garage')) resolve(emptyResult);
				});
			}
		};
		const repository = new TimelineRepository(client);
		const first = repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 0,
			endMs: 100,
			bucketMs: 10,
			prefetchMs: 0
		});

		await repository.loadWindow({
			sourceIds: ['garage'],
			startMs: 0,
			endMs: 100,
			bucketMs: 10,
			prefetchMs: 0
		});
		await first;

		expect(signals[0]?.aborted).toBe(true);
		expect(repository.loading).toBe(false);
	});

	it('loads attachment-free metadata before a sparse thumbnail query', async () => {
		const calls: StoredTimelineQueryOptions[] = [];
		const event = {
			id: 'person-1',
			source_id: 'front-door',
			source: 'camera' as const,
			kind: 'person',
			start_time_ms: 150,
			end_time_ms: null,
			confidence: 0.9,
			bbox: null,
			zone: null,
			thumbnail_url: null,
			attachments: [
				{
					id: 'thumb-1',
					type: 'thumbnail',
					content_type: 'image/jpeg',
					byte_length: 100,
					ordinal: 0,
					timestamp_ms: 150
				}
			]
		};
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push(options);
					if (options.includeAttachments) {
						return {
							ranges: [],
							events: [{ ...event, revision: 1, thumbnail_url: 'blob:person-1' }]
						};
					}
					const result = { ranges: [], events: [event] };
					options.onPage?.(result);
					return result;
				}
			)
		};
		const repository = new TimelineRepository(client, {
			get: async () => null,
			put: async () => undefined
		});

		await repository.loadWindow({
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			bucketMs: 10,
			prefetchMs: 0,
			viewportExtentPx: 600
		});
		await vi.waitFor(() => expect(repository.events[0]?.thumbnail_url).toBe('blob:person-1'));
		expect(repository.events).toHaveLength(1);
		expect(repository.events[0]?.revision).toBe(1);

		expect(calls).toHaveLength(2);
		expect(calls[0]?.includeAttachments).toBe(false);
		expect(calls[1]).toMatchObject({
			sourceIds: ['front-door'],
			startMs: 150,
			endMs: 151,
			includeAttachments: true
		});
	});

	it('does not re-touch a cached thumbnail for an unchanged viewport', async () => {
		const memoryHits: string[] = [];
		const handlePerformanceEvent = (event: Event) => {
			const detail = (event as CustomEvent<{ name: string; eventId?: string }>).detail;
			if (detail.name === 'ThumbnailCacheHitMemory' && detail.eventId) {
				memoryHits.push(detail.eventId);
			}
		};
		window.addEventListener('keeppeek:timeline-performance', handlePerformanceEvent);
		const event = {
			id: 'person-1',
			source_id: 'front-door',
			source: 'camera' as const,
			kind: 'person',
			start_time_ms: 150,
			end_time_ms: null,
			confidence: 0.9,
			bbox: null,
			zone: null,
			thumbnail_url: null,
			attachments: [
				{
					id: 'thumb-1',
					type: 'thumbnail',
					content_type: 'image/jpeg',
					byte_length: 100,
					ordinal: 0,
					timestamp_ms: 150
				}
			]
		};
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					if (options.includeAttachments) {
						return {
							ranges: [],
							events: [{ ...event, revision: 1, thumbnail_url: 'blob:person-1' }]
						};
					}
					return { ranges: [], events: [event] };
				}
			)
		};
		const repository = new TimelineRepository(client, {
			get: async () => null,
			put: async () => undefined
		});
		const request = {
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			bucketMs: 10,
			prefetchMs: 0,
			viewportExtentPx: 600
		};

		try {
			await repository.loadWindow(request);
			await vi.waitFor(() => expect(repository.events[0]?.thumbnail_url).toBe('blob:person-1'));
			await repository.loadWindow(request);
			memoryHits.length = 0;
			await repository.loadWindow(request);
			expect(memoryHits).toEqual([]);
		} finally {
			repository.dispose();
			window.removeEventListener('keeppeek:timeline-performance', handlePerformanceEvent);
		}
	});

	it('retains rendered data but reloads coverage after reconnect revalidation', async () => {
		let calls = 0;
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls += 1;
					return {
						ranges: [
							{
								sourceId: 'front-door',
								streamId: 'main',
								startMs: options.startMs,
								endMs: options.endMs
							}
						],
						events: []
					};
				}
			)
		};
		const repository = new TimelineRepository(client);
		const request = {
			sourceIds: ['front-door'],
			startMs: 100,
			endMs: 200,
			bucketMs: 10,
			prefetchMs: 0
		};

		await repository.loadWindow(request);
		expect(repository.ranges).toHaveLength(1);
		repository.revalidate();
		expect(repository.ranges).toHaveLength(1);
		await repository.loadWindow(request);

		expect(calls).toBe(2);
		expect(repository.ranges).toHaveLength(1);
	});

	it('fetches thumbnails for zero-duration events with canonical snapshot attachments', async () => {
		const calls: StoredTimelineQueryOptions[] = [];
		const event = {
			id: 'instant-snap-1',
			source_id: 'front-door',
			source: 'camera' as const,
			kind: 'motion',
			start_time_ms: 150,
			end_time_ms: 150,
			confidence: null,
			bbox: null,
			zone: null,
			thumbnail_url: null,
			canonical_attachment_id: 'ingest-0',
			image_availability: 'available' as const,
			attachments: [
				{
					id: 'ingest-0',
					type: 'snapshot',
					content_type: 'image/jpeg',
					byte_length: 100,
					ordinal: 0,
					timestamp_ms: 150
				}
			]
		};
		const diskGet = vi.fn(async () => null);
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push(options);
					if (options.includeAttachments) {
						return {
							ranges: [],
							events: [{ ...event, revision: 1, thumbnail_url: 'blob:instant-snap-1' }]
						};
					}
					return { ranges: [], events: [event] };
				}
			)
		};
		const repository = new TimelineRepository(client, {
			get: diskGet,
			put: async () => undefined
		});

		try {
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 100,
				endMs: 200,
				bucketMs: 10,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			await vi.waitFor(() =>
				expect(repository.events[0]?.thumbnail_url).toBe('blob:instant-snap-1')
			);
			expect(calls).toHaveLength(2);
			expect(calls[1]).toMatchObject({
				sourceIds: ['front-door'],
				startMs: 150,
				endMs: 151,
				includeAttachments: true
			});
			expect(diskGet).toHaveBeenCalledWith(
				expect.objectContaining({
					eventId: 'instant-snap-1',
					attachmentId: 'ingest-0'
				})
			);
		} finally {
			repository.dispose();
		}
	});

	it('skips thumbnail fetches when image_availability is unavailable', async () => {
		const calls: StoredTimelineQueryOptions[] = [];
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push(options);
					return {
						ranges: [],
						events: [
							{
								id: 'unavail-1',
								source_id: 'front-door',
								source: 'camera' as const,
								kind: 'person',
								start_time_ms: 150,
								end_time_ms: 150,
								confidence: 0.9,
								bbox: null,
								zone: null,
								thumbnail_url: null,
								canonical_attachment_id: 'thumb-1',
								image_availability: 'unavailable' as const,
								attachments: [
									{
										id: 'thumb-1',
										type: 'thumbnail',
										content_type: 'image/jpeg',
										byte_length: 100,
										ordinal: 0,
										timestamp_ms: 150
									}
								]
							}
						]
					};
				}
			)
		};
		const diskGet = vi.fn(async () => null);
		const repository = new TimelineRepository(client, {
			get: diskGet,
			put: async () => undefined
		});

		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		try {
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 100,
				endMs: 200,
				bucketMs: 10,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			await vi.advanceTimersByTimeAsync(100);
			expect(calls).toHaveLength(1);
			expect(diskGet).not.toHaveBeenCalled();
			expect(repository.events[0]?.thumbnail_url).toBeNull();
		} finally {
			repository.dispose();
			vi.useRealTimers();
		}
	});

	it('preserves canonicalAttachment on searchEventMetadata hits when attachments array is empty', async () => {
		const calls: StoredTimelineQueryOptions[] = [];
		const canonicalAttachment = {
			id: 'ingest-0',
			type: 'snapshot',
			content_type: 'image/jpeg',
			byte_length: 256,
			ordinal: 0,
			timestamp_ms: 150
		};
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					calls.push(options);
					if (options.includeAttachments) {
						return {
							ranges: [],
							events: [
								{
									id: 'hit-1',
									source_id: 'front-door',
									revision: 2,
									source: 'camera' as const,
									kind: 'person',
									start_time_ms: 150,
									end_time_ms: 150,
									confidence: null,
									bbox: null,
									zone: null,
									thumbnail_url: 'blob:hit-1',
									canonical_attachment_id: 'ingest-0',
									image_availability: 'available' as const,
									attachments: [canonicalAttachment]
								}
							]
						};
					}
					return { ranges: [], events: [] };
				}
			),
			searchEventMetadata: vi.fn(async (_options: EventMetadataSearchOptions) => ({
				hits: [
					{
						eventId: 'hit-1',
						revision: 2,
						sourceId: 'front-door',
						eventType: 'person',
						origin: 'camera' as const,
						startMs: 150,
						endMs: 150,
						confidence: null,
						bbox: null,
						bboxAttachmentId: null,
						zone: null,
						text: null,
						previewStartMs: 140,
						previewEndMs: 160,
						attachments: [],
						canonicalAttachment,
						hasImageAttachment: true,
						imageAvailability: 'available' as const,
						iconKey: 'person' as const,
						rejectedIconKey: null,
						keyframes: [],
						keyframesTruncated: false
					}
				],
				candidatesTruncated: false,
				nextPageToken: ''
			}))
		};
		const diskGet = vi.fn(async () => null);
		const repository = new TimelineRepository(client, {
			get: diskGet,
			put: async () => undefined
		});

		try {
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 100,
				endMs: 200,
				bucketMs: 10,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			await vi.waitFor(() => expect(repository.events[0]?.thumbnail_url).toBe('blob:hit-1'));
			expect(diskGet).toHaveBeenCalledWith(
				expect.objectContaining({
					eventId: 'hit-1',
					attachmentId: 'ingest-0'
				})
			);
			expect(repository.events[0]?.attachments).toEqual([canonicalAttachment]);
		} finally {
			repository.dispose();
		}
	});

	it('fetches thumbnails for dense cards spaced ~68 px apart', async () => {
		const attachmentCalls: StoredTimelineQueryOptions[] = [];
		const events = [200, 268, 336].map((startMs, index) => ({
			id: `dense-${index}`,
			source_id: 'front-door',
			source: 'camera' as const,
			kind: 'animal',
			start_time_ms: startMs,
			end_time_ms: startMs + 1,
			confidence: 0.8,
			bbox: null,
			zone: null,
			thumbnail_url: null,
			canonical_attachment_id: `thumb-${index}`,
			image_availability: 'available' as const,
			attachments: [
				{
					id: `thumb-${index}`,
					type: 'thumbnail',
					content_type: 'image/jpeg',
					byte_length: 128,
					ordinal: 0,
					timestamp_ms: startMs
				}
			]
		}));
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					if (options.includeAttachments) {
						attachmentCalls.push(options);
						const matched = events.filter(
							(event) =>
								event.start_time_ms >= options.startMs && event.start_time_ms < options.endMs
						);
						return {
							ranges: [],
							events: matched.map((event) => ({
								...event,
								revision: 1,
								thumbnail_url: `blob:${event.id}`
							}))
						};
					}
					return { ranges: [], events };
				}
			)
		};
		const repository = new TimelineRepository(client, {
			get: async () => null,
			put: async () => undefined
		});

		try {
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 0,
				endMs: 1_000,
				bucketMs: 100,
				prefetchMs: 0,
				viewportExtentPx: 1_000
			});
			await vi.waitFor(() =>
				expect(repository.events.map((event) => event.thumbnail_url)).toEqual([
					'blob:dense-2',
					'blob:dense-1',
					'blob:dense-0'
				])
			);
			expect(attachmentCalls).toHaveLength(3);
		} finally {
			repository.dispose();
		}
	});

	it.each(['animal', 'pet', 'package'])(
		'prioritizes %s thumbnails over nearby generic motion events',
		async (priorityKind) => {
			const attachmentCalls: StoredTimelineQueryOptions[] = [];
			const events = [
				{
					id: 'motion-newer',
					source_id: 'front-door',
					source: 'camera' as const,
					kind: 'motion',
					start_time_ms: 510,
					end_time_ms: 511,
					confidence: 0.99,
					bbox: null,
					zone: null,
					thumbnail_url: null,
					canonical_attachment_id: 'thumb-motion',
					image_availability: 'available' as const,
					attachments: [
						{
							id: 'thumb-motion',
							type: 'thumbnail',
							content_type: 'image/jpeg',
							byte_length: 128,
							ordinal: 0,
							timestamp_ms: 510
						}
					]
				},
				{
					id: `${priorityKind}-older`,
					source_id: 'front-door',
					source: 'camera' as const,
					kind: priorityKind,
					start_time_ms: 500,
					end_time_ms: 501,
					confidence: 0.5,
					bbox: null,
					zone: null,
					thumbnail_url: null,
					canonical_attachment_id: `thumb-${priorityKind}`,
					image_availability: 'available' as const,
					attachments: [
						{
							id: `thumb-${priorityKind}`,
							type: 'thumbnail',
							content_type: 'image/jpeg',
							byte_length: 128,
							ordinal: 0,
							timestamp_ms: 500
						}
					]
				}
			];
			const client = {
				queryStoredTimeline: vi.fn(
					async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
						if (options.includeAttachments) {
							attachmentCalls.push(options);
							const matched = events.filter((event) => options.eventTypes?.includes(event.kind));
							return {
								ranges: [],
								events: matched.map((event) => ({
									...event,
									revision: 1,
									thumbnail_url: `blob:${event.id}`
								}))
							};
						}
						return { ranges: [], events };
					}
				)
			};
			const repository = new TimelineRepository(client, {
				get: async () => null,
				put: async () => undefined
			});

			try {
				await repository.loadWindow({
					sourceIds: ['front-door'],
					startMs: 0,
					endMs: 1_000,
					bucketMs: 100,
					prefetchMs: 0,
					viewportExtentPx: 1_000
				});
				await vi.waitFor(() =>
					expect(
						repository.events.find((event) => event.id === `${priorityKind}-older`)?.thumbnail_url
					).toBe(`blob:${priorityKind}-older`)
				);
				expect(attachmentCalls).toHaveLength(1);
				expect(attachmentCalls[0]?.eventTypes).toEqual([priorityKind]);
				expect(
					repository.events.find((event) => event.id === 'motion-newer')?.thumbnail_url
				).toBeNull();
			} finally {
				repository.dispose();
			}
		}
	);

	it('evicts decoded thumbnails across large timelines without repeated event scans', async () => {
		const events = Array.from({ length: 4_000 }, (_, index) => ({
			id: `ev-${index}`,
			source_id: 'front-door',
			source: 'camera' as const,
			kind: 'person',
			start_time_ms: 100_000 - index,
			end_time_ms: 100_000 - index,
			confidence: 0.9,
			bbox: null,
			zone: null,
			thumbnail_url: index < 30 ? `blob:ev-${index}` : null,
			canonical_attachment_id: `thumb-${index}`,
			image_availability: 'available' as const,
			attachments: [
				{
					id: `thumb-${index}`,
					type: 'thumbnail',
					content_type: 'image/jpeg',
					byte_length: 2 * 1_048_576,
					ordinal: 0,
					timestamp_ms: 100_000 - index
				}
			]
		}));
		const releaseObjectUrl = vi.fn();
		const client = {
			releaseObjectUrl,
			queryStoredTimeline: vi.fn(async () => ({ ranges: [], events }))
		};
		const repository = new TimelineRepository(client, {
			get: async () => null,
			put: async () => undefined
		});

		try {
			const started = performance.now();
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 90_000,
				endMs: 101_000,
				bucketMs: 100,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			const elapsedMs = performance.now() - started;
			const activeUrls = repository.events.filter((event) => event.thumbnail_url !== null);
			expect(activeUrls).toHaveLength(12);
			expect(releaseObjectUrl).toHaveBeenCalledTimes(18);
			expect(elapsedMs).toBeLessThan(1_000);
		} finally {
			repository.dispose();
		}
	});

	it('updates existing event thumbnails in place while keeping chronological merge order', async () => {
		let callCount = 0;
		const client = {
			queryStoredTimeline: vi.fn(
				async (options: StoredTimelineQueryOptions): Promise<StoredTimelineResult> => {
					callCount += 1;
					if (options.includeAttachments) {
						return {
							ranges: [],
							events: [
								{
									id: 'ev-2',
									source_id: 'front-door',
									source: 'camera' as const,
									kind: 'person',
									start_time_ms: 200,
									end_time_ms: 210,
									confidence: 0.9,
									bbox: null,
									zone: null,
									thumbnail_url: 'blob:ev-2',
									canonical_attachment_id: 'thumb-2',
									image_availability: 'available' as const,
									attachments: []
								}
							]
						};
					}
					return {
						ranges: [{ sourceId: 'front-door', streamId: 'main', startMs: 100, endMs: 400 }],
						events:
							callCount === 1
								? [
										{
											id: 'ev-3',
											source_id: 'front-door',
											source: 'camera' as const,
											kind: 'person',
											start_time_ms: 300,
											end_time_ms: 310,
											confidence: 0.9,
											bbox: null,
											zone: null,
											thumbnail_url: null,
											canonical_attachment_id: null,
											attachments: []
										},
										{
											id: 'ev-2',
											source_id: 'front-door',
											source: 'camera' as const,
											kind: 'person',
											start_time_ms: 200,
											end_time_ms: 210,
											confidence: 0.9,
											bbox: null,
											zone: null,
											thumbnail_url: null,
											canonical_attachment_id: 'thumb-2',
											image_availability: 'available' as const,
											attachments: [
												{
													id: 'thumb-2',
													type: 'thumbnail' as const,
													content_type: 'image/jpeg',
													byte_length: 128,
													ordinal: 0,
													timestamp_ms: 200
												}
											]
										}
									]
								: [
										{
											id: 'ev-4',
											source_id: 'front-door',
											source: 'camera' as const,
											kind: 'vehicle',
											start_time_ms: 350,
											end_time_ms: 360,
											confidence: 0.8,
											bbox: null,
											zone: null,
											thumbnail_url: null,
											canonical_attachment_id: null,
											attachments: []
										}
									]
					};
				}
			)
		};
		const repository = new TimelineRepository(client, {
			get: async () => null,
			put: async () => undefined
		});

		try {
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 100,
				endMs: 350,
				bucketMs: 50,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			await vi.waitFor(() =>
				expect(repository.events.find((event) => event.id === 'ev-2')?.thumbnail_url).toBe(
					'blob:ev-2'
				)
			);
			await repository.loadWindow({
				sourceIds: ['front-door'],
				startMs: 350,
				endMs: 450,
				bucketMs: 50,
				prefetchMs: 0,
				viewportExtentPx: 600
			});
			expect(repository.events.map((event) => event.id)).toEqual(['ev-4', 'ev-3', 'ev-2']);
			expect(repository.events.find((event) => event.id === 'ev-2')?.thumbnail_url).toBe(
				'blob:ev-2'
			);
		} finally {
			repository.dispose();
		}
	});
});
