import { create } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import { ShareEvidenceSchema } from './proto/webrtc_pb';
import { RangeSharePreview } from './sharing-range-preview';
import {
	FailedRangeExport,
	guestExportByteLimitError,
	incompatibleRangeCodec,
	missingRangeProof,
	type RangePreparation,
	type RecordingShareTarget
} from './sharing-range';

const baseTarget: RecordingShareTarget = {
	sourceId: 'front-door',
	startMs: 10_000,
	endMs: 25_000
};
const guard = { sourceId: 'front-door', startMs: 10_000n, endMs: 25_000n };

function makeJob(overrides: Record<string, unknown> = {}) {
	return {
		id: 'job-main',
		sourceId: 'front-door',
		streamId: 'main' as const,
		requestedStartMs: 10_000,
		requestedEndMs: 25_000,
		alignedStartMs: 10_000,
		status: 'ready' as const,
		progress: 1,
		bytesWritten: 2048,
		estimatedBytes: 2048,
		fileName: 'clip.mp4',
		sha256: null,
		expiresAtMs: Date.now() + 120_000,
		missingRanges: [],
		error: null,
		retryable: false,
		burnInTimestamp: false,
		eventSeed: null,
		...overrides
	};
}

function makeClient() {
	return {
		getServerCapabilities: vi.fn().mockResolvedValue({
			capabilityIds: ['keeppeek.guest-range.v1'],
			storedMediaSources: []
		}),
		getRecordingCoverage: vi.fn().mockResolvedValue({
			cameras: [
				{
					camera_id: 'front-door',
					streams: [
						{ stream_id: 'main', recording_stream_id: 'front-door/main' },
						{ stream_id: 'sub', recording_stream_id: 'front-door/sub' }
					]
				}
			]
		}),
		queryStoredTimeline: vi.fn().mockResolvedValue({
			ranges: [
				{ sourceId: 'front-door', streamId: 'main', startMs: 10_000, endMs: 25_000 },
				{ sourceId: 'front-door', streamId: 'sub', startMs: 10_000, endMs: 25_000 }
			],
			events: []
		}),
		getEventWorkflow: vi.fn().mockResolvedValue({ states: [] }),
		listExports: vi.fn().mockResolvedValue([]),
		getExport: vi.fn(),
		createExport: vi.fn().mockResolvedValue(makeJob())
	};
}

function makePreparation(
	client: ReturnType<typeof makeClient>,
	target: RecordingShareTarget = baseTarget
): RangePreparation {
	return {
		client: client as unknown as RangePreparation['client'],
		target
	};
}

describe('RangeSharePreview', () => {
	it('reuses a ready selection on reload without re-preparing the export', async () => {
		const client = makeClient();
		client.listExports.mockResolvedValue([makeJob({ id: 'cached-main' })]);
		const evidence = create(ShareEvidenceSchema);
		const previewFn = vi.fn().mockResolvedValue(evidence);
		const session = new RangeSharePreview(previewFn);
		const range = makePreparation(client);

		const first = await session.load(range, 'reload', new AbortController().signal);
		const second = await session.load(range, 'reload', new AbortController().signal);

		expect(first).toEqual({ evidence, guard });
		expect(second).toEqual({ evidence, guard });
		expect(client.listExports).toHaveBeenCalledTimes(1);
		expect(client.createExport).not.toHaveBeenCalled();
		expect(previewFn).toHaveBeenCalledTimes(2);
	});

	it('reuses a remembered waiting-phase export on reload and transitions to ready', async () => {
		const client = makeClient();
		client.createExport.mockResolvedValue(
			makeJob({ id: 'slow-job', status: 'failed', error: 'export still flushing' })
		);
		client.getExport.mockResolvedValue(makeJob({ id: 'slow-job', status: 'ready' }));
		const evidence = create(ShareEvidenceSchema);
		const previewFn = vi.fn().mockResolvedValue(evidence);
		const session = new RangeSharePreview(previewFn);
		const range = makePreparation(client);

		const firstError = await session
			.load(range, 'reload', new AbortController().signal)
			.catch((cause: unknown) => cause);
		expect(firstError).toBeInstanceOf(FailedRangeExport);
		expect(session.recovery(firstError)).toBe('replacement');

		const reloaded = await session.load(range, 'reload', new AbortController().signal);
		expect(reloaded).toEqual({ evidence, guard });
		expect(client.createExport).toHaveBeenCalledTimes(1);
		expect(client.getExport).toHaveBeenCalledWith('slow-job');

		await session.load(range, 'reload', new AbortController().signal);
		expect(client.getExport).toHaveBeenCalledTimes(1);
	});

	it('recovers from CorrectedRangeStream by switching to an alternate stream only when unspecified', async () => {
		const correctedAudioMessage =
			'recorded audio correction prevents verification of the selected source interval';
		const client = makeClient();
		client.createExport
			.mockRejectedValueOnce(new Error(correctedAudioMessage))
			.mockResolvedValueOnce(makeJob({ id: 'sub-export', streamId: 'sub' }));
		const evidence = create(ShareEvidenceSchema);
		const previewFn = vi.fn().mockResolvedValue(evidence);
		const session = new RangeSharePreview(previewFn);

		const result = await session.load(
			makePreparation(client, baseTarget),
			'reload',
			new AbortController().signal
		);
		expect(result).toEqual({ evidence, guard });
		expect(client.createExport.mock.calls.map(([req]) => req.streamId)).toEqual(['main', 'sub']);

		const pinnedClient = makeClient();
		pinnedClient.createExport.mockRejectedValue(new Error(correctedAudioMessage));
		const pinnedSession = new RangeSharePreview(vi.fn());
		await expect(
			pinnedSession.load(
				makePreparation(pinnedClient, { ...baseTarget, streamId: 'main' }),
				'reload',
				new AbortController().signal
			)
		).rejects.toThrow(correctedAudioMessage);
		expect(pinnedClient.createExport).toHaveBeenCalledTimes(1);
	});

	it('classifies byte-limit alternate recovery, replacement recovery, and replaceable artifacts', async () => {
		const client = makeClient();
		client.createExport.mockResolvedValue(
			makeJob({ id: 'over-limit', status: 'failed', error: guestExportByteLimitError })
		);
		const session = new RangeSharePreview(vi.fn());
		const range = makePreparation(client);

		const byteLimitCause = await session
			.load(range, 'reload', new AbortController().signal)
			.catch((cause: unknown) => cause);
		expect(session.recovery(byteLimitCause)).toBe('alternate');
		expect(session.recovery(new Error(missingRangeProof))).toBeUndefined();

		const pinnedClient = makeClient();
		pinnedClient.createExport.mockResolvedValue(
			makeJob({ id: 'over-limit-pinned', status: 'failed', error: guestExportByteLimitError })
		);
		const pinned = new RangeSharePreview(vi.fn());
		const pinnedCause = await pinned
			.load(
				makePreparation(pinnedClient, { ...baseTarget, streamId: 'main' }),
				'reload',
				new AbortController().signal
			)
			.catch((cause: unknown) => cause);
		expect(pinned.recovery(pinnedCause)).toBeUndefined();

		const reusedClient = makeClient();
		reusedClient.listExports.mockResolvedValue([makeJob({ id: 'legacy-reused' })]);
		const reusedSession = new RangeSharePreview(
			vi.fn().mockRejectedValue(new Error(missingRangeProof))
		);
		const missingProofCause = await reusedSession
			.load(makePreparation(reusedClient), 'reload', new AbortController().signal)
			.catch((cause: unknown) => cause);
		expect(reusedSession.recovery(missingProofCause)).toBe('replacement');

		const freshClient = makeClient();
		const freshSession = new RangeSharePreview(
			vi.fn().mockRejectedValue(new Error(missingRangeProof))
		);
		const freshProofCause = await freshSession
			.load(makePreparation(freshClient), 'reload', new AbortController().signal)
			.catch((cause: unknown) => cause);
		expect(freshSession.recovery(freshProofCause)).toBeUndefined();
		expect(
			freshSession.recovery(new Error('the completed export file is no longer available'))
		).toBe('replacement');
	});

	it('exhausts fallback and rethrows the original preview error when alternate preparation fails', async () => {
		const client = makeClient();
		client.listExports.mockResolvedValue([makeJob({ id: 'main-ready', streamId: 'main' })]);
		client.getRecordingCoverage.mockResolvedValue({
			cameras: [
				{
					camera_id: 'front-door',
					streams: [
						{ stream_id: 'main', recording_stream_id: 'front-door/shared' },
						{ stream_id: 'sub', recording_stream_id: 'front-door/shared' }
					]
				}
			]
		});
		const previewFn = vi.fn().mockRejectedValue(new Error(incompatibleRangeCodec));
		const session = new RangeSharePreview(previewFn);
		const range = makePreparation(client);

		await expect(session.load(range, 'reload', new AbortController().signal)).rejects.toThrow(
			incompatibleRangeCodec
		);
		expect(previewFn).toHaveBeenCalledTimes(1);

		await expect(session.load(range, 'reload', new AbortController().signal)).rejects.toThrow(
			incompatibleRangeCodec
		);
		expect(client.getRecordingCoverage).toHaveBeenCalledTimes(1);
	});

	it('propagates non-RangePreparationError failures thrown during alternate preparation', async () => {
		const client = makeClient();
		client.listExports.mockResolvedValue([makeJob({ id: 'main-ready', streamId: 'main' })]);
		const transportError = new TypeError('socket closed');
		client.getRecordingCoverage.mockRejectedValue(transportError);
		const session = new RangeSharePreview(
			vi.fn().mockRejectedValue(new Error(incompatibleRangeCodec))
		);

		await expect(
			session.load(makePreparation(client), 'reload', new AbortController().signal)
		).rejects.toThrow(transportError);
	});

	it('aborts immediately when AbortSignal is aborted before load or before preview', async () => {
		const client = makeClient();
		const previewFn = vi.fn().mockResolvedValue(create(ShareEvidenceSchema));
		const session = new RangeSharePreview(previewFn);

		await expect(
			session.load(makePreparation(client), 'reload', AbortSignal.abort('cancelled'))
		).rejects.toBe('cancelled');
		expect(client.getServerCapabilities).not.toHaveBeenCalled();
		expect(previewFn).not.toHaveBeenCalled();

		const controller = new AbortController();
		client.listExports.mockImplementation(async () => {
			controller.abort('closed-dialog');
			return [makeJob({ id: 'main-ready' })];
		});
		await expect(session.load(makePreparation(client), 'reload', controller.signal)).rejects.toBe(
			'closed-dialog'
		);
		expect(previewFn).not.toHaveBeenCalled();
	});
});
