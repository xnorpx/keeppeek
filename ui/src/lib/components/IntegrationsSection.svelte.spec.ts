import { page } from 'vitest/browser';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { CapabilityState } from '$lib/capability-state.svelte';
import '../../app.css';

const capabilityState = new CapabilityState(['keeppeek.mqtt-forwarder.v1', 'keeppeek.homekit.v1']);

vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => capabilityState
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => ({
		mcpAccess: {},
		getMqttIntegration: async () => ({
			configuration: {
				enabled: false,
				broker_url: '',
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
				enabled: false,
				state: 'disabled',
				detail: 'MQTT 5 event forwarding is disabled.',
				connected_at_ms: null,
				last_received_at_ms: null,
				last_delivered_at_ms: null,
				pending_items: 0,
				pending_bytes: 0,
				oldest_unacknowledged_timestamp_ms: null,
				retry_count: 0,
				duplicate_count: 0,
				outbox_limit_bytes: 67_108_864
			},
			configuration_revision: '1'
		})
	})
}));

import IntegrationsSection from './IntegrationsSection.svelte';

describe('IntegrationsSection', () => {
	afterEach(() => vi.restoreAllMocks());

	it('renders shipped Home Assistant and Prometheus integrations, hides Webhooks, and copies YAML snippets', async () => {
		await page.viewport(1280, 900);
		const writeText = vi.fn().mockResolvedValue(undefined);
		Object.defineProperty(navigator, 'clipboard', {
			configurable: true,
			value: { writeText }
		});

		const view = await render(IntegrationsSection, { props: { administrator: false } });
		const section = view.container.querySelector<HTMLElement>('#integrations')!;

		expect(section.textContent).not.toContain('RUNTIME UNAVAILABLE');
		expect(section.textContent).not.toContain('Configuration unavailable');
		expect(section.textContent).not.toContain('Webhooks');

		await expect.element(page.getByText('CARD PACKAGE SHIPPED', { exact: true })).toBeVisible();
		await expect.element(page.getByText('AVAILABLE', { exact: true })).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open /metrics' }))
			.toHaveAttribute('href', '/metrics');
		await expect
			.element(page.getByRole('link', { name: 'Access credentials' }))
			.toHaveAttribute('href', '#access');

		await page.getByRole('button', { name: 'Copy card YAML' }).click();
		expect(writeText).toHaveBeenLastCalledWith(
			expect.stringContaining('type: custom:keeppeek-card')
		);

		await page.getByRole('button', { name: 'Copy scrape config' }).click();
		expect(writeText).toHaveBeenLastCalledWith(expect.stringContaining('metrics_path: /metrics'));

		await view.unmount();
	});

	it('keeps Home Assistant and Prometheus cards within 390px mobile viewport without overflow', async () => {
		await page.viewport(390, 844);
		const view = await render(IntegrationsSection, { props: { administrator: false } });
		const section = view.container.querySelector<HTMLElement>('#integrations')!;

		expect(section.getBoundingClientRect().right).toBeLessThanOrEqual(390);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);
		await view.unmount();
	});
});
