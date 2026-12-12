import { create } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import { MqttControlClient } from './control-client-mqtt';
import {
	MqttConfigurationViewSchema,
	MqttIntegrationResultSchema,
	MqttRuntimeStatusSchema,
	MqttSettingsSnapshotSchema,
	MqttTestResultSchema,
	type Ok,
	type Request
} from './proto/webrtc_pb';
import type { MqttIntegration, MqttSettingsUpdate, MqttTestResult } from './integrations';

const integration: MqttIntegration = {
	configuration: {
		enabled: true,
		broker_url: 'mqtts://broker.example:8883',
		client_id: 'keeppeek',
		instance_id: 'home-nvr',
		forwarder_id: 'mqtt',
		topic_prefix: 'keeppeek',
		username: 'operator',
		password_configured: true,
		tls_ca_path: '/etc/keeppeek/mqtt-ca.pem',
		qos: 1,
		retain_events: false,
		retain_health: true,
		outbox_max_mb: 64,
		retry_min_ms: 250,
		retry_max_ms: 30_000
	},
	status: {
		enabled: true,
		state: 'connected',
		detail: 'MQTT 5 broker is connected.',
		connected_at_ms: 1,
		last_received_at_ms: 2,
		last_delivered_at_ms: 3,
		pending_items: 0,
		pending_bytes: 0,
		oldest_unacknowledged_timestamp_ms: null,
		retry_count: 0,
		duplicate_count: 0,
		outbox_limit_bytes: 67_108_864
	},
	configuration_revision: '7'
};

function settingsResult(state: MqttIntegration, revision = 7n): NonNullable<Ok['result']> {
	return {
		case: 'mqttIntegrationResult',
		value: create(MqttIntegrationResultSchema, {
			result: {
				case: 'settings',
				value: create(MqttSettingsSnapshotSchema, {
					revision,
					configuration: create(MqttConfigurationViewSchema, {
						enabled: state.configuration.enabled,
						brokerUrl: state.configuration.broker_url,
						clientId: state.configuration.client_id,
						instanceId: state.configuration.instance_id,
						forwarderId: state.configuration.forwarder_id,
						topicPrefix: state.configuration.topic_prefix,
						...(state.configuration.username === null
							? {}
							: { username: state.configuration.username }),
						passwordConfigured: state.configuration.password_configured,
						...(state.configuration.tls_ca_path === null
							? {}
							: { tlsCaPath: state.configuration.tls_ca_path }),
						qos: state.configuration.qos,
						retainEvents: state.configuration.retain_events,
						retainHealth: state.configuration.retain_health,
						outboxMaxMb: BigInt(state.configuration.outbox_max_mb),
						retryMinMs: BigInt(state.configuration.retry_min_ms),
						retryMaxMs: BigInt(state.configuration.retry_max_ms)
					}),
					status: create(MqttRuntimeStatusSchema, {
						state: state.status.state,
						enabled: state.status.enabled,
						detail: state.status.detail,
						...(state.status.connected_at_ms === null
							? {}
							: { connectedAtMs: BigInt(state.status.connected_at_ms) }),
						...(state.status.last_received_at_ms === null
							? {}
							: { lastReceivedAtMs: BigInt(state.status.last_received_at_ms) }),
						...(state.status.last_delivered_at_ms === null
							? {}
							: { lastDeliveredAtMs: BigInt(state.status.last_delivered_at_ms) }),
						pendingItems: BigInt(state.status.pending_items),
						pendingBytes: BigInt(state.status.pending_bytes),
						...(state.status.oldest_unacknowledged_timestamp_ms === null
							? {}
							: {
									oldestUnacknowledgedTimestampMs: BigInt(
										state.status.oldest_unacknowledged_timestamp_ms
									)
								}),
						retryCount: BigInt(state.status.retry_count),
						duplicateCount: BigInt(state.status.duplicate_count),
						outboxLimitBytes: BigInt(state.status.outbox_limit_bytes)
					})
				})
			}
		})
	};
}

function protoTestResult(result: MqttTestResult): NonNullable<Ok['result']> {
	return {
		case: 'mqttIntegrationResult',
		value: create(MqttIntegrationResultSchema, {
			result: {
				case: 'testResult',
				value: create(MqttTestResultSchema, {
					ok: result.ok,
					...(result.kind === null ? {} : { kind: result.kind }),
					detail: result.detail
				})
			}
		})
	};
}

describe('MQTT control client', () => {
	it('gets, updates, and tests MQTT without reflecting a password', async () => {
		const testResult: MqttTestResult = { ok: true, kind: null, detail: 'Connected.' };
		const responses: NonNullable<Ok['result']>[] = [
			settingsResult(integration, 7n),
			settingsResult(integration, 8n),
			protoTestResult(testResult)
		];
		const sent: Request['command'][] = [];
		const client = new MqttControlClient(async (command) => {
			sent.push(command);
			return responses.shift()!;
		});
		const update: MqttSettingsUpdate = {
			...integration.configuration,
			password: 'write-only-secret',
			expected_configuration_revision: '7'
		};

		await expect(client.get()).resolves.toEqual(integration);
		const saved = await client.update(update);
		expect(saved).toMatchObject({ configuration_revision: '8' });
		await expect(client.test(update)).resolves.toEqual(testResult);

		expect(sent.map((command) => command.case)).toEqual([
			'mqttIntegrationCommand',
			'mqttIntegrationCommand',
			'mqttIntegrationCommand'
		]);
		const updateCommand = sent[1];
		if (
			updateCommand.case !== 'mqttIntegrationCommand' ||
			updateCommand.value.action.case !== 'update'
		) {
			throw new Error('expected MQTT update command');
		}
		expect(updateCommand.value.action.value.expectedRevision).toBe(7n);
		expect(updateCommand.value.action.value.settings?.password).toBe('write-only-secret');
		expect(JSON.stringify(saved)).not.toContain('write-only-secret');
	});
});
