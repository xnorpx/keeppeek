import { create } from '@bufbuild/protobuf';
import { timestampFromDate } from '@bufbuild/protobuf/wkt';
import { describe, expect, it } from 'vitest';
import {
	buildAdvancedSearchProto,
	buildDeleteSavedSearchCommand,
	buildListSavedSearchesCommand,
	buildSaveEventSearchCommand,
	decodePlannerDiagnostics,
	decodeSavedEventSearch,
	decodeSemanticSummary
} from './control-client-event-search';
import {
	EVENT_EXPRESSION_VERSION,
	eventExpressionToProto,
	protoToEventExpression,
	type EventExpressionNode
} from './event-expression';
import {
	EventSearchPlannerDiagnosticsSchema,
	EventSearchSemanticSummarySchema,
	SavedEventSearchRecordSchema
} from './proto/webrtc_pb';

const sampleExpression: EventExpressionNode = {
	op: 'and',
	children: [
		{ op: 'predicate', predicate: { kind: 'camera_ids', values: ['front-door', 'driveway'] } },
		{
			op: 'or',
			children: [
				{ op: 'predicate', predicate: { kind: 'event_types', values: ['person'] } },
				{ op: 'predicate', predicate: { kind: 'text', field: 'text', prefix: 'delivery' } }
			]
		},
		{
			op: 'not',
			child: { op: 'predicate', predicate: { kind: 'workflow', state: 'dismissed' } }
		}
	]
};

describe('control-client-event-search', () => {
	it('builds advanced search protobuf messages with expression trees and optional semantic ranking', () => {
		const embeddingValues = [0.125, -0.5, 0.75];
		const proto = buildAdvancedSearchProto({
			expression: sampleExpression,
			streamId: 'main',
			startMs: 1_000,
			endMs: 2_000,
			includePreviewKeyframes: true,
			semantic: {
				modelId: 'clip-vit-b32',
				modelVersion: '2026.01',
				values: embeddingValues,
				minimumScore: 0.42
			}
		});

		expect(proto.expressionVersion).toBe(EVENT_EXPRESSION_VERSION);
		expect(proto.includePreviewKeyframes).toBe(true);
		expect(protoToEventExpression(proto.expression)).toEqual(sampleExpression);
		expect(proto.semantic?.embedding?.modelId).toBe('clip-vit-b32');
		expect(proto.semantic?.embedding?.modelVersion).toBe('2026.01');
		expect(proto.semantic?.embedding?.values).toEqual(embeddingValues);
		expect(proto.semantic?.minimumScore).toBeCloseTo(0.42, 5);

		const minimal = buildAdvancedSearchProto({
			expression: { op: 'predicate', predicate: { kind: 'has_image' } },
			expressionVersion: 2,
			streamId: 'sub',
			startMs: 0,
			endMs: 100
		});
		expect(minimal.expressionVersion).toBe(2);
		expect(minimal.includePreviewKeyframes).toBe(false);
		expect(minimal.semantic).toBeUndefined();

		const noVersionSemantic = buildAdvancedSearchProto({
			expression: { op: 'predicate', predicate: { kind: 'missing_zone' } },
			streamId: 'main',
			startMs: 0,
			endMs: 100,
			semantic: { modelId: 'clip-v1', values: [1, 0] }
		});
		expect(noVersionSemantic.semantic?.embedding?.modelVersion).toBe('');
		expect(noVersionSemantic.semantic?.minimumScore).toBeUndefined();
	});

	it('decodes semantic summaries and planner diagnostics including absent inputs', () => {
		expect(decodeSemanticSummary(undefined)).toBeUndefined();
		expect(decodePlannerDiagnostics(undefined)).toBeUndefined();

		const searchedStart = new Date('2026-08-18T00:00:00Z');
		const searchedEnd = new Date('2026-08-18T06:00:00Z');
		const summary = decodeSemanticSummary(
			create(EventSearchSemanticSummarySchema, {
				modelId: 'clip-vit-b32',
				modelVersion: 'v1',
				producerId: 'ai-worker-1',
				dimensions: 512,
				scoreInterpretation: 'cosine_similarity',
				minimumScore: 0.35,
				searchedStartTime: timestampFromDate(searchedStart),
				searchedEndTime: timestampFromDate(searchedEnd),
				candidateCount: 1_500n,
				candidatesTruncated: true
			})
		);
		expect(summary).toEqual({
			modelId: 'clip-vit-b32',
			modelVersion: 'v1',
			producerId: 'ai-worker-1',
			dimensions: 512,
			scoreInterpretation: 'cosine_similarity',
			minimumScore: expect.closeTo(0.35, 5),
			searchedStartMs: searchedStart.getTime(),
			searchedEndMs: searchedEnd.getTime(),
			candidateCount: 1_500,
			candidatesTruncated: true
		});

		const emptyTimes = decodeSemanticSummary(
			create(EventSearchSemanticSummarySchema, {
				modelId: 'clip',
				candidateCount: 0n
			})
		);
		expect(emptyTimes?.searchedStartMs).toBe(0);
		expect(emptyTimes?.searchedEndMs).toBe(0);

		const diagnostics = decodePlannerDiagnostics(
			create(EventSearchPlannerDiagnosticsSchema, {
				planCategory: 'indexed_time_camera',
				estimatedCandidates: 240n,
				scannedCandidates: 198n,
				wallTimeMs: 14n
			})
		);
		expect(diagnostics).toEqual({
			planCategory: 'indexed_time_camera',
			estimatedCandidates: 240,
			scannedCandidates: 198,
			wallTimeMs: 14
		});
	});

	it('builds list, save, and delete saved-search commands and decodes saved records', () => {
		const listCmd = buildListSavedSearchesCommand('ws-local-1');
		expect(listCmd.action.case).toBe('listSavedSearches');
		if (listCmd.action.case !== 'listSavedSearches') throw new Error('expected listSavedSearches');
		expect(listCmd.action.value.localWorkspaceId).toBe('ws-local-1');

		const createCmd = buildSaveEventSearchCommand('ws-local-1', {
			expectedRevision: 0,
			name: 'Front door deliveries',
			expression: sampleExpression
		});
		expect(createCmd.action.case).toBe('saveSearch');
		if (createCmd.action.case !== 'saveSearch') throw new Error('expected saveSearch');
		expect(createCmd.action.value.searchId).toBe('');
		expect(createCmd.action.value.expectedRevision).toBe(0n);
		expect(createCmd.action.value.expressionVersion).toBe(EVENT_EXPRESSION_VERSION);
		expect(protoToEventExpression(createCmd.action.value.expression)).toEqual(sampleExpression);

		const updateCmd = buildSaveEventSearchCommand('ws-local-1', {
			searchId: 'saved-42',
			expectedRevision: 7,
			name: 'Updated filter',
			expression: sampleExpression,
			expressionVersion: 2
		});
		if (updateCmd.action.case !== 'saveSearch') throw new Error('expected saveSearch');
		expect(updateCmd.action.value.searchId).toBe('saved-42');
		expect(updateCmd.action.value.expectedRevision).toBe(7n);
		expect(updateCmd.action.value.expressionVersion).toBe(2);

		const deleteCmd = buildDeleteSavedSearchCommand('ws-local-1', 'saved-42', 8);
		expect(deleteCmd.action.case).toBe('deleteSavedSearch');
		if (deleteCmd.action.case !== 'deleteSavedSearch') {
			throw new Error('expected deleteSavedSearch');
		}
		expect(deleteCmd.action.value).toMatchObject({
			localWorkspaceId: 'ws-local-1',
			searchId: 'saved-42',
			expectedRevision: 8n
		});

		const updatedAt = new Date('2026-08-18T09:15:00Z');
		const decoded = decodeSavedEventSearch(
			create(SavedEventSearchRecordSchema, {
				searchId: 'saved-42',
				ownerId: 'operator-1',
				revision: 8n,
				name: 'Front door deliveries',
				expressionVersion: 1,
				expression: eventExpressionToProto(sampleExpression),
				unsupportedDraftJson: '',
				updatedAt: timestampFromDate(updatedAt),
				tombstonedReferences: ['deleted-cam-9'],
				editable: true
			})
		);
		expect(decoded).toEqual({
			searchId: 'saved-42',
			ownerId: 'operator-1',
			revision: 8,
			name: 'Front door deliveries',
			expressionVersion: 1,
			expression: sampleExpression,
			unsupportedDraftJson: '',
			updatedAtMs: updatedAt.getTime(),
			tombstonedReferences: ['deleted-cam-9'],
			editable: true
		});

		const sparseRecord = decodeSavedEventSearch(
			create(SavedEventSearchRecordSchema, {
				searchId: 'saved-legacy',
				unsupportedDraftJson: '{"v":99}',
				editable: false
			})
		);
		expect(sparseRecord.expression).toBeNull();
		expect(sparseRecord.updatedAtMs).toBe(0);
		expect(sparseRecord.unsupportedDraftJson).toBe('{"v":99}');
		expect(sparseRecord.editable).toBe(false);
	});
});
