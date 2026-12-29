import { create, toBinary } from '@bufbuild/protobuf';
import { timestampFromDate } from '@bufbuild/protobuf/wkt';
import { describe, expect, it } from 'vitest';
import {
	appendAnalyticsChunk,
	buildProtoActivityQuery,
	decodeActivitySummaryResponse,
	decodeAnalyticsStatus,
	MAX_ANALYTICS_RESPONSE_BYTES,
	protoConfidenceBand,
	type PendingAnalyticsTransfer
} from './control-client-analytics';
import {
	ActivityAnalyticsChunkSchema,
	ActivityAnalyticsStatusSchema,
	ActivityBreakdownRowSchema,
	ActivityBucketGranularity,
	ActivityCameraHealthStatus,
	ActivityCameraSourceHealthSchema,
	ActivityComparisonMode,
	ActivityComparisonSummarySchema,
	ActivityCompletenessState,
	ActivityDimension,
	ActivityDimensionEntrySchema,
	ActivityHeatmapCellSchema,
	ActivityMeasuresSchema,
	ActivityRetentionEvidenceSchema,
	ActivityRollupState,
	ActivitySeriesSchema,
	ActivitySourceHealthSummarySchema,
	ActivitySummaryResponseSchema,
	ActivityTimeBucketSchema,
	ActivityTimeIntervalSchema,
	ActivityWeekStart,
	DataChannelKind,
	EventConfidenceBand,
	EventImageFilter,
	EventOrigin,
	EventWorkflowQuerySchema
} from './proto/webrtc_pb';

function makePendingTransfer(): PendingAnalyticsTransfer {
	return {
		chunks: new Map(),
		chunkCount: null,
		totalBytes: 0,
		resolve: () => {},
		reject: () => {}
	};
}

describe('control-client-analytics', () => {
	it('maps all confidence bands and builds protobuf activity queries with explicit and default bounds', () => {
		expect(protoConfidenceBand('unknown')).toBe(EventConfidenceBand.UNKNOWN);
		expect(protoConfidenceBand('low')).toBe(EventConfidenceBand.LOW);
		expect(protoConfidenceBand('medium')).toBe(EventConfidenceBand.MEDIUM);
		expect(protoConfidenceBand('high')).toBe(EventConfidenceBand.HIGH);

		const workflow = create(EventWorkflowQuerySchema, { bookmarked: true });
		const startMs = Date.parse('2026-08-01T00:00:00Z');
		const endMs = Date.parse('2026-08-08T00:00:00Z');
		const fullQuery = buildProtoActivityQuery(
			'q-full',
			{
				startMs,
				endMs,
				timezone: 'America/Los_Angeles',
				granularity: 'hour_of_day',
				weekStart: 'sunday',
				filter: {
					sourceIds: ['front-door'],
					groupIds: ['perimeter'],
					eventTypes: ['person', 'vehicle'],
					origins: ['camera', 'keeppeek'],
					zones: ['driveway'],
					includeMissingZone: true,
					confidenceBands: ['high', 'low'],
					image: 'with'
				},
				groupBy: [
					'camera',
					'group',
					'event_type',
					'origin',
					'zone',
					'confidence_band',
					'image',
					'workflow'
				],
				comparison: 'previous_calendar',
				denseBuckets: false,
				maxBuckets: 48,
				maxSeries: 12,
				maxRankedRows: 10,
				includeHeatmap: true
			},
			workflow
		);

		expect(fullQuery.queryId).toBe('q-full');
		expect(fullQuery.timezone).toBe('America/Los_Angeles');
		expect(fullQuery.granularity).toBe(ActivityBucketGranularity.HOUR_OF_DAY);
		expect(fullQuery.weekStart).toBe(ActivityWeekStart.SUNDAY);
		expect(fullQuery.filter?.origins).toEqual([EventOrigin.CAMERA, EventOrigin.KEEPPEEK]);
		expect(fullQuery.filter?.image).toBe(EventImageFilter.WITH_IMAGE);
		expect(fullQuery.filter?.confidenceBands).toEqual([
			EventConfidenceBand.HIGH,
			EventConfidenceBand.LOW
		]);
		expect(fullQuery.filter?.workflow).toEqual(workflow);
		expect(fullQuery.groupBy).toEqual([
			ActivityDimension.CAMERA,
			ActivityDimension.GROUP,
			ActivityDimension.EVENT_TYPE,
			ActivityDimension.ORIGIN,
			ActivityDimension.ZONE,
			ActivityDimension.CONFIDENCE_BAND,
			ActivityDimension.IMAGE,
			ActivityDimension.WORKFLOW
		]);
		expect(fullQuery.comparison).toBe(ActivityComparisonMode.PREVIOUS_CALENDAR);
		expect(fullQuery.denseBuckets).toBe(false);
		expect(fullQuery.maxBuckets).toBe(48);
		expect(fullQuery.maxSeries).toBe(12);
		expect(fullQuery.maxRankedRows).toBe(10);
		expect(fullQuery.includeHeatmap).toBe(true);
		expect(fullQuery.channel).toBe(DataChannelKind.RELIABLE_DATA);

		const defaultQuery = buildProtoActivityQuery('q-default', {
			startMs,
			endMs,
			granularity: 'weekday_weekend',
			filter: { image: 'without' },
			comparison: 'previous_duration'
		});
		expect(defaultQuery.timezone).toBe('');
		expect(defaultQuery.granularity).toBe(ActivityBucketGranularity.WEEKDAY_WEEKEND);
		expect(defaultQuery.weekStart).toBe(ActivityWeekStart.UNSPECIFIED);
		expect(defaultQuery.filter?.image).toBe(EventImageFilter.WITHOUT_IMAGE);
		expect(defaultQuery.comparison).toBe(ActivityComparisonMode.PREVIOUS_DURATION);
		expect(defaultQuery.denseBuckets).toBe(true);
		expect(defaultQuery.maxBuckets).toBe(366);
		expect(defaultQuery.maxSeries).toBe(64);
		expect(defaultQuery.maxRankedRows).toBe(64);
		expect(defaultQuery.includeHeatmap).toBe(false);

		const mondayQuery = buildProtoActivityQuery('q-monday', {
			startMs,
			endMs,
			granularity: 'month',
			weekStart: 'monday'
		});
		expect(mondayQuery.granularity).toBe(ActivityBucketGranularity.MONTH);
		expect(mondayQuery.weekStart).toBe(ActivityWeekStart.MONDAY);
		expect(mondayQuery.filter?.image).toBe(EventImageFilter.ANY);
		expect(mondayQuery.comparison).toBe(ActivityComparisonMode.NONE);
	});

	it('decodes analytics status across rollup states and optional timestamps', () => {
		const oldest = new Date('2026-07-01T00:00:00Z');
		const rebuilt = new Date('2026-08-10T12:30:00Z');
		const decoded = decodeAnalyticsStatus(
			create(ActivityAnalyticsStatusSchema, {
				state: ActivityRollupState.READY,
				analyticsGeneration: 7n,
				schemaVersion: 3,
				siteTimezone: 'America/New_York',
				weekStart: ActivityWeekStart.SUNDAY,
				tzdbVersion: '2026a',
				rollupRowCount: 1_234n,
				maxRollupRows: 100_000n,
				oldestRetainedEventTime: timestampFromDate(oldest),
				lastRebuildCompletedAt: timestampFromDate(rebuilt),
				statusDetail: 'healthy'
			})
		);
		expect(decoded).toEqual({
			state: 'ready',
			analyticsGeneration: 7,
			schemaVersion: 3,
			siteTimezone: 'America/New_York',
			weekStart: 'sunday',
			tzdbVersion: '2026a',
			rollupRowCount: 1_234,
			maxRollupRows: 100_000,
			oldestRetainedEventMs: oldest.getTime(),
			lastRebuildCompletedAtMs: rebuilt.getTime(),
			statusDetail: 'healthy'
		});

		const stateCases: Array<[ActivityRollupState, string]> = [
			[ActivityRollupState.REBUILDING, 'rebuilding'],
			[ActivityRollupState.DEGRADED, 'degraded'],
			[ActivityRollupState.UNSPECIFIED, 'unavailable']
		];
		for (const [protoState, expected] of stateCases) {
			const sparse = decodeAnalyticsStatus(
				create(ActivityAnalyticsStatusSchema, { state: protoState })
			);
			expect(sparse.state).toBe(expected);
			expect(sparse.siteTimezone).toBe('UTC');
			expect(sparse.weekStart).toBe('monday');
			expect(sparse.oldestRetainedEventMs).toBeNull();
			expect(sparse.lastRebuildCompletedAtMs).toBeNull();
			expect(sparse.statusDetail).toBeNull();
		}
	});

	it('decodes complete activity summary responses including comparisons, buckets, series, heatmap, and health', () => {
		const generatedAt = new Date('2026-08-18T10:00:00Z');
		const start = new Date('2026-08-17T00:00:00Z');
		const end = new Date('2026-08-18T00:00:00Z');
		const measures = create(ActivityMeasuresSchema, {
			eventCount: 12n,
			distinctEventCount: 10n,
			intervalEventCount: 4n,
			openIntervalEventCount: 1n,
			totalDurationMs: 24_000n,
			averageDurationMs: 6_000,
			withImageCount: 9n,
			withConfidenceCount: 8n,
			withZoneCount: 5n,
			percentWithImage: 75,
			percentWithConfidence: 66.7,
			percentWithZone: 41.7
		});
		const row = create(ActivityBreakdownRowSchema, {
			key: 'front-door',
			label: 'Front Door',
			isUnknown: false,
			measures,
			sharePercent: 100
		});

		const protoResponse = create(ActivitySummaryResponseSchema, {
			queryId: 'q-1',
			generatedAt: timestampFromDate(generatedAt),
			startTime: timestampFromDate(start),
			endTime: timestampFromDate(end),
			timezone: 'Europe/Berlin',
			tzdbVersion: '2026a',
			granularity: ActivityBucketGranularity.WEEK,
			weekStart: ActivityWeekStart.SUNDAY,
			analyticsGeneration: 9n,
			groupPolicyRevision: 2n,
			dataSource: 'rollup',
			rollupState: ActivityRollupState.DEGRADED,
			totals: measures,
			comparison: create(ActivityComparisonSummarySchema, {
				mode: ActivityComparisonMode.PREVIOUS_DURATION,
				startTime: timestampFromDate(new Date('2026-08-16T00:00:00Z')),
				endTime: timestampFromDate(start),
				totals: measures,
				eventCountDelta: 3n,
				eventCountDeltaPercent: 25,
				completeness: ActivityCompletenessState.PARTIAL_RETENTION,
				retentionPartial: true,
				sourceHealthGap: true
			}),
			buckets: [
				create(ActivityTimeBucketSchema, {
					startTime: timestampFromDate(start),
					endTime: timestampFromDate(end),
					label: 'Mon',
					utcOffsetSeconds: 7200,
					dstFold: 1,
					partialCurrent: true,
					completeness: ActivityCompletenessState.SOURCE_GAP,
					retentionPartial: false,
					sourceHealthGap: true,
					measures
				})
			],
			series: [
				create(ActivitySeriesSchema, {
					dimensions: [
						create(ActivityDimensionEntrySchema, {
							dimension: ActivityDimension.CAMERA,
							value: 'front-door'
						}),
						create(ActivityDimensionEntrySchema, {
							dimension: ActivityDimension.UNSPECIFIED,
							value: 'ignored'
						})
					],
					label: 'Front Door',
					totals: measures,
					bucketCounts: [5n, 7n]
				})
			],
			seriesTruncated: true,
			heatmap: [
				create(ActivityHeatmapCellSchema, {
					weekday: 1,
					localHour: 14,
					eventCount: 6n,
					distinctEventCount: 5n,
					completeness: ActivityCompletenessState.PARTIAL_CURRENT
				})
			],
			byCamera: [row],
			byEventType: [row],
			byZone: [row],
			byOrigin: [row],
			byConfidenceBand: [row],
			byGroup: [row],
			retention: create(ActivityRetentionEvidenceSchema, {
				partialRetention: true,
				oldestRetainedEventTime: timestampFromDate(start),
				deletedEventCountInRange: 2n,
				deletedIntervals: [
					create(ActivityTimeIntervalSchema, {
						startTime: timestampFromDate(start),
						endTime: timestampFromDate(end)
					})
				]
			}),
			sourceHealth: create(ActivitySourceHealthSummarySchema, {
				authorizedCameras: 5n,
				reportingCameras: 1n,
				healthyNoReportsCameras: 1n,
				missingHealthCameras: 1n,
				noExpectedSourceCameras: 1n,
				unknownHistoryCameras: 1n,
				cameras: [
					create(ActivityCameraSourceHealthSchema, {
						cameraId: 'c1',
						displayName: 'C1',
						status: ActivityCameraHealthStatus.REPORTING,
						reportedEvents: 10n,
						missingHealthMs: 0n,
						healthyObservedMs: 1_000n
					}),
					create(ActivityCameraSourceHealthSchema, {
						cameraId: 'c2',
						displayName: 'C2',
						status: ActivityCameraHealthStatus.HEALTHY_NO_REPORTS
					}),
					create(ActivityCameraSourceHealthSchema, {
						cameraId: 'c3',
						displayName: 'C3',
						status: ActivityCameraHealthStatus.MISSING_HEALTH
					}),
					create(ActivityCameraSourceHealthSchema, {
						cameraId: 'c4',
						displayName: 'C4',
						status: ActivityCameraHealthStatus.NO_EXPECTED_SOURCE
					}),
					create(ActivityCameraSourceHealthSchema, {
						cameraId: 'c5',
						displayName: 'C5',
						status: ActivityCameraHealthStatus.UNSPECIFIED
					})
				]
			}),
			provenanceNotice: 'Partial retention applied',
			exact: false
		});

		const decoded = decodeActivitySummaryResponse(protoResponse);
		expect(decoded.generatedAtMs).toBe(generatedAt.getTime());
		expect(decoded.granularity).toBe('week');
		expect(decoded.weekStart).toBe('sunday');
		expect(decoded.rollupState).toBe('degraded');
		expect(decoded.comparison).toMatchObject({
			mode: 'previous_duration',
			eventCountDelta: 3,
			eventCountDeltaPercent: 25,
			completeness: 'partial_retention',
			retentionPartial: true,
			sourceHealthGap: true
		});
		expect(decoded.buckets[0]).toMatchObject({
			label: 'Mon',
			utcOffsetSeconds: 7200,
			dstFold: 1,
			partialCurrent: true,
			completeness: 'source_gap'
		});
		expect(decoded.series[0]).toMatchObject({
			dimensions: { camera: 'front-door' },
			bucketCounts: [5, 7]
		});
		expect(decoded.heatmap[0]).toMatchObject({
			weekday: 1,
			localHour: 14,
			eventCount: 6,
			completeness: 'partial_current'
		});
		expect(decoded.retention.deletedIntervals).toEqual([
			{ startMs: start.getTime(), endMs: end.getTime() }
		]);
		expect(decoded.sourceHealth.cameras.map((cam) => cam.status)).toEqual([
			'reporting',
			'healthy_no_reports',
			'missing_health',
			'no_expected_source',
			'unknown_history'
		]);
		expect(decoded.exact).toBe(false);

		const sparse = decodeActivitySummaryResponse(
			create(ActivitySummaryResponseSchema, {
				queryId: 'q-sparse',
				granularity: ActivityBucketGranularity.UNSPECIFIED
			})
		);
		expect(sparse.timezone).toBe('UTC');
		expect(sparse.granularity).toBe('day');
		expect(sparse.comparison).toBeNull();
		expect(sparse.totals.averageDurationMs).toBeNull();
		expect(sparse.totals.percentWithImage).toBeNull();
	});

	it('reassembles out-of-order analytics chunks and rejects malformed, duplicate, or oversized transfers', () => {
		const response = create(ActivitySummaryResponseSchema, {
			queryId: 'chunked-1',
			timezone: 'UTC',
			granularity: ActivityBucketGranularity.HOUR,
			exact: true
		});
		const bytes = toBinary(ActivitySummaryResponseSchema, response);
		const midpoint = Math.floor(bytes.byteLength / 2);

		const transfer = makePendingTransfer();
		expect(
			appendAnalyticsChunk(
				transfer,
				create(ActivityAnalyticsChunkSchema, {
					queryId: 'chunked-1',
					chunkIndex: 1,
					chunkCount: 2,
					payload: bytes.slice(midpoint)
				})
			)
		).toBeNull();

		const completed = appendAnalyticsChunk(
			transfer,
			create(ActivityAnalyticsChunkSchema, {
				queryId: 'chunked-1',
				chunkIndex: 0,
				chunkCount: 2,
				payload: bytes.slice(0, midpoint)
			})
		);
		expect(completed?.queryId).toBe('chunked-1');
		expect(completed?.granularity).toBe('hour');
		expect(completed?.exact).toBe(true);

		expect(() =>
			appendAnalyticsChunk(
				makePendingTransfer(),
				create(ActivityAnalyticsChunkSchema, {
					chunkIndex: 0,
					chunkCount: 0,
					payload: new Uint8Array()
				})
			)
		).toThrow('metadata is invalid');

		expect(() =>
			appendAnalyticsChunk(
				makePendingTransfer(),
				create(ActivityAnalyticsChunkSchema, {
					chunkIndex: 2,
					chunkCount: 2,
					payload: new Uint8Array()
				})
			)
		).toThrow('metadata is invalid');

		const mismatch = makePendingTransfer();
		appendAnalyticsChunk(
			mismatch,
			create(ActivityAnalyticsChunkSchema, {
				chunkIndex: 0,
				chunkCount: 2,
				payload: new Uint8Array([1])
			})
		);
		expect(() =>
			appendAnalyticsChunk(
				mismatch,
				create(ActivityAnalyticsChunkSchema, {
					chunkIndex: 1,
					chunkCount: 3,
					payload: new Uint8Array([2])
				})
			)
		).toThrow('chunk count changed');

		const duplicate = makePendingTransfer();
		appendAnalyticsChunk(
			duplicate,
			create(ActivityAnalyticsChunkSchema, {
				chunkIndex: 0,
				chunkCount: 2,
				payload: new Uint8Array([1])
			})
		);
		expect(() =>
			appendAnalyticsChunk(
				duplicate,
				create(ActivityAnalyticsChunkSchema, {
					chunkIndex: 0,
					chunkCount: 2,
					payload: new Uint8Array([1])
				})
			)
		).toThrow('Duplicate activity analytics chunk');

		const oversized = makePendingTransfer();
		expect(() =>
			appendAnalyticsChunk(
				oversized,
				create(ActivityAnalyticsChunkSchema, {
					chunkIndex: 0,
					chunkCount: 1,
					payload: new Uint8Array(MAX_ANALYTICS_RESPONSE_BYTES + 1)
				})
			)
		).toThrow('exceeded 1 MiB limit');
	});
});
