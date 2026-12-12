import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import MqttIntegrationPanel from './MqttIntegrationPanel.svelte';
import type { MqttIntegration, MqttSettingsUpdate } from '$lib/integrations';

const context = vi.hoisted(() => ({ control: vi.fn() }));
vi.mock('$lib/control-context', () => ({ useControlClient: context.control }));
vi.mock('$lib/capability-context', async () => {
	const { CapabilityState } = await import('$lib/capability-state.svelte');
	return {
		useCapabilityState: () => new CapabilityState(['keeppeek.mqtt-forwarder.v1'])
	};
});

function makeIntegration(revision: string, brokerUrl = 'mqtt://broker:1883'): MqttIntegration {
	return {
		configuration: {
			enabled: true,
			broker_url: brokerUrl,
			client_id: 'keeppeek',
			instance_id: 'home-nvr',
			forwarder_id: 'mqtt',
			topic_prefix: 'keeppeek',
			username: null,
			password_configured: false,
			tls_ca_path: null,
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
			detail: 'Connected.',
			connected_at_ms: 1,
			last_received_at_ms: null,
			last_delivered_at_ms: null,
			pending_items: 0,
			pending_bytes: 0,
			oldest_unacknowledged_timestamp_ms: null,
			retry_count: 0,
			duplicate_count: 0,
			outbox_limit_bytes: 67_108_864
		},
		configuration_revision: revision
	};
}

describe('MqttIntegrationPanel', () => {
	it('preserves dirty draft across a 409 conflict, refreshes editingRevision, and succeeds on retry', async () => {
		let serverIntegration = makeIntegration('7', 'mqtt://broker:1883');
		const getMqttIntegration = vi.fn(async () => serverIntegration);
		const savedRevisions: Array<string | undefined> = [];
		const updateMqttIntegration = vi.fn(async (update: MqttSettingsUpdate) => {
			savedRevisions.push(update.expected_configuration_revision);
			if (savedRevisions.length === 1) {
				serverIntegration = makeIntegration('8', 'mqtt://other-admin:1883');
				throw new Error('MQTT settings changed elsewhere (409 conflict).');
			}
			serverIntegration = makeIntegration('9', update.broker_url);
			return serverIntegration;
		});

		context.control.mockReturnValue({
			getMqttIntegration,
			updateMqttIntegration,
			testMqttIntegration: vi.fn()
		});

		await render(MqttIntegrationPanel);

		await page.getByRole('button', { name: 'Edit broker', exact: true }).click();
		const brokerInput = page.getByLabelText('Broker URL');
		await brokerInput.fill('mqtt://my-edited-broker:1883');
		await page.getByRole('button', { name: 'Save MQTT settings', exact: true }).click();

		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent(
				'MQTT settings changed elsewhere (409 conflict). Latest server revision (8) was loaded. Review your draft and save again.'
			);
		await expect.element(brokerInput).toHaveValue('mqtt://my-edited-broker:1883');
		expect(savedRevisions).toEqual(['7']);

		await page.getByRole('button', { name: 'Save MQTT settings', exact: true }).click();
		await expect
			.element(page.getByRole('status'))
			.toHaveTextContent('MQTT settings saved and applied.');
		expect(savedRevisions).toEqual(['7', '8']);
	});
});
