import { create } from '@bufbuild/protobuf';
import {
	GetMqttSettingsSchema,
	MqttIntegrationCommandSchema,
	MqttSettingsInputSchema,
	TestMqttSettingsSchema,
	UpdateMqttSettingsSchema,
	type MqttIntegrationResult,
	type MqttSettingsSnapshot,
	type MqttTestResult as ProtoMqttTestResult,
	type Ok,
	type Request
} from './proto/webrtc_pb';
import type {
	MqttConnectionState,
	MqttIntegration,
	MqttSettingsUpdate,
	MqttTestResult
} from './integrations';

const validConnectionStates = new Set<string>([
	'disabled',
	'connecting',
	'connected',
	'degraded',
	'outbox_full'
]);
const validTestKinds = new Set<string>(['authentication', 'tls', 'network', 'protocol', 'timeout']);

type SendRequest = (command: Request['command']) => Promise<Ok['result']>;

export class MqttControlClient {
	constructor(private readonly sendRequest: SendRequest) {}

	async get(): Promise<MqttIntegration> {
		const command = create(MqttIntegrationCommandSchema, {
			action: { case: 'get', value: create(GetMqttSettingsSchema, {}) }
		});
		const result = await this.dispatch(command);
		if (result.result.case !== 'settings') {
			throw new Error('Server returned an unexpected MQTT settings response.');
		}
		return mqttIntegration(result.result.value);
	}

	async update(update: MqttSettingsUpdate): Promise<MqttIntegration> {
		const command = create(MqttIntegrationCommandSchema, {
			action: {
				case: 'update',
				value: create(UpdateMqttSettingsSchema, {
					expectedRevision: update.expected_configuration_revision
						? BigInt(update.expected_configuration_revision)
						: undefined,
					settings: settingsInput(update)
				})
			}
		});
		const result = await this.dispatch(command);
		if (result.result.case !== 'settings') {
			throw new Error('Server returned an unexpected MQTT update response.');
		}
		return mqttIntegration(result.result.value);
	}

	async test(update: MqttSettingsUpdate): Promise<MqttTestResult> {
		const command = create(MqttIntegrationCommandSchema, {
			action: {
				case: 'test',
				value: create(TestMqttSettingsSchema, {
					settings: settingsInput(update)
				})
			}
		});
		const result = await this.dispatch(command);
		if (result.result.case !== 'testResult') {
			throw new Error('Server returned an invalid MQTT test result.');
		}
		return mqttTestResult(result.result.value);
	}

	private async dispatch(
		command: ReturnType<typeof create<typeof MqttIntegrationCommandSchema>>
	): Promise<MqttIntegrationResult> {
		const result = await this.sendRequest({ case: 'mqttIntegrationCommand', value: command });
		if (result.case !== 'mqttIntegrationResult') {
			throw new Error('Server returned an unexpected MQTT response.');
		}
		return result.value;
	}
}

function settingsInput(update: MqttSettingsUpdate) {
	return create(MqttSettingsInputSchema, {
		enabled: update.enabled,
		brokerUrl: update.broker_url,
		clientId: update.client_id,
		instanceId: update.instance_id,
		forwarderId: update.forwarder_id,
		topicPrefix: update.topic_prefix,
		...(update.username === null ? {} : { username: update.username }),
		...(update.password === undefined ? {} : { password: update.password }),
		clearPassword: update.clear_password ?? false,
		...(update.tls_ca_path === null ? {} : { tlsCaPath: update.tls_ca_path }),
		qos: update.qos,
		retainEvents: update.retain_events,
		retainHealth: update.retain_health,
		outboxMaxMb: BigInt(update.outbox_max_mb),
		retryMinMs: BigInt(update.retry_min_ms),
		retryMaxMs: BigInt(update.retry_max_ms)
	});
}

function mqttIntegration(snapshot: MqttSettingsSnapshot): MqttIntegration {
	const config = snapshot.configuration;
	const status = snapshot.status;
	if (!config || !status || !validConnectionStates.has(status.state)) {
		throw new Error('Server returned invalid MQTT settings.');
	}
	return {
		configuration: {
			enabled: config.enabled,
			broker_url: config.brokerUrl,
			client_id: config.clientId,
			instance_id: config.instanceId,
			forwarder_id: config.forwarderId,
			topic_prefix: config.topicPrefix,
			username: config.username ?? null,
			password_configured: config.passwordConfigured,
			tls_ca_path: config.tlsCaPath ?? null,
			qos: config.qos,
			retain_events: config.retainEvents,
			retain_health: config.retainHealth,
			outbox_max_mb: Number(config.outboxMaxMb),
			retry_min_ms: Number(config.retryMinMs),
			retry_max_ms: Number(config.retryMaxMs)
		},
		status: {
			enabled: status.enabled,
			state: status.state as MqttConnectionState,
			detail: status.detail,
			connected_at_ms: status.connectedAtMs === undefined ? null : Number(status.connectedAtMs),
			last_received_at_ms:
				status.lastReceivedAtMs === undefined ? null : Number(status.lastReceivedAtMs),
			last_delivered_at_ms:
				status.lastDeliveredAtMs === undefined ? null : Number(status.lastDeliveredAtMs),
			pending_items: Number(status.pendingItems),
			pending_bytes: Number(status.pendingBytes),
			oldest_unacknowledged_timestamp_ms:
				status.oldestUnacknowledgedTimestampMs === undefined
					? null
					: Number(status.oldestUnacknowledgedTimestampMs),
			retry_count: Number(status.retryCount),
			duplicate_count: Number(status.duplicateCount),
			outbox_limit_bytes: Number(status.outboxLimitBytes)
		},
		configuration_revision: snapshot.revision.toString()
	};
}

function mqttTestResult(result: ProtoMqttTestResult): MqttTestResult {
	const kind = result.kind ?? null;
	if (kind !== null && !validTestKinds.has(kind)) {
		throw new Error('Server returned an invalid MQTT test result.');
	}
	return {
		ok: result.ok,
		kind: kind as MqttTestResult['kind'],
		detail: result.detail
	};
}
