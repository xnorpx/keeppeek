import { describe, expect, it } from 'vitest';
import {
	directCardConfigToml,
	homeAssistantCardYaml,
	homeAssistantHacsUrl,
	integrationsEvidence,
	prometheusScrapeConfigYaml
} from '$lib/integrations';

describe('integration evidence', () => {
	it('reports shipped runtimes for MQTT, Home Assistant direct card, and Prometheus /metrics', () => {
		const evidence = integrationsEvidence();

		expect(evidence.connectedCount).toBeNull();
		expect(evidence.configuredCount).toBeNull();
		expect(evidence.integrations).toHaveLength(4);
		expect(
			evidence.integrations.find((integration) => integration.id === 'mqtt-forwarder')
		).toMatchObject({
			configurationRuntime: 'available',
			healthRuntime: 'available',
			implementedEndpoint: '/integrations/mqtt',
			prerequisites: []
		});
		expect(
			evidence.integrations.find((integration) => integration.id === 'home-assistant')
		).toMatchObject({
			configurationRuntime: 'available',
			healthRuntime: 'unavailable',
			implementedEndpoint: '/create'
		});
		expect(
			evidence.integrations.find((integration) => integration.id === 'prometheus')
		).toMatchObject({
			configurationRuntime: 'available',
			healthRuntime: 'available',
			implementedEndpoint: '/metrics',
			prerequisites: []
		});
		expect(
			evidence.integrations.find((integration) => integration.id === 'webhooks')
		).toMatchObject({
			configurationRuntime: 'unavailable',
			healthRuntime: 'unavailable'
		});
	});

	it('preserves direct-card and pull-metrics egress boundaries', () => {
		const integrations = integrationsEvidence().integrations;

		expect(integrations.find((integration) => integration.id === 'home-assistant')).toMatchObject({
			architecture: 'Direct browser card; Home Assistant is not a media proxy.'
		});
		expect(integrations.find((integration) => integration.id === 'prometheus')).toMatchObject({
			egress: 'No push. Remote collectors read metrics from GET /metrics.',
			implementedEndpoint: '/metrics'
		});
		expect(integrationsEvidence().thirdPartyMediaRelay).toBe(false);
	});

	it('formats Home Assistant Lovelace YAML presets, direct_card TOML, and Prometheus scrape config', () => {
		expect(homeAssistantCardYaml('https://nvr.example.com')).toContain(
			'type: custom:keeppeek-card\nendpoint: https://nvr.example.com'
		);
		expect(homeAssistantCardYaml('   ')).toContain('endpoint: https://keeppeek.example.net');
		expect(
			homeAssistantCardYaml('https://nvr.example.com', {
				preset: 'hero',
				sources: [{ source_id: 'cam-1', title: 'Front Door' }]
			})
		).toContain('layout: hero\nfocus_quality: high');
		expect(homeAssistantCardYaml('https://nvr.example.com', { preset: 'kiosk' })).toContain(
			'hide_header: true'
		);
		expect(directCardConfigToml('https://ha.example.net:8123/lovelace/0')).toBe(
			'[direct_card]\nallowed_origins = [\n  "https://ha.example.net:8123",\n]'
		);
		expect(homeAssistantHacsUrl).toContain('xnorpx&repository=keeppeek-card');
		expect(prometheusScrapeConfigYaml('nvr.example.com:8443', 'https')).toContain(
			'metrics_path: /metrics\n    scheme: https'
		);
		expect(prometheusScrapeConfigYaml('nvr.example.com:8443', 'https')).toContain(
			'targets: ["nvr.example.com:8443"]'
		);
	});

	it('names only implemented operational evidence as available', () => {
		expect(integrationsEvidence().availableOperationalEvidence).toEqual([
			'HealthCommand',
			'LoggingCommand',
			'/metrics'
		]);
	});
});
