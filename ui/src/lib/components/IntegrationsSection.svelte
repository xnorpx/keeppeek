<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { useCapabilityState } from '$lib/capability-context';
	import { mcpAccessCapability } from '$lib/control-client-mcp-access';
	import { remoteRelayCapability } from '$lib/control-client-remote-relay';
	import { useControlClient } from '$lib/control-context';
	import {
		directCardConfigToml,
		homeAssistantCardYaml,
		homeAssistantHacsUrl,
		integrationsEvidence,
		prometheusScrapeConfigYaml,
		type HomeAssistantCardPreset
	} from '$lib/integrations';
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import CheckIcon from '@lucide/svelte/icons/check';
	import CopyIcon from '@lucide/svelte/icons/copy';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import HomeIcon from '@lucide/svelte/icons/house';
	import HomeKitIntegrationPanel from './HomeKitIntegrationPanel.svelte';
	import KeyRoundIcon from '@lucide/svelte/icons/key-round';
	import McpAccessPanel from './McpAccessPanel.svelte';
	import MqttIntegrationPanel from './MqttIntegrationPanel.svelte';
	import RemoteRelayPanel from './RemoteRelayPanel.svelte';

	let { administrator = false }: { administrator?: boolean } = $props();

	const controlClient = useControlClient();
	const capabilities = useCapabilityState();
	let mcpAccessAvailable = $derived(administrator && capabilities.supports(mcpAccessCapability));
	let remoteRelayAvailable = $derived(
		administrator && capabilities.supports(remoteRelayCapability)
	);
	const evidence = integrationsEvidence();
	const metricsEndpoint = '/metrics';
	const visibleIntegrations = evidence.integrations.filter(
		(integration) => integration.id !== 'webhooks'
	);
	const homeAssistant = evidence.integrations.find(
		(integration) => integration.id === 'home-assistant'
	)!;
	const prometheus = evidence.integrations.find((integration) => integration.id === 'prometheus')!;

	let cardOrigin = $state('https://keeppeek.example.net');
	let haOriginInput = $state('https://homeassistant.local:8123');
	let cardPreset = $state<HomeAssistantCardPreset>('grid');
	let scrapeHost = $state('localhost:3000');
	let scrapeScheme = $state<'http' | 'https'>('http');
	let copiedSnippet = $state<'home-assistant' | 'direct-card-toml' | 'prometheus' | null>(null);
	let copyError = $state<string | null>(null);
	let copyResetTimer: ReturnType<typeof setTimeout> | null = null;

	let homeAssistantYaml = $derived(homeAssistantCardYaml(cardOrigin, { preset: cardPreset }));
	let directCardToml = $derived(directCardConfigToml(haOriginInput));
	let prometheusYaml = $derived(prometheusScrapeConfigYaml(scrapeHost, scrapeScheme));

	onMount(() => {
		cardOrigin = window.location.origin;
		scrapeHost = window.location.host;
		scrapeScheme = window.location.protocol === 'https:' ? 'https' : 'http';
		return () => {
			if (copyResetTimer !== null) {
				clearTimeout(copyResetTimer);
			}
		};
	});

	async function copySnippet(
		kind: 'home-assistant' | 'direct-card-toml' | 'prometheus',
		text: string
	): Promise<void> {
		copyError = null;
		try {
			await navigator.clipboard.writeText(text);
			copiedSnippet = kind;
			if (copyResetTimer !== null) clearTimeout(copyResetTimer);
			copyResetTimer = setTimeout(() => {
				copiedSnippet = null;
				copyResetTimer = null;
			}, 2_000);
		} catch {
			copyError = 'Clipboard access is unavailable.';
		}
	}
</script>

<section
	id="integrations"
	class="scroll-mt-4 overflow-hidden rounded-md border border-hairline bg-surface"
	aria-labelledby="integrations-heading"
>
	<header class="flex flex-wrap items-end justify-between gap-4 border-b border-hairline px-5 py-5">
		<div class="max-w-2xl">
			<p class="font-mono text-2xs tracking-caps text-primary-soft">INTEGRATIONS</p>
			<h2 id="integrations-heading" class="mt-1 text-xl font-semibold">
				Everything has an explicit egress boundary
			</h2>
			<p class="mt-1 text-sm leading-6 text-text-muted">
				Home Assistant connects directly from the browser, MQTT 5 forwards committed events, and
				Prometheus scrapes <code class="font-mono text-xs">/metrics</code>.
			</p>
		</div>
		<span
			class="inline-flex h-8 items-center gap-2 rounded-full border border-hairline px-3 font-mono text-2xs tracking-caps text-text-muted"
		>
			<span class="size-1.5 rounded-full bg-healthy"></span> DIRECT BY DEFAULT · OPTIONAL ENCRYPTED RELAY
		</span>
	</header>

	<div class="divide-y divide-hairline">
		{#if mcpAccessAvailable}
			<McpAccessPanel controller={controlClient.mcpAccess} />
		{/if}
		{#if remoteRelayAvailable}
			<RemoteRelayPanel controller={controlClient.remoteRelay} />
		{/if}
		<HomeKitIntegrationPanel {administrator} />
		{#each visibleIntegrations as integration (integration.id)}
			{#if integration.id === 'mqtt-forwarder'}
				<MqttIntegrationPanel />
			{:else if integration.id === 'home-assistant'}
				<article
					data-integration-panel="home-assistant"
					class="grid gap-5 p-5 lg:grid-cols-[17rem_minmax(0,1fr)_22rem] lg:items-start"
				>
					<div class="min-w-0">
						<div class="flex items-center gap-2">
							<span
								class="grid size-8 shrink-0 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
							>
								<HomeIcon class="size-4" />
							</span>
							<div class="min-w-0">
								<h3 class="text-base font-semibold">{homeAssistant.label}</h3>
								<p class="flex items-center gap-1.5 font-mono text-2xs tracking-caps text-healthy">
									<span class="size-1.5 rounded-full bg-healthy"></span> CARD PACKAGE SHIPPED
								</p>
							</div>
						</div>
						<p class="mt-3 text-xs leading-5 text-text-muted">
							Direct browser-to-KeepPeek Lovelace card (<code class="font-mono text-foreground"
								>custom:keeppeek-card</code
							>). No server-side Home Assistant card registry is stored.
						</p>
						<div class="mt-3 flex flex-wrap gap-2">
							<button
								type="button"
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium text-foreground hover:bg-surface md:h-8 md:min-h-0"
								onclick={() => void copySnippet('home-assistant', homeAssistantYaml)}
							>
								{#if copiedSnippet === 'home-assistant'}
									<CheckIcon class="size-3.5 text-healthy" /> Copied card YAML
								{:else}
									<CopyIcon class="size-3.5" /> Copy card YAML
								{/if}
							</button>
							<a
								href={homeAssistantHacsUrl}
								target="_blank"
								rel="noopener noreferrer"
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium text-foreground hover:bg-raised md:h-8 md:min-h-0"
							>
								<ExternalLinkIcon class="size-3.5" /> Add to HACS
							</a>
							<a
								href="#access"
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium text-foreground hover:bg-raised md:h-8 md:min-h-0"
							>
								<KeyRoundIcon class="size-3.5" /> Access credentials
							</a>
						</div>
					</div>

					<div class="min-w-0 space-y-3">
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">ARCHITECTURE & EGRESS</p>
							<p class="mt-1 text-sm text-foreground">{homeAssistant.architecture}</p>
							<p class="mt-1 text-xs leading-5 text-text-muted">{homeAssistant.egress}</p>
						</div>
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">
								LOVELACE RESOURCE SETUP
							</p>
							<p class="mt-1 text-xs leading-5 text-text-muted">
								Install via Home Assistant Marketplace / HACS (<code
									class="font-mono text-foreground"
									>/local/community/keeppeek-card/keeppeek-card.js</code
								>) or copy <code class="font-mono text-foreground">keeppeek.js</code> into Home
								Assistant <code class="font-mono text-foreground">www/</code> and register
								<code class="font-mono text-foreground">/local/keeppeek.js</code> as a
								<strong>JavaScript module</strong> resource (manifest:
								<code class="font-mono text-foreground">keeppeek-card.json</code>).
							</p>
						</div>
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint"> SERVER PREREQUISITES </p>
							<ul class="mt-1 space-y-1 text-xs leading-5 text-text-muted">
								{#each homeAssistant.prerequisites as prerequisite (prerequisite)}
									<li class="flex gap-2">
										<span aria-hidden="true">·</span><span>{prerequisite}</span>
									</li>
								{/each}
							</ul>
						</div>
					</div>

					<div class="min-w-0 space-y-2 rounded-sm border border-hairline bg-raised p-3">
						<div class="flex flex-wrap items-center justify-between gap-2">
							<p class="font-mono text-2xs tracking-caps text-text-faint">DASHBOARD CARD YAML</p>
							<select
								aria-label="Home Assistant card preset"
								class="h-7 rounded-xs border border-hairline bg-background px-2 text-xs text-foreground"
								value={cardPreset}
								onchange={(event) => {
									cardPreset = event.currentTarget.value as HomeAssistantCardPreset;
								}}
							>
								<option value="grid">Live Grid</option>
								<option value="hero">Hero Wall</option>
								<option value="doorbell">Doorbell</option>
								<option value="kiosk">Kiosk</option>
							</select>
						</div>
						<pre
							class="overflow-x-auto rounded-xs border border-hairline bg-background p-2.5 font-mono text-xs leading-5 text-foreground"
							><code>{homeAssistantYaml}</code></pre
						>
						<div class="space-y-1.5 border-t border-hairline pt-2">
							<div class="flex items-center justify-between gap-2">
								<label
									for="ha-origin-input"
									class="font-mono text-2xs tracking-caps text-text-faint"
									>HOME ASSISTANT ORIGIN</label
								>
								<button
									type="button"
									class="inline-flex h-6 items-center gap-1 rounded-xs border border-hairline bg-surface px-2 text-2xs text-foreground hover:bg-raised"
									onclick={() => void copySnippet('direct-card-toml', directCardToml)}
								>
									{#if copiedSnippet === 'direct-card-toml'}
										<CheckIcon class="size-3 text-healthy" /> Copied
									{:else}
										<CopyIcon class="size-3" /> Copy TOML
									{/if}
								</button>
							</div>
							<input
								id="ha-origin-input"
								type="url"
								bind:value={haOriginInput}
								class="w-full rounded-xs border border-hairline bg-background px-2 py-1 font-mono text-xs text-foreground"
							/>
							<pre
								class="overflow-x-auto rounded-xs border border-hairline bg-background p-2 font-mono text-2xs leading-4 text-foreground"
								><code>{directCardToml}</code></pre
							>
						</div>
						<p class="text-2xs leading-4 text-text-faint">
							Keep a dedicated User token in Home Assistant <code>secrets.yaml</code>.
						</p>
					</div>
				</article>
			{:else if integration.id === 'prometheus'}
				<article
					data-integration-panel="prometheus"
					class="grid gap-5 p-5 lg:grid-cols-[17rem_minmax(0,1fr)_22rem] lg:items-start"
				>
					<div class="min-w-0">
						<div class="flex items-center gap-2">
							<span
								class="grid size-8 shrink-0 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
							>
								<ActivityIcon class="size-4" />
							</span>
							<div class="min-w-0">
								<h3 class="text-base font-semibold">{prometheus.label}</h3>
								<p class="flex items-center gap-1.5 font-mono text-2xs tracking-caps text-healthy">
									<span class="size-1.5 rounded-full bg-healthy"></span> AVAILABLE
								</p>
							</div>
						</div>
						<p class="mt-3 text-xs leading-5 text-text-muted">
							Live Prometheus text exposition on
							<code class="font-mono text-foreground">{metricsEndpoint}</code>.
						</p>
						<div class="mt-3 flex flex-wrap gap-2">
							<button
								type="button"
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium text-foreground hover:bg-surface md:h-8 md:min-h-0"
								onclick={() => void copySnippet('prometheus', prometheusYaml)}
							>
								{#if copiedSnippet === 'prometheus'}
									<CheckIcon class="size-3.5 text-healthy" /> Copied scrape config
								{:else}
									<CopyIcon class="size-3.5" /> Copy scrape config
								{/if}
							</button>
							<a
								href={metricsEndpoint}
								class="inline-flex min-h-11 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium text-foreground hover:bg-raised md:h-8 md:min-h-0"
							>
								<ExternalLinkIcon class="size-3.5" /> Open /metrics
							</a>
						</div>
					</div>

					<div class="min-w-0 space-y-3">
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">ARCHITECTURE & EGRESS</p>
							<p class="mt-1 text-sm text-foreground">{prometheus.architecture}</p>
							<p class="mt-1 text-xs leading-5 text-text-muted">{prometheus.egress}</p>
						</div>
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">AUTHENTICATION</p>
							<p class="mt-1 text-xs leading-5 text-text-muted">
								<code class="font-mono text-foreground">GET /metrics</code> requires
								<strong>Administrator</strong> access (trusted local network or
								<code class="font-mono text-foreground">Authorization: Bearer &lt;token&gt;</code>).
							</p>
						</div>
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">ENDPOINT</p>
							<p class="mt-1 font-mono text-xs text-foreground">{metricsEndpoint}</p>
						</div>
					</div>

					<div class="min-w-0 space-y-2 rounded-sm border border-hairline bg-raised p-3">
						<p class="font-mono text-2xs tracking-caps text-text-faint">SCRAPE_CONFIGS YAML</p>
						<pre
							class="overflow-x-auto rounded-xs border border-hairline bg-background p-2.5 font-mono text-xs leading-5 text-foreground"
							><code>{prometheusYaml}</code></pre
						>
						<p class="text-2xs leading-4 text-text-faint">
							Omit <code>authorization</code> when Prometheus scrapes from a trusted local network.
						</p>
					</div>
				</article>
			{/if}
		{/each}
	</div>

	{#if copyError}
		<p class="border-t border-hairline px-5 py-2.5 text-xs text-destructive" role="alert">
			{copyError}
		</p>
	{/if}

	<footer
		class="grid gap-4 border-t border-hairline bg-raised/40 px-5 py-4 lg:grid-cols-[minmax(0,1fr)_auto] lg:items-center"
	>
		<div>
			<p class="font-mono text-2xs tracking-caps text-text-faint">
				AVAILABLE OPERATIONAL EVIDENCE
			</p>
			<p class="mt-1 text-xs leading-5 text-text-muted">
				Server health, Prometheus metrics, and redacted logs are live KeepPeek surfaces. They do not
				prove that an external collector, broker, or dashboard card is configured.
			</p>
		</div>
		<div class="flex flex-wrap gap-2">
			<a
				href={resolve('/system-health')}
				class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium"
			>
				<ActivityIcon class="size-3.5" /> Health
			</a>
			<a
				href={resolve('/settings/logs')}
				class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium"
			>
				<ExternalLinkIcon class="size-3.5" /> Logs
			</a>
			<a
				href={metricsEndpoint}
				class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-surface px-3 text-xs font-medium"
			>
				<ActivityIcon class="size-3.5" /> Metrics
			</a>
		</div>
	</footer>
</section>
