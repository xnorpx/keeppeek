import { create, fromBinary, toBinary } from '@bufbuild/protobuf';
import {
	AnySchema,
	durationFromMs,
	timestampDate,
	timestampFromDate
} from '@bufbuild/protobuf/wkt';
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
	AccessRole as ProtoAccessRole,
	AccessSessionSchema,
	CameraManufacturerResultSchema,
	CameraDiscoveryResultSchema,
	CameraCatalogCameraSchema,
	CameraCatalogInfoSchema,
	CameraCatalogSearchResultSchema,
	CameraCatalogStreamHintsSchema,
	CameraCatalogStreamSchema,
	CameraLoginProbeFailureKind,
	CameraLoginProbeMethod,
	CameraLoginProbeResultSchema,
	CameraStreamProbeResultSchema,
	CameraStreamVerificationSchema,
	CameraDeviceCapabilitiesSchema,
	CameraInfoSchema,
	CameraUpdatedSchema,
	CameraConfigurationResultSchema,
	CameraSettingsSchema,
	CameraSnapshotChunkSchema,
	CameraSnapshotMessageSchema,
	CameraSnapshotResultSchema,
	ChimeSettingsResultSchema,
	DoorbellAutoReplySchema,
	DoorbellSettingsResultSchema,
	EventSubscriptionDeliverySchema,
	SubscriptionResultSchema,
	CameraHealthSnapshotSchema,
	CameraHealthDimensionsSnapshotSchema,
	CatalogHealthSnapshotSchema,
	CameraBackend as ProtoCameraBackend,
	CameraTransport as ProtoCameraTransport,
	CodecDescriptorSchema,
	ControlEnvelopeSchema,
	DataChannelKind,
	DiscoveredCameraSchema,
	DiskHealthSnapshotSchema,
	HardwiredChimeType,
	EventSearchDeliverySchema,
	EventSearchField,
	EventImageFilter,
	EventOrigin,
	EventSchema,
	EventBoundingBoxSchema,
	EventAttachmentDescriptorSchema,
	EventImageAvailability,
	EventSearchHitSchema,
	EventSearchKeyframeSchema,
	EventSearchMediaChunkSchema,
	EventSearchMediaDeliverySchema,
	EventSearchMediaEndSchema,
	EventSearchMessageSchema,
	EventSearchQueryEndSchema,
	EventSearchResultSchema,
	ErrorCode,
	ErrorSchema,
	DetectionControlSchema,
	ExportDownloadResultSchema,
	ExportFileChunkSchema,
	ExportJobListSchema,
	ExportJobSchema,
	ExportJobStatus,
	ExportMessageSchema,
	HealthIssueSnapshotSchema,
	HealthProfileSummarySchema,
	HealthTotalsSnapshotSchema,
	LiveAudioTimingSchema,
	LiveStreamMetadataSchema,
	LogBufferStatsSchema,
	LogEntrySchema,
	LogSnapshotResultSchema,
	LoadHealthSnapshotSchema,
	LoggingSettingsResultSchema,
	MediaDataConfigurationSchema,
	MemoryHealthSnapshotSchema,
	MetricsSnapshotResultSchema,
	MotionDetectionResultSchema,
	MediaDataFormatSchema,
	MediaStreamCapabilitySchema,
	MediaVariantCapabilitySchema,
	MessageSchema,
	NotificationSchema,
	NotificationClearResultSchema,
	NotificationDeliveryAttemptSchema,
	NotificationHistoryEventSchema,
	NotificationHistoryGroupSchema,
	NotificationHistorySchema,
	NotificationInboxSchema,
	NotificationItemSchema,
	NotificationMutationResultSchema,
	NotificationRuleConflictErrorSchema,
	NotificationRuleListSchema,
	NotificationRuleRecordSchema,
	NotificationRuleResultSchema,
	NotificationTestResultSchema,
	OkSchema,
	CoverageWindowSchema,
	PtzPresetSchema,
	PtzResultSchema,
	RecordingCoverageResultSchema,
	RecordingCoverageStorageSchema,
	RecordingCoverageTotalsSchema,
	RecordingCapacityEstimateSchema,
	RecordingDemandHealthSnapshotSchema,
	RecordedAudioTimingSchema,
	ReportingStatusResultSchema,
	ReportingResultSchema,
	ProcessHealthSnapshotSchema,
	ResponseSchema,
	RuntimeConfigurationResultSchema,
	RuntimeStorageConfigurationSchema,
	SanitizedRuntimeConfigurationSchema,
	ServerCapabilitiesSchema,
	ServerHealthSnapshotSchema,
	SourceSessionSchema,
	StorageHealthSnapshotSchema,
	StorageSafetyHealthSnapshotSchema,
	StreamHealthSnapshotSchema,
	StreamHealthDimensionsSnapshotSchema,
	SubscribeLogsResultSchema,
	SystemHealthSnapshotSchema,
	StoredMediaSourceCapabilitySchema,
	StoredMediaStreamCapabilitySchema,
	StoredMediaDeliverySchema,
	StoredMediaFragmentSchema,
	StoredMediaInitializationSchema,
	StoredMediaKeyFrameSchema,
	StoredMediaMode,
	StoredMediaObjectRepresentation,
	StoredMediaQueryDeliverySchema,
	StoredMediaQueryEndSchema,
	StoredMediaQueryMessageSchema,
	StoredMediaQueryPageSchema,
	StoredMediaRangeSchema,
	StoredMediaStateSchema,
	StoredMediaStatus,
	type NotificationRuleResult,
	type QueryStoredMediaTimeline,
	type QueryEvents,
	type Request,
	type Ok,
	VideoDataFormatSchema,
	VideoDataFrameSchema,
	WebRtcHealthSnapshotSchema,
	WebRtcSourceHealthSnapshotSchema
} from './proto/webrtc_pb';

const api = vi.hoisted(() => {
	class MockApiRequestError extends Error {
		constructor(
			readonly status: number,
			message: string
		) {
			super(message);
		}
	}
	return {
		ApiRequestError: MockApiRequestError,
		createSession: vi.fn(),
		deleteSession: vi.fn()
	};
});

vi.mock('./api', () => api);

import { ControlClient, NotificationConflictError, StoredMediaPlayback } from './control-client';

function catalogCamera() {
	return create(CameraCatalogCameraSchema, {
		id: 'reolink-rlc-811a',
		brand: 'Reolink',
		model: 'RLC-811A',
		aliases: ['RLC 811 A'],
		cameraType: 'bullet',
		resolutionLabel: '4K',
		megapixels: 8,
		twoWayAudio: true,
		protocols: ['onvif', 'rtsp'],
		codecs: ['H.265', 'H.264'],
		streams: [
			create(CameraCatalogStreamSchema, {
				name: 'main',
				resolution: '3840x2160',
				fps: 25,
				codec: 'H.265'
			})
		],
		sources: ['https://example.com/rlc-811a'],
		streamHints: create(CameraCatalogStreamHintsSchema, {
			mainRtspUrl: 'rtsp://192.0.2.50/main',
			subRtspUrl: 'rtsp://192.0.2.50/sub'
		})
	});
}

class FakeDataChannel {
	static localAccess = false;
	static omitAccessSession = false;
	static omittedSource: string | undefined;
	static absoluteExpiry = 1_777_086_400_000n;
	readyState: RTCDataChannelState = 'connecting';
	binaryType: BinaryType = 'blob';
	onopen: (() => void) | null = null;
	onclose: (() => void) | null = null;
	onerror: (() => void) | null = null;
	onmessage: ((event: MessageEvent) => void) | null = null;

	constructor(
		readonly label: string,
		readonly options: RTCDataChannelInit
	) {}
	activeFilter = 'info';
	notificationConflict = false;
	notificationActions: string[] = [];
	ptzActions: string[] = [];
	snapshotChunkingFlags: boolean[] = [];
	storedTimelineQueries: QueryStoredMediaTimeline[] = [];
	cancelledTimelineQueryIds: string[] = [];
	eventSearchQueries: QueryEvents[] = [];
	eventSearchRefusals: string[] = [];
	eventSearchRefusalDelay = 0;
	eventSearchCancelled: string[] = [];
	subscribedEvents: Array<{ subscriptionId: string; sourceIds: string[]; eventTypes: string[] }> =
		[];
	unsubscribedEventIds: string[] = [];
	exportRecordedAudio?: import('./proto/webrtc_pb').RecordedAudioTiming;

	send(data: ArrayBuffer | ArrayBufferView): void {
		if (this.label !== 'control-channel') return;
		const bytes =
			data instanceof ArrayBuffer
				? new Uint8Array(data)
				: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
		const request = fromBinary(ControlEnvelopeSchema, bytes);
		if (request.message.case !== 'request') throw new Error('expected request');
		const command = request.message.value.command;
		if (command.case === 'subscribeEvents') {
			this.subscribedEvents.push({
				subscriptionId: command.value.subscriptionId,
				sourceIds: [...command.value.sourceIds],
				eventTypes: [...command.value.eventTypes]
			});
			const response = create(ControlEnvelopeSchema, {
				message: {
					case: 'response',
					value: create(ResponseSchema, {
						requestId: request.message.value.requestId,
						result: {
							case: 'ok',
							value: create(OkSchema, {
								result: {
									case: 'subscriptionResult',
									value: create(SubscriptionResultSchema, {
										subscriptionId: command.value.subscriptionId,
										delivery: {
											case: 'events',
											value: create(EventSubscriptionDeliverySchema, {
												attachmentRoutes: []
											})
										}
									})
								}
							})
						}
					})
				}
			});
			const encoded = toBinary(ControlEnvelopeSchema, response);
			queueMicrotask(() => this.onmessage?.({ data: encoded.buffer } as MessageEvent));
			return;
		}
		if (command.case === 'unsubscribe') {
			this.unsubscribedEventIds.push(...command.value.subscriptionIds);
			const response = create(ControlEnvelopeSchema, {
				message: {
					case: 'response',
					value: create(ResponseSchema, {
						requestId: request.message.value.requestId,
						result: {
							case: 'ok',
							value: create(OkSchema, {})
						}
					})
				}
			});
			const encoded = toBinary(ControlEnvelopeSchema, response);
			queueMicrotask(() => this.onmessage?.({ data: encoded.buffer } as MessageEvent));
			return;
		}
		if (command.case === 'notificationRuleCommand') {
			const action = command.value.action;
			this.notificationActions.push(action.case ?? 'none');
			const definition = JSON.stringify({
				id: 'front-door-person',
				name: 'Front door person',
				actions: []
			});
			const rule = create(NotificationRuleRecordSchema, {
				ruleId: 'front-door-person',
				ownerId: 'administrator',
				activeDefinitionJson: definition,
				activeRevision: 3n,
				draftDefinitionJson: definition,
				draftRevision: 4n,
				createdAtMs: 1_777_000_000_000n,
				updatedAtMs: 1_777_000_010_000n
			});
			const notification = create(NotificationItemSchema, {
				logicalId: 'notification-1',
				ruleId: 'front-door-person',
				sourceId: 'front-door',
				lifecycle: 'active',
				stage: 'enriched',
				revision: 5n,
				title: 'Person detected',
				body: 'Front door',
				deepLink: '/keep?event=notification-1',
				attachmentAvailable: true,
				severity: 'warning',
				createdAtMs: 1_777_000_020_000n,
				updatedAtMs: 1_777_000_030_000n
			});
			let notificationResult: NotificationRuleResult['result'];
			switch (action.case) {
				case 'listRules':
					notificationResult = {
						case: 'rules',
						value: create(NotificationRuleListSchema, { rules: [rule] })
					};
					break;
				case 'getInbox':
					notificationResult = {
						case: 'inbox',
						value: create(NotificationInboxSchema, {
							items: [notification],
							unreadCount: 1n
						})
					};
					break;
				case 'getHistory':
					notificationResult = {
						case: 'history',
						value: create(NotificationHistorySchema, {
							groups: [
								create(NotificationHistoryGroupSchema, {
									notification,
									events: [
										create(NotificationHistoryEventSchema, {
											sequence: 6n,
											revision: 5n,
											stage: 'enriched',
											outcome: 'delivered',
											occurredAtMs: 1_777_000_030_000n
										})
									],
									attempts: [
										create(NotificationDeliveryAttemptSchema, {
											sequence: 7n,
											channel: 'browser',
											stage: 'enriched',
											attempt: 1,
											outcome: 'delivered',
											targetHash: 'browser-target',
											providerStatus: 200,
											attemptedAtMs: 1_777_000_030_000n
										})
									]
								})
							]
						})
					};
					break;
				case 'delete':
					notificationResult = {
						case: 'mutation',
						value: create(NotificationMutationResultSchema, {
							logicalId: action.value.ruleId
						})
					};
					break;
				case 'markSeen':
				case 'acknowledge':
				case 'clear':
					notificationResult = {
						case: 'mutation',
						value: create(NotificationMutationResultSchema, {
							logicalId: action.value.logicalId
						})
					};
					break;
				case 'clearScope':
					notificationResult = {
						case: 'cleared',
						value: create(NotificationClearResultSchema, { clearedCount: 2n })
					};
					break;
				case 'test':
					notificationResult = {
						case: 'test',
						value: create(NotificationTestResultSchema, {
							matchedRules: 1,
							createdNotifications: 1,
							queuedAttempts: 1
						})
					};
					break;
				default:
					notificationResult = { case: 'rule', value: rule };
			}
			const result =
				action.case === 'saveDraft' && this.notificationConflict
					? {
							case: 'error' as const,
							value: create(ErrorSchema, {
								code: ErrorCode.REJECTED,
								message: 'notification rule revision conflict',
								details: [
									create(AnySchema, {
										typeUrl: 'type.googleapis.com/keeppeek.webrtc.v1.NotificationRuleConflictError',
										value: toBinary(
											NotificationRuleConflictErrorSchema,
											create(NotificationRuleConflictErrorSchema, {
												activeRevision: 3n,
												draftRevision: 4n
											})
										)
									})
								]
							})
						}
					: {
							case: 'ok' as const,
							value: create(OkSchema, {
								result: {
									case: 'notificationRuleResult',
									value: create(NotificationRuleResultSchema, { result: notificationResult })
								}
							})
						};
			const response = create(ControlEnvelopeSchema, {
				message: {
					case: 'response',
					value: create(ResponseSchema, {
						requestId: request.message.value.requestId,
						result
					})
				}
			});
			queueMicrotask(() =>
				this.onmessage?.({ data: toBinary(ControlEnvelopeSchema, response).buffer } as MessageEvent)
			);
			return;
		}
		if (command.case === 'eventSearchCommand') {
			const action = command.value.action;
			if (action.case === 'query') {
				this.eventSearchQueries.push(action.value);
				const refusal = this.eventSearchRefusals.shift();
				if (refusal) {
					const reply = create(ControlEnvelopeSchema, {
						message: {
							case: 'response',
							value: create(ResponseSchema, {
								requestId: request.message.value.requestId,
								result: {
									case: 'error',
									value: create(ErrorSchema, { code: ErrorCode.REJECTED, message: refusal })
								}
							})
						}
					});
					const deliverRefusal = () =>
						this.onmessage?.({
							data: toBinary(ControlEnvelopeSchema, reply).buffer
						} as MessageEvent);
					if (this.eventSearchRefusalDelay)
						setTimeout(deliverRefusal, this.eventSearchRefusalDelay);
					else queueMicrotask(deliverRefusal);
					return;
				}

				const sourceId =
					action.value.search.case === 'metadata'
						? (action.value.search.value.sourceIds[0] ?? 'front-door')
						: (action.value.sourceId ?? 'front-door');
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: request.message.value.requestId,
							result: {
								case: 'ok',
								value: create(OkSchema, {
									result: {
										case: 'eventSearchDelivery',
										value: create(EventSearchDeliverySchema, {
											queryId: action.value.queryId,
											channel: DataChannelKind.RELIABLE_DATA
										})
									}
								})
							}
						})
					}
				});
				const reliable = FakePeerConnection.latest?.channels.find(
					(channel) => channel.label === 'reliable-data'
				);
				const keyframe = create(EventSearchKeyframeSchema, {
					sourceId,
					streamId: action.value.streamId,
					recordingId: 'recording-7',
					fragmentSequence: 7n,
					eventTime: timestampFromDate(new Date('2026-08-20T01:00:00Z')),
					fragmentStartTime: timestampFromDate(new Date('2026-08-20T00:59:59Z')),
					byteLen: 3n
				});
				const hit = create(EventSearchHitSchema, {
					eventId: 'event-42',
					revision: 4n,
					sourceId,
					eventType: 'person',
					origin: EventOrigin.KEEPPEEK,
					startTime: timestampFromDate(new Date('2026-08-20T01:00:00Z')),
					confidence: 0.93,
					boundingBox: create(EventBoundingBoxSchema, {
						x: 0.1,
						y: 0.2,
						width: 0.3,
						height: 0.4
					}),
					zone: 'Porch',
					text: 'Alice at the front door',
					hasImageAttachment: true,
					canonicalAttachment: create(EventAttachmentDescriptorSchema, {
						attachmentId: 'snapshot-hero',
						attachmentType: 'snapshot',
						contentType: 'image/jpeg',
						byteLen: 3n,
						ordinal: 2,
						timestamp: timestampFromDate(new Date('2026-08-20T01:00:00Z'))
					}),
					attachments: [
						create(EventAttachmentDescriptorSchema, {
							attachmentId: 'snapshot-hero',
							attachmentType: 'snapshot',
							contentType: 'image/jpeg',
							byteLen: 3n,
							ordinal: 2,
							timestamp: timestampFromDate(new Date('2026-08-20T01:00:00Z'))
						})
					],
					iconKey: 'person',
					rejectedIconKey: '<svg?onload=alert(1)>',
					boundingBoxAttachmentId: 'snapshot-hero',
					imageAvailability: EventImageAvailability.AVAILABLE,
					previewStartTime: timestampFromDate(new Date('2026-08-20T00:59:55Z')),
					previewEndTime: timestampFromDate(new Date('2026-08-20T01:00:10Z')),
					keyframes: [keyframe]
				});
				const result = create(MessageSchema, {
					message: {
						case: 'eventSearch',
						value: create(EventSearchMessageSchema, {
							message: {
								case: 'result',
								value: create(EventSearchResultSchema, {
									queryId: action.value.queryId,
									sequence: 1n,
									hit
								})
							}
						})
					}
				});
				const end = create(MessageSchema, {
					message: {
						case: 'eventSearch',
						value: create(EventSearchMessageSchema, {
							message: {
								case: 'queryEnd',
								value: create(EventSearchQueryEndSchema, {
									queryId: action.value.queryId,
									resultCount: 1n,
									nextPageToken: action.value.pageToken ? '' : 'next-page-token'
								})
							}
						})
					}
				});
				queueMicrotask(() =>
					this.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent)
				);
				queueMicrotask(() =>
					reliable?.onmessage?.({ data: toBinary(MessageSchema, result).buffer } as MessageEvent)
				);
				queueMicrotask(() =>
					reliable?.onmessage?.({ data: toBinary(MessageSchema, end).buffer } as MessageEvent)
				);
				return;
			}
			if (action.case === 'fetchMedia') {
				const object = action.value.objects[0]!;
				const isAttachment =
					object.representation === StoredMediaObjectRepresentation.EVENT_ATTACHMENT;
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: request.message.value.requestId,
							result: {
								case: 'ok',
								value: create(OkSchema, {
									result: {
										case: 'eventSearchMediaDelivery',
										value: create(EventSearchMediaDeliverySchema, {
											transferId: action.value.transferId,
											channel: DataChannelKind.RELIABLE_DATA,
											objectCount: 1
										})
									}
								})
							}
						})
					}
				});
				const reliable = FakePeerConnection.latest?.channels.find(
					(channel) => channel.label === 'reliable-data'
				);
				const chunk = create(MessageSchema, {
					message: {
						case: 'eventSearch',
						value: create(EventSearchMessageSchema, {
							message: {
								case: 'mediaChunk',
								value: create(EventSearchMediaChunkSchema, {
									transferId: action.value.transferId,
									objectId: object.objectId,
									representation: object.representation,
									contentType: isAttachment ? 'image/jpeg' : 'video/avc',
									byteLen: 3n,
									chunkCount: 1,
									payload: Uint8Array.from([1, 2, 3]),
									codec: isAttachment ? '' : 'avc1.42C01F',
									width: isAttachment ? 0 : 640,
									height: isAttachment ? 0 : 360,
									decoderConfig: isAttachment ? new Uint8Array() : Uint8Array.from([4, 5]),
									nalLengthSize: isAttachment ? 0 : 4,
									eventId: object.eventId,
									eventRevision: object.eventRevision,
									attachmentId: object.attachmentId
								})
							}
						})
					}
				});
				const end = create(MessageSchema, {
					message: {
						case: 'eventSearch',
						value: create(EventSearchMessageSchema, {
							message: {
								case: 'mediaEnd',
								value: create(EventSearchMediaEndSchema, {
									transferId: action.value.transferId,
									objectCount: 1
								})
							}
						})
					}
				});
				queueMicrotask(() =>
					this.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent)
				);
				queueMicrotask(() =>
					reliable?.onmessage?.({ data: toBinary(MessageSchema, chunk).buffer } as MessageEvent)
				);
				queueMicrotask(() =>
					reliable?.onmessage?.({ data: toBinary(MessageSchema, end).buffer } as MessageEvent)
				);
				return;
			}
			if (action.case === 'cancelQuery') this.eventSearchCancelled.push(action.value.queryId);
			if (action.case === 'cancelQuery' || action.case === 'cancelMedia') return;
			throw new Error('unexpected event search action');
		}
		if (command.case === 'storedMediaCommand') {
			const action = command.value.action;
			if (action.case === 'open') {
				const preview = action.value.recordedAudioPreview?.selection;
				const state = recordedTimingState(
					1n,
					Date.UTC(2026, 7, 20, 12),
					preview?.case === 'offsetMs' ? preview.value : undefined
				);
				state.storedMediaId = action.value.storedMediaId;
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: {
							requestId: request.message.value.requestId,
							result: { case: 'ok', value: { result: { case: 'storedMediaState', value: state } } }
						}
					}
				});
				queueMicrotask(() =>
					this.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent)
				);
				return;
			}
			if (action.case === 'queryTimeline') {
				this.storedTimelineQueries.push(action.value);
				const delivery = create(StoredMediaQueryDeliverySchema, {
					queryId: action.value.queryId,
					channel: DataChannelKind.RELIABLE_DATA
				});
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: request.message.value.requestId,
							result: {
								case: 'ok',
								value: create(OkSchema, {
									result: { case: 'storedMediaQueryDelivery', value: delivery }
								})
							}
						})
					}
				});
				queueMicrotask(() =>
					this.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent)
				);
				if (!action.value.sourceIds.includes('slow')) {
					const reliable = FakePeerConnection.latest?.channels.find(
						(channel) => channel.label === 'reliable-data'
					);
					const rangeStart = timestampFromDate(new Date('2026-08-20T01:00:00Z'));
					const rangeEnd = timestampFromDate(new Date('2026-08-20T01:01:00Z'));
					const operationalEvents = action.value.events?.eventTypes.includes(
						'recording_interrupted'
					)
						? [
								create(EventSchema, {
									eventId: 'operational-1',
									revision: 3n,
									sourceId: 'front-door',
									origin: EventOrigin.KEEPPEEK,
									eventType: 'recording_interrupted',
									startTime: timestampFromDate(new Date('2026-08-20T01:00:00Z')),
									endTime: timestampFromDate(new Date('2026-08-20T01:02:00Z')),
									text: 'Requested recording writes are not progressing',
									payload: {
										severity: 'critical',
										cause: 'recording_not_progressing',
										affected_streams: ['main'],
										recording_interrupted: true,
										evidence_source: 'recording_writer',
										stream_id: 'main',
										duration_ms: 120_000,
										recovered: true
									}
								})
							]
						: [];
					const page = create(MessageSchema, {
						message: {
							case: 'storedMediaQuery',
							value: create(StoredMediaQueryMessageSchema, {
								message: {
									case: 'page',
									value: create(StoredMediaQueryPageSchema, {
										queryId: action.value.queryId,
										sequence: 0n,
										availability: action.value.sourceIds.map((sourceId) =>
											create(StoredMediaRangeSchema, {
												sourceId,
												streamId: 'main',
												startTime: rangeStart,
												endTime: rangeEnd
											})
										),
										events: operationalEvents
									})
								}
							})
						}
					});
					const end = create(MessageSchema, {
						message: {
							case: 'storedMediaQuery',
							value: create(StoredMediaQueryMessageSchema, {
								message: {
									case: 'end',
									value: create(StoredMediaQueryEndSchema, {
										queryId: action.value.queryId,
										pageCount: 1n,
										attachmentCount: 0n
									})
								}
							})
						}
					});
					queueMicrotask(() =>
						reliable?.onmessage?.({ data: toBinary(MessageSchema, page).buffer } as MessageEvent)
					);
					queueMicrotask(() =>
						reliable?.onmessage?.({ data: toBinary(MessageSchema, end).buffer } as MessageEvent)
					);
				}
				return;
			}
			if (action.case === 'cancelTimelineQuery') {
				this.cancelledTimelineQueryIds.push(action.value.queryId);
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: request.message.value.requestId,
							result: { case: 'ok', value: create(OkSchema) }
						})
					}
				});
				queueMicrotask(() =>
					this.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent)
				);
				return;
			}
			throw new Error('unexpected stored media action');
		}
		const result =
			command.case === 'exportCommand'
				? (() => {
						const action = command.value.action;
						const exportJob = (status: ExportJobStatus) =>
							create(ExportJobSchema, {
								jobId: action.case === 'create' ? action.value.jobId : 'export-test',
								sourceId: 'front-door',
								streamId: 'main',
								requestedStartTime: timestampFromDate(new Date('2026-08-20T06:20:00Z')),
								requestedEndTime: timestampFromDate(new Date('2026-08-20T06:30:00Z')),
								alignedStartTime: timestampFromDate(new Date('2026-08-20T06:19:59Z')),
								status,
								progressPerMille: status === ExportJobStatus.READY ? 1_000 : 0,
								bytesWritten: status === ExportJobStatus.READY ? 3n : 0n,
								estimatedBytes: 3n,
								fileName: status === ExportJobStatus.READY ? 'front-door-export.mp4' : undefined,
								sha256:
									status === ExportJobStatus.READY
										? '039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81'
										: undefined,
								expiresAt:
									status === ExportJobStatus.READY
										? timestampFromDate(new Date('2026-08-21T06:30:00Z'))
										: undefined,
								retryable: status === ExportJobStatus.FAILED,
								recordedAudio: this.exportRecordedAudio,
								eventSeed: action.case === 'create' ? action.value.eventSeed : undefined
							});
						if (action.case === 'list') {
							return {
								case: 'exportJobs' as const,
								value: create(ExportJobListSchema, {
									jobs: [exportJob(ExportJobStatus.RUNNING)]
								})
							};
						}
						if (action.case === 'download') {
							const data = create(MessageSchema, {
								message: {
									case: 'export',
									value: create(ExportMessageSchema, {
										message: {
											case: 'fileChunk',
											value: create(ExportFileChunkSchema, {
												jobId: action.value.jobId,
												chunkCount: 1,
												payload: new Uint8Array([1, 2, 3])
											})
										}
									})
								}
							});
							const encoded = toBinary(MessageSchema, data);
							const reliable = FakePeerConnection.latest?.channels.find(
								(channel) => channel.label === 'reliable-data'
							);
							queueMicrotask(() => reliable?.onmessage?.({ data: encoded.buffer } as MessageEvent));
							return {
								case: 'exportDownload' as const,
								value: create(ExportDownloadResultSchema, {
									job: exportJob(ExportJobStatus.READY),
									channel: 1,
									chunkCount: 1
								})
							};
						}
						return {
							case: 'exportJob' as const,
							value: exportJob(
								action.case === 'get'
									? ExportJobStatus.READY
									: action.case === 'cancel'
										? ExportJobStatus.CANCELLED
										: action.case === 'retry'
											? ExportJobStatus.RUNNING
											: ExportJobStatus.RUNNING
							)
						};
					})()
				: command.case === 'cameraControlCommand'
					? (() => {
							const action = command.value.action;
							return action.case === 'ptz'
								? (() => {
										const ptzAction = action.value.action.case;
										this.ptzActions.push(ptzAction ?? 'missing');
										return {
											case: 'ptzResult' as const,
											value: create(PtzResultSchema, {
												sourceId: action.value.sourceId,
												presets:
													ptzAction === 'listPresets'
														? [create(PtzPresetSchema, { presetId: 7, name: 'Gate' })]
														: []
											})
										};
									})()
								: action.case === 'getMotionDetection'
									? {
											case: 'motionDetectionResult' as const,
											value: create(MotionDetectionResultSchema, {
												supported: true,
												controllable: false,
												enabled: true
											})
										}
									: action.case === 'setMotionDetection'
										? {
												case: 'motionDetectionResult' as const,
												value: create(MotionDetectionResultSchema, {
													supported: true,
													controllable: true,
													enabled: action.value.enabled,
													detections: action.value.detectionType
														? [
																create(DetectionControlSchema, {
																	detectionType: action.value.detectionType,
																	supported: true,
																	controllable: true,
																	enabled: action.value.enabled
																})
															]
														: []
												})
											}
										: action.case === 'setManufacturer'
											? {
													case: 'cameraManufacturerResult' as const,
													value: create(CameraManufacturerResultSchema, {
														sourceId: action.value.sourceId,
														manufacturer:
															action.value.manufacturer?.value.case === 'set'
																? action.value.manufacturer.value.value
																: 'ONVIF'
													})
												}
											: action.case === 'getSnapshot'
												? (() => {
														this.snapshotChunkingFlags.push(
															Boolean(action.value.allowDataChannelChunking)
														);
														return {
															case: 'cameraSnapshotResult' as const,
															value: create(CameraSnapshotResultSchema, {
																sourceId: action.value.sourceId,
																contentType: 'image/jpeg',
																payload: new Uint8Array([0xff, 0xd8, 0xff, 0xd9]),
																width: 640,
																height: 360,
																capturedAtMs: 1_796_400_000_000n,
																cached: true
															})
														};
													})()
												: action.case === 'getDoorbellSettings' ||
													  action.case === 'setDoorbellSettings'
													? {
															case: 'doorbellSettingsResult' as const,
															value: create(DoorbellSettingsResultSchema, {
																sourceId: action.value.sourceId,
																talkAndReplyVolume: 65,
																visitorVolume: 85,
																speakerVolume: 75,
																buttonSoundEnabled: true,
																indicatorLedEnabled: false,
																autoReply: create(DoorbellAutoReplySchema, {
																	enabled: true,
																	fileId: '1',
																	timeoutSecs: 15
																})
															})
														}
													: action.case === 'getChimeSettings' || action.case === 'setChimeSettings'
														? {
																case: 'chimeSettingsResult' as const,
																value: create(ChimeSettingsResultSchema, {
																	sourceId: action.value.sourceId,
																	chimeId: 'c1',
																	volume: 3,
																	ledEnabled: true,
																	silentSecs: 600,
																	hardwiredChimeType: HardwiredChimeType.MECHANICAL
																})
															}
														: (() => {
																throw new Error('unexpected camera action');
															})();
						})()
					: command.case === 'loggingCommand'
						? (() => {
								if (command.value.action.case === 'getSnapshot') {
									return {
										case: 'logSnapshotResult' as const,
										value: create(LogSnapshotResultSchema, {
											entries: [
												create(LogEntrySchema, {
													sequence: 1n,
													timestampMs: 2n,
													level: 'info',
													target: 'keeppeek::test',
													message: 'ready'
												})
											],
											oldestSequence: 1n,
											newestSequence: 1n,
											truncated: false,
											stats: create(LogBufferStatsSchema, {
												entryCount: 1n,
												byteCount: 32n,
												maxEntries: 10_000n,
												maxBytes: 1_000_000n,
												maxStreams: 8n
											})
										})
									};
								}
								if (
									command.value.action.case === 'subscribeLogs' ||
									command.value.action.case === 'unsubscribeLogs'
								) {
									return {
										case: 'subscribeLogsResult' as const,
										value: create(SubscribeLogsResultSchema, {
											replayTruncated: false
										})
									};
								}
								if (command.value.action.case === 'setFilter') {
									this.activeFilter = command.value.action.value.filter;
								}
								return {
									case: 'loggingSettingsResult' as const,
									value: create(LoggingSettingsResultSchema, {
										activeFilter: this.activeFilter,
										defaultFilter: 'info,keeppeek=debug',
										version: '0.1.0',
										buffer: create(LogBufferStatsSchema, {
											entryCount: 4n,
											byteCount: 512n,
											maxEntries: 10_000n,
											maxBytes: 1_000_000n,
											maxStreams: 8n
										})
									})
								};
							})()
						: command.case === 'healthCommand' && command.value.action.case === 'getMetrics'
							? {
									case: 'metricsSnapshotResult' as const,
									value: create(MetricsSnapshotResultSchema, {
										prometheusText: 'keeppeek_server_info 1\n',
										generatedAtMs: 1_777_000_000_000n
									})
								}
							: command.case === 'recordingCoverageCommand'
								? {
										case: 'recordingCoverageResult' as const,
										value: create(RecordingCoverageResultSchema, {
											generatedAtMs: 2_000n,
											catalogAvailable: true,
											catalogRevision: 1n,
											window: create(CoverageWindowSchema, {
												startMs: 1_000n,
												endMs: 2_000n,
												minimumGapMs: 5_000n
											}),
											totals: create(RecordingCoverageTotalsSchema, {
												cameras: 0n
											}),
											storage: create(RecordingCoverageStorageSchema, {
												pressure: 'normal',
												recordingState: 'active',
												projectionAssumption: 'ok'
											}),
											groups: [],
											cameras: [],
											findings: []
										})
									}
								: command.case === 'reportingCommand'
									? {
											case: 'reportingResult' as const,
											value: create(ReportingResultSchema, {
												result: {
													case: 'status',
													value: create(ReportingStatusResultSchema, {
														configured: false
													})
												}
											})
										}
									: command.case === 'healthCommand' && command.value.action.case === 'get'
										? {
												case: 'healthResult' as const,
												value: create(ServerHealthSnapshotSchema, {
													status: 'degraded',
													healthContractVersion: 1,
													generatedAtMs: 1_777_000_000_000n,
													uptimeSeconds: 3_600n,
													version: '0.1.0',
													totals: create(HealthTotalsSnapshotSchema, {
														configuredCameras: 1n,
														connectedCameras: 1n,
														freshCameras: 1n,
														decodableCameras: 1n,
														recordingCameras: 0n,
														recordingRequestedCameras: 0n,
														connectedVideoStreams: 1n,
														freshVideoStreams: 1n,
														decodableVideoStreams: 1n,
														recordingRequestedVideoStreams: 0n,
														ingressFps: 24.5,
														ingressBitrateBps: 1_500_000n
													}),
													system: create(SystemHealthSnapshotSchema, {
														hostName: 'keeppeek.local',
														architecture: 'arm64',
														logicalCores: 8n,
														systemCpuPercent: 12.5,
														process: create(ProcessHealthSnapshotSchema, {
															pid: 42,
															residentMemoryBytes: 536_870_912n
														}),
														memory: create(MemoryHealthSnapshotSchema, {
															totalBytes: 16_000_000_000n,
															usedBytes: 8_000_000_000n,
															availableBytes: 8_000_000_000n
														}),
														load: create(LoadHealthSnapshotSchema, { oneMinute: 1.5 }),
														disks: [
															create(DiskHealthSnapshotSchema, {
																name: 'recordings',
																mountPoint: '/recordings',
																totalBytes: 2_000_000_000n,
																availableBytes: 500_000_000n,
																usedBytes: 1_500_000_000n,
																storesRecordings: true
															})
														]
													}),
													storage: create(StorageHealthSnapshotSchema, {
														mediumTermPath: '/recordings',
														longTermPath: '/recordings',
														pathsAreSame: true,
														minimumFreeBytes: 100_000_000n,
														maximumUsedPercent: 85,
														warningFreeBytes: 150_000_000n,
														criticalFreeBytes: 100_000_000n,
														cleanupHysteresisBytes: 50_000_000n,
														catalog: create(CatalogHealthSnapshotSchema, {
															events: 12n,
															recordingBytes: 1_400_000_000n,
															protectedFiles: 2n,
															oldestRecordingAtMs: 1_776_000_000_000n,
															newestRecordingAtMs: 1_777_000_000_000n
														}),
														demand: create(RecordingDemandHealthSnapshotSchema, {
															activeStreams: 1n,
															totalViewers: 2n
														}),
														safety: create(StorageSafetyHealthSnapshotSchema, {
															pressure: 'warning',
															recordingState: 'degraded',
															totalBytes: 2_000_000_000n,
															availableBytes: 140_000_000n,
															keeppeekBytes: 1_400_000_000n,
															effectiveLimitBytes: 1_390_000_000n,
															cleanupTargetBytes: 1_340_000_000n,
															warningFreeBytes: 150_000_000n,
															criticalFreeBytes: 100_000_000n,
															recoveryFreeBytes: 200_000_000n,
															lastCleanupFilesRemoved: 3n,
															lastCleanupBytesRemoved: 60_000_000n,
															lastCleanupReason: 'filesystem_headroom'
														})
													}),
													webrtc: create(WebRtcHealthSnapshotSchema, {
														activeSessions: 1n,
														multiTrackSessions: 1n,
														multiTracks: 2n,
														sources: [
															create(WebRtcSourceHealthSnapshotSchema, {
																cameraIp: '192.0.2.10',
																stream: 'main',
																subscribers: 2n,
																bitrateBps: 4_000_000n,
																hasKeyframe: true,
																keyframeAgeMs: 250n,
																liveAudio: create(LiveAudioTimingSchema, {
																	configuredOffsetMs: -80,
																	appliedOffsetMs: -80,
																	preview: false,
																	heldAudioBytes: 0,
																	heldVideoBytes: 65_536,
																	heldVideoFrames: 4,
																	capacityDrops: 1n,
																	expiredDrops: 2n
																})
															})
														]
													}),
													cameras: [
														create(CameraHealthSnapshotSchema, {
															id: 'front-door',
															ip: '192.0.2.10',
															name: 'Front Door',
															backend: 'Reolink',
															transport: 'TCP',
															state: 'degraded',
															reason: 'ingress_drops',
															reasonCodes: ['ingress_drops'],
															detail: 'Recent ingress frames were dropped',
															dimensions: create(CameraHealthDimensionsSnapshotSchema, {
																configured: true,
																expected: true,
																configuredVideoStreams: 1n,
																connectedVideoStreams: 1n,
																reportingVideoStreams: 1n,
																freshVideoStreams: 1n,
																decodableVideoStreams: 1n,
																configuredVideoStreamIds: ['main'],
																connectedVideoStreamIds: ['main'],
																connectedVideoStreamIdsKnown: true,
																reportingVideoStreamIds: ['main'],
																freshVideoStreamIds: ['main'],
																decodableVideoStreamIds: ['main'],
																transportConnected: true,
																framesFresh: true,
																decodable: true,
																recentDrops: 3n,
																recordingRequested: false
															}),
															configuredProfiles: [
																create(HealthProfileSummarySchema, {
																	name: 'Main',
																	stream: 'main',
																	encoding: 'h264'
																})
															],
															streams: [
																create(StreamHealthSnapshotSchema, {
																	type: 'video_main',
																	fps: 24.5,
																	drops: 3n,
																	updatedAtMs: 1_777_000_000_000n,
																	reportAgeMs: 200n,
																	frameAgeMs: 100n,
																	keyframeAgeMs: 1_000n,
																	recentDrops: 3n,
																	state: 'degraded',
																	reason: 'ingress_drops',
																	reasonCodes: ['ingress_drops'],
																	detail: 'Recent ingress frames were dropped',
																	dimensions: create(StreamHealthDimensionsSnapshotSchema, {
																		expected: true,
																		transportConnected: true,
																		reportFresh: true,
																		reportFreshnessThresholdMs: 30_000n,
																		framesFresh: true,
																		frameFreshnessThresholdMs: 20_000n,
																		decodable: true,
																		keyframeFreshnessThresholdMs: 30_000n,
																		recentDrops: 3n
																	})
																})
															]
														}),
														create(CameraHealthSnapshotSchema, {
															id: 'future-camera',
															ip: '192.0.2.11',
															name: 'Future Camera',
															state: 'future_state',
															reason: 'future_reason',
															dimensions: create(CameraHealthDimensionsSnapshotSchema, {
																configured: true,
																expected: true
															})
														}),
														create(CameraHealthSnapshotSchema, {
															id: 'healthy-camera',
															ip: '192.0.2.12',
															name: 'Healthy Camera',
															state: 'healthy',
															reason: 'healthy',
															dimensions: create(CameraHealthDimensionsSnapshotSchema, {
																configured: true,
																expected: true
															})
														})
													],
													issues: [
														create(HealthIssueSnapshotSchema, {
															severity: 'warning',
															scope: 'Front Door',
															message: 'Measured stream FPS is low'
														})
													]
												})
											}
										: command.case === 'serverCommand' && command.value.action.case === 'restart'
											? { case: 'restartResult' as const, value: { restarting: true } }
											: command.case === 'serverCommand' &&
												  command.value.action.case === 'getAccessKey'
												? {
														case: 'accessKeyResult' as const,
														value: {
															accessKey: '550e8400-e29b-41d4-a716-446655440000',
															rotated: false
														}
													}
												: command.case === 'serverCommand' &&
													  command.value.action.case === 'rotateAccessKey'
													? {
															case: 'accessKeyResult' as const,
															value: {
																accessKey: '3d813cbb-47fb-4a95-953d-1339b8ff7f54',
																rotated: true
															}
														}
													: command.case === 'cameraConfigurationCommand' &&
														  command.value.action.case === 'get'
														? {
																case: 'cameraConfigurationResult' as const,
																value: create(CameraConfigurationResultSchema, {
																	cameras: [
																		create(CameraSettingsSchema, {
																			id: '192.0.2.50',
																			ip: '192.0.2.50',
																			displayName: 'Gate',
																			usernameConfigured: true,
																			passwordConfigured: true,
																			backend: ProtoCameraBackend.REO_PROTO,
																			transport: ProtoCameraTransport.TCP,
																			health: 'healthy',
																			model: 'RLC-811A'
																		})
																	],
																	configurationRevision: 'camera-revision-7'
																})
															}
														: command.case === 'cameraConfigurationCommand' &&
															  command.value.action.case === 'getCatalog'
															? {
																	case: 'cameraCatalogInfo' as const,
																	value: create(CameraCatalogInfoSchema, {
																		version: '2.1.0',
																		tag: 'v2.1.0',
																		generatedAt: '2026-08-22T06:13:00Z',
																		cameraCount: 3433,
																		websiteUrl: 'https://www.cctv-database.com/'
																	})
																}
															: command.case === 'cameraConfigurationCommand' &&
																  command.value.action.case === 'searchCatalog'
																? {
																		case: 'cameraCatalogSearchResult' as const,
																		value: create(CameraCatalogSearchResultSchema, {
																			cameras: [catalogCamera()]
																		})
																	}
																: command.case === 'cameraConfigurationCommand' &&
																	  command.value.action.case === 'discover'
																	? {
																			case: 'cameraDiscoveryResult' as const,
																			value: create(CameraDiscoveryResultSchema, {
																				cameras: [
																					create(DiscoveredCameraSchema, {
																						ip: '192.0.2.50',
																						brand: 'reolink',
																						name: 'Gate',
																						onvifPort: 8000,
																						sources: ['onvif'],
																						configured: false,
																						catalog: catalogCamera()
																					})
																				]
																			})
																		}
																	: command.case === 'cameraConfigurationCommand' &&
																		  command.value.action.case === 'probeStreams'
																		? {
																				case: 'cameraStreamProbeResult' as const,
																				value: create(CameraStreamProbeResultSchema, {
																					mainRtspUrl: 'rtsp://192.0.2.50/main',
																					subRtspUrl: 'rtsp://192.0.2.50/sub',
																					onvifPort: 8000,
																					manufacturer: 'Reolink',
																					model: 'RLC-811A',
																					profiles: [
																						create(HealthProfileSummarySchema, {
																							name: 'mainStream',
																							stream: 'main',
																							encoding: 'h265',
																							resolution: '3840x2160',
																							framerate: 25
																						})
																					],
																					streams: [
																						create(CameraStreamVerificationSchema, {
																							stream: 'main',
																							verified: true,
																							codec: 'h265',
																							resolution: '3840x2160',
																							declaredFps: 25,
																							framesReceived: 2,
																							keyframeReceived: true,
																							elapsedMs: 120n
																						})
																					]
																				})
																			}
																		: command.case === 'cameraConfigurationCommand' &&
																			  command.value.action.case === 'probeLogin'
																			? {
																					case: 'cameraLoginProbeResult' as const,
																					value: create(CameraLoginProbeResultSchema, {
																						sourceId: command.value.action.value.sourceId,
																						ok: false,
																						method: CameraLoginProbeMethod.REOLINK,
																						failureKind: CameraLoginProbeFailureKind.AUTH_FAILED,
																						summary:
																							'Saved credentials were rejected by the Reolink camera.',
																						elapsedMs: 37n
																					})
																				}
																			: command.case === 'cameraConfigurationCommand' &&
																				  command.value.action.case === 'update'
																				? (() => {
																						const update = command.value.action.value;
																						if (
																							update.username !== undefined ||
																							update.password !== undefined
																						) {
																							throw new Error(
																								'omitted credentials must remain absent'
																							);
																						}
																						if (update.mainRtspUrl?.value.case !== 'clear') {
																							throw new Error('null RTSP URL must encode as clear');
																						}
																						if (
																							update.expectedConfigurationRevision !==
																							'camera-revision-7'
																						) {
																							throw new Error(
																								'camera update must include the current revision'
																							);
																						}
																						return {
																							case: 'cameraConfigurationResult' as const,
																							value: create(CameraConfigurationResultSchema, {
																								camera: create(CameraSettingsSchema, {
																									id: update.ip,
																									ip: update.ip,
																									displayName:
																										update.displayName?.value.case === 'set'
																											? update.displayName.value.value
																											: undefined,
																									usernameConfigured: true,
																									passwordConfigured: true,
																									backend: update.backend,
																									transport: update.transport
																								}),
																								restartRequired: true,
																								configurationRevision: 'camera-revision-8'
																							})
																						};
																					})()
																				: command.case === 'cameraConfigurationCommand' &&
																					  command.value.action.case === 'remove'
																					? (() => {
																							if (
																								command.value.action.value
																									.expectedConfigurationRevision !==
																								'camera-revision-7'
																							) {
																								throw new Error(
																									'camera removal must include the current revision'
																								);
																							}
																							return {
																								case: 'cameraConfigurationResult' as const,
																								value: create(CameraConfigurationResultSchema, {
																									removed: true,
																									configurationRevision: 'camera-revision-8'
																								})
																							};
																						})()
																					: command.case === 'runtimeConfigurationCommand' &&
																						  command.value.action.case === 'get'
																						? {
																								case: 'runtimeConfigurationResult' as const,
																								value: create(RuntimeConfigurationResultSchema, {
																									config: create(
																										SanitizedRuntimeConfigurationSchema,
																										{
																											host: '0.0.0.0',
																											port: 3000,
																											storage: create(
																												RuntimeStorageConfigurationSchema,
																												{
																													mediumTermPath: '/recordings/medium',
																													longTermPath: '/recordings/long',
																													recordingCatalogPath:
																														'/metadata/recordings.db',
																													eventThumbnailPath: '/metadata/thumbnails'
																												}
																											),
																											cameraCount: 1n,
																											recordingEstimate: create(
																												RecordingCapacityEstimateSchema
																											)
																										}
																									)
																								})
																							}
																						: command.case === 'runtimeConfigurationCommand' &&
																							  command.value.action.case === 'update'
																							? {
																									case: 'runtimeConfigurationResult' as const,
																									value: create(RuntimeConfigurationResultSchema, {
																										config: create(
																											SanitizedRuntimeConfigurationSchema,
																											{
																												host: command.value.action.value.host,
																												port: command.value.action.value.port,
																												storage: command.value.action.value.storage,
																												cameraCount: 2n,
																												recordingEstimate: create(
																													RecordingCapacityEstimateSchema,
																													{
																														estimatedBitrateBps: 8_000_000n,
																														bytesPerDay: 86_400_000_000n,
																														knownStreams: 2n,
																														estimatedRetentionDays: 2.5
																													}
																												)
																											}
																										),
																										restartRequired: true
																									})
																								}
																							: (() => {
																									throw new Error('unexpected control command');
																								})();
		const response = create(ControlEnvelopeSchema, {
			message: {
				case: 'response',
				value: create(ResponseSchema, {
					requestId: request.message.value.requestId,
					result: {
						case: 'ok',
						value: create(OkSchema, {
							result
						})
					}
				})
			}
		});
		const encoded = toBinary(ControlEnvelopeSchema, response);
		queueMicrotask(() => this.onmessage?.({ data: encoded.buffer } as MessageEvent));
	}

	open(): void {
		this.readyState = 'open';
		this.onopen?.();
		if (this.label === 'control-channel') {
			const notification = create(ControlEnvelopeSchema, {
				message: {
					case: 'notification',
					value: create(NotificationSchema, {
						event: {
							case: 'initialCapabilities',
							value: create(ServerCapabilitiesSchema, {
								revision: 2n,
								capabilityIds: ['keeppeek.runtime-config.v1'],
								accessSession: FakeDataChannel.omitAccessSession
									? undefined
									: create(AccessSessionSchema, {
											sessionId: 'session-42',
											principalId: '550e8400-e29b-41d4-a716-446655440001',
											displayName: 'Remote viewer',
											role: ProtoAccessRole.USER,
											local: FakeDataChannel.localAccess,
											clientClassification: 'direct_remote',
											createdAtMs: 1_777_000_000_000n,
											lastActivityAtMs: 1_777_000_000_000n,
											absoluteExpiresAtMs: FakeDataChannel.absoluteExpiry
										}),
								cameras: [
									create(CameraInfoSchema, {
										sourceId: 'front-door',
										displayName: 'Front Door',
										manufacturer: 'Reolink',
										model: 'RLC-811A',
										ip: '192.0.2.10',
										webUrl: 'http://192.0.2.10',
										httpPort: 80,
										rtspPort: 554,
										onvifPort: 8000,
										isReolink: true,
										deviceCapabilities: create(CameraDeviceCapabilitiesSchema, {
											audio: true,
											events: true,
											recording: true
										})
									}),
									create(CameraInfoSchema, {
										sourceId: 'garage',
										displayName: 'Garage',
										ip: '192.0.2.11'
									})
								].filter((camera) => camera.sourceId !== FakeDataChannel.omittedSource),
								sourceSessions: [
									create(SourceSessionSchema, {
										sourceSessionId: 'camera:front-door',
										sourceId: 'front-door',
										displayName: 'Front Door',
										video: create(MediaStreamCapabilitySchema, {
											variants: [
												create(MediaVariantCapabilitySchema, {
													variantId: 'sub',
													codec: create(CodecDescriptorSchema, { name: 'H264' }),
													format: create(MediaDataFormatSchema, {
														format: {
															case: 'video',
															value: create(VideoDataFormatSchema, {
																width: 640,
																height: 360
															})
														}
													}),
													nominalBitrateBps: 1_500_000n
												})
											]
										})
									})
								],
								storedMediaSources: [
									create(StoredMediaSourceCapabilitySchema, {
										sourceId: 'garage',
										displayName: 'Garage',
										streams: [
											create(StoredMediaStreamCapabilitySchema, {
												streamId: 'main',
												contentType: 'video/mp4'
											})
										]
									})
								]
							})
						}
					})
				}
			});
			const encoded = toBinary(ControlEnvelopeSchema, notification);
			queueMicrotask(() => this.onmessage?.({ data: encoded.buffer } as MessageEvent));
		}
	}

	close(): void {
		this.readyState = 'closed';
		this.onclose?.();
	}
}

class FakePeerConnection {
	static latest: FakePeerConnection | null = null;
	readonly channels: FakeDataChannel[] = [];
	localDescription: RTCSessionDescription | null = null;
	connectionState: RTCPeerConnectionState = 'new';
	onconnectionstatechange: (() => void) | null = null;

	constructor() {
		FakePeerConnection.latest = this;
	}

	createDataChannel(label: string, options: RTCDataChannelInit): RTCDataChannel {
		const channel = new FakeDataChannel(label, options);
		this.channels.push(channel);
		return channel as unknown as RTCDataChannel;
	}

	async createOffer(): Promise<RTCSessionDescriptionInit> {
		return { type: 'offer', sdp: 'v=0\r\nm=application 9 UDP/DTLS/SCTP webrtc-datachannel' };
	}

	async setLocalDescription(description: RTCSessionDescriptionInit): Promise<void> {
		this.localDescription = description as RTCSessionDescription;
	}

	async setRemoteDescription(): Promise<void> {
		for (const channel of this.channels) channel.open();
	}

	close(): void {
		this.connectionState = 'closed';
	}
}

function recordedTimingState(generation: bigint, anchorMs: number, appliedOffsetMs?: number) {
	return create(StoredMediaStateSchema, {
		storedMediaId: 'recorded-timing',
		generation,
		requestedTime: timestampFromDate(new Date(anchorMs + 500)),
		fragmentTime: timestampFromDate(new Date(anchorMs)),
		endTime: timestampFromDate(new Date(anchorMs + 60_000)),
		status: StoredMediaStatus.ACTIVE,
		mode: StoredMediaMode.PLAYBACK,
		playing: false,
		playbackRate: 2,
		recordedAudio:
			appliedOffsetMs === undefined
				? undefined
				: { configuredOffsetMs: appliedOffsetMs, appliedOffsetMs, mappingVersion: 1 },
		delivery: { contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"' }
	});
}

function installRecordedTimingSource() {
	class TimingSourceBuffer extends EventTarget {
		updating = false;
		mode: AppendMode = 'segments';
		readonly appended: Array<{ mode: AppendMode; bytes: number[] }> = [];
		appendBuffer(bytes: ArrayBuffer): void {
			this.appended.push({ mode: this.mode, bytes: [...new Uint8Array(bytes)] });
			this.dispatchEvent(new Event('updateend'));
		}
	}
	class TimingMediaSource extends EventTarget {
		static readonly instances: TimingMediaSource[] = [];
		static isTypeSupported(): boolean {
			return true;
		}
		readyState: ReadyState = 'open';
		duration = Number.NaN;
		readonly sourceBuffer = new TimingSourceBuffer();
		constructor() {
			super();
			TimingMediaSource.instances.push(this);
		}
		addSourceBuffer(): SourceBuffer {
			return this.sourceBuffer as unknown as SourceBuffer;
		}
	}
	vi.stubGlobal('MediaSource', TimingMediaSource);
	vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:recorded-timing');
	vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
	return TimingMediaSource;
}

function recordedTimingPlayback(appliedOffsetMs?: number) {
	const TimingMediaSource = installRecordedTimingSource();
	const anchorMs = Date.UTC(2026, 7, 20, 12);
	const seek = vi.fn(async (timestampMs: number) =>
		recordedTimingState(2n, timestampMs - 500, appliedOffsetMs)
	);
	const update = vi.fn(async () => recordedTimingState(1n, anchorMs, appliedOffsetMs));
	const refill = vi.fn(async () => recordedTimingState(1n, anchorMs, appliedOffsetMs));
	const close = vi.fn(async () => {});
	const playback = new StoredMediaPlayback(
		'recorded-timing',
		'front-door',
		'main',
		seek,
		refill,
		update,
		close
	);
	playback.configure(recordedTimingState(1n, anchorMs, appliedOffsetMs));
	return { playback, anchorMs, seek, update, refill, close, sources: TimingMediaSource.instances };
}

function startRefill(playback: StoredMediaPlayback, anchorMs: number) {
	playback.configure({
		...recordedTimingState(1n, anchorMs, 200),
		playing: true,
		delivery: create(StoredMediaDeliverySchema, {
			contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"',
			maxBufferDuration: durationFromMs(5_000)
		})
	});
	appendTimingPeriod(playback, 1n, anchorMs, 1n);
	playback.observe(1);
}

function appendTimingPeriod(
	playback: StoredMediaPlayback,
	generation: bigint,
	startMs: number,
	id: bigint
) {
	playback.receiveInitialization(
		create(StoredMediaInitializationSchema, {
			storedMediaId: playback.id,
			generation,
			initializationId: id,
			contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"',
			chunkCount: 1,
			payload: new Uint8Array([Number(id), 0])
		})
	);
	playback.receiveFragment(
		create(StoredMediaFragmentSchema, {
			storedMediaId: playback.id,
			generation,
			initializationId: id,
			sequence: id,
			startTime: timestampFromDate(new Date(startMs)),
			duration: durationFromMs(2_000),
			chunkCount: 1,
			payload: new Uint8Array([Number(id), 1])
		})
	);
}

afterEach(() => {
	FakeDataChannel.localAccess = false;
	FakeDataChannel.omitAccessSession = false;
	FakeDataChannel.omittedSource = undefined;
	FakeDataChannel.absoluteExpiry = 1_777_086_400_000n;
	vi.useRealTimers();
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
	vi.clearAllMocks();
	FakePeerConnection.latest = null;
});

describe('ControlClient', () => {
	it('serializes pause after an active refill without invalidating its cursor snapshot', async () => {
		const { playback, anchorMs, refill, update } = recordedTimingPlayback(200);
		const release = Promise.withResolvers<void>();
		let revision = 0;
		let serverPlaying = true;
		refill.mockImplementationOnce(async () => {
			const capturedRevision = revision;
			await release.promise;
			if (capturedRevision !== revision) {
				throw new Error('stored media cursor changed during playback update');
			}
			return { ...recordedTimingState(1n, anchorMs, 200), playing: serverPlaying };
		});
		update.mockImplementation(async (playing?: boolean) => {
			revision += 1;
			serverPlaying = playing ?? serverPlaying;
			return { ...recordedTimingState(1n, anchorMs, 200), playing: serverPlaying };
		});
		const failures = vi.fn();
		playback.onError(failures);
		playback.configure({
			...recordedTimingState(1n, anchorMs, 200),
			playing: true,
			delivery: create(StoredMediaDeliverySchema, {
				contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"',
				maxBufferDuration: durationFromMs(5_000)
			})
		});
		appendTimingPeriod(playback, 1n, anchorMs, 1n);
		playback.observe(1);
		await vi.waitFor(() => expect(refill).toHaveBeenCalledOnce());
		playback.setPlaying(false);
		await Promise.resolve();
		release.resolve();
		await vi.waitFor(() => expect(update).toHaveBeenCalledOnce());
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(failures).not.toHaveBeenCalled();
		expect(playback.error).toBeNull();
		expect(serverPlaying).toBe(false);
		playback.observe(1.5);
		expect(refill).toHaveBeenCalledOnce();
		playback.dispose();
	});
	it('keeps a real current refill failure visible while allowing the next pause', async () => {
		const { playback, anchorMs, refill, update } = recordedTimingPlayback(200);
		refill.mockRejectedValueOnce(new Error('fixture source is unavailable'));
		const failures = vi.fn();
		playback.onError(failures);
		startRefill(playback, anchorMs);
		await vi.waitFor(() => expect(failures).toHaveBeenCalledWith('fixture source is unavailable'));
		playback.setPlaying(false);
		await vi.waitFor(() => expect(update).toHaveBeenCalledOnce());
		expect(playback.error).toBe('fixture source is unavailable');
		playback.dispose();
	});
	it('closes immediately during a refill and never starts queued cursor work afterward', async () => {
		const { playback, anchorMs, refill, update, close, seek, sources } =
			recordedTimingPlayback(200);
		const release = Promise.withResolvers<void>();
		refill.mockImplementationOnce(async () => {
			await release.promise;
			return { ...recordedTimingState(1n, anchorMs, 200), playing: true };
		});
		startRefill(playback, anchorMs);
		await vi.waitFor(() => expect(refill).toHaveBeenCalledOnce());
		playback.setPlaying(false);
		const pendingSeek = playback.seek(anchorMs + 10_000);
		const rejected = expect(pendingSeek).rejects.toThrow('closed');
		await playback.close();
		expect(close).toHaveBeenCalledOnce();
		expect(URL.revokeObjectURL).toHaveBeenCalledWith('blob:recorded-timing');
		await rejected;
		release.resolve();
		await new Promise((resolve) => setTimeout(resolve, 0));
		expect(update).not.toHaveBeenCalled();
		expect(seek).not.toHaveBeenCalled();
		expect(sources).toHaveLength(1);
		expect(playback.error).toBeNull();
	});
	it('keeps a later pause authoritative when an earlier play response completes', async () => {
		const { playback, anchorMs, update, refill } = recordedTimingPlayback(200);
		const playResponse = Promise.withResolvers<void>();
		const pauseResponse = Promise.withResolvers<void>();
		playback.configure({
			...recordedTimingState(1n, anchorMs, 200),
			delivery: create(StoredMediaDeliverySchema, {
				contentType: 'video/mp4; codecs="avc1.42E01E, mp4a.40.2"',
				maxBufferDuration: durationFromMs(5_000)
			})
		});
		appendTimingPeriod(playback, 1n, anchorMs, 1n);
		update.mockImplementationOnce(async () => {
			await playResponse.promise;
			return { ...recordedTimingState(1n, anchorMs, 200), playing: true };
		});
		update.mockImplementationOnce(async () => {
			await pauseResponse.promise;
			return recordedTimingState(1n, anchorMs, 200);
		});
		playback.setPlaying(true);
		await vi.waitFor(() => expect(update).toHaveBeenCalledOnce());
		playback.setPlaying(false);
		playResponse.resolve();
		await vi.waitFor(() => expect(update).toHaveBeenCalledTimes(2));
		playback.observe(1.5);
		expect(refill).not.toHaveBeenCalled();
		pauseResponse.resolve();
		await new Promise((resolve) => setTimeout(resolve, 0));
		playback.observe(1.5);
		expect(refill).not.toHaveBeenCalled();
		expect(playback.error).toBeNull();
		playback.dispose();
	});
	it('bounds queued cursor commands while retaining the capacity error', async () => {
		const { playback, anchorMs, update } = recordedTimingPlayback(200);
		const release = Promise.withResolvers<void>();
		update.mockImplementation(async () => {
			await release.promise;
			return recordedTimingState(1n, anchorMs, 200);
		});
		for (let index = 0; index < 10; index += 1) playback.setPlaybackRate(index + 3);
		await vi.waitFor(() =>
			expect(playback.error).toBe('Stored media cursor operation queue is full.')
		);
		expect(update).toHaveBeenCalledOnce();
		release.resolve();
		await vi.waitFor(() => expect(update).toHaveBeenCalledTimes(8));
		expect(playback.error).toBe('Stored media cursor operation queue is full.');
		playback.dispose();
	});
	it('preserves server-captured export timing and keeps absent legacy timing unknown', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'export-timing',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest?.channels[0];
		if (!channel) throw new Error('Control channel is unavailable');
		channel.exportRecordedAudio = create(RecordedAudioTimingSchema, {
			configuredOffsetMs: 250,
			appliedOffsetMs: 250,
			configurationRevision: 'captured-timing',
			mappingVersion: 1,
			audioPresent: true,
			clippedAudioSamples: 2
		});
		const job = await client.createExport({
			sourceId: 'front-door',
			streamId: 'main',
			startMs: 0,
			endMs: 1_000
		});
		expect(job.recordedAudio).toEqual(channel.exportRecordedAudio);
		channel.exportRecordedAudio = undefined;
		expect((await client.getExport('legacy-export')).recordedAudio).toBeUndefined();
		expect(job.recordedAudio?.appliedOffsetMs).toBe(250);
		await client.close();
	});

	it('bounds preview application to one operation and cancels it after a newer seek', async () => {
		const { playback, anchorMs, seek, update } = recordedTimingPlayback(250);
		let completeSeek!: (state: ReturnType<typeof recordedTimingState>) => void;
		seek.mockImplementationOnce(
			() =>
				new Promise((resolve) => {
					completeSeek = resolve;
				})
		);
		seek.mockResolvedValueOnce(recordedTimingState(3n, anchorMs + 20_000, 250));
		const preview = playback.setRecordedAudioPreview(-250, anchorMs + 12_500);
		const cancelled = expect(preview).rejects.toMatchObject({ name: 'AbortError' });
		await expect(playback.setRecordedAudioPreview(0, anchorMs)).rejects.toThrow('already applying');
		await vi.waitFor(() => expect(seek).toHaveBeenCalledOnce());
		const selectedMoment = playback.seek(anchorMs + 20_500);
		completeSeek(recordedTimingState(2n, anchorMs + 12_000, 250));
		await cancelled;
		await selectedMoment;
		expect(update).not.toHaveBeenCalled();
		expect(playback.anchorTimeMs).toBe(anchorMs + 20_000);
		playback.dispose();
	});

	it.each([-5001, 5001, 0.5, Number.NaN])(
		'rejects invalid preview %s before moving the cursor',
		async (offsetMs) => {
			const { playback, anchorMs, seek, update } = recordedTimingPlayback(250);
			await expect(playback.setRecordedAudioPreview(offsetMs, anchorMs)).rejects.toThrow(
				'whole number'
			);
			expect(seek).not.toHaveBeenCalled();
			expect(update).not.toHaveBeenCalled();
			playback.dispose();
		}
	);
	it.each([{}, { default_offset_ms: -250, main_offset_ms: 0 }])(
		'encodes a recorded-audio-only save with its captured revision: %j',
		async (settings: { default_offset_ms?: number; main_offset_ms?: number }) => {
			const client = new ControlClient();
			const sender = client as unknown as {
				request(command: Request['command']): Promise<Ok['result']>;
			};
			const send = vi.spyOn(sender, 'request').mockResolvedValue({
				case: 'cameraConfigurationResult',
				value: create(CameraConfigurationResultSchema, {
					camera: { id: 'camera', ip: '192.0.2.10', recordedAudio: {} },
					configurationRevision: 'next',
					restartRequired: false
				})
			});
			const result = await client.updateCamera('192.0.2.10', {
				recorded_audio: settings,
				expected_configuration_revision: 'captured'
			});
			expect(result.restart_required).toBe(false);
			expect(result.camera.recorded_audio).toEqual({});
			expect(send).toHaveBeenCalledOnce();
			const command = send.mock.calls[0]![0];
			if (command.case !== 'cameraConfigurationCommand' || command.value.action.case !== 'update') {
				throw new Error('Expected a camera update.');
			}
			const update = command.value.action.value;
			expect(update.expectedConfigurationRevision).toBe('captured');
			expect(update.recordedAudio).toBeDefined();
			expect(update.recordedAudio?.mainOffsetMs).toBe(settings.main_offset_ms);
			expect(update.username).toBeUndefined();
			expect(update.password).toBeUndefined();
			expect(update.backend).toBeUndefined();
			expect(update.recordingMode).toBeUndefined();
		}
	);
	it.each([-250, 0, 250, null])(
		'applies preview %s at the selected moment without changing rate or play intent',
		async (offsetMs) => {
			const { playback, anchorMs, seek, update, sources } = recordedTimingPlayback(250);
			update.mockImplementationOnce(async () => {
				expect(seek).toHaveBeenCalledWith(anchorMs + 12_500);
				appendTimingPeriod(playback, 3n, anchorMs + 12_000, 1n);
				return {
					...recordedTimingState(3n, anchorMs + 12_000, offsetMs ?? 250),
					recordedAudio: {
						...recordedTimingState(3n, anchorMs, offsetMs ?? 250).recordedAudio!,
						preview: offsetMs !== null
					}
				};
			});
			const timings = vi.fn();
			const detach = playback.onRecordedAudio(timings);
			await playback.setRecordedAudioPreview(offsetMs, anchorMs + 12_500);
			expect(update).toHaveBeenCalledWith(
				undefined,
				undefined,
				undefined,
				expect.objectContaining({
					selection:
						offsetMs === null
							? { case: 'useConfigured', value: true }
							: { case: 'offsetMs', value: offsetMs }
				})
			);
			expect(playback.recordedAudio?.appliedOffsetMs).toBe(offsetMs ?? 250);
			expect(timings).toHaveBeenLastCalledWith(playback.recordedAudio);
			expect(playback.anchorTimeMs).toBe(anchorMs + 12_000);
			expect(playback.initialOffsetSeconds).toBe(0.5);
			expect(sources[2]!.sourceBuffer.appended.map((append) => append.mode)).toEqual([
				offsetMs === 0 ? 'sequence' : 'segments',
				offsetMs === 0 ? 'sequence' : 'segments'
			]);
			detach();
			playback.dispose();
		}
	);

	it('does not apply a preview after the cursor is disposed during its anchor seek', async () => {
		const { playback, anchorMs, seek, update } = recordedTimingPlayback(250);
		let completeSeek!: (value: ReturnType<typeof recordedTimingState>) => void;
		seek.mockImplementationOnce(
			() =>
				new Promise((resolve) => {
					completeSeek = resolve;
				})
		);
		const preview = playback.setRecordedAudioPreview(-250, anchorMs + 12_500);
		const rejected = expect(preview).rejects.toThrow('closed');
		await vi.waitFor(() => expect(seek).toHaveBeenCalledOnce());
		playback.dispose();
		completeSeek(recordedTimingState(2n, anchorMs + 12_000, 250));
		await rejected;
		expect(update).not.toHaveBeenCalled();
	});
	it.each([-250, 250])(
		'preserves timestamp mode across two corrected periods and seek (%ims)',
		async (offsetMs) => {
			const { playback, anchorMs, seek, sources } = recordedTimingPlayback(offsetMs);
			appendTimingPeriod(playback, 1n, anchorMs, 1n);
			appendTimingPeriod(playback, 1n, anchorMs + 2_000, 2n);
			expect(sources).toHaveLength(1);
			expect(sources[0]!.sourceBuffer.appended).toEqual([
				{ mode: 'segments', bytes: [1, 0] },
				{ mode: 'segments', bytes: [1, 1] },
				{ mode: 'segments', bytes: [2, 0] },
				{ mode: 'segments', bytes: [2, 1] }
			]);
			expect(playback.anchorTimeMs).toBe(anchorMs);
			expect(playback.initialOffsetSeconds).toBe(0.5);
			await playback.seek(anchorMs + 10_500);
			expect(seek).toHaveBeenCalledWith(anchorMs + 10_500);
			expect(sources).toHaveLength(2);
			expect(playback.anchorTimeMs).toBe(anchorMs + 10_000);
			expect(playback.initialOffsetSeconds).toBe(0.5);
			appendTimingPeriod(playback, 2n, anchorMs + 10_000, 3n);
			appendTimingPeriod(playback, 2n, anchorMs + 12_000, 4n);
			appendTimingPeriod(playback, 1n, anchorMs + 4_000, 5n);
			expect(sources[1]!.sourceBuffer.appended.map((append) => append.mode)).toEqual([
				'segments',
				'segments',
				'segments',
				'segments'
			]);
			expect(playback.recordedAudio?.appliedOffsetMs).toBe(offsetMs);
			expect(playback.error).toBeNull();
			playback.dispose();
		}
	);

	it.each([undefined, 0])(
		'keeps legacy sequence mode for an uncorrected offset (%s)',
		(offsetMs) => {
			const { playback, anchorMs, sources } = recordedTimingPlayback(offsetMs);
			appendTimingPeriod(playback, 1n, anchorMs, 1n);
			expect(sources[0]!.sourceBuffer.appended.map((append) => append.mode)).toEqual([
				'sequence',
				'sequence'
			]);
			playback.configure(recordedTimingState(2n, anchorMs + 5_000, 250));
			appendTimingPeriod(playback, 2n, anchorMs + 5_000, 2n);
			expect(sources[1]!.sourceBuffer.mode).toBe('segments');
			const stored = BigInt(playback.anchorTimeMs) * 1_000_000n + 2_123_000n;
			expect(playback.storedNsForMediaUs(2_123)).toBe(stored);
			expect(playback.mediaUsForStoredNs(stored)).toBe(2_123);
			playback.configure(recordedTimingState(3n, anchorMs + 8_000, 0));
			appendTimingPeriod(playback, 3n, anchorMs + 8_000, 3n);
			expect(sources[2]!.sourceBuffer.mode).toBe('sequence');
			playback.configure(recordedTimingState(2n, anchorMs, 250));
			expect(playback.recordedAudio?.appliedOffsetMs).toBe(0);
			expect(playback.anchorTimeMs).toBe(anchorMs + 8_000);
			playback.dispose();
		}
	);
	it('keeps stale recording pagination local to the dashboard', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'coverage-stale',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.getServerCapabilities();
		const statesBefore = states.length;
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		vi.spyOn(channel, 'send').mockImplementationOnce((payload) => {
			const envelope = fromBinary(ControlEnvelopeSchema, payload as Uint8Array);
			if (envelope.message.case !== 'request') return;
			const requestId = envelope.message.value.requestId;
			queueMicrotask(() => {
				channel.onmessage?.(
					new MessageEvent('message', {
						data: toBinary(
							ControlEnvelopeSchema,
							create(ControlEnvelopeSchema, {
								message: {
									case: 'response',
									value: create(ResponseSchema, {
										requestId,
										result: {
											case: 'error',
											value: create(ErrorSchema, {
												code: ErrorCode.REJECTED,
												message: 'Recording coverage changed'
											})
										}
									})
								}
							})
						).buffer
					})
				);
			});
		});

		await expect(client.getRecordingCoverage({ pageToken: 'stale' })).rejects.toMatchObject({
			status: 409
		});

		expect(states).toHaveLength(statesBefore);
		expect(states.at(-1)).toBe('authenticated');
		await client.close();
	});

	it('aborts a transmitted health request when report collection is cancelled', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'report-health-abort',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		try {
			await client.getServerCapabilities();
			const channel = FakePeerConnection.latest!.channels.find(
				(item) => item.label === 'control-channel'
			)!;
			const sent = Promise.withResolvers<void>();
			vi.spyOn(channel, 'send').mockImplementationOnce(() => sent.resolve());
			const controller = new AbortController();
			const reason = new Error('Report collection was cancelled');
			const rejected = expect(client.getHealth(controller.signal)).rejects.toBe(reason);
			await sent.promise;
			controller.abort(reason);
			await rejected;
			await expect(client.getHealth()).resolves.toMatchObject({ status: 'degraded' });
		} finally {
			await client.close();
		}
	});

	it('preserves verified access on snapshot collection failures and clears it on actual authorization loss', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'diagnostic-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.signIn('550e8400-e29b-41d4-a716-446655440000');
		const authenticatedChanges = states.length;
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		const replyError = (code: ErrorCode, message: string) =>
			vi.spyOn(channel, 'send').mockImplementationOnce((payload) => {
				const envelope = fromBinary(ControlEnvelopeSchema, payload as Uint8Array);
				if (envelope.message.case !== 'request') return;
				const requestId = envelope.message.value.requestId;
				queueMicrotask(() => {
					channel.onmessage?.(
						new MessageEvent('message', {
							data: toBinary(
								ControlEnvelopeSchema,
								create(ControlEnvelopeSchema, {
									message: {
										case: 'response',
										value: create(ResponseSchema, {
											requestId,
											result: {
												case: 'error',
												value: create(ErrorSchema, { code, message })
											}
										})
									}
								})
							).buffer
						})
					);
				});
			});
		replyError(ErrorCode.UNAVAILABLE, 'Unavailable');
		replyError(ErrorCode.INTERNAL, 'Network unavailable');
		await expect(client.getLogSnapshot()).rejects.toThrow('Unavailable');
		await expect(client.getMetricsSnapshot()).rejects.toThrow('Network unavailable');
		expect(states).toHaveLength(authenticatedChanges);
		expect(states.at(-1)).toBe('authenticated');
		api.createSession.mockRejectedValueOnce(new api.ApiRequestError(401, 'Unauthorized'));
		FakePeerConnection.latest!.connectionState = 'failed';
		FakePeerConnection.latest!.onconnectionstatechange?.();
		await vi.waitFor(() => expect(states.at(-1)).toBe('sign-in-required'));
		await client.close();
	});

	it('keeps the remote bearer private while publishing resolved session metadata', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-42',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: Array<{ status: string; serialized: string }> = [];
		client.onAccessState((state) => {
			states.push({ status: state.status, serialized: JSON.stringify(state) });
		});
		const accessKey = '550e8400-e29b-41d4-a716-446655440000';

		await client.signIn(accessKey);

		expect(api.createSession).toHaveBeenCalledWith(
			expect.objectContaining({ type: 'offer' }),
			accessKey
		);
		expect(states.at(-1)?.status).toBe('authenticated');
		expect(states.at(-1)?.serialized).toContain('Remote viewer');
		expect(states.every((state) => !state.serialized.includes(accessKey))).toBe(true);
		await client.close();
		expect(api.deleteSession).toHaveBeenLastCalledWith('session-42', accessKey);
	});

	it.each([true, false])(
		'honors the server privacy recovery decision for a current bearer (allowed %s)',
		async (allowed) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			FakeDataChannel.absoluteExpiry = BigInt(Date.now() + 3600_000);
			const response = { session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } };
			api.createSession.mockResolvedValueOnce(response);
			if (allowed) api.createSession.mockResolvedValueOnce({ ...response, session_id: 'restored' });
			else
				api.createSession.mockRejectedValueOnce(
					new api.ApiRequestError(409, 'previous session unavailable')
				);
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const states: string[] = [];
			client.onAccessState((state) => states.push(state.status));
			await client.signIn('retained-bearer');
			FakePeerConnection.latest!.channels[0].close();
			await vi.waitFor(() =>
				expect(states.at(-1)).toBe(allowed ? 'authenticated' : 'sign-in-required')
			);
			expect(api.createSession).toHaveBeenLastCalledWith(
				expect.objectContaining({ type: 'offer' }),
				'retained-bearer',
				'first'
			);
			expect(api.createSession).toHaveBeenCalledTimes(2);
			if (allowed) expect(api.deleteSession).not.toHaveBeenCalled();
			else expect(api.deleteSession).toHaveBeenCalledExactlyOnceWith('first', 'retained-bearer');
			await client.close();
		}
	);

	it.each(['active', 'revoked', 'rotated'])(
		'checks cookie authority before attempting privacy recovery (%s)',
		async (authority) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			const active = authority === 'active';
			const identity = { id: 'viewer', display_name: 'Remote viewer', role: 'user' };
			const browserSession = {
				local: false,
				bearer_enabled: false,
				methods: [],
				identity,
				csrf_token: 'cookie-session'
			};
			const discovered = {
				...browserSession,
				identity: authority === 'revoked' ? null : identity,
				csrf_token: authority === 'rotated' ? 'replacement-cookie' : browserSession.csrf_token
			};
			const discover = vi
				.fn()
				.mockResolvedValueOnce(Response.json(browserSession))
				.mockResolvedValueOnce(Response.json(discovered));
			vi.stubGlobal('fetch', discover);
			const answer = { type: 'answer', sdp: 'v=0' };
			api.createSession.mockResolvedValueOnce({ session_id: 'original', answer });
			if (active) api.createSession.mockResolvedValueOnce({ session_id: 'restored', answer });
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const states: string[] = [];
			client.onAccessState(({ status }) => states.push(status));
			await client.checkAccess();
			FakePeerConnection.latest!.channels[0].close();
			await vi.waitFor(() =>
				expect(states.slice(-2)).toEqual([
					'checking',
					active ? 'authenticated' : 'sign-in-required'
				])
			);
			expect(discover).toHaveBeenCalledTimes(2);
			expect(api.createSession).toHaveBeenCalledTimes(active ? 2 : 1);
			if (active) {
				expect(api.createSession).toHaveBeenLastCalledWith(
					expect.objectContaining({ type: 'offer' }),
					{ csrfToken: 'cookie-session' },
					'original'
				);
			} else {
				expect(api.deleteSession).toHaveBeenCalledExactlyOnceWith('original', {
					csrfToken: 'cookie-session'
				});
			}
			await client.close();
		}
	);

	it('deletes an unconfirmed replacement using the original bearer before requiring sign-in', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const response = { session_id: 'old', answer: { type: 'answer', sdp: 'v=0' } };
		api.createSession
			.mockResolvedValueOnce(response)
			.mockResolvedValueOnce({ ...response, session_id: 'unconfirmed' });
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.signIn('original-bearer');
		FakeDataChannel.omitAccessSession = true;
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() => expect(states.at(-1)).toBe('sign-in-required'));
		expect(api.deleteSession).toHaveBeenCalledExactlyOnceWith('unconfirmed', 'original-bearer');
		await client.close();
	});

	it.each(['control-channel', 'reliable-data'])(
		'publishes the interruption before stored playback errors when %s closes first',
		async (channel) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			installRecordedTimingSource();
			const answer = { type: 'answer', sdp: 'v=0' };
			const recovered = Promise.withResolvers<{ session_id: string; answer: typeof answer }>();
			api.createSession
				.mockResolvedValueOnce({ session_id: 'old', answer })
				.mockReturnValueOnce(recovered.promise);
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const observed: string[] = [];
			client.onAccessState((state) => observed.push(state.status));
			await client.signIn('viewer');
			const playback = await client.openStoredMedia({
				sourceId: 'front-door',
				streamId: 'main',
				timestampMs: 1000,
				endTimeMs: 9000,
				playing: false,
				playbackRate: 2,
				recordedAudioPreview: -40
			});
			expect(playback.recordedAudio?.appliedOffsetMs).toBe(-40);
			playback.onError(() => observed.push('playback error'));
			observed.length = 0;
			FakePeerConnection.latest!.channels.find((item) => item.label === channel)!.close();
			expect(observed).toEqual(['checking', 'playback error']);
			recovered.resolve({ session_id: 'restored', answer });
			await vi.waitFor(() => expect(observed.at(-1)).toBe('authenticated'));
			await client.close();
		}
	);

	it.each([
		{ local: true, confirmed: false },
		{ local: true, confirmed: true },
		{ local: false, confirmed: false },
		{ local: false, confirmed: true }
	])(
		'reports an interrupted connection for local=$local when replacement creation succeeds=$confirmed',
		async ({ local, confirmed }) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			FakeDataChannel.localAccess = local;
			const answer = { type: 'answer', sdp: 'v=0' };
			api.createSession.mockResolvedValueOnce({ session_id: 'original', answer });
			if (confirmed) api.createSession.mockResolvedValueOnce({ session_id: 'unconfirmed', answer });
			else
				api.createSession.mockRejectedValueOnce(
					new api.ApiRequestError(401, 'Previous session unavailable.')
				);
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const states: Array<{ status: string; message: string | null }> = [];
			client.onAccessState(({ status, message }) => states.push({ status, message }));
			if (local) await client.getServerCapabilities();
			else await client.signIn('remote-key');
			FakeDataChannel.omitAccessSession = confirmed;
			FakePeerConnection.latest!.channels[0].close();
			await vi.waitFor(() =>
				expect(states.at(-1)).toEqual({
					status: local ? 'error' : 'sign-in-required',
					message: local
						? 'The recorder connection was interrupted. Retry to reconnect.'
						: 'The remote session expired, was revoked, or disconnected.'
				})
			);
			expect(api.deleteSession).toHaveBeenCalledExactlyOnceWith(
				confirmed ? 'unconfirmed' : 'original',
				local ? null : 'remote-key'
			);
			expect(api.createSession).toHaveBeenCalledTimes(2);
			await expect(client.createWebRtcSession({ type: 'offer', sdp: 'v=0' })).rejects.toThrow(
				'Sign in again'
			);
			if (local) {
				FakeDataChannel.omitAccessSession = false;
				api.createSession.mockResolvedValueOnce({ session_id: 'fresh', answer });
				vi.stubGlobal(
					'fetch',
					vi.fn().mockResolvedValue(
						Response.json({
							local: true,
							bearer_enabled: true,
							methods: [],
							identity: null,
							csrf_token: null
						})
					)
				);
				await client.checkAccess();
				expect(states.at(-1)?.status).toBe('authenticated');
				expect(api.createSession).toHaveBeenLastCalledWith(expect.any(Object), null);
			}
			await client.close();
		}
	);

	it('re-publishes an error state during local reconnect when capabilities fail after session discovery', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.localAccess = true;
		api.createSession.mockResolvedValue({
			session_id: 'reconnected',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: Array<{ status: string; message: string | null }> = [];
		client.onAccessState(({ status, message }) => states.push({ status, message }));
		await client.getServerCapabilities();

		// Force the initial reconnect attempt into status='error'.
		FakeDataChannel.omitAccessSession = true;
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() => expect(states.at(-1)?.status).toBe('error'));

		// Now /auth/session succeeds (local: true), /create succeeds, but capabilities arrive with a failure.
		FakeDataChannel.omitAccessSession = false;
		vi.stubGlobal(
			'fetch',
			vi.fn().mockResolvedValue(
				Response.json({
					local: true,
					bearer_enabled: true,
					methods: [],
					identity: null,
					csrf_token: null
				})
			)
		);
		const statesBeforeRetry = states.length;
		vi.spyOn(client, 'getServerCapabilities').mockRejectedValueOnce(
			new Error('WebRTC server capabilities did not arrive.')
		);
		await expect(client.checkAccess()).rejects.toThrow(
			'WebRTC server capabilities did not arrive.'
		);
		expect(states.length).toBe(statesBeforeRetry + 1);
		expect(states.at(-1)?.status).toBe('error');
		await client.close();
	});

	it('lets the recorder decide continuity when the browser clock is ahead', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.absoluteExpiry = BigInt(Date.now() - 1);
		const session = {
			session_id: 'first',
			answer: { type: 'answer', sdp: 'v=0' }
		};
		api.createSession.mockResolvedValueOnce(session).mockResolvedValueOnce({
			session_id: 'replacement',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.signIn('retained-bearer');
		FakePeerConnection.latest!.channels[0].close();
		await vi.waitFor(() => expect(states.at(-1)).toBe('authenticated'));
		expect(api.createSession).toHaveBeenLastCalledWith(
			expect.any(Object),
			'retained-bearer',
			'first'
		);
		await client.close();
	});

	it('recovers from transient disconnected state within the grace period without reconnecting', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const answer = { type: 'answer', sdp: 'v=0' };
		api.createSession.mockResolvedValueOnce({ session_id: 'first', answer });
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.signIn('retained-bearer');
		const peer = FakePeerConnection.latest!;
		vi.useFakeTimers();

		peer.connectionState = 'disconnected';
		peer.onconnectionstatechange?.();
		await vi.advanceTimersByTimeAsync(3_999);
		expect(states.at(-1)).toBe('authenticated');
		expect(api.createSession).toHaveBeenCalledTimes(1);

		peer.connectionState = 'connected';
		peer.onconnectionstatechange?.();
		await vi.advanceTimersByTimeAsync(10_000);
		expect(states.at(-1)).toBe('authenticated');
		expect(api.createSession).toHaveBeenCalledTimes(1);
		expect(api.deleteSession).not.toHaveBeenCalled();
		expect(vi.getTimerCount()).toBe(0);

		await client.close();
		expect(api.deleteSession).toHaveBeenCalledExactlyOnceWith('first', 'retained-bearer');
	});

	it('escalates a sustained disconnected peer after the bounded grace timeout without resetting on repeated events', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const answer = { type: 'answer', sdp: 'v=0' };
		api.createSession
			.mockResolvedValueOnce({ session_id: 'first', answer })
			.mockResolvedValueOnce({ session_id: 'restored', answer });
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: string[] = [];
		client.onAccessState((state) => states.push(state.status));
		await client.signIn('retained-bearer');
		const peer = FakePeerConnection.latest!;
		vi.useFakeTimers();

		peer.connectionState = 'disconnected';
		peer.onconnectionstatechange?.();
		await vi.advanceTimersByTimeAsync(2_000);
		peer.connectionState = 'connecting';
		peer.onconnectionstatechange?.();
		await vi.advanceTimersByTimeAsync(1_999);
		expect(states.at(-1)).toBe('authenticated');
		expect(api.createSession).toHaveBeenCalledTimes(1);

		await vi.advanceTimersByTimeAsync(1);
		await vi.waitFor(() => expect(states.at(-1)).toBe('authenticated'));
		expect(states.slice(-2)).toEqual(['checking', 'authenticated']);
		expect(api.createSession).toHaveBeenCalledTimes(2);
		expect(api.createSession).toHaveBeenLastCalledWith(
			expect.any(Object),
			'retained-bearer',
			'first'
		);
		expect(vi.getTimerCount()).toBe(0);

		await client.close();
	});

	it.each(['failed', 'closed', 'control-channel', 'reliable-data'] as const)(
		'escalates immediately on %s even while disconnect grace is pending',
		async (trigger) => {
			vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
			const answer = { type: 'answer', sdp: 'v=0' };
			api.createSession
				.mockResolvedValueOnce({ session_id: 'first', answer })
				.mockResolvedValueOnce({ session_id: 'restored', answer });
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const states: string[] = [];
			client.onAccessState((state) => states.push(state.status));
			await client.signIn('retained-bearer');
			const peer = FakePeerConnection.latest!;
			vi.useFakeTimers();

			peer.connectionState = 'disconnected';
			peer.onconnectionstatechange?.();
			await vi.advanceTimersByTimeAsync(1_000);
			expect(api.createSession).toHaveBeenCalledTimes(1);

			if (trigger === 'failed' || trigger === 'closed') {
				peer.connectionState = trigger;
				peer.onconnectionstatechange?.();
			} else {
				peer.channels.find((channel) => channel.label === trigger)!.close();
			}
			expect(states.at(-1)).toBe('checking');
			await vi.waitFor(() => expect(states.at(-1)).toBe('authenticated'));
			expect(api.createSession).toHaveBeenCalledTimes(2);
			expect(vi.getTimerCount()).toBe(0);

			await client.close();
		}
	);

	it('cancels a pending disconnect grace timer when the client closes', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const answer = { type: 'answer', sdp: 'v=0' };
		api.createSession.mockResolvedValueOnce({ session_id: 'first', answer });
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		await client.signIn('retained-bearer');
		const peer = FakePeerConnection.latest!;
		vi.useFakeTimers();

		peer.connectionState = 'disconnected';
		peer.onconnectionstatechange?.();
		expect(vi.getTimerCount()).toBe(1);

		await client.close();
		expect(vi.getTimerCount()).toBe(0);
		await vi.advanceTimersByTimeAsync(10_000);
		expect(api.createSession).toHaveBeenCalledTimes(1);
	});

	it.each([false, true])(
		'ends a lost replacement before capabilities (channel open: %s)',
		async (opened) => {
			const signaled = Promise.withResolvers<void>();
			let connection = 0;
			class DelayedReplacement extends FakePeerConnection {
				override async setRemoteDescription(): Promise<void> {
					if (++connection !== 2) return super.setRemoteDescription();
					if (opened) {
						this.channels[0]!.readyState = 'open';
						this.channels[0]!.onopen?.();
					}
					signaled.resolve();
				}
			}
			vi.stubGlobal('RTCPeerConnection', DelayedReplacement);
			const session = { session_id: 'first', answer: { type: 'answer', sdp: 'v=0' } };
			api.createSession
				.mockResolvedValueOnce(session)
				.mockResolvedValueOnce({ ...session, session_id: 'lost' })
				.mockResolvedValueOnce({ ...session, session_id: 'fresh' });
			api.deleteSession.mockResolvedValue(undefined);
			const client = new ControlClient();
			const states: string[] = [];
			client.onAccessState((state) => states.push(state.status));
			await client.signIn('first-bearer');
			FakePeerConnection.latest!.channels[0].close();
			await signaled.promise;
			FakePeerConnection.latest!.channels[0].close();
			expect(states.at(-1)).toBe('sign-in-required');
			await client.signIn('next-bearer');
			expect(states.at(-1)).toBe('authenticated');
			expect(api.deleteSession).toHaveBeenCalledWith('lost', 'first-bearer');
			await client.close();
		}
	);

	it('keeps a local workspace identity during recovery and blocks commands until capabilities arrive', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.localAccess = true;
		FakeDataChannel.absoluteExpiry = BigInt(Date.now() + 3600_000);
		const response = { session_id: 'old', answer: { type: 'answer', sdp: 'v=0' } };
		const pending = Promise.withResolvers<typeof response>();
		api.createSession.mockResolvedValueOnce(response).mockReturnValueOnce(pending.promise);
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: { status: string; principal?: string }[] = [];
		client.onAccessState((state) =>
			states.push({ status: state.status, principal: state.session?.principalId })
		);
		await client.getServerCapabilities();
		const principal = states.at(-1)?.principal;
		FakePeerConnection.latest!.channels[0].close();
		expect(states.at(-1)).toEqual({ status: 'checking', principal });
		await expect(client.getHealth()).rejects.toThrow(/reconnecting/);
		pending.resolve({ ...response, session_id: 'fresh' });
		await vi.waitFor(() => expect(states.at(-1)).toEqual({ status: 'authenticated', principal }));
		expect(api.createSession).toHaveBeenCalledTimes(2);
		await client.close();
	});

	it('publishes the recorder-confirmed camera set after same-principal recovery', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'camera-set',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const states: { status: string; ids?: readonly string[] }[] = [];
		client.onAccessState((state) =>
			states.push({ status: state.status, ids: state.cameraSourceIds })
		);
		await client.signIn('camera-viewer');
		expect(states.at(-1)).toEqual({ status: 'authenticated', ids: ['front-door', 'garage'] });
		FakeDataChannel.omittedSource = 'garage';
		FakePeerConnection.latest!.channels[0].close();
		expect(states.at(-1)).toEqual({ status: 'checking', ids: ['front-door', 'garage'] });
		await vi.waitFor(() =>
			expect(states.at(-1)).toEqual({ status: 'authenticated', ids: ['front-door'] })
		);
		expect((await client.getCameras()).map((camera) => camera.id)).toEqual(['front-door']);
		await client.close();
	});

	it('clears a rejected bearer and publishes token-free sign-in state', async () => {
		vi.useFakeTimers();
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		const accessKey = '550e8400-e29b-41d4-a716-446655440000';
		api.createSession.mockRejectedValue(new api.ApiRequestError(401, 'Unauthorized'));
		const client = new ControlClient();
		let serializedState = '';
		client.onAccessState((state) => {
			serializedState = JSON.stringify(state);
		});

		await expect(client.signIn(accessKey)).rejects.toMatchObject({ status: 401 });

		expect(api.createSession).toHaveBeenCalledWith(expect.any(Object), accessKey);
		expect(serializedState).toContain('sign-in-required');
		expect(serializedState).not.toContain(accessKey);
		expect(vi.getTimerCount()).toBe(0);
	});

	it('maps notification rules and decodes revision conflicts', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-notifications',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();

		const rules = await client.listNotificationRules();
		expect(rules).toHaveLength(1);
		expect(rules[0]).toMatchObject({
			id: 'front-door-person',
			ownerId: 'administrator',
			activeRevision: 3n,
			draftRevision: 4n
		});
		await expect(
			client.activateNotificationRule('front-door-person', 3n, 4n)
		).resolves.toMatchObject({
			id: 'front-door-person',
			activeRevision: 3n,
			draftRevision: 4n
		});
		await expect(
			client.deleteNotificationRule('front-door-person', 3n, 4n)
		).resolves.toBeUndefined();
		await expect(client.testNotificationRule('front-door-person')).resolves.toEqual({
			matchedRules: 1,
			createdNotifications: 1,
			queuedAttempts: 1
		});
		await expect(client.getNotificationInbox()).resolves.toMatchObject({
			unreadCount: 1n,
			items: [
				{
					logicalId: 'notification-1',
					stage: 'enriched',
					severity: 'warning',
					revision: 5n,
					seenAtMs: null,
					acknowledgedAtMs: null
				}
			]
		});
		await expect(client.getNotificationHistory()).resolves.toMatchObject([
			{
				notification: { logicalId: 'notification-1' },
				events: [{ sequence: 6n, stage: 'enriched', outcome: 'delivered' }],
				attempts: [
					{
						sequence: 7n,
						channel: 'browser',
						providerStatus: 200,
						outcome: 'delivered'
					}
				]
			}
		]);
		await expect(client.markNotificationSeen('notification-1')).resolves.toBeUndefined();
		await expect(client.acknowledgeNotification('notification-1')).resolves.toBeUndefined();
		await expect(client.clearNotification('notification-1')).resolves.toBeUndefined();
		await expect(client.clearNotifications({ kind: 'all' })).resolves.toBe(2n);
		await expect(
			client.clearNotifications({ kind: 'rule', ruleId: 'front-door-person' })
		).resolves.toBe(2n);
		await expect(client.clearNotifications({ kind: 'before', beforeMs: 1234 })).resolves.toBe(2n);

		const control = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		);
		expect(control).toBeDefined();
		control!.notificationConflict = true;
		await expect(client.saveNotificationRuleDraft(rules[0]!.draft, 0n)).rejects.toMatchObject({
			name: 'NotificationConflictError',
			activeRevision: 3n,
			draftRevision: 4n
		} satisfies Partial<NotificationConflictError>);
		expect(control!.notificationActions).toEqual([
			'listRules',
			'activate',
			'delete',
			'test',
			'getInbox',
			'getHistory',
			'markSeen',
			'acknowledge',
			'clear',
			'clearScope',
			'clearScope',
			'clearScope',
			'saveDraft'
		]);
		await client.close();
	});

	it('applies a camera update only to the current session and its existing inventory', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'camera-inventory',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		const original = await client.getServerCapabilities();
		const stateReconnect = vi.spyOn(client.stateStore, 'handleConnectionOpened');
		const profileReconnect = vi.spyOn(client.runtimeProfiles, 'handleConnectionOpened');
		const access = vi.fn();
		const contracts = vi.fn();
		client.onAccessState(access);
		client.onCapabilities(contracts);
		const receive = FakePeerConnection.latest!.channels[0].onmessage!;
		function update(sourceId: string, cameraId: string) {
			const value = create(CameraUpdatedSchema, {
				sourceId,
				camera: {
					sourceId: cameraId,
					displayName: 'Updated',
					deviceCapabilities: { twoWayAudio: true }
				}
			});
			const envelope = create(ControlEnvelopeSchema, {
				message: { case: 'notification', value: { event: { case: 'cameraUpdated', value } } }
			});
			receive({ data: toBinary(ControlEnvelopeSchema, envelope).buffer } as MessageEvent);
		}
		update('front-door', 'garage');
		update('unknown', 'unknown');
		expect(await client.getServerCapabilities()).toBe(original);
		update('front-door', 'front-door');
		const current = await client.getServerCapabilities();
		expect(current.cameras[0].displayName).toBe('Updated');
		expect(current.cameras[1]).toBe(original.cameras[1]);
		expect(current.accessSession).toBe(original.accessSession);
		expect(current.sourceSessions).toBe(original.sourceSessions);
		expect(current.storedMediaSources).toBe(original.storedMediaSources);
		expect((await client.getCameras())[0]).toMatchObject({
			id: 'front-door',
			capabilities: { two_way_audio: true }
		});
		expect(access).toHaveBeenCalledTimes(1);
		expect(contracts).toHaveBeenCalledTimes(1);
		expect(stateReconnect).not.toHaveBeenCalled();
		expect(profileReconnect).not.toHaveBeenCalled();
		await client.close();
		const replacement = await client.getServerCapabilities();
		update('front-door', 'front-door');
		expect(await client.getServerCapabilities()).toBe(replacement);
		expect(replacement.cameras[0].displayName).toBe('Front Door');
		await client.close();
	});

	it('uses the canonical negotiated channels and correlates binary motion control', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-42',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		let advertised: readonly string[] = [];
		client.onCapabilities((capabilityIds) => {
			advertised = capabilityIds;
		});

		await expect(client.setMotionDetection('front-door', false)).resolves.toEqual({
			supported: true,
			controllable: true,
			enabled: false,
			error: null
		});
		await expect(client.getCameras()).resolves.toEqual([
			{
				id: 'front-door',
				ip: '192.0.2.10',
				name: 'Front Door',
				manufacturer: 'Reolink',
				model: 'RLC-811A',
				firmware_version: null,
				serial_number: null,
				hardware_id: null,
				hostname: null,
				mac_address: null,
				is_reolink: true,
				web_url: 'http://192.0.2.10',
				ports: { http: 80, https: null, rtsp: 554, onvif: 8000 },
				capabilities: {
					ptz: false,
					audio: true,
					events: true,
					recording: true,
					analytics: false,
					imaging: false,
					two_way_audio: false
				},
				profiles: [
					{
						name: 'subStream',
						stream: 'sub',
						encoding: 'h264',
						resolution: '640x360',
						framerate: null,
						bitrate_kbps: 1500,
						quality_rank: null,
						recorded_content_type: null,
						gop: null,
						h264_profile: null,
						audio: null
					}
				]
			},
			{
				id: 'garage',
				ip: '192.0.2.11',
				name: 'Garage',
				manufacturer: null,
				model: null,
				firmware_version: null,
				serial_number: null,
				hardware_id: null,
				hostname: null,
				mac_address: null,
				is_reolink: false,
				web_url: undefined,
				ports: { http: null, https: null, rtsp: null, onvif: null },
				capabilities: {
					ptz: false,
					audio: false,
					events: false,
					recording: false,
					analytics: false,
					imaging: false,
					two_way_audio: false
				},
				profiles: [
					{
						name: 'mainStream',
						stream: 'main',
						encoding: null,
						resolution: null,
						framerate: null,
						bitrate_kbps: null,
						quality_rank: null,
						recorded_content_type: 'video/mp4',
						gop: null,
						h264_profile: null,
						audio: null
					}
				]
			}
		]);
		await expect(client.getHealth()).resolves.toMatchObject({
			status: 'degraded',
			health_contract_version: 1,
			generated_at_ms: 1_777_000_000_000,
			totals: {
				configured_cameras: 1,
				connected_cameras: 1,
				fresh_cameras: 1,
				decodable_cameras: 1,
				recording_requested_cameras: 0,
				ingress_fps: 24.5
			},
			system: {
				host_name: 'keeppeek.local',
				process: { pid: 42, resident_memory_bytes: 536_870_912 },
				disks: [{ mount_point: '/recordings', stores_recordings: true }]
			},
			storage: {
				minimum_free_bytes: 100_000_000,
				maximum_used_percent: 85,
				catalog: {
					events: 12,
					recording_bytes: 1_400_000_000,
					protected_files: 2,
					oldest_recording_at_ms: 1_776_000_000_000,
					newest_recording_at_ms: 1_777_000_000_000
				},
				safety: {
					pressure: 'warning',
					recording_state: 'degraded',
					effective_limit_bytes: 1_390_000_000,
					last_cleanup_files_removed: 3,
					last_cleanup_bytes_removed: 60_000_000,
					last_cleanup_reason: 'filesystem_headroom'
				},
				demand: { active_streams: 1, total_viewers: 2 }
			},
			webrtc: {
				active_sessions: 1,
				browser_sessions: 1,
				browser_tracks: 2,
				sources: [
					{
						camera_ip: '192.0.2.10',
						stream: 'main',
						subscribers: 2,
						bitrate_bps: 4_000_000,
						has_keyframe: true,
						keyframe_age_ms: 250,
						live_audio: {
							configured_offset_ms: -80,
							applied_offset_ms: -80,
							preview: false,
							held_audio_bytes: 0,
							held_video_bytes: 65_536,
							held_video_frames: 4,
							capacity_drops: 1,
							expired_drops: 2
						}
					}
				]
			},
			cameras: [
				{
					id: 'front-door',
					state: 'degraded',
					reason: 'ingress_drops',
					detail: 'Recent ingress frames were dropped',
					dimensions: {
						transport_connected: true,
						frames_fresh: true,
						decodable: true,
						recent_drops: 3
					},
					configured_profiles: [{ stream: 'main', encoding: 'h264' }],
					streams: [
						{
							type: 'video_main',
							fps: 24.5,
							drops: 3,
							state: 'degraded',
							reason: 'ingress_drops',
							frame_age_ms: 100,
							keyframe_age_ms: 1_000,
							dimensions: { frames_fresh: true, decodable: true }
						}
					]
				},
				{ id: 'future-camera', state: 'unknown', reason: 'unknown' },
				{ id: 'healthy-camera', state: 'healthy', reason: 'healthy' }
			],
			issues: [{ severity: 'warning', scope: 'Front Door' }]
		});
		await expect(client.getCameraDetails('front-door')).resolves.toMatchObject({
			camera: {
				id: 'front-door',
				backend: 'Reolink',
				transport: 'TCP',
				ports: { http: 80, rtsp: 554, onvif: 8000 },
				profiles: [{ stream: 'main', encoding: 'h264' }]
			},
			health: { id: 'front-door', state: 'degraded' },
			motion_detection: { supported: true, controllable: false, enabled: true, error: null }
		});
		await expect(
			client.movePtz('front-door', { pan: 1, tilt: 0, zoom: 0 })
		).resolves.toBeUndefined();
		await expect(client.stopPtz('front-door')).resolves.toBeUndefined();
		await expect(client.getPtzPresets('front-door')).resolves.toEqual([{ id: 7, name: 'Gate' }]);
		await expect(client.gotoPtzPreset('front-door', 7)).resolves.toBeUndefined();
		const createdExport = await client.createExport({
			sourceId: 'front-door',
			streamId: 'main',
			startMs: Date.parse('2026-08-20T06:20:00Z'),
			endMs: Date.parse('2026-08-20T06:30:00Z'),
			event: {
				id: 'event-42',
				revision: 4,
				attachments: [
					{
						id: 'snapshot-hero',
						type: 'snapshot',
						content_type: 'image/jpeg',
						byte_length: 3,
						ordinal: 0,
						timestamp_ms: Date.parse('2026-08-20T06:25:00Z')
					}
				],
				canonical_attachment_id: 'snapshot-hero',
				icon_key: 'person',
				image_availability: 'available'
			}
		});
		expect(createdExport).toMatchObject({
			id: expect.stringMatching(/^export-[0-9a-f-]{36}$/),
			status: 'running',
			sourceId: 'front-door',
			estimatedBytes: 3,
			eventSeed: {
				eventId: 'event-42',
				revision: 4,
				canonicalAttachment: { id: 'snapshot-hero' },
				iconKey: 'person',
				imageAvailability: 'available'
			}
		});
		await expect(client.listExports()).resolves.toMatchObject([
			{ status: 'running', sourceId: 'front-door' }
		]);
		await expect(client.getExport('export-test')).resolves.toMatchObject({
			status: 'ready',
			fileName: 'front-door-export.mp4',
			bytesWritten: 3,
			sha256: '039058c6f2c0cb492c533b0a4d14ef77cc0f78abccced5287d84a1a2011cfb81'
		});
		await expect(client.cancelExport('export-test')).resolves.toMatchObject({
			status: 'cancelled'
		});
		await expect(client.retryExport('export-test')).resolves.toMatchObject({ status: 'running' });
		const downloaded = await client.downloadExport('export-test');
		expect(downloaded.job.status).toBe('ready');
		expect(new Uint8Array(await downloaded.blob.arrayBuffer())).toEqual(new Uint8Array([1, 2, 3]));
		await expect(client.setCameraManufacturer('front-door', 'Hikvision')).resolves.toBe(
			'Hikvision'
		);
		await expect(client.setCameraManufacturer('front-door', null)).resolves.toBe('ONVIF');
		await expect(client.getLoggingSettings()).resolves.toMatchObject({ active_filter: 'info' });
		await expect(client.setLoggingFilter('warn,str0m=error')).resolves.toMatchObject({
			active_filter: 'warn,str0m=error',
			buffer: { entry_count: 4, byte_count: 512 }
		});
		await expect(client.restartServer()).resolves.toBeUndefined();
		await expect(client.revealAccessKey()).resolves.toBe('550e8400-e29b-41d4-a716-446655440000');
		await expect(client.rotateAccessKey()).resolves.toBe('3d813cbb-47fb-4a95-953d-1339b8ff7f54');
		await expect(client.getCameraCatalog()).resolves.toEqual({
			version: '2.1.0',
			tag: 'v2.1.0',
			generated_at: '2026-08-22T06:13:00Z',
			camera_count: 3433,
			website_url: 'https://www.cctv-database.com/'
		});
		await expect(
			client.searchCameraCatalog('RLC-811A', { limit: 5, ip: '192.0.2.50' })
		).resolves.toMatchObject([
			{
				id: 'reolink-rlc-811a',
				brand: 'Reolink',
				model: 'RLC-811A',
				streams: [{ name: 'main', resolution: '3840x2160', fps: 25, codec: 'H.265' }],
				stream_hints: {
					main_rtsp_url: 'rtsp://192.0.2.50/main',
					sub_rtsp_url: 'rtsp://192.0.2.50/sub'
				}
			}
		]);
		await expect(client.discoverCameras(['192.168.137.0/24'])).resolves.toEqual([
			{
				ip: '192.0.2.50',
				brand: 'reolink',
				name: 'Gate',
				model: null,
				onvif_port: 8000,
				sources: ['onvif'],
				configured: false,
				health: null,
				catalog: {
					id: 'reolink-rlc-811a',
					brand: 'Reolink',
					model: 'RLC-811A',
					aliases: ['RLC 811 A'],
					camera_type: 'bullet',
					resolution_label: '4K',
					megapixels: 8,
					sensor: null,
					field_of_view: null,
					night_vision: null,
					ip_rating: null,
					ik_rating: null,
					two_way_audio: true,
					release_year: null,
					community_notes_count: 0,
					protocols: ['onvif', 'rtsp'],
					codecs: ['H.265', 'H.264'],
					streams: [{ name: 'main', resolution: '3840x2160', fps: 25, codec: 'H.265' }],
					sources: ['https://example.com/rlc-811a'],
					stream_hints: {
						main_rtsp_url: 'rtsp://192.0.2.50/main',
						sub_rtsp_url: 'rtsp://192.0.2.50/sub'
					}
				}
			}
		]);
		await expect(
			client.probeCameraStreams({
				ip: '192.0.2.50',
				username: 'operator',
				password: 'secret',
				onvif_port: 8000
			})
		).resolves.toEqual({
			main_rtsp_url: 'rtsp://192.0.2.50/main',
			sub_rtsp_url: 'rtsp://192.0.2.50/sub',
			onvif_port: 8000,
			manufacturer: 'Reolink',
			model: 'RLC-811A',
			firmware_version: null,
			serial_number: null,
			hardware_id: null,
			profiles: [
				{
					name: 'mainStream',
					stream: 'main',
					encoding: 'h265',
					resolution: '3840x2160',
					framerate: 25,
					bitrate_kbps: null,
					gop: null,
					h264_profile: null,
					audio: null
				}
			],
			streams: [
				{
					stream: 'main',
					verified: true,
					codec: 'h265',
					resolution: '3840x2160',
					declared_fps: 25,
					frames_received: 2,
					keyframe_received: true,
					elapsed_ms: 120,
					error: null
				}
			],
			onvif_error: null
		});
		await expect(client.probeCameraLogin('front-door')).resolves.toEqual({
			source_id: 'front-door',
			ok: false,
			method: 'reolink',
			failure_kind: 'auth_failed',
			summary: 'Saved credentials were rejected by the Reolink camera.',
			elapsed_ms: 37
		});
		await expect(client.getCameraSettings()).resolves.toEqual([
			{
				id: '192.0.2.50',
				ip: '192.0.2.50',
				configuration_revision: 'camera-revision-7',
				display_name: 'Gate',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: null,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: false,
				backend: 'reo-proto',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				event_pre_recording_duration_secs: 0,
				event_recording_stream: 'main',
				health: 'healthy',
				model: 'RLC-811A'
			}
		]);
		await expect(client.getRuntimeConfiguration()).resolves.toMatchObject({
			host: '0.0.0.0',
			port: 3000,
			camera_count: 1,
			storage: { recording_catalog_path: '/metadata/recordings.db' }
		});
		await expect(
			client.updateCamera('192.0.2.50', {
				display_name: 'Updated Gate',
				main_rtsp_url: null,
				backend: 'reo-proto',
				transport: 'udp'
			})
		).resolves.toMatchObject({
			camera: {
				ip: '192.0.2.50',
				display_name: 'Updated Gate',
				password_configured: true,
				main_rtsp_url: null,
				backend: 'reo-proto',
				transport: 'udp'
			},
			restart_required: true
		});
		await expect(client.removeCamera('192.0.2.50')).resolves.toBeUndefined();
		await expect(
			client.updateRuntimeConfiguration({
				host: '127.0.0.1',
				port: 3200,
				move_existing_recordings: true,
				storage: {
					medium_term_path: '/recordings/medium',
					long_term_path: '/recordings/long',
					recording_catalog_path: '/metadata/recordings.db',
					event_thumbnail_path: '/metadata/thumbnails',
					event_thumbnail_max_mb: 512,
					short_term_secs: 30,
					medium_term_secs: 120,
					flush_interval_secs: 15,
					write_buffer_bytes: 16_384,
					long_term_max_gb: 24,
					minimum_free_gb: 8,
					maximum_used_percent: 85,
					warning_free_gb: 12,
					critical_free_gb: 8,
					cleanup_hysteresis_gb: 2
				}
			})
		).resolves.toMatchObject({
			config: {
				host: '127.0.0.1',
				port: 3200,
				camera_count: 2,
				storage: {
					recording_catalog_path: '/metadata/recordings.db',
					write_buffer_bytes: 16_384,
					minimum_free_gb: 8,
					maximum_used_percent: 85,
					warning_free_gb: 12,
					critical_free_gb: 8,
					cleanup_hysteresis_gb: 2
				},
				recording_estimate: { estimated_retention_days: 2.5 }
			},
			restart_required: true
		});
		expect(advertised).toEqual(['keeppeek.runtime-config.v1']);
		const peer = FakePeerConnection.latest;
		expect(peer?.channels.map((channel) => [channel.label, channel.options])).toEqual([
			['control-channel', { negotiated: true, id: 0, ordered: true }],
			['reliable-data', { negotiated: true, id: 1, ordered: true }],
			['unreliable-data', { negotiated: true, id: 2, ordered: false, maxRetransmits: 0 }],
			['stored-media', { negotiated: true, id: 3, ordered: false }],
			['stored-media-scrub', { negotiated: true, id: 4, ordered: false, maxRetransmits: 2 }]
		]);
		expect(peer?.channels[0]?.ptzActions).toEqual([
			'continuous',
			'stop',
			'listPresets',
			'gotoPreset'
		]);

		await client.close();
		expect(api.deleteSession).toHaveBeenCalledWith('session-42', null);
	});

	it('batches one UTC day across cameras and cancels an abandoned timeline query', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-timeline',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();

		const recordings = await client.getRecordingsForDate(['front-door', 'garage'], '2026-08-20');
		const control = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		);
		expect(control?.storedTimelineQueries).toHaveLength(1);
		const query = control!.storedTimelineQueries[0]!;
		expect(query.sourceIds).toEqual(['front-door', 'garage']);
		expect(timestampDate(query.startTime!).toISOString()).toBe('2026-08-20T00:00:00.000Z');
		expect(timestampDate(query.endTime!).toISOString()).toBe('2026-08-21T00:00:00.000Z');
		expect(recordings.map((response) => response.segments.length)).toEqual([1, 1]);
		expect(query.availabilityBucket).toBeUndefined();
		const windowStartMs = Date.parse('2026-08-20T12:00:00Z');
		await client.getRecordingsInRange(
			['front-door'],
			'2026-08-20',
			windowStartMs,
			windowStartMs + 5 * 60_000
		);
		const boundedQuery = control!.storedTimelineQueries[1]!;
		expect(timestampDate(boundedQuery.startTime!).getTime()).toBe(windowStartMs);
		expect(timestampDate(boundedQuery.endTime!).getTime()).toBe(windowStartMs + 5 * 60_000);

		const controller = new AbortController();
		const abandoned = client.getRecordingsForDate(['slow'], '2026-08-20', controller.signal);
		await vi.waitFor(() => expect(control?.storedTimelineQueries).toHaveLength(3));
		controller.abort();
		await expect(abandoned).rejects.toMatchObject({ name: 'AbortError' });
		await vi.waitFor(() =>
			expect(control?.cancelledTimelineQueryIds).toEqual([
				control?.storedTimelineQueries[2]?.queryId
			])
		);
	});

	it('streams bucketed timeline pages before query completion', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-timeline-pages',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		let completed = false;
		const pages: number[] = [];

		const result = await client
			.queryStoredTimeline({
				sourceIds: ['front-door'],
				startMs: Date.parse('2026-08-20T00:00:00Z'),
				endMs: Date.parse('2026-08-20T02:00:00Z'),
				availabilityBucketMs: 60_000,
				eventTypes: ['person'],
				includeEvents: true,
				includeAttachments: false,
				includeAvailability: false,
				onPage: (page) => {
					expect(completed).toBe(false);
					pages.push(page.ranges.length);
				}
			})
			.finally(() => (completed = true));

		const control = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		);
		const query = control?.storedTimelineQueries[0];
		expect(query?.availabilityBucket).toEqual(durationFromMs(60_000));
		expect(query?.events?.eventTypes).toEqual(['person']);
		expect(query?.events?.includeAttachments).toBe(false);
		expect(query?.omitAvailability).toBe(true);
		expect(pages).toEqual([1]);
		expect(result.ranges).toHaveLength(1);
	});

	it('queries cross-UTC-midnight recording ranges without clamping to UTC midnight and coalesces 15-minute availability buckets', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-cross-utc-midnight',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		// Prime the connection with an initial availability range query.
		const availabilityRanges = await client.getRecordingAvailabilityRanges('front-door');
		const control = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		);
		const reliable = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'reliable-data'
		);
		if (!control || !reliable) {
			throw new Error('Expected fake control and reliable channels');
		}
		const availabilityQuery = control.storedTimelineQueries[0]!;
		expect(availabilityQuery.availabilityBucket).toEqual(durationFromMs(900_000));
		expect(availabilityRanges).toEqual([
			{
				startMs: Date.parse('2026-08-20T01:00:00Z'),
				endMs: Date.parse('2026-08-20T01:01:00Z')
			}
		]);

		// Intercept the next queryTimeline so it emits a range AFTER UTC midnight (2026-08-21T02:00..02:30Z)
		// inside a Pacific civil day window (2026-08-20T07:00Z..2026-08-21T07:00Z).
		const origSend = control.send.bind(control);
		control.send = (data: ArrayBuffer) => {
			const env = fromBinary(ControlEnvelopeSchema, new Uint8Array(data));
			if (
				env.message.case === 'request' &&
				env.message.value.command.case === 'storedMediaCommand' &&
				env.message.value.command.value.action.case === 'queryTimeline'
			) {
				const query = env.message.value.command.value.action.value;
				control.storedTimelineQueries.push(query);
				const delivery = create(StoredMediaQueryDeliverySchema, {
					queryId: query.queryId,
					channel: DataChannelKind.RELIABLE_DATA
				});
				const response = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: env.message.value.requestId,
							result: {
								case: 'ok',
								value: create(OkSchema, {
									result: { case: 'storedMediaQueryDelivery', value: delivery }
								})
							}
						})
					}
				});
				const page = create(MessageSchema, {
					message: {
						case: 'storedMediaQuery',
						value: create(StoredMediaQueryMessageSchema, {
							message: {
								case: 'page',
								value: create(StoredMediaQueryPageSchema, {
									queryId: query.queryId,
									sequence: 0n,
									availability: [
										create(StoredMediaRangeSchema, {
											sourceId: 'front-door',
											streamId: 'main',
											startTime: timestampFromDate(new Date('2026-08-21T02:00:00Z')),
											endTime: timestampFromDate(new Date('2026-08-21T02:30:00Z'))
										})
									],
									events: []
								})
							}
						})
					}
				});
				const end = create(MessageSchema, {
					message: {
						case: 'storedMediaQuery',
						value: create(StoredMediaQueryMessageSchema, {
							message: {
								case: 'end',
								value: create(StoredMediaQueryEndSchema, {
									queryId: query.queryId,
									pageCount: 1n,
									attachmentCount: 0n
								})
							}
						})
					}
				});
				queueMicrotask(() => {
					control.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, response).buffer
					} as MessageEvent);
					reliable.onmessage?.({ data: toBinary(MessageSchema, page).buffer } as MessageEvent);
					reliable.onmessage?.({ data: toBinary(MessageSchema, end).buffer } as MessageEvent);
				});
				return;
			}
			origSend(data);
		};

		const pacificStartMs = Date.parse('2026-08-20T07:00:00Z');
		const pacificEndMs = Date.parse('2026-08-21T07:00:00Z');
		const crossDay = await client.getRecordingsInRange(
			['front-door'],
			'2026-08-20',
			pacificStartMs,
			pacificEndMs
		);
		const crossDayQuery = control.storedTimelineQueries[1]!;
		expect(timestampDate(crossDayQuery.startTime!).getTime()).toBe(pacificStartMs);
		expect(timestampDate(crossDayQuery.endTime!).getTime()).toBe(pacificEndMs);
		expect(crossDay[0]?.segments).toHaveLength(1);
		expect(crossDay[0]?.segments[0]?.start_time_ms).toBe(Date.parse('2026-08-21T02:00:00Z'));
		expect(crossDay[0]?.segments[0]?.end_time_ms).toBe(Date.parse('2026-08-21T02:30:00Z'));
		await client.close();
	});

	it('loads legacy event metadata without full-day attachments', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-event-metadata-only',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();

		await client.getRecordingEvents('front-door', '2026-08-20');

		const query = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		)?.storedTimelineQueries[0];
		expect(query?.events?.includeAttachments).toBe(false);
	});

	it('decodes durable operational event evidence from stored timeline pages', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-operational-event',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();

		const result = await client.queryStoredTimeline({
			sourceIds: ['front-door'],
			startMs: Date.parse('2026-08-20T00:00:00Z'),
			endMs: Date.parse('2026-08-21T00:00:00Z'),
			eventTypes: ['recording_interrupted'],
			includeEvents: true,
			includeAttachments: false,
			includeAvailability: false
		});

		expect(result.events).toHaveLength(1);
		expect(result.events[0]).toMatchObject({
			id: 'operational-1',
			revision: 3,
			source_id: 'front-door',
			source: 'keeppeek',
			kind: 'recording_interrupted',
			start_time_ms: Date.parse('2026-08-20T01:00:00Z'),
			end_time_ms: Date.parse('2026-08-20T01:02:00Z'),
			text: 'Requested recording writes are not progressing',
			operational: {
				kind: 'recording_interrupted',
				severity: 'critical',
				cause: 'recording_not_progressing',
				affected_streams: ['main'],
				recording_interrupted: true,
				evidence_source: 'recording_writer',
				stream_id: 'main',
				duration_ms: 120_000,
				recovered: true
			}
		});
	});

	it('searches indexed event previews and fetches a decoder-ready keyframe', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-event-preview',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();

		const page = await client.searchEventPreviews({
			sourceId: 'front-door',
			streamId: 'main',
			eventType: 'person',
			startMs: Date.parse('2026-08-20T00:59:00Z'),
			endMs: Date.parse('2026-08-20T01:01:00Z')
		});
		const query = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		)?.eventSearchQueries[0];
		expect(query?.search.case).toBe('text');
		if (query?.search.case !== 'text') throw new Error('expected text event search');
		expect(query.search.value.field).toBe(EventSearchField.EVENT_TYPE);
		expect(page.hits[0]).toMatchObject({ eventId: 'event-42', eventType: 'person' });

		const media = await client.fetchEventPreviewKeyframe(page.hits[0]!.keyframes[0]!);
		expect(media).toMatchObject({
			codec: 'avc1.42C01F',
			width: 640,
			height: 360,
			nalLengthSize: 4
		});
		expect([...media.payload]).toEqual([1, 2, 3]);
	});

	it('allows the latest event query to recover while cancelled searches drain', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'search-capacity',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		const options = {
			sourceIds: ['front-door'],
			streamId: 'main' as const,
			startMs: 1,
			endMs: 5000
		};
		const capacity = 'event search task limit is reached';
		channel.eventSearchRefusals.push(capacity, capacity.toUpperCase() + '.');
		const page = await client.searchEventMetadata(options);
		expect(page.hits.map((hit) => hit.eventId)).toContain('event-42');
		expect(channel.eventSearchQueries).toHaveLength(3);
		expect(new Set(channel.eventSearchQueries.map((query) => query.queryId)).size).toBe(1);
		channel.eventSearchRefusals.push('permission denied');
		await expect(client.searchEventMetadata(options)).rejects.toThrow('permission denied');
		expect(channel.eventSearchQueries).toHaveLength(4);

		channel.eventSearchRefusals.push(capacity);
		const controller = new AbortController();
		const pending = client.searchEventMetadata({ ...options, signal: controller.signal });
		await vi.waitFor(() => expect(channel.eventSearchQueries).toHaveLength(5), { interval: 1 });
		const replaced = new Error('A newer search replaced this query');
		controller.abort(replaced);
		await expect(pending).rejects.toBe(replaced);
		expect(channel.eventSearchQueries).toHaveLength(5);
		channel.eventSearchRefusals.push(...Array<string>(6).fill(capacity));
		await expect(client.searchEventMetadata(options)).rejects.toMatchObject({
			name: 'EventSearchCapacityError',
			message: capacity
		});
		expect(channel.eventSearchQueries).toHaveLength(11);
		await client.close();
	});

	it('preserves the supplied abort reason for an outstanding playback control response', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		vi.stubGlobal('MediaSource', class extends EventTarget {});
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:stored-abort');
		api.createSession.mockResolvedValue({
			session_id: 'playback-abort-reason',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		let sent!: () => void;
		const transmitted = new Promise<void>((resolve) => {
			sent = resolve;
		});
		vi.spyOn(channel, 'send').mockImplementationOnce(() => sent());
		const controller = new AbortController();
		const reason = new Error('The active playback selection was replaced.');
		try {
			const opened = client.openStoredMedia({
				sourceId: 'front-door',
				streamId: 'main',
				timestampMs: 1,
				endTimeMs: 5000,
				playing: false,
				playbackRate: 1,
				signal: controller.signal
			});
			const rejected = expect(opened).rejects.toBe(reason);
			await transmitted;
			controller.abort(reason);
			await rejected;
		} finally {
			await client.close();
		}
	});

	it('cancels a search between connection readiness and control send without allocating a response', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'search-cancel-before-send',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		vi.useFakeTimers();
		try {
			const timers = vi.getTimerCount();
			const controller = new AbortController();
			const query = client.searchEventMetadata({
				sourceIds: ['front-door'],
				streamId: 'main',
				startMs: 1,
				endMs: 5000,
				signal: controller.signal
			});
			queueMicrotask(() => controller.abort());
			await expect(query).rejects.toMatchObject({ name: 'AbortError' });
			expect(channel.eventSearchQueries).toHaveLength(0);
			expect(channel.eventSearchCancelled).toHaveLength(0);
			expect(vi.getTimerCount()).toBe(timers);
		} finally {
			await client.close();
			vi.useRealTimers();
		}
	});

	it('releases the control response timer when sending a search fails', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'search-send-failure',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		vi.spyOn(channel, 'send').mockImplementationOnce(() => {
			throw new Error('Transport closed during send');
		});
		vi.useFakeTimers();
		try {
			const timers = vi.getTimerCount();
			await expect(
				client.searchEventMetadata({
					sourceIds: ['front-door'],
					streamId: 'main',
					startMs: 1,
					endMs: 5000
				})
			).rejects.toThrow('Transport closed during send');
			expect(vi.getTimerCount()).toBe(timers);
		} finally {
			await client.close();
			vi.useRealTimers();
		}
	});

	it('stops retrying a slow event query at its delivery deadline', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'search-deadline',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		vi.useFakeTimers();
		try {
			channel.eventSearchRefusalDelay = 9_980;
			channel.eventSearchRefusals.push('event search task limit is reached');
			const query = client.searchEventMetadata({
				sourceIds: ['front-door'],
				streamId: 'main',
				startMs: 1,
				endMs: 5000
			});
			const failure = expect(query).rejects.toThrow('Event search timed out.');
			await vi.advanceTimersByTimeAsync(10_100);
			await failure;
			expect(channel.eventSearchQueries).toHaveLength(1);
			expect(channel.eventSearchCancelled).toEqual([channel.eventSearchQueries[0]!.queryId]);
		} finally {
			await client.close();
			vi.useRealTimers();
		}
	});

	it('encodes metadata filters and decodes a rich bounded event page', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-event-metadata',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();

		const page = await client.searchEventMetadata({
			sourceIds: ['front-door'],
			streamId: 'main',
			startMs: Date.parse('2026-08-20T00:00:00Z'),
			endMs: Date.parse('2026-08-21T00:00:00Z'),
			eventTypes: ['person'],
			origins: ['keeppeek'],
			zones: ['Porch'],
			minimumConfidence: 0.8,
			image: 'with',
			text: 'Alice',
			pageSize: 18
		});
		const query = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		)?.eventSearchQueries[0];
		expect(query?.search.case).toBe('metadata');
		if (query?.search.case !== 'metadata') throw new Error('expected metadata event search');
		expect(query.search.value).toMatchObject({
			sourceIds: ['front-door'],
			eventTypes: ['person'],
			origins: [EventOrigin.KEEPPEEK],
			zones: ['Porch'],
			minimumConfidence: 0.8,
			image: EventImageFilter.WITH_IMAGE,
			text: 'Alice'
		});
		expect(query.pageSize).toBe(18);
		expect(page.nextPageToken).toBe('next-page-token');
		expect(page.hits[0]).toMatchObject({
			eventId: 'event-42',
			revision: 4,
			sourceId: 'front-door',
			origin: 'keeppeek',
			confidence: 0.93,
			zone: 'Porch',
			text: 'Alice at the front door',
			hasImageAttachment: true,
			canonicalAttachment: {
				id: 'snapshot-hero',
				type: 'snapshot',
				content_type: 'image/jpeg',
				ordinal: 2
			},
			imageAvailability: 'available',
			iconKey: 'person',
			rejectedIconKey: '<svg?onload=alert(1)>',
			bboxAttachmentId: 'snapshot-hero'
		});
		expect(page.hits[0]?.bbox).toHaveLength(4);
		for (const [index, value] of [0.1, 0.2, 0.3, 0.4].entries()) {
			expect(page.hits[0]?.bbox?.[index]).toBeCloseTo(value);
		}

		const attachment = await client.fetchCanonicalEventAttachment({
			id: page.hits[0]!.eventId,
			source_id: page.hits[0]!.sourceId,
			revision: page.hits[0]!.revision,
			canonical_attachment_id: page.hits[0]!.canonicalAttachment!.id
		});
		expect(attachment.type).toBe('image/jpeg');
		expect([...new Uint8Array(await attachment.arrayBuffer())]).toEqual([1, 2, 3]);
	});

	it('refills at half-buffer and ends only after the terminal generation is appended', async () => {
		class FakeSourceBuffer extends EventTarget {
			updating = false;
			mode: AppendMode = 'segments';
			appendCount = 0;
			changeTypes: string[] = [];
			operations: string[] = [];

			appendBuffer(): void {
				this.appendCount += 1;
				this.operations.push('append');
				this.dispatchEvent(new Event('updateend'));
			}

			changeType(contentType: string): void {
				this.changeTypes.push(contentType);
				this.operations.push('change-type');
			}
		}

		class FakeMediaSource extends EventTarget {
			static latest: FakeMediaSource | null = null;
			static instances: FakeMediaSource[] = [];
			static isTypeSupported(): boolean {
				return true;
			}

			readyState: ReadyState = 'open';
			duration = Number.NaN;
			readonly sourceBuffer = new FakeSourceBuffer();
			endCount = 0;

			constructor() {
				super();
				FakeMediaSource.latest = this;
				FakeMediaSource.instances.push(this);
			}

			addSourceBuffer(): SourceBuffer {
				return this.sourceBuffer as unknown as SourceBuffer;
			}

			endOfStream(): void {
				this.endCount += 1;
				this.readyState = 'ended';
			}
		}

		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:stored-test');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = (
			generation: bigint,
			status: StoredMediaStatus,
			contentType = 'video/mp4; codecs="avc1.42E01E"'
		) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'review-test',
				status,
				generation,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(anchorMs + 2_000)),
				mode: 1,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: 1,
					contentType,
					maxBufferDuration: durationFromMs(5_000)
				})
			});
		const mixedContentType = 'video/mp4; codecs="avc1.42E01E, hev1.1.6.L150.00"';
		const refill = vi.fn(async () => state(1n, StoredMediaStatus.ENDED, mixedContentType));
		const playback = new StoredMediaPlayback(
			'review-test',
			'front-door',
			'main',
			vi.fn(async () => state(2n, StoredMediaStatus.ACTIVE)),
			refill,
			vi.fn(async () => state(1n, StoredMediaStatus.ACTIVE)),
			vi.fn(async () => {})
		);
		const archiveChanges: boolean[] = [];
		const stopArchive = playback.onArchive((archive) => archiveChanges.push(archive));
		playback.configure({ ...state(1n, StoredMediaStatus.ACTIVE), archive: true });
		playback.configure({ ...state(0n, StoredMediaStatus.ACTIVE), archive: false });
		expect(archiveChanges).toEqual([false, true]);
		stopArchive();
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'review-test',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([1])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'review-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(1_000),
				chunkCount: 2,
				payload: new Uint8Array([2])
			})
		);

		playback.observe(0.6);
		expect(refill).not.toHaveBeenCalled();
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'review-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(1_000),
				chunkIndex: 1,
				chunkCount: 2,
				payload: new Uint8Array([5])
			})
		);
		await vi.waitFor(() => expect(refill).toHaveBeenCalledWith(anchorMs));
		playback.observe(0.6);
		expect(refill).toHaveBeenCalledTimes(1);
		expect(FakeMediaSource.latest?.endCount).toBe(0);

		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'review-test',
				generation: 1n,
				initializationId: 1n,
				contentType: mixedContentType,
				chunkCount: 1,
				payload: new Uint8Array([3])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'review-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs + 1_000)),
				duration: durationFromMs(1_000),
				chunkCount: 1,
				payload: new Uint8Array([4])
			})
		);

		await vi.waitFor(() => expect(FakeMediaSource.latest?.endCount).toBe(1));
		expect(FakeMediaSource.instances).toHaveLength(1);
		expect(FakeMediaSource.latest?.sourceBuffer.appendCount).toBe(4);
		expect(FakeMediaSource.latest?.sourceBuffer.changeTypes).toEqual([mixedContentType]);
		expect(FakeMediaSource.latest?.sourceBuffer.operations).toEqual([
			'append',
			'append',
			'change-type',
			'append',
			'append'
		]);
	});

	it('fails closed when the browser cannot apply a stored codec transition', () => {
		const scenarios = [
			{
				behavior: 'unsupported',
				expected: 'Browser does not support video/mp4; codecs="avc1.42E01E, hev1.1.6.L150.00".'
			},
			{
				behavior: 'missing',
				expected: 'Browser cannot switch stored media codecs.'
			},
			{ behavior: 'throws', expected: 'injected changeType failure' }
		] as const;
		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const initialContentType = 'video/mp4; codecs="avc1.42E01E"';
		const mixedContentType = 'video/mp4; codecs="avc1.42E01E, hev1.1.6.L150.00"';

		for (const scenario of scenarios) {
			class FakeSourceBuffer extends EventTarget {
				updating = false;
				mode: AppendMode = 'segments';
				changeType: ((contentType: string) => void) | undefined =
					scenario.behavior === 'missing'
						? undefined
						: () => {
								if (scenario.behavior === 'throws') {
									throw new Error('injected changeType failure');
								}
							};

				appendBuffer(): void {
					this.dispatchEvent(new Event('updateend'));
				}
			}

			class FakeMediaSource extends EventTarget {
				static isTypeSupported(contentType: string): boolean {
					return scenario.behavior !== 'unsupported' || contentType === initialContentType;
				}

				readyState: ReadyState = 'open';
				duration = Number.NaN;
				readonly sourceBuffer = new FakeSourceBuffer();

				addSourceBuffer(): SourceBuffer {
					return this.sourceBuffer as unknown as SourceBuffer;
				}
			}

			vi.stubGlobal('MediaSource', FakeMediaSource);
			vi.spyOn(URL, 'createObjectURL').mockReturnValue(`blob:transition-${scenario.behavior}`);
			vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
			const state = create(StoredMediaStateSchema, {
				storedMediaId: `transition-${scenario.behavior}`,
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.RELIABLE_DATA,
					contentType: initialContentType,
					maxBufferDuration: durationFromMs(1_000)
				})
			});
			const playback = new StoredMediaPlayback(
				`transition-${scenario.behavior}`,
				'front-door',
				'sub',
				vi.fn(async () => state),
				vi.fn(async () => state),
				vi.fn(async () => state),
				vi.fn(async () => {})
			);
			playback.configure(state);
			playback.receiveInitialization(
				create(StoredMediaInitializationSchema, {
					storedMediaId: `transition-${scenario.behavior}`,
					generation: 1n,
					initializationId: 1n,
					contentType: initialContentType,
					chunkCount: 1,
					payload: new Uint8Array([1])
				})
			);
			playback.receiveInitialization(
				create(StoredMediaInitializationSchema, {
					storedMediaId: `transition-${scenario.behavior}`,
					generation: 1n,
					initializationId: 2n,
					contentType: mixedContentType,
					chunkCount: 1,
					payload: new Uint8Array([2])
				})
			);

			expect(playback.error).toBe(scenario.expected);
			playback.dispose();
			vi.restoreAllMocks();
			vi.unstubAllGlobals();
		}
	});

	it('reports startup failures and retains replaced object URLs until disposal', () => {
		class FakeMediaSource extends EventTarget {
			static isTypeSupported(): boolean {
				return true;
			}

			readyState: ReadyState = 'closed';
			duration = Number.NaN;
		}

		vi.stubGlobal('MediaSource', FakeMediaSource);
		const createObjectUrl = vi
			.spyOn(URL, 'createObjectURL')
			.mockReturnValueOnce('blob:startup-1')
			.mockReturnValueOnce('blob:startup-2');
		const revokeObjectUrl = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);
		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = (generation: bigint) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'startup-test',
				status: StoredMediaStatus.ACTIVE,
				generation,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(anchorMs + 1_000)),
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.RELIABLE_DATA,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(1_000)
				})
			});
		const playback = new StoredMediaPlayback(
			'startup-test',
			'front-door',
			'main',
			vi.fn(async () => state(2n)),
			vi.fn(async () => state(1n)),
			vi.fn(async () => state(1n)),
			vi.fn(async () => {})
		);
		playback.configure(state(1n));
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'startup-test',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([1])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'startup-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(1_000),
				chunkCount: 1,
				payload: new Uint8Array([2])
			})
		);

		const startup = vi.fn();
		playback.onStartup(startup);
		expect(startup.mock.calls.map(([event]) => event.phase)).toEqual([
			'metadata',
			'initialization',
			'first-fragment'
		]);

		const errors = vi.fn();
		playback.onError(errors);
		playback.fail('Browser rejected the recording codec.');
		expect(errors).toHaveBeenCalledWith('Browser rejected the recording codec.');

		playback.configure(state(2n));
		expect(createObjectUrl).toHaveBeenCalledTimes(2);
		expect(revokeObjectUrl).not.toHaveBeenCalled();
		playback.dispose();
		expect(revokeObjectUrl.mock.calls.map(([url]) => url)).toEqual([
			'blob:startup-1',
			'blob:startup-2'
		]);
	});

	it('appends bytes that arrive before the MediaSource opens', () => {
		class FakeSourceBuffer extends EventTarget {
			updating = false;
			mode: AppendMode = 'segments';
			appendCount = 0;

			appendBuffer(): void {
				this.appendCount += 1;
				this.dispatchEvent(new Event('updateend'));
			}
		}

		class FakeMediaSource extends EventTarget {
			static latest: FakeMediaSource | null = null;
			static isTypeSupported(): boolean {
				return true;
			}

			readyState: ReadyState = 'closed';
			duration = Number.NaN;
			readonly sourceBuffer = new FakeSourceBuffer();

			constructor() {
				super();
				FakeMediaSource.latest = this;
			}

			addSourceBuffer(): SourceBuffer {
				return this.sourceBuffer as unknown as SourceBuffer;
			}
		}

		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:sourceopen-test');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = create(StoredMediaStateSchema, {
			storedMediaId: 'sourceopen-test',
			status: StoredMediaStatus.ACTIVE,
			generation: 1n,
			requestedTime: timestampFromDate(new Date(anchorMs)),
			fragmentTime: timestampFromDate(new Date(anchorMs)),
			endTime: timestampFromDate(new Date(anchorMs + 1_000)),
			mode: StoredMediaMode.PLAYBACK,
			playing: true,
			playbackRate: 1,
			delivery: create(StoredMediaDeliverySchema, {
				mediaChannel: DataChannelKind.RELIABLE_DATA,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				maxBufferDuration: durationFromMs(1_000)
			})
		});
		const playback = new StoredMediaPlayback(
			'sourceopen-test',
			'front-door',
			'main',
			vi.fn(async () => state),
			vi.fn(async () => state),
			vi.fn(async () => state),
			vi.fn(async () => {})
		);
		playback.configure(state);
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'sourceopen-test',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([1])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'sourceopen-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(1_000),
				chunkCount: 1,
				payload: new Uint8Array([2])
			})
		);

		expect(FakeMediaSource.latest?.sourceBuffer.appendCount).toBe(0);
		if (!FakeMediaSource.latest) throw new Error('MediaSource was not created');
		FakeMediaSource.latest.readyState = 'open';
		FakeMediaSource.latest.dispatchEvent(new Event('sourceopen'));
		expect(FakeMediaSource.latest.sourceBuffer.appendCount).toBe(2);
		playback.dispose();
	});

	it('refills a paused cursor immediately after playback starts', async () => {
		class FakeSourceBuffer extends EventTarget {
			updating = false;
			mode: AppendMode = 'segments';
			appendBuffer(): void {
				this.dispatchEvent(new Event('updateend'));
			}
		}
		class FakeMediaSource extends EventTarget {
			static isTypeSupported(): boolean {
				return true;
			}
			readyState: ReadyState = 'open';
			duration = Number.NaN;
			readonly sourceBuffer = new FakeSourceBuffer();
			addSourceBuffer(): SourceBuffer {
				return this.sourceBuffer as unknown as SourceBuffer;
			}
		}
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:start-refill-test');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = (playing: boolean) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'start-refill-test',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(anchorMs + 60_000)),
				mode: StoredMediaMode.PLAYBACK,
				playing,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.RELIABLE_DATA,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(5_000)
				})
			});
		const refill = vi.fn(async () => state(true));
		const playback = new StoredMediaPlayback(
			'start-refill-test',
			'front-door',
			'main',
			vi.fn(async () => state(false)),
			refill,
			vi.fn(async () => state(true)),
			vi.fn(async () => {})
		);
		playback.configure(state(false));
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'start-refill-test',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([1])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'start-refill-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(1_000),
				chunkCount: 1,
				payload: new Uint8Array([2])
			})
		);
		expect(refill).not.toHaveBeenCalled();

		playback.setPlaying(true);
		await vi.waitFor(() => expect(refill).toHaveBeenCalledWith(anchorMs));
		playback.dispose();
	});

	it('keeps one cursor seek in flight and dispatches only the latest pending target', async () => {
		class FakeMediaSource extends EventTarget {
			static isTypeSupported(): boolean {
				return true;
			}
			readyState: ReadyState = 'closed';
			duration = Number.NaN;
		}
		vi.useFakeTimers();
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:seek-test');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = (generation: bigint, requestedMs: number) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'review-seek',
				status: StoredMediaStatus.ACTIVE,
				generation,
				requestedTime: timestampFromDate(new Date(requestedMs)),
				fragmentTime: timestampFromDate(new Date(requestedMs)),
				endTime: timestampFromDate(new Date(anchorMs + 86_400_000)),
				mode: 1,
				playing: false,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: 1,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(5_000)
				})
			});
		const resolvers: Array<(value: ReturnType<typeof state>) => void> = [];
		const requested: number[] = [];
		const seek = vi.fn(
			(timestampMs: number) =>
				new Promise<ReturnType<typeof state>>((resolve) => {
					requested.push(timestampMs);
					resolvers.push(resolve);
				})
		);
		const playback = new StoredMediaPlayback(
			'review-seek',
			'front-door',
			'main',
			seek,
			vi.fn(async () => state(1n, anchorMs)),
			vi.fn(async () => state(1n, anchorMs)),
			vi.fn(async () => {})
		);
		playback.configure(state(1n, anchorMs));

		const first = playback.seek(anchorMs + 1_000);
		await vi.advanceTimersByTimeAsync(0);
		const superseded = playback.seek(anchorMs + 2_000);
		const latest = playback.seek(anchorMs + 3_000);
		await superseded;
		expect(requested).toEqual([anchorMs + 1_000]);

		resolvers[0]!(state(2n, anchorMs + 1_000));
		await first;
		await vi.advanceTimersByTimeAsync(49);
		expect(requested).toEqual([anchorMs + 1_000]);
		await vi.advanceTimersByTimeAsync(1);
		expect(requested).toEqual([anchorMs + 1_000, anchorMs + 3_000]);
		resolvers[1]!(state(3n, anchorMs + 3_000));
		await latest;
		expect(playback.id).toBe('review-seek');
		playback.dispose();
	});

	it('assembles stored keyframes and commits one cursor across scrub and playback', async () => {
		class FakeMediaSource extends EventTarget {
			static isTypeSupported(): boolean {
				return true;
			}
			readyState: ReadyState = 'closed';
			duration = Number.NaN;
		}
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:keyframe-test');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const state = (generation: bigint, mode: StoredMediaMode, contentType: string) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'review-keyframe',
				status: StoredMediaStatus.ACTIVE,
				generation,
				requestedTime: timestampFromDate(new Date(anchorMs + 100)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(anchorMs + 60_000)),
				mode,
				playing: mode === StoredMediaMode.PLAYBACK,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.RELIABLE_DATA,
					contentType,
					maxBufferDuration: durationFromMs(5_000)
				})
			});
		const update = vi.fn(
			async (
				playing: boolean | undefined,
				_playbackRate: number | undefined,
				mode: StoredMediaMode | undefined
			) =>
				state(
					2n,
					mode ?? StoredMediaMode.PLAYBACK,
					mode === StoredMediaMode.SCRUB
						? 'video/h264; format=avcc'
						: 'video/mp4; codecs="avc1.42E01E"'
				)
		);
		const playback = new StoredMediaPlayback(
			'review-keyframe',
			'front-door',
			'main',
			vi.fn(async () => state(2n, StoredMediaMode.SCRUB, 'video/h264; format=avcc')),
			vi.fn(async () => state(2n, StoredMediaMode.PLAYBACK, 'video/mp4')),
			update,
			vi.fn(async () => {})
		);
		playback.configure(state(1n, StoredMediaMode.PLAYBACK, 'video/mp4'));
		await playback.enterScrub();
		playback.configure(state(2n, StoredMediaMode.SCRUB, 'video/h264; format=avcc'));

		const configuration = create(MediaDataConfigurationSchema, {
			streamBindingId: 'stored:review-keyframe:video',
			codec: create(CodecDescriptorSchema, { name: 'avc1.42E01E' }),
			format: create(MediaDataFormatSchema, {
				format: {
					case: 'video',
					value: create(VideoDataFormatSchema, {
						width: 640,
						height: 360,
						decoderConfig: Uint8Array.from([4, 5])
					})
				}
			}),
			configurationRevision: 2n
		});
		for (const [fragmentIndex, payload] of [
			[1, Uint8Array.from([3])],
			[0, Uint8Array.from([1, 2])]
		] as const) {
			playback.receiveKeyFrame(
				create(StoredMediaKeyFrameSchema, {
					storedMediaId: 'review-keyframe',
					generation: 2n,
					configuration,
					frame: create(VideoDataFrameSchema, {
						streamBindingId: configuration.streamBindingId,
						frameId: 7n,
						timestamp: timestampFromDate(new Date(anchorMs)),
						fragmentIndex,
						fragmentCount: 2,
						keyFrame: true,
						payload,
						configurationRevision: 2n
					})
				})
			);
		}

		const preview = vi.fn();
		playback.onKeyFrame(preview);
		expect(preview).toHaveBeenCalledOnce();
		expect(preview.mock.calls[0]?.[0]).toMatchObject({
			storedMediaId: 'review-keyframe',
			generation: 2n,
			codec: 'avc1.42E01E',
			width: 640,
			height: 360
		});
		expect([...preview.mock.calls[0]![0].payload]).toEqual([1, 2, 3]);
		playback.receiveKeyFrame(
			create(StoredMediaKeyFrameSchema, {
				storedMediaId: 'review-keyframe',
				generation: 1n,
				configuration: create(MediaDataConfigurationSchema, {
					...configuration,
					configurationRevision: 1n
				}),
				frame: create(VideoDataFrameSchema, {
					streamBindingId: configuration.streamBindingId,
					frameId: 8n,
					timestamp: timestampFromDate(new Date(anchorMs - 1_000)),
					fragmentCount: 1,
					keyFrame: true,
					payload: Uint8Array.from([9]),
					configurationRevision: 1n
				})
			})
		);
		expect(preview).toHaveBeenCalledOnce();

		await playback.commitPlayback(true, 1);
		expect(update.mock.calls.map((call) => [call[0], call[2]])).toEqual([
			[false, StoredMediaMode.SCRUB],
			[true, StoredMediaMode.PLAYBACK]
		]);
		expect(playback.id).toBe('review-keyframe');
		playback.dispose();
	});

	it('retries empty ACTIVE live-tail refills on a bounded schedule and cancels cleanly on dispose', async () => {
		vi.useFakeTimers();
		try {
			class FakeSourceBuffer extends EventTarget {
				updating = false;
				mode: AppendMode = 'segments';

				appendBuffer(): void {
					this.dispatchEvent(new Event('updateend'));
				}
			}

			class FakeMediaSource extends EventTarget {
				static isTypeSupported(): boolean {
					return true;
				}

				readyState: ReadyState = 'open';
				duration = Number.NaN;
				readonly sourceBuffer = new FakeSourceBuffer();

				addSourceBuffer(): SourceBuffer {
					return this.sourceBuffer as unknown as SourceBuffer;
				}

				endOfStream(): void {
					this.readyState = 'ended';
				}
			}

			vi.stubGlobal('MediaSource', FakeMediaSource);
			vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:retry-refill');
			vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

			const anchorMs = Date.UTC(2026, 7, 20, 12);
			const activeState = create(StoredMediaStateSchema, {
				storedMediaId: 'retry-refill',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.RELIABLE_DATA,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(5_000)
				})
			});
			const refill = vi.fn(async () => activeState);
			const playback = new StoredMediaPlayback(
				'retry-refill',
				'front-door',
				'sub',
				vi.fn(async () => activeState),
				refill,
				vi.fn(async () => activeState),
				vi.fn(async () => {})
			);
			playback.configure(activeState);
			playback.receiveInitialization(
				create(StoredMediaInitializationSchema, {
					storedMediaId: 'retry-refill',
					generation: 1n,
					initializationId: 1n,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					chunkCount: 1,
					payload: new Uint8Array([1])
				})
			);
			playback.receiveFragment(
				create(StoredMediaFragmentSchema, {
					storedMediaId: 'retry-refill',
					generation: 1n,
					initializationId: 1n,
					sequence: 1n,
					startTime: timestampFromDate(new Date(anchorMs)),
					duration: durationFromMs(600),
					chunkCount: 1,
					payload: new Uint8Array([2])
				})
			);

			await vi.waitFor(() => expect(refill).toHaveBeenCalledTimes(1));

			// Bounded retry steps: 400, 600, 800, 1000, 1500, 2000 (6 retries => 7 total calls max).
			for (const delay of [400, 600, 800]) {
				await vi.advanceTimersByTimeAsync(delay);
			}
			expect(refill).toHaveBeenCalledTimes(4);

			// Deliver a new fragment: resets retry attempts back to 0 and schedules again when depleted.
			playback.receiveFragment(
				create(StoredMediaFragmentSchema, {
					storedMediaId: 'retry-refill',
					generation: 1n,
					initializationId: 1n,
					sequence: 2n,
					startTime: timestampFromDate(new Date(anchorMs + 600)),
					duration: durationFromMs(600),
					chunkCount: 1,
					payload: new Uint8Array([3])
				})
			);
			await vi.waitFor(() => expect(refill).toHaveBeenCalledTimes(5));

			// Drain all 6 bounded retries and confirm it stops cleanly without unbounded polling.
			for (const delay of [400, 600, 800, 1_000, 1_500, 2_000, 5_000]) {
				await vi.advanceTimersByTimeAsync(delay);
			}
			expect(refill).toHaveBeenCalledTimes(11);

			playback.dispose();
			await vi.advanceTimersByTimeAsync(10_000);
			expect(refill).toHaveBeenCalledTimes(11);
		} finally {
			vi.useRealTimers();
		}
	});

	it('reorders out-of-order initializations and fragments received on unordered stored-media SCTP', () => {
		const appended: Uint8Array[] = [];
		const updateEndListeners: Array<() => void> = [];
		const fakeBuffer = {
			updating: false,
			appendBuffer(data: BufferSource) {
				const bytes =
					data instanceof ArrayBuffer
						? new Uint8Array(data)
						: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
				appended.push(new Uint8Array(bytes));
				for (const listener of updateEndListeners) listener();
			},
			addEventListener(event: string, listener: () => void) {
				if (event === 'updateend') updateEndListeners.push(listener);
			},
			removeEventListener: vi.fn()
		};
		class FakeMediaSource {
			static isTypeSupported = () => true;
			readyState = 'open';
			duration = 0;
			addEventListener(_event: string, listener: () => void) {
				listener();
			}
			addSourceBuffer() {
				return fakeBuffer;
			}
			endOfStream = vi.fn();
		}
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:unordered');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.parse('2026-04-12T10:00:00Z');
		const playback = new StoredMediaPlayback(
			'unordered-test',
			'front-gate',
			'auto',
			vi.fn(),
			vi.fn(),
			vi.fn(),
			vi.fn()
		);
		playback.configure(
			create(StoredMediaStateSchema, {
				storedMediaId: 'unordered-test',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.STORED_MEDIA,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(10_000)
				})
			})
		);

		// Deliver sequence 2 and its chunks before sequence 1 and before initialization 1 arrives.
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-test',
				generation: 1n,
				initializationId: 2n,
				sequence: 2n,
				startTime: timestampFromDate(new Date(anchorMs + 2_000)),
				duration: durationFromMs(2_000),
				chunkIndex: 1,
				chunkCount: 2,
				payload: new Uint8Array([22])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-test',
				generation: 1n,
				initializationId: 2n,
				sequence: 2n,
				startTime: timestampFromDate(new Date(anchorMs + 2_000)),
				duration: durationFromMs(2_000),
				chunkIndex: 0,
				chunkCount: 2,
				payload: new Uint8Array([21])
			})
		);
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'unordered-test',
				generation: 1n,
				initializationId: 2n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([20])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-test',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(2_000),
				chunkCount: 1,
				payload: new Uint8Array([11])
			})
		);
		expect(appended).toEqual([]);

		// Initialization 1 completes last and unlocks strict [init1, frag1, init2, frag2] emission.
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'unordered-test',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([10])
			})
		);
		expect(appended.map((chunk) => Array.from(chunk))).toEqual([[10], [11], [20], [21, 22]]);
		playback.dispose();
	});

	it('preserves early init/fragments during SCRUB -> PLAYBACK promotion and multi-chunk fragments straddling configure()', () => {
		const appended: Uint8Array[] = [];
		const updateEndListeners: Array<() => void> = [];
		const fakeBuffer = {
			updating: false,
			appendBuffer(data: BufferSource) {
				const bytes =
					data instanceof ArrayBuffer
						? new Uint8Array(data)
						: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
				appended.push(new Uint8Array(bytes));
				for (const listener of updateEndListeners) listener();
			},
			addEventListener(event: string, listener: () => void) {
				if (event === 'updateend') updateEndListeners.push(listener);
			},
			removeEventListener: vi.fn()
		};
		class FakeMediaSource {
			static isTypeSupported = () => true;
			readyState = 'open';
			duration = 0;
			addEventListener(_event: string, listener: () => void) {
				listener();
			}
			addSourceBuffer() {
				return fakeBuffer;
			}
			endOfStream = vi.fn();
		}
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:scrub-promo');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.parse('2026-04-12T10:00:00Z');
		const playback = new StoredMediaPlayback(
			'scrub-promo',
			'front-gate',
			'auto',
			vi.fn(),
			vi.fn(),
			vi.fn(),
			vi.fn()
		);

		// Open in SCRUB on stream 4 (STORED_MEDIA_SCRUB).
		playback.configure(
			create(StoredMediaStateSchema, {
				storedMediaId: 'scrub-promo',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				mode: StoredMediaMode.SCRUB,
				playing: false,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.STORED_MEDIA_SCRUB,
					contentType: 'video/mp4',
					maxBufferDuration: durationFromMs(10_000)
				})
			})
		);

		// Early init 1 and chunk 0 of fragment 1 arrive on stream 3 before PLAYBACK configure() arrives on stream 0.
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'scrub-promo',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([10])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'scrub-promo',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(2_000),
				chunkIndex: 0,
				chunkCount: 2,
				payload: new Uint8Array([11])
			})
		);

		// Now PLAYBACK configure() arrives with the full codec contentType and promotes to STORED_MEDIA.
		playback.configure(
			create(StoredMediaStateSchema, {
				storedMediaId: 'scrub-promo',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				mode: StoredMediaMode.PLAYBACK,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: DataChannelKind.STORED_MEDIA,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(10_000)
				})
			})
		);

		// Chunk 1 of fragment 1 arrives AFTER configure() updated #contentType — must not fail consistency.
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'scrub-promo',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(2_000),
				chunkIndex: 1,
				chunkCount: 2,
				payload: new Uint8Array([12])
			})
		);

		expect(playback.error).toBeNull();
		expect(appended.map((chunk) => Array.from(chunk))).toEqual([[10], [11, 12]]);
		playback.dispose();
	});

	it('prunes consumed initializations so unordered STORED_MEDIA calls endOfStream and resumes after PLAYBACK -> SCRUB -> PLAYBACK', () => {
		const appended: Uint8Array[] = [];
		let endOfStreamCalls = 0;
		class FakeSourceBuffer extends EventTarget {
			updating = false;
			mode: AppendMode = 'segments';
			buffered = {
				length: 0,
				start: () => 0,
				end: () => 0
			} as unknown as TimeRanges;
			appendBuffer(data: BufferSource): void {
				const bytes =
					data instanceof ArrayBuffer
						? new Uint8Array(data)
						: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
				appended.push(bytes.slice());
				this.dispatchEvent(new Event('updateend'));
			}
		}
		class FakeMediaSource extends EventTarget {
			static isTypeSupported(): boolean {
				return true;
			}
			readyState: ReadyState = 'open';
			duration = Number.NaN;
			addSourceBuffer(): SourceBuffer {
				return new FakeSourceBuffer() as unknown as SourceBuffer;
			}
			endOfStream(): void {
				endOfStreamCalls += 1;
				this.readyState = 'ended';
			}
		}
		vi.stubGlobal('MediaSource', FakeMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:unordered-eos');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const makeState = (
			generation: bigint,
			mode: StoredMediaMode,
			status: StoredMediaStatus,
			channel: DataChannelKind
		) =>
			create(StoredMediaStateSchema, {
				storedMediaId: 'unordered-eos',
				status,
				generation,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(anchorMs + 2_000)),
				mode,
				playing: mode === StoredMediaMode.PLAYBACK,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: channel,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(10_000)
				})
			});
		const playback = new StoredMediaPlayback(
			'unordered-eos',
			'front-door',
			'auto',
			vi.fn(async () =>
				makeState(
					1n,
					StoredMediaMode.PLAYBACK,
					StoredMediaStatus.ACTIVE,
					DataChannelKind.STORED_MEDIA
				)
			),
			vi.fn(async () =>
				makeState(
					1n,
					StoredMediaMode.PLAYBACK,
					StoredMediaStatus.ACTIVE,
					DataChannelKind.STORED_MEDIA
				)
			),
			vi.fn(async () =>
				makeState(
					1n,
					StoredMediaMode.PLAYBACK,
					StoredMediaStatus.ACTIVE,
					DataChannelKind.STORED_MEDIA
				)
			),
			vi.fn(async () => {})
		);
		playback.configure(
			makeState(1n, StoredMediaMode.PLAYBACK, StoredMediaStatus.ENDED, DataChannelKind.STORED_MEDIA)
		);
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'unordered-eos',
				generation: 1n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([1])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-eos',
				generation: 1n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(2_000),
				chunkCount: 1,
				payload: new Uint8Array([2])
			})
		);
		expect(endOfStreamCalls).toBe(1);

		// Enter SCRUB, receive a stale generation-1 fragment while scrubbing, then resume PLAYBACK
		// on rotated generation 2 starting cleanly at sequence 1.
		playback.configure(
			makeState(
				1n,
				StoredMediaMode.SCRUB,
				StoredMediaStatus.ACTIVE,
				DataChannelKind.STORED_MEDIA_SCRUB
			)
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-eos',
				generation: 1n,
				initializationId: 1n,
				sequence: 2n,
				startTime: timestampFromDate(new Date(anchorMs + 2_000)),
				duration: durationFromMs(2_000),
				chunkCount: 1,
				payload: new Uint8Array([99])
			})
		);
		playback.receiveInitialization(
			create(StoredMediaInitializationSchema, {
				storedMediaId: 'unordered-eos',
				generation: 2n,
				initializationId: 1n,
				contentType: 'video/mp4; codecs="avc1.42E01E"',
				chunkCount: 1,
				payload: new Uint8Array([3])
			})
		);
		playback.receiveFragment(
			create(StoredMediaFragmentSchema, {
				storedMediaId: 'unordered-eos',
				generation: 2n,
				initializationId: 1n,
				sequence: 1n,
				startTime: timestampFromDate(new Date(anchorMs)),
				duration: durationFromMs(2_000),
				chunkCount: 1,
				payload: new Uint8Array([4])
			})
		);
		playback.configure(
			makeState(2n, StoredMediaMode.PLAYBACK, StoredMediaStatus.ENDED, DataChannelKind.STORED_MEDIA)
		);
		expect(playback.error).toBeNull();
		expect(appended.map((chunk) => Array.from(chunk))).toEqual([[1], [2], [3], [4]]);
		expect(endOfStreamCalls).toBe(2);
		playback.dispose();
	});

	it('fetches inline and DataChannel-chunked camera still snapshots over protobuf control', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValueOnce({
			session_id: 'snapshot-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		const snapshot = await client.getCameraSnapshot('192.0.2.142', 640);
		expect(snapshot).toEqual({
			dataUrl: 'data:image/jpeg;base64,/9j/2Q==',
			width: 640,
			height: 360,
			capturedAtMs: 1_796_400_000_000,
			cached: true
		});
		const controlChannel = FakePeerConnection.latest!.channels.find(
			(c) => c.label === 'control-channel'
		)!;
		expect(controlChannel.snapshotChunkingFlags).toEqual([true]);

		const dataChannel = FakePeerConnection.latest!.channels.find(
			(c) => c.label === 'reliable-data'
		)!;
		const origSend = controlChannel.send.bind(controlChannel);
		const transferId = 'snap-transfer-1';
		const part0 = new Uint8Array([0xff, 0xd8]);
		const part1 = new Uint8Array([0xff, 0xd9]);
		controlChannel.send = (data: ArrayBuffer) => {
			const env = fromBinary(ControlEnvelopeSchema, new Uint8Array(data));
			if (env.message.case === 'request') {
				const requestId = env.message.value.requestId;
				const emitChunk = (chunkIndex: number, payload: Uint8Array) => {
					const msg = create(MessageSchema, {
						message: {
							case: 'cameraSnapshot',
							value: create(CameraSnapshotMessageSchema, {
								message: {
									case: 'chunk',
									value: create(CameraSnapshotChunkSchema, {
										transferId,
										chunkIndex,
										chunkCount: 2,
										payload
									})
								}
							})
						}
					});
					dataChannel.onmessage?.({ data: toBinary(MessageSchema, msg).buffer } as MessageEvent);
				};
				// Emit chunk 0 BEFORE control response (out-of-order across channels), and chunk 1 AFTER.
				queueMicrotask(() => {
					emitChunk(0, part0);
					const resp = create(ControlEnvelopeSchema, {
						message: {
							case: 'response',
							value: create(ResponseSchema, {
								requestId,
								result: {
									case: 'ok',
									value: create(OkSchema, {
										result: {
											case: 'cameraSnapshotResult',
											value: create(CameraSnapshotResultSchema, {
												sourceId: '192.0.2.142',
												contentType: 'image/jpeg',
												payload: new Uint8Array(),
												width: 1280,
												height: 720,
												capturedAtMs: 1_796_400_000_005n,
												cached: false,
												transferId,
												chunkCount: 2,
												totalBytes: 4n
											})
										}
									})
								}
							})
						}
					});
					controlChannel.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, resp).buffer
					} as MessageEvent);
					queueMicrotask(() => emitChunk(1, part1));
				});
				return;
			}
			origSend(data);
		};

		const chunked = await client.getCameraSnapshot('192.0.2.142', 1280);
		expect(chunked).toEqual({
			dataUrl: 'data:image/jpeg;base64,/9j/2Q==',
			width: 1280,
			height: 720,
			capturedAtMs: 1_796_400_000_005,
			cached: false
		});
		await client.close();
	});

	it('sets finite MediaSource duration once sourceopen fires after early configure', () => {
		class DeferredSourceBuffer extends EventTarget {
			updating = false;
			mode: AppendMode = 'segments';
			appendBuffer(): void {}
		}
		class DeferredMediaSource extends EventTarget {
			static latest: DeferredMediaSource | null = null;
			static isTypeSupported(): boolean {
				return true;
			}
			readyState: ReadyState = 'closed';
			duration = Number.NaN;
			readonly sourceBuffer = new DeferredSourceBuffer();
			constructor() {
				super();
				DeferredMediaSource.latest = this;
			}
			addSourceBuffer(): SourceBuffer {
				return this.sourceBuffer as unknown as SourceBuffer;
			}
		}
		vi.stubGlobal('MediaSource', DeferredMediaSource);
		vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:deferred-duration');
		vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => undefined);

		const anchorMs = Date.UTC(2026, 7, 20, 12);
		const endMs = anchorMs + 42_000;
		const playback = new StoredMediaPlayback(
			'deferred-duration',
			'front-door',
			'sub',
			vi.fn(async () => recordedTimingState(1n, anchorMs)),
			vi.fn(async () => recordedTimingState(1n, anchorMs)),
			vi.fn(async () => recordedTimingState(1n, anchorMs)),
			vi.fn(async () => {})
		);
		playback.configure(
			create(StoredMediaStateSchema, {
				storedMediaId: 'deferred-duration',
				status: StoredMediaStatus.ACTIVE,
				generation: 1n,
				requestedTime: timestampFromDate(new Date(anchorMs)),
				fragmentTime: timestampFromDate(new Date(anchorMs)),
				endTime: timestampFromDate(new Date(endMs)),
				mode: 1,
				playing: true,
				playbackRate: 1,
				delivery: create(StoredMediaDeliverySchema, {
					mediaChannel: 1,
					contentType: 'video/mp4; codecs="avc1.42E01E"',
					maxBufferDuration: durationFromMs(5_000)
				})
			})
		);
		const mediaSource = DeferredMediaSource.latest!;
		expect(mediaSource.duration).toBeNaN();
		mediaSource.readyState = 'open';
		mediaSource.dispatchEvent(new Event('sourceopen'));
		expect(mediaSource.duration).toBe(42);
		playback.dispose();
	});

	it('subscribes to live events, dispatches notifications, resubscribes on reconnect, and unsubscribes', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'live-event-sub',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;

		const received: Array<{
			eventId: string;
			sourceId: string;
			eventType: string;
			endTimeMs: number | null;
			hasImageAttachment: boolean;
		}> = [];
		const unsubscribe = client.subscribeEvents({
			sourceIds: ['192.0.2.142'],
			onEvent: (event) => {
				received.push({
					eventId: event.eventId,
					sourceId: event.sourceId,
					eventType: event.eventType,
					endTimeMs: event.endTimeMs,
					hasImageAttachment: event.hasImageAttachment
				});
			}
		});

		await vi.waitFor(() => expect(channel.subscribedEvents).toHaveLength(1));
		const subscriptionId = channel.subscribedEvents[0]!.subscriptionId;
		expect(channel.subscribedEvents[0]).toEqual({
			subscriptionId,
			sourceIds: ['192.0.2.142'],
			eventTypes: []
		});

		const startDate = new Date('2026-12-05T17:10:00Z');
		const endDate = new Date('2026-12-05T17:10:15Z');
		const liveEventEnvelope = create(ControlEnvelopeSchema, {
			message: {
				case: 'notification',
				value: create(NotificationSchema, {
					event: {
						case: 'liveEvent',
						value: create(EventSchema, {
							eventId: 'ftp-clip-1',
							revision: 1n,
							sourceId: '192.0.2.142',
							origin: EventOrigin.CAMERA,
							eventType: 'person',
							startTime: timestampFromDate(startDate),
							endTime: timestampFromDate(endDate),
							canonicalAttachmentId: 'ingest-0',
							subscriptionId
						})
					}
				})
			}
		});
		channel.onmessage?.({
			data: toBinary(ControlEnvelopeSchema, liveEventEnvelope).buffer
		} as MessageEvent);

		expect(received).toEqual([
			{
				eventId: 'ftp-clip-1',
				sourceId: '192.0.2.142',
				eventType: 'person',
				endTimeMs: endDate.getTime(),
				hasImageAttachment: true
			}
		]);

		// Simulate reconnect initialCapabilities push triggering automatic re-subscription.
		FakePeerConnection.latest!.channels[1].close();
		await vi.waitFor(() => {
			const reconnectedChannel = FakePeerConnection.latest!.channels.find(
				(item) => item.label === 'control-channel'
			)!;
			expect(reconnectedChannel).not.toBe(channel);
			expect(reconnectedChannel.subscribedEvents).toHaveLength(1);
		});
		const reconnectedChannel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;

		unsubscribe();
		await vi.waitFor(() =>
			expect(reconnectedChannel.unsubscribedEventIds).toEqual([subscriptionId])
		);
		await client.close();
	});

	it('connects when subscribeEvents is called before connecting without double-subscribing on initialCapabilities', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValueOnce({
			session_id: 'early-event-sub',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		const unsubscribe = client.subscribeEvents({
			sourceIds: ['192.0.2.142'],
			onEvent: () => undefined
		});

		await vi.waitFor(() => {
			const controlChannel = FakePeerConnection.latest?.channels.find(
				(item) => item.label === 'control-channel'
			);
			expect(controlChannel?.subscribedEvents).toHaveLength(1);
		});
		await new Promise<void>((resolve) => queueMicrotask(() => queueMicrotask(resolve)));
		const controlChannel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;
		expect(controlChannel.subscribedEvents).toHaveLength(1);

		unsubscribe();
		await vi.waitFor(() => expect(controlChannel.unsubscribedEventIds).toHaveLength(1));
		await client.close();
	});

	it('clears a stale previous session after 409 so manual reconnect starts fresh', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		FakeDataChannel.localAccess = true;
		api.createSession
			.mockResolvedValueOnce({
				session_id: 'initial-local-session',
				answer: { type: 'answer', sdp: 'v=0' }
			})
			.mockRejectedValueOnce(new api.ApiRequestError(409, 'previous session cannot be resumed'))
			.mockResolvedValueOnce({
				session_id: 'recovered-local-session',
				answer: { type: 'answer', sdp: 'v=0' }
			});
		api.deleteSession.mockResolvedValue(undefined);
		vi.stubGlobal(
			'fetch',
			vi.fn().mockResolvedValue(
				Response.json({
					local: true,
					bearer_enabled: true,
					methods: [],
					identity: null,
					csrf_token: null
				})
			)
		);

		const client = new ControlClient();
		const statuses: string[] = [];
		client.onAccessState(({ status }) => statuses.push(status));
		await client.getServerCapabilities();
		FakePeerConnection.latest!.channels[0].close();

		await vi.waitFor(() => expect(statuses.at(-1)).toBe('error'));
		await client.checkAccess();

		expect(api.createSession).toHaveBeenCalledTimes(3);
		expect(api.createSession).toHaveBeenLastCalledWith(
			expect.objectContaining({ type: 'offer' }),
			null
		);
		expect(statuses.at(-1)).toBe('authenticated');
		await client.close();
	});

	it('reads and updates Reolink doorbell and chime settings', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'doorbell-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();

		const db = await client.getDoorbellSettings('front-door');
		expect(db.visitorVolume).toBe(85);
		const updatedDb = await client.setDoorbellSettings('front-door', {
			talkAndReplyVolume: 65,
			indicatorLedEnabled: false
		});
		expect(updatedDb.talkAndReplyVolume).toBe(65);
		expect(updatedDb.indicatorLedEnabled).toBe(false);

		const chime = await client.getChimeSettings('front-door', 'c1');
		expect(chime.chimeId).toBe('c1');
		const updatedChime = await client.setChimeSettings('front-door', {
			chimeId: 'c1',
			volume: 3,
			silentSecs: 600,
			hardwiredChimeType: HardwiredChimeType.MECHANICAL
		});
		expect(updatedChime.volume).toBe(3);
		expect(updatedChime.hardwiredChimeType).toBe(HardwiredChimeType.MECHANICAL);

		const personToggle = await client.setMotionDetection('front-door', true, 'person');
		expect(personToggle.detections).toEqual([
			{
				detection_type: 'person',
				supported: true,
				controllable: true,
				enabled: true,
				error: null
			}
		]);
		await client.close();
	});

	it('evicts a removed camera from cached capabilities without dropping remaining cameras', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'remove-camera-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();

		const initialCapabilities = await client.getServerCapabilities();
		expect(initialCapabilities.cameras.map((camera) => camera.sourceId)).toEqual([
			'front-door',
			'garage'
		]);
		expect(initialCapabilities.storedMediaSources.map((source) => source.sourceId)).toEqual([
			'garage'
		]);

		await expect(client.removeCamera('192.0.2.10', '')).resolves.toBeUndefined();
		expect(client.peekCachedCameras().map((camera) => camera.id)).toEqual(['garage']);
		await expect(client.getCameras()).resolves.toEqual([
			expect.objectContaining({ id: 'garage', ip: '192.0.2.11' })
		]);
		const updatedCapabilities = await client.getServerCapabilities();
		expect(updatedCapabilities.storedMediaSources.map((source) => source.sourceId)).toEqual([
			'garage'
		]);
		expect(updatedCapabilities.sourceSessions.map((session) => session.sourceId)).not.toContain(
			'front-door'
		);

		await client.close();
	});
});

describe('ControlClient reliable-data rejection safety', () => {
	async function trackUnhandledRejections(run: () => Promise<void>): Promise<unknown[]> {
		const unhandled: unknown[] = [];
		const onUnhandled = (reason: unknown) => {
			unhandled.push(reason);
		};
		process.on('unhandledRejection', onUnhandled);
		try {
			await run();
		} finally {
			process.off('unhandledRejection', onUnhandled);
		}
		return unhandled;
	}

	async function connectedClientWithDroppedSend(
		dropCases: ReadonlySet<string>
	): Promise<{ client: ControlClient; control: FakeDataChannel }> {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'session-unhandled-safety',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		api.deleteSession.mockResolvedValue(undefined);
		const client = new ControlClient();
		await client.getCameras();
		const control = FakePeerConnection.latest?.channels.find(
			(channel) => channel.label === 'control-channel'
		);
		if (!control) throw new Error('expected control-channel');
		const sendOriginal = control.send.bind(control);
		vi.spyOn(control, 'send').mockImplementation((data) => {
			const bytes =
				data instanceof ArrayBuffer
					? new Uint8Array(data)
					: new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
			const envelope = fromBinary(ControlEnvelopeSchema, bytes);
			if (
				envelope.message.case === 'request' &&
				dropCases.has(envelope.message.value.command.case ?? '')
			) {
				return;
			}
			sendOriginal(data);
		});
		return { client, control };
	}

	it.each([
		{
			name: 'queryStoredTimeline',
			dropCase: 'storedMediaCommand',
			invoke: (client: ControlClient, signal?: AbortSignal) =>
				client.queryStoredTimeline({
					sourceIds: ['front-door'],
					startMs: Date.parse('2026-08-20T00:00:00Z'),
					endMs: Date.parse('2026-08-20T02:00:00Z'),
					includeEvents: false,
					includeAttachments: false,
					signal
				})
		},
		{
			name: 'fetchEventPreviewKeyframe',
			dropCase: 'eventSearchCommand',
			invoke: (client: ControlClient, signal?: AbortSignal) =>
				client.fetchEventPreviewKeyframe(
					{
						sourceId: 'front-door',
						streamId: 'main',
						recordingId: 'rec-1',
						fragmentSequence: 1n,
						eventTimeMs: 1_000,
						fragmentStartMs: 1_000,
						byteLength: 1024
					},
					signal
				)
		},
		{
			name: 'fetchTimelapseSampleWindow',
			dropCase: 'storedMediaCommand',
			invoke: (client: ControlClient, signal?: AbortSignal) =>
				client.fetchTimelapseSampleWindow({
					sourceId: 'front-door',
					streamId: 'main',
					sampleToken: new Uint8Array([1, 2, 3]),
					signal
				})
		},
		{
			name: 'downloadExport',
			dropCase: 'exportCommand',
			invoke: (client: ControlClient) => client.downloadExport('export-1')
		}
	])(
		'does not leak unhandled rejections when $name loses the channel before request settlement',
		async ({ dropCase, invoke }) => {
			const unhandled = await trackUnhandledRejections(async () => {
				const { client, control } = await connectedClientWithDroppedSend(new Set([dropCase]));
				const pending = invoke(client);
				const assertion = expect(pending).rejects.toThrow();
				await Promise.resolve();
				await Promise.resolve();
				control.close();
				await assertion;
				await new Promise((resolve) => setTimeout(resolve, 0));
				await client.close();
			});
			expect(unhandled).toEqual([]);
		}
	);

	it.each([
		{
			name: 'queryStoredTimeline',
			dropCase: 'storedMediaCommand',
			invoke: (client: ControlClient) =>
				client.queryStoredTimeline({
					sourceIds: ['front-door'],
					startMs: Date.parse('2026-08-20T00:00:00Z'),
					endMs: Date.parse('2026-08-20T02:00:00Z'),
					includeEvents: false,
					includeAttachments: false
				})
		},
		{
			name: 'fetchEventPreviewKeyframe',
			dropCase: 'eventSearchCommand',
			invoke: (client: ControlClient) =>
				client.fetchEventPreviewKeyframe({
					sourceId: 'front-door',
					streamId: 'main',
					recordingId: 'rec-1',
					fragmentSequence: 1n,
					eventTimeMs: 1_000,
					fragmentStartMs: 1_000,
					byteLength: 1024
				})
		},
		{
			name: 'fetchTimelapseSampleWindow',
			dropCase: 'storedMediaCommand',
			invoke: (client: ControlClient) =>
				client.fetchTimelapseSampleWindow({
					sourceId: 'front-door',
					streamId: 'main',
					sampleToken: new Uint8Array([1, 2, 3])
				})
		},
		{
			name: 'downloadExport',
			dropCase: 'exportCommand',
			invoke: (client: ControlClient) => client.downloadExport('export-timeout')
		}
	])(
		'does not leak unhandled rejections when $name times out before request settlement',
		async ({ dropCase, invoke }) => {
			const unhandled = await trackUnhandledRejections(async () => {
				const { client } = await connectedClientWithDroppedSend(new Set([dropCase]));
				vi.useFakeTimers();
				const pending = invoke(client);
				const assertion = expect(pending).rejects.toThrow();
				await vi.advanceTimersByTimeAsync(125_000);
				await assertion;
				vi.useRealTimers();
				await new Promise((resolve) => setTimeout(resolve, 0));
				await client.close();
			});
			expect(unhandled).toEqual([]);
		}
	);

	it('does not leak unhandled rejections when fetchTimelapseSampleWindow is aborted before channel close', async () => {
		const unhandled = await trackUnhandledRejections(async () => {
			const { client, control } = await connectedClientWithDroppedSend(
				new Set(['storedMediaCommand'])
			);
			const ac = new AbortController();
			const pending = client.fetchTimelapseSampleWindow({
				sourceId: 'front-door',
				streamId: 'main',
				sampleToken: new Uint8Array([1, 2, 3]),
				signal: ac.signal
			});
			const assertion = expect(pending).rejects.toThrow();
			await Promise.resolve();
			await Promise.resolve();
			ac.abort();
			control.close();
			await assertion;
			await new Promise((resolve) => setTimeout(resolve, 0));
			await client.close();
		});
		expect(unhandled).toEqual([]);
	});

	it('rejects oversized or pre-response inconsistent snapshot chunks without hanging and separates 403/409 coverage errors', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValue({
			session_id: 'edge-cases-session',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		await client.getCameraSnapshot('192.0.2.142', 640);
		const controlChannel = FakePeerConnection.latest!.channels.find(
			(c) => c.label === 'control-channel'
		)!;
		const dataChannel = FakePeerConnection.latest!.channels.find(
			(c) => c.label === 'reliable-data'
		)!;
		const emitSnapshotChunk = (
			transferId: string,
			chunkIndex: number,
			chunkCount: number,
			payload: Uint8Array
		) => {
			const msg = create(MessageSchema, {
				message: {
					case: 'cameraSnapshot',
					value: create(CameraSnapshotMessageSchema, {
						message: {
							case: 'chunk',
							value: create(CameraSnapshotChunkSchema, {
								transferId,
								chunkIndex,
								chunkCount,
								payload
							})
						}
					})
				}
			});
			dataChannel.onmessage?.({ data: toBinary(MessageSchema, msg).buffer } as MessageEvent);
		};

		const origSend = controlChannel.send.bind(controlChannel);
		controlChannel.send = (data: ArrayBuffer) => {
			const env = fromBinary(ControlEnvelopeSchema, new Uint8Array(data));
			if (env.message.case !== 'request') {
				origSend(data);
				return;
			}
			const req = env.message.value;
			if (req.command.case === 'cameraControlCommand') {
				const transferId = 'pre-fail-transfer';
				emitSnapshotChunk(transferId, 0, 2, new Uint8Array([0xff, 0xd8]));
				emitSnapshotChunk(transferId, 1, 3, new Uint8Array([0xff, 0xd9]));
				const resp = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: req.requestId,
							result: {
								case: 'ok',
								value: create(OkSchema, {
									result: {
										case: 'cameraSnapshotResult',
										value: create(CameraSnapshotResultSchema, {
											sourceId: '192.0.2.142',
											contentType: 'image/jpeg',
											payload: new Uint8Array(),
											width: 640,
											height: 360,
											capturedAtMs: 1_796_400_000_005n,
											cached: false,
											transferId,
											chunkCount: 2,
											totalBytes: 4n
										})
									}
								})
							}
						})
					}
				});
				queueMicrotask(() =>
					controlChannel.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, resp).buffer
					} as MessageEvent)
				);
				return;
			}
			if (req.command.case === 'recordingCoverageCommand') {
				const isToken =
					req.command.value.action.case === 'get' && req.command.value.action.value.pageToken;
				const resp = create(ControlEnvelopeSchema, {
					message: {
						case: 'response',
						value: create(ResponseSchema, {
							requestId: req.requestId,
							result: {
								case: 'error',
								value: create(ErrorSchema, {
									code: ErrorCode.REJECTED,
									message: isToken
										? 'recording coverage page token expired'
										: 'camera access is not permitted'
								})
							}
						})
					}
				});
				queueMicrotask(() =>
					controlChannel.onmessage?.({
						data: toBinary(ControlEnvelopeSchema, resp).buffer
					} as MessageEvent)
				);
				return;
			}
			origSend(data);
		};

		await expect(client.getCameraSnapshot('192.0.2.142', 640)).rejects.toThrow(/inconsistent/i);
		await expect(client.getRecordingCoverage({})).rejects.toMatchObject({ status: 403 });
		await expect(client.getRecordingCoverage({ pageToken: 'old' })).rejects.toMatchObject({
			status: 409
		});
		await client.close();
	});

	it('dispatches liveStreamMetadata notifications to listeners', async () => {
		vi.stubGlobal('RTCPeerConnection', FakePeerConnection);
		api.createSession.mockResolvedValueOnce({
			session_id: 'live-meta-sub',
			answer: { type: 'answer', sdp: 'v=0' }
		});
		const client = new ControlClient();
		const received: unknown[] = [];
		const unsubscribe = client.onLiveStreamMetadata((update) => received.push(update));
		await client.getServerCapabilities();
		const channel = FakePeerConnection.latest!.channels.find(
			(item) => item.label === 'control-channel'
		)!;

		const envelope = create(ControlEnvelopeSchema, {
			message: {
				case: 'notification',
				value: create(NotificationSchema, {
					event: {
						case: 'liveStreamMetadata',
						value: create(LiveStreamMetadataSchema, {
							sourceId: '192.0.2.142',
							activeHints: ['motion', 'person'],
							audioPresent: true,
							soundActivity: true,
							audioLevelDbov: 31,
							updatedAtMs: 1700000000000n
						})
					}
				})
			}
		});
		channel.onmessage?.({
			data: toBinary(ControlEnvelopeSchema, envelope).buffer
		} as MessageEvent);

		expect(received).toEqual([
			{
				sourceId: '192.0.2.142',
				activeHints: ['motion', 'person'],
				audioPresent: true,
				soundActivity: true,
				audioLevelDbov: 31,
				updatedAtMs: 1700000000000
			}
		]);

		unsubscribe();
		channel.onmessage?.({
			data: toBinary(ControlEnvelopeSchema, envelope).buffer
		} as MessageEvent);
		expect(received).toHaveLength(1);
		await client.close();
	});
});
