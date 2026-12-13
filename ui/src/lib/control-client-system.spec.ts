import { create } from '@bufbuild/protobuf';
import { timestampFromDate } from '@bufbuild/protobuf/wkt';
import { describe, expect, it } from 'vitest';
import { numeric, serverHealth, SystemControlClient } from './control-client-system';
import {
	CameraHealthSnapshotSchema,
	PreRecordingDiagnosticsSchema,
	PreRecordingReason,
	EventRecordingStream,
	EventSchema,
	HealthTotalsSnapshotSchema,
	HealthIssueSnapshotSchema,
	LoadHealthSnapshotSchema,
	MemoryHealthSnapshotSchema,
	ProcessHealthSnapshotSchema,
	RecordingDemandHealthSnapshotSchema,
	ServerHealthSnapshotSchema,
	StorageHealthSnapshotSchema,
	StorageSafetyHealthSnapshotSchema,
	SupervisorStatusSnapshotSchema,
	SupervisorUpdateChannel,
	SupervisorUpdateMode,
	SystemHealthSnapshotSchema,
	WebRtcHealthSnapshotSchema,
	WebRtcSessionQueueHealthSnapshotSchema
} from './proto/webrtc_pb';
import {
	RuntimeConfigurationResultSchema,
	SanitizedRuntimeConfigurationSchema,
	StorageVolumeCommandSchema,
	StorageVolumeResultSchema,
	StorageVolumeRole,
	StorageVolumeState
} from './proto/webrtc_pb';
import {
	ArchiveCommandSchema,
	ArchiveResultSchema,
	ArchiveSettingsSchema
} from './proto/webrtc_pb';
import type { Request } from './proto/webrtc_pb';
import type { RecordingEvent } from './types';

const unusedEventMapper = (): RecordingEvent => {
	throw new Error('Unexpected operational event.');
};

describe('control client system mapping', () => {
	it('preserves archive references and exact byte limits through revisioned settings updates', async () => {
		const archive = create(ArchiveSettingsSchema, {
			targetId: '{secret:TARGET}',
			root: '{secret:ROOT}',
			sourceIds: ['{secret:SOURCE}'],
			maximumPendingBytes: 9_000_000_000_000_000_000n
		});
		const config = create(SanitizedRuntimeConfigurationSchema, {
			storage: { archive },
			recordingEstimate: {}
		});
		let sent: Request['command'] | undefined;
		const client = new SystemControlClient(async (command) => {
			sent = command;
			return {
				case: 'runtimeConfigurationResult',
				value: create(RuntimeConfigurationResultSchema, { config })
			};
		}, unusedEventMapper);
		const mapped = await client.getRuntimeConfiguration();
		expect(mapped.storage.archive).toEqual(archive);
		await client.updateRuntimeConfiguration({
			...mapped,
			expected_configuration_revision: 'revision',
			move_existing_recordings: false
		});
		if (sent?.case !== 'runtimeConfigurationCommand' || sent.value.action.case !== 'update')
			throw new Error('Expected settings update');
		expect(sent.value.action.value.storage?.archive).toEqual(archive);
		expect(sent.value.action.value.expectedConfigurationRevision).toBe('revision');
	});
	it('routes archive operations and rejects an unrelated control response', async () => {
		const command = create(ArchiveCommandSchema, { action: { case: 'probe', value: {} } });
		const response = create(ArchiveResultSchema, {
			result: { case: 'status', value: { probePending: true } }
		});
		const client = new SystemControlClient(async (sent) => {
			expect(sent).toEqual({ case: 'archiveCommand', value: command });
			return { case: 'archiveResult', value: response };
		}, unusedEventMapper);
		expect(await client.archive(command)).toEqual(response);
		const invalid = new SystemControlClient(async () => ({ case: undefined }), unusedEventMapper);
		await expect(invalid.archive(command)).rejects.toThrow('unexpected archive response');
	});
	it('preserves named-volume references and exact byte limits through settings updates', async () => {
		const config = create(SanitizedRuntimeConfigurationSchema, {
			storage: {
				namedVolumes: {
					volumes: [
						{
							id: 'archive',
							root: '{secret:ARCHIVE}',
							roles: [StorageVolumeRole.ARCHIVE],
							state: StorageVolumeState.DISABLED,
							capacityBytes: 9_000_000_000_000_000_000n
						}
					]
				}
			},
			recordingEstimate: {}
		});
		let sent: Request['command'] | undefined;
		const client = new SystemControlClient(async (command) => {
			sent = command;
			return {
				case: 'runtimeConfigurationResult',
				value: create(RuntimeConfigurationResultSchema, { config })
			};
		}, unusedEventMapper);
		const mapped = await client.getRuntimeConfiguration();
		await client.updateRuntimeConfiguration({
			...mapped,
			expected_configuration_revision: 'revision',
			move_existing_recordings: false
		});
		expect(sent?.case).toBe('runtimeConfigurationCommand');
		if (sent?.case !== 'runtimeConfigurationCommand' || sent.value.action.case !== 'update')
			throw new Error('Expected settings update');
		expect(sent.value.action.value.storage?.namedVolumes).toEqual(config.storage?.namedVolumes);
	});

	it('routes volume commands through the control channel and rejects unrelated responses', async () => {
		const command = create(StorageVolumeCommandSchema, { action: { case: 'list', value: {} } });
		const response = create(StorageVolumeResultSchema, {
			result: { case: 'volumes', value: { runtimeAvailable: false } }
		});
		const client = new SystemControlClient(async (sent) => {
			expect(sent).toEqual({ case: 'storageVolumeCommand', value: command });
			return { case: 'storageVolumeResult', value: response };
		}, unusedEventMapper);
		expect(await client.storageVolumes(command)).toEqual(response);
		const invalid = new SystemControlClient(async () => ({ case: undefined }), unusedEventMapper);
		await expect(invalid.storageVolumes(command)).rejects.toThrow(
			'unexpected storage volume response'
		);
	});
	it('normalizes known and future health values without weakening the response contract', () => {
		const health = serverHealth(
			create(ServerHealthSnapshotSchema, {
				healthContractVersion: 1,
				totals: create(HealthTotalsSnapshotSchema),
				system: create(SystemHealthSnapshotSchema, {
					process: create(ProcessHealthSnapshotSchema),
					memory: create(MemoryHealthSnapshotSchema),
					load: create(LoadHealthSnapshotSchema)
				}),
				storage: create(StorageHealthSnapshotSchema, {
					demand: create(RecordingDemandHealthSnapshotSchema),
					safety: create(StorageSafetyHealthSnapshotSchema, {
						pressure: 'warning',
						recordingState: 'degraded',
						blockedByRetention: true,
						retentionHeldFiles: 4n
					})
				}),
				webrtc: create(WebRtcHealthSnapshotSchema),
				cameras: [
					create(CameraHealthSnapshotSchema, {
						id: 'known',
						preRecording: create(PreRecordingDiagnosticsSchema, {
							enabled: true,
							active: false,
							selectedStream: EventRecordingStream.SUB,
							requestedMs: 30_000n,
							availableMs: 4_000n,
							retainedBytes: 1_048_576n,
							reason: PreRecordingReason.GLOBAL_PRESSURE
						}),
						state: 'healthy',
						reason: 'healthy'
					}),
					create(CameraHealthSnapshotSchema, {
						id: 'future',
						state: 'future-state',
						reason: 'future-reason'
					})
				]
			}),
			unusedEventMapper
		);

		expect(health.cameras[0]?.pre_recording).toEqual({
			enabled: true,
			active: false,
			selected_stream: 'sub',
			requested_ms: 30_000,
			available_ms: 4_000,
			retained_bytes: 1_048_576,
			reason: 'global pressure'
		});
		expect(health.cameras.map(({ id, state, reason }) => ({ id, state, reason }))).toEqual([
			{ id: 'known', state: 'healthy', reason: 'healthy' },
			{ id: 'future', state: 'unknown', reason: 'unknown' }
		]);
		expect(health.storage.safety).toMatchObject({
			pressure: 'warning',
			recording_state: 'degraded',
			blocked_by_retention: true,
			retention_held_files: 4
		});
	});

	it('clamps protobuf integers that exceed JavaScript safe precision', () => {
		expect(numeric(BigInt(Number.MAX_SAFE_INTEGER) + 1n)).toBe(Number.MAX_SAFE_INTEGER);
		expect(numeric(42n)).toBe(42);
	});

	it('maps operational health evidence through the canonical event owner', () => {
		const operationalEvent = create(EventSchema, { eventId: 'operational-1' });
		const mappedEvent = { id: 'operational-1' } as RecordingEvent;
		const health = serverHealth(
			create(ServerHealthSnapshotSchema, {
				healthContractVersion: 1,
				totals: create(HealthTotalsSnapshotSchema),
				system: create(SystemHealthSnapshotSchema, {
					process: create(ProcessHealthSnapshotSchema),
					memory: create(MemoryHealthSnapshotSchema),
					load: create(LoadHealthSnapshotSchema)
				}),
				storage: create(StorageHealthSnapshotSchema, {
					demand: create(RecordingDemandHealthSnapshotSchema),
					safety: create(StorageSafetyHealthSnapshotSchema, {
						pressure: 'warning',
						recordingState: 'degraded',
						blockedByRetention: true,
						retentionHeldFiles: 4n
					})
				}),
				webrtc: create(WebRtcHealthSnapshotSchema),
				issues: [
					create(HealthIssueSnapshotSchema, {
						cameraId: 'front-door',
						operationalEventId: 'operational-1',
						timelineStart: timestampFromDate(new Date('2026-08-20T01:00:00Z')),
						timelineEnd: timestampFromDate(new Date('2026-08-20T01:02:00Z'))
					})
				],
				operationalEvents: [operationalEvent]
			}),
			(event) => {
				expect(event).toBe(operationalEvent);
				return mappedEvent;
			}
		);

		expect(health.issues[0]).toMatchObject({
			camera_id: 'front-door',
			operational_event_id: 'operational-1',
			timeline_start_ms: Date.parse('2026-08-20T01:00:00Z'),
			timeline_end_ms: Date.parse('2026-08-20T01:02:00Z')
		});
		expect(health.operational_events).toEqual([mappedEvent]);
	});

	it('preserves exact 64-bit WebRTC session queue keys above MAX_SAFE_INTEGER', () => {
		const firstId = 18_446_744_073_709_551_614n;
		const secondId = 18_446_744_073_709_551_615n;
		const health = serverHealth(
			create(ServerHealthSnapshotSchema, {
				healthContractVersion: 1,
				totals: create(HealthTotalsSnapshotSchema),
				system: create(SystemHealthSnapshotSchema, {
					process: create(ProcessHealthSnapshotSchema),
					memory: create(MemoryHealthSnapshotSchema),
					load: create(LoadHealthSnapshotSchema)
				}),
				storage: create(StorageHealthSnapshotSchema, {
					demand: create(RecordingDemandHealthSnapshotSchema),
					safety: create(StorageSafetyHealthSnapshotSchema, {
						pressure: 'warning',
						recordingState: 'degraded',
						blockedByRetention: true,
						retentionHeldFiles: 4n
					})
				}),
				webrtc: create(WebRtcHealthSnapshotSchema, {
					sessionQueues: [
						create(WebRtcSessionQueueHealthSnapshotSchema, {
							sessionId: firstId,
							trackId: 'camera-0',
							cameraIp: '192.0.2.15',
							stream: 'sub'
						}),
						create(WebRtcSessionQueueHealthSnapshotSchema, {
							sessionId: secondId,
							trackId: 'camera-0',
							cameraIp: '192.0.2.15',
							stream: 'sub'
						})
					]
				})
			}),
			unusedEventMapper
		);

		expect(health.webrtc.session_queues.map((queue) => queue.session_id_key)).toEqual([
			firstId.toString(),
			secondId.toString()
		]);
		expect(new Set(health.webrtc.session_queues.map((queue) => queue.session_id_key)).size).toBe(2);
	});

	it('coalesces concurrent getHealth requests and keeps shared requests alive until all waiters abort', async () => {
		let calls = 0;
		const signals: Array<AbortSignal | undefined> = [];
		let resolveRequest!: (value: {
			case: 'healthResult';
			value: ReturnType<typeof create<typeof ServerHealthSnapshotSchema>>;
		}) => void;
		const client = new SystemControlClient(async (_command, signal) => {
			calls += 1;
			signals.push(signal);
			return await new Promise((resolve) => {
				resolveRequest = resolve;
			});
		}, unusedEventMapper);

		const firstAbort = new AbortController();
		const secondAbort = new AbortController();
		const first = client.getHealth(firstAbort.signal);
		const second = client.getHealth(secondAbort.signal);
		expect(calls).toBe(1);

		const firstReason = new Error('first caller cancelled');
		firstAbort.abort(firstReason);
		await expect(first).rejects.toBe(firstReason);
		expect(signals[0]?.aborted).toBe(false);

		resolveRequest({
			case: 'healthResult',
			value: create(ServerHealthSnapshotSchema, {
				healthContractVersion: 1,
				status: 'healthy',
				totals: create(HealthTotalsSnapshotSchema),
				system: create(SystemHealthSnapshotSchema, {
					load: create(LoadHealthSnapshotSchema),
					memory: create(MemoryHealthSnapshotSchema),
					process: create(ProcessHealthSnapshotSchema)
				}),
				storage: create(StorageHealthSnapshotSchema, {
					demand: create(RecordingDemandHealthSnapshotSchema),
					safety: create(StorageSafetyHealthSnapshotSchema, {
						pressure: 'warning',
						recordingState: 'degraded',
						blockedByRetention: true,
						retentionHeldFiles: 4n
					})
				}),
				webrtc: create(WebRtcHealthSnapshotSchema)
			})
		});
		await expect(second).resolves.toMatchObject({ status: 'healthy' });
	});

	it('maps server timezone, config path, and supervisor update status and runs checkForUpdates', async () => {
		const seenTimeouts: Array<number | undefined> = [];
		const client = new SystemControlClient(async (command, _signal, timeoutMs) => {
			seenTimeouts.push(timeoutMs);
			if (command.case === 'healthCommand') {
				return {
					case: 'healthResult',
					value: create(ServerHealthSnapshotSchema, {
						healthContractVersion: 1,
						status: 'healthy',
						totals: create(HealthTotalsSnapshotSchema),
						system: create(SystemHealthSnapshotSchema, {
							load: create(LoadHealthSnapshotSchema),
							memory: create(MemoryHealthSnapshotSchema),
							process: create(ProcessHealthSnapshotSchema),
							timezoneName: 'Europe/Stockholm',
							timezoneOffsetSeconds: 3600,
							configFilePath: '/etc/keeppeek/config.toml',
							supervisor: create(SupervisorStatusSnapshotSchema, {
								supervised: true,
								activeChannel: SupervisorUpdateChannel.MAIN,
								configuredChannel: SupervisorUpdateChannel.MAIN,
								updateMode: SupervisorUpdateMode.NOTIFY,
								updateCheckSupported: true,
								runningVersion: '0.1.0',
								lastCheckedUnixMs: 1_750_000_000_000n
							})
						}),
						storage: create(StorageHealthSnapshotSchema, {
							demand: create(RecordingDemandHealthSnapshotSchema)
						}),
						webrtc: create(WebRtcHealthSnapshotSchema)
					})
				};
			}
			if (command.case === 'serverCommand' && command.value.action.case === 'checkForUpdates') {
				return {
					case: 'checkForUpdatesResult',
					value: {
						$typeName: 'keeppeek.webrtc.v1.CheckForUpdatesResult',
						channel: SupervisorUpdateChannel.RELEASE,
						currentVersion: '0.1.0',
						notModified: false,
						compatibleTag: '0.1.2',
						compatibleVersion: '0.1.2',
						signedManifestAvailable: true,
						standaloneBinaryAvailable: true,
						newerMajorVersion: '1.0.0',
						requiresFreshInstall: true,
						checkedAtUnixMs: 1_750_000_050_000n,
						updateAvailable: true,
						supervisor: create(SupervisorStatusSnapshotSchema, {
							supervised: true,
							activeChannel: SupervisorUpdateChannel.RELEASE,
							configuredChannel: SupervisorUpdateChannel.RELEASE,
							updateMode: SupervisorUpdateMode.NOTIFY,
							updateCheckSupported: true,
							runningVersion: '0.1.0',
							lastCheckedUnixMs: 1_750_000_050_000n
						})
					}
				};
			}
			throw new Error(`unexpected command ${command.case}`);
		}, unusedEventMapper);

		const health = await client.getHealth();
		expect(health.system.timezone_name).toBe('Europe/Stockholm');
		expect(health.system.timezone_offset_seconds).toBe(3600);
		expect(health.system.config_file_path).toBe('/etc/keeppeek/config.toml');
		expect(health.system.supervisor).toMatchObject({
			supervised: true,
			active_channel: 'main',
			update_check_supported: true,
			last_checked_unix_ms: 1_750_000_000_000
		});

		const check = await client.checkForUpdates('release');
		expect(check).toMatchObject({
			channel: 'release',
			current_version: '0.1.0',
			compatible_version: '0.1.2',
			newer_major_version: '1.0.0',
			requires_fresh_install: true,
			update_available: true,
			checked_at_unix_ms: 1_750_000_050_000
		});
		expect(check.supervisor?.last_checked_unix_ms).toBe(1_750_000_050_000);
		expect(seenTimeouts.at(-1)).toBe(35_000);
	});

	it('keeps restart and access key server commands on the default control timeout', async () => {
		const seenTimeouts: Array<number | undefined> = [];
		const client = new SystemControlClient(async (command, _signal, timeoutMs) => {
			seenTimeouts.push(timeoutMs);
			if (command.case === 'serverCommand' && command.value.action.case === 'restart') {
				return {
					case: 'restartResult',
					value: { $typeName: 'keeppeek.webrtc.v1.RestartResult', restarting: true }
				};
			}
			if (command.case === 'serverCommand' && command.value.action.case === 'getAccessKey') {
				return {
					case: 'accessKeyResult',
					value: {
						$typeName: 'keeppeek.webrtc.v1.AccessKeyResult',
						accessKey: 'key-1',
						rotated: false
					}
				};
			}
			if (command.case === 'serverCommand' && command.value.action.case === 'rotateAccessKey') {
				return {
					case: 'accessKeyResult',
					value: {
						$typeName: 'keeppeek.webrtc.v1.AccessKeyResult',
						accessKey: 'key-2',
						rotated: true
					}
				};
			}
			throw new Error(`unexpected command ${command.case}`);
		}, unusedEventMapper);

		await client.restartServer();
		await expect(client.revealAccessKey()).resolves.toBe('key-1');
		await expect(client.rotateAccessKey()).resolves.toBe('key-2');
		expect(seenTimeouts).toEqual([undefined, undefined, undefined]);
	});
});
