export type IntegrationEvidence = {
	id: 'home-assistant' | 'mqtt-forwarder' | 'webhooks' | 'prometheus';
	label: string;
	architecture: string;
	egress: string;
	configurationRuntime: 'available' | 'unavailable';
	healthRuntime: 'available' | 'unavailable';
	implementedEndpoint: string | null;
	prerequisites: readonly string[];
};

const integrations = Object.freeze<IntegrationEvidence[]>([
	{
		id: 'home-assistant',
		label: 'Home Assistant',
		architecture: 'Direct browser card; Home Assistant is not a media proxy.',
		egress: 'Configured dashboard browsers connect directly to KeepPeek over HTTPS and WebRTC.',
		configurationRuntime: 'available',
		healthRuntime: 'unavailable',
		implementedEndpoint: '/create',
		prerequisites: [
			'Add the dashboard origin to [direct_card].allowed_origins in config.toml. KeepPeek reloads it automatically without a restart.',
			'Create a dedicated User credential in Settings > Access for the card token.'
		]
	},
	{
		id: 'mqtt-forwarder',
		label: 'MQTT 5 event forwarder',
		architecture: 'A supervised durable runtime publishes committed events to an MQTT 5 broker.',
		egress: 'Normalized event revisions and selected health changes leave through the forwarder.',
		configurationRuntime: 'available',
		healthRuntime: 'available',
		implementedEndpoint: '/integrations/mqtt',
		prerequisites: []
	},
	{
		id: 'webhooks',
		label: 'Webhooks',
		architecture: 'Server-owned signed event POST delivery with retry state.',
		egress: 'Configured event payloads would be pushed to each endpoint.',
		configurationRuntime: 'unavailable',
		healthRuntime: 'unavailable',
		implementedEndpoint: null,
		prerequisites: ['endpoint registry', 'signing secrets', 'durable retry queue']
	},
	{
		id: 'prometheus',
		label: 'Prometheus',
		architecture: 'A collector pulls text metrics; KeepPeek sends nothing proactively.',
		egress: 'No push. Remote collectors read metrics from GET /metrics.',
		configurationRuntime: 'available',
		healthRuntime: 'available',
		implementedEndpoint: '/metrics',
		prerequisites: []
	}
]);

export const homeAssistantHacsUrl =
	'https://my.home-assistant.io/redirect/hacs_repository/?owner=xnorpx&repository=keeppeek-card&category=plugin';

export type HomeAssistantCardPreset = 'grid' | 'hero' | 'doorbell' | 'kiosk';

export type HomeAssistantCardYamlOptions = {
	preset?: HomeAssistantCardPreset;
	sources?: readonly { source_id: string; title?: string }[];
};

export function homeAssistantCardYaml(
	origin: string,
	options?: HomeAssistantCardYamlOptions
): string {
	const endpoint = origin.trim() || 'https://keeppeek.example.net';
	const preset = options?.preset ?? 'grid';
	const sources =
		options?.sources && options.sources.length > 0
			? options.sources.slice(0, 16)
			: [{ source_id: '192.168.1.20' }];
	const lines = [
		'type: custom:keeppeek-card',
		`endpoint: ${endpoint}`,
		'token: !secret keeppeek_lovelace_token',
		'title: Cameras'
	];
	if (preset === 'hero') {
		lines.push('layout: hero', 'focus_quality: high');
	} else if (preset === 'doorbell') {
		lines.push('layout: single', 'focus_quality: high', 'controls_mode: always');
	} else if (preset === 'kiosk') {
		lines.push(
			'layout: hero',
			'hide_header: true',
			'fit: cover',
			'cycle_seconds: 20',
			'focus_quality: high'
		);
	}
	lines.push('sources:');
	for (const source of sources) {
		lines.push(`  - source_id: ${JSON.stringify(source.source_id)}`);
		if (source.title) lines.push(`    title: ${JSON.stringify(source.title)}`);
		lines.push(`    quality: ${preset === 'hero' || preset === 'kiosk' ? 'low' : 'auto'}`);
	}
	return lines.join('\n');
}

export function directCardConfigToml(homeAssistantOrigin: string): string {
	const raw = homeAssistantOrigin.trim();
	let normalized = 'https://home.example.net';
	if (raw) {
		try {
			const parsed = new URL(raw);
			if (parsed.protocol === 'https:' || parsed.protocol === 'http:') {
				normalized = parsed.origin;
			}
		} catch {
			normalized = raw.replace(/\/+$/, '');
		}
	}
	return `[direct_card]\nallowed_origins = [\n  ${JSON.stringify(normalized)},\n]`;
}

export function prometheusScrapeConfigYaml(host: string, scheme: 'http' | 'https'): string {
	const target = host.trim() || 'localhost:3000';
	return [
		'scrape_configs:',
		'  - job_name: keeppeek',
		'    metrics_path: /metrics',
		`    scheme: ${scheme}`,
		'    authorization:',
		'      type: Bearer',
		'      credentials_file: /etc/prometheus/keeppeek_token',
		'    static_configs:',
		`      - targets: ["${target}"]`
	].join('\n');
}

export type IntegrationsEvidence = {
	integrations: readonly IntegrationEvidence[];
	connectedCount: null;
	configuredCount: null;
	availableOperationalEvidence: readonly ['HealthCommand', 'LoggingCommand', '/metrics'];
	thirdPartyMediaRelay: false;
};

export function integrationsEvidence(): IntegrationsEvidence {
	return {
		integrations,
		connectedCount: null,
		configuredCount: null,
		availableOperationalEvidence: ['HealthCommand', 'LoggingCommand', '/metrics'],
		thirdPartyMediaRelay: false
	};
}

export type MqttConnectionState =
	'disabled' | 'connecting' | 'connected' | 'degraded' | 'outbox_full';

export type MqttConfiguration = {
	enabled: boolean;
	broker_url: string;
	client_id: string;
	instance_id: string;
	forwarder_id: string;
	topic_prefix: string;
	username: string | null;
	password_configured: boolean;
	tls_ca_path: string | null;
	qos: number;
	retain_events: boolean;
	retain_health: boolean;
	outbox_max_mb: number;
	retry_min_ms: number;
	retry_max_ms: number;
};

export type MqttStatus = {
	enabled: boolean;
	state: MqttConnectionState;
	detail: string;
	connected_at_ms: number | null;
	last_received_at_ms: number | null;
	last_delivered_at_ms: number | null;
	pending_items: number;
	pending_bytes: number;
	oldest_unacknowledged_timestamp_ms: number | null;
	retry_count: number;
	duplicate_count: number;
	outbox_limit_bytes: number;
};

export type MqttIntegration = {
	configuration: MqttConfiguration;
	status: MqttStatus;
	configuration_revision: string;
};

export type MqttSettingsUpdate = Omit<MqttConfiguration, 'password_configured'> & {
	password?: string;
	clear_password?: boolean;
	expected_configuration_revision?: string;
};

export type MqttTestResult = {
	ok: boolean;
	kind: 'authentication' | 'tls' | 'network' | 'protocol' | 'timeout' | null;
	detail: string;
};
