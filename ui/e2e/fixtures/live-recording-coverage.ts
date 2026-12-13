import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import type { Page } from '@playwright/test';
import {
	ControlEnvelopeSchema,
	GetRecordingCoverageSchema,
	RecordingCoverageCommandSchema,
	RequestSchema,
	type RecordingCoverageResult as ProtoRecordingCoverageResult
} from '../../src/lib/proto/webrtc_pb';
import type {
	RecordingCoverageResponse,
	RecordingCoverageState,
	RecordingGapCause,
	RecordingWriterState
} from '../../src/lib/types';

export type LiveRecordingCoverageQuery = {
	search?: string;
	stream?: 'main' | 'sub' | '';
};

export async function fetchLiveRecordingCoverage(
	page: Page,
	backendUrl: string | null,
	query: LiveRecordingCoverageQuery = {},
	accessKey?: string
): Promise<RecordingCoverageResponse> {
	const envelope = create(ControlEnvelopeSchema, {
		message: {
			case: 'request',
			value: create(RequestSchema, {
				requestId: 1n,
				command: {
					case: 'recordingCoverageCommand',
					value: create(RecordingCoverageCommandSchema, {
						action: {
							case: 'get',
							value: create(GetRecordingCoverageSchema, {
								...(query.search ? { search: query.search } : {}),
								...(query.stream ? { stream: query.stream } : {})
							})
						}
					})
				}
			})
		}
	});
	const requestBytes = Array.from(toBinary(ControlEnvelopeSchema, envelope));

	const probePage = await page.context().newPage();
	try {
		await probePage.goto(backendUrl ?? '/', { waitUntil: 'domcontentloaded' });
		const responseBytes = await probePage.evaluate(
			async ({ requestPayload, token }) => {
				const peer = new RTCPeerConnection({ iceServers: [] });
				let sessionId = '';
				try {
					const control = peer.createDataChannel('control-channel', {
						id: 0,
						negotiated: true,
						ordered: true
					});
					peer.createDataChannel('reliable-data', { id: 1, negotiated: true, ordered: true });
					peer.createDataChannel('unreliable-data', {
						id: 2,
						negotiated: true,
						ordered: false,
						maxRetransmits: 0
					});

					const opened = new Promise<void>((resolve, reject) => {
						const timer = setTimeout(
							() => reject(new Error('Timed out waiting for WebRTC control channel.')),
							10_000
						);
						control.onopen = () => {
							clearTimeout(timer);
							resolve();
						};
						control.onerror = () => {
							clearTimeout(timer);
							reject(new Error('WebRTC control channel failed.'));
						};
					});

					const offer = await peer.createOffer();
					await peer.setLocalDescription(offer);
					const jsonBytes = new TextEncoder().encode(
						JSON.stringify({ offer: peer.localDescription })
					);
					const compressedStream = new Blob([jsonBytes])
						.stream()
						.pipeThrough(new CompressionStream('gzip'));
					const compressed = await new Response(compressedStream).arrayBuffer();
					const headers: Record<string, string> = {
						'Content-Type': 'application/json',
						'Content-Encoding': 'gzip'
					};
					if (token) headers.Authorization = `Bearer ${token}`;
					const createRes = await fetch('/create', {
						method: 'POST',
						headers,
						body: compressed
					});
					if (!createRes.ok) {
						throw new Error(`POST /create returned ${createRes.status}`);
					}
					const created = (await createRes.json()) as {
						session_id: string;
						answer: RTCSessionDescriptionInit;
					};
					sessionId = created.session_id;
					await peer.setRemoteDescription(created.answer);
					await opened;

					return await new Promise<number[]>((resolve, reject) => {
						const timer = setTimeout(
							() => reject(new Error('Timed out waiting for recording coverage reply.')),
							10_000
						);
						let settled = false;
						control.onmessage = async (event) => {
							const data =
								event.data instanceof ArrayBuffer
									? new Uint8Array(event.data)
									: new Uint8Array(await (event.data as Blob).arrayBuffer());
							// Notification tag in ControlEnvelope is field 3 (wire byte 0x1a); Response is field 2 (0x12).
							if (data[0] === 0x12 && !settled) {
								settled = true;
								clearTimeout(timer);
								resolve(Array.from(data));
							}
						};
						control.send(Uint8Array.from(requestPayload));
					});
				} finally {
					peer.close();
					if (sessionId) {
						const deleteHeaders: Record<string, string> = { 'Content-Type': 'application/json' };
						if (token) deleteHeaders.Authorization = `Bearer ${token}`;
						await fetch('/delete', {
							method: 'POST',
							headers: deleteHeaders,
							body: JSON.stringify({ session_id: sessionId })
						}).catch(() => undefined);
					}
				}
			},
			{ requestPayload: requestBytes, token: accessKey }
		);

		const decoded = fromBinary(ControlEnvelopeSchema, Uint8Array.from(responseBytes));
		if (decoded.message.case !== 'response') {
			throw new Error(`Expected control response, received ${decoded.message.case}`);
		}
		if (decoded.message.value.result.case === 'error') {
			throw new Error(
				`RecordingCoverageCommand failed: ${decoded.message.value.result.value.message}`
			);
		}
		if (
			decoded.message.value.result.case !== 'ok' ||
			decoded.message.value.result.value.result.case !== 'recordingCoverageResult'
		) {
			throw new Error('Unexpected response payload for RecordingCoverageCommand.');
		}
		return mapProtoCoverage(decoded.message.value.result.value.result.value);
	} finally {
		await probePage.close().catch(() => undefined);
	}
}

export async function tryFetchLiveRecordingCoverage(
	page: Page,
	backendUrl: string | null,
	query: LiveRecordingCoverageQuery = {},
	accessKey?: string
): Promise<RecordingCoverageResponse | null> {
	try {
		return await fetchLiveRecordingCoverage(page, backendUrl, query, accessKey);
	} catch {
		return null;
	}
}

function mapProtoCoverage(result: ProtoRecordingCoverageResult): RecordingCoverageResponse {
	if (!result.window || !result.totals || !result.storage) {
		throw new Error('Server returned an incomplete recording coverage snapshot.');
	}
	return {
		generated_at_ms: Number(result.generatedAtMs),
		catalog_available: result.catalogAvailable,
		catalog_revision: Number(result.catalogRevision),
		catalog_updated_at_ms:
			result.catalogUpdatedAtMs === undefined ? null : Number(result.catalogUpdatedAtMs),
		window: {
			start_ms: Number(result.window.startMs),
			end_ms: Number(result.window.endMs),
			minimum_gap_ms: Number(result.window.minimumGapMs)
		},
		totals: {
			cameras: Number(result.totals.cameras),
			healthy: Number(result.totals.healthy),
			degraded: Number(result.totals.degraded),
			paused_by_policy: Number(result.totals.pausedByPolicy),
			not_configured: Number(result.totals.notConfigured),
			unknown: Number(result.totals.unknown),
			recording_bytes: Number(result.totals.recordingBytes),
			estimated_bytes_per_day: Number(result.totals.estimatedBytesPerDay)
		},
		storage: {
			pressure: result.storage.pressure,
			recording_state: result.storage.recordingState,
			available_bytes:
				result.storage.availableBytes === undefined ? null : Number(result.storage.availableBytes),
			effective_limit_bytes:
				result.storage.effectiveLimitBytes === undefined
					? null
					: Number(result.storage.effectiveLimitBytes),
			recording_bytes: Number(result.storage.recordingBytes),
			estimated_bytes_per_day: Number(result.storage.estimatedBytesPerDay),
			projected_retention_days:
				result.storage.projectedRetentionDays === undefined
					? null
					: result.storage.projectedRetentionDays,
			projection_assumption: result.storage.projectionAssumption
		},
		groups: [...result.groups],
		cameras: result.cameras.map((camera) => ({
			camera_id: camera.cameraId,
			camera_name: camera.cameraName,
			groups: [...camera.groups],
			state: camera.state as RecordingCoverageState,
			recording_requested: camera.recordingRequested,
			policy: camera.policy,
			health_href: camera.healthHref,
			streams: camera.streams.map((stream) => ({
				stream_id: stream.streamId,
				recording_stream_id: stream.recordingStreamId,
				recording_requested: stream.recordingRequested,
				writer_state: stream.writerState as RecordingWriterState,
				last_frame_at_ms: stream.lastFrameAtMs === undefined ? null : Number(stream.lastFrameAtMs),
				last_write_at_ms: stream.lastWriteAtMs === undefined ? null : Number(stream.lastWriteAtMs),
				last_finalize_at_ms:
					stream.lastFinalizeAtMs === undefined ? null : Number(stream.lastFinalizeAtMs),
				last_catalog_commit_at_ms:
					stream.lastCatalogCommitAtMs === undefined ? null : Number(stream.lastCatalogCommitAtMs),
				oldest_retained_at_ms:
					stream.oldestRetainedAtMs === undefined ? null : Number(stream.oldestRetainedAtMs),
				newest_retained_at_ms:
					stream.newestRetainedAtMs === undefined ? null : Number(stream.newestRetainedAtMs),
				effective_retention_ms:
					stream.effectiveRetentionMs === undefined ? null : Number(stream.effectiveRetentionMs),
				recording_bytes: Number(stream.recordingBytes),
				estimated_bytes_per_day: Number(stream.estimatedBytesPerDay),
				selected_coverage_ms: Number(stream.selectedCoverageMs),
				coverage_percent: stream.coveragePercent,
				gap_count: Number(stream.gapCount),
				largest_gap_ms: Number(stream.largestGapMs),
				playable_fragments: Number(stream.playableFragments),
				ranges: stream.ranges.map((range) => ({
					start_ms: Number(range.startMs),
					end_ms: Number(range.endMs)
				})),
				range_count: Number(stream.rangeCount),
				bucket_ms: Number(stream.bucketMs),
				buckets: stream.buckets.map((bucket) => ({
					start_ms: Number(bucket.startMs),
					end_ms: Number(bucket.endMs),
					coverage_ms: Number(bucket.coverageMs)
				})),
				detail_truncated: stream.detailTruncated,
				gaps: stream.gaps.map((gap) => ({
					start_ms: Number(gap.startMs),
					end_ms: gap.endMs === undefined ? null : Number(gap.endMs),
					observed_end_ms: Number(gap.observedEndMs),
					duration_ms: Number(gap.durationMs),
					cause: gap.cause as RecordingGapCause,
					explanation: gap.explanation,
					evidence_source: gap.evidenceSource,
					operational_event_id: gap.operationalEventId ?? null,
					before_href: gap.beforeHref ?? null,
					after_href: gap.afterHref ?? null,
					health_href: gap.healthHref,
					logs_href: gap.logsHref
				}))
			}))
		})),
		findings: result.findings.map((finding) => ({
			severity: finding.severity,
			camera_id: finding.cameraId,
			camera_name: finding.cameraName,
			stream_id: finding.streamId ?? null,
			kind: finding.kind,
			message: finding.message,
			started_at_ms: finding.startedAtMs === undefined ? null : Number(finding.startedAtMs),
			health_href: finding.healthHref,
			playback_href: finding.playbackHref ?? null,
			logs_href: finding.logsHref
		})),
		next_page_token: result.nextPageToken ?? null
	};
}
