<script lang="ts">
	import { create } from '@bufbuild/protobuf';
	import DesktopPaperRail from '$lib/components/DesktopPaperRail.svelte';
	import McpAccessPanel from '$lib/components/McpAccessPanel.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import { McpAccessStateSchema, type McpAccessState } from '$lib/proto/webrtc_pb';
	import BotIcon from '@lucide/svelte/icons/bot';
	import CheckIcon from '@lucide/svelte/icons/check';
	import FileDiffIcon from '@lucide/svelte/icons/file-diff';
	import KeyRoundIcon from '@lucide/svelte/icons/key-round';
	import LockIcon from '@lucide/svelte/icons/lock';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';

	type Stage = 'access' | 'plan' | 'handoff';

	function makeMcpState(overrides?: {
		enabled?: boolean;
		revision?: string;
		enabledAtUnixSecs?: bigint;
		enabledDurationSecs?: bigint;
	}): McpAccessState {
		return create(McpAccessStateSchema, {
			configurationRevision: overrides?.revision ?? 'rev-14',
			enabled: overrides?.enabled ?? false,
			allowWrites: false,
			allowSnapshots: false,
			allowCameraDeviceWrites: false,
			allowCameraDebugging: false,
			debugCameraIds: [],
			enabledAtUnixSecs: overrides?.enabledAtUnixSecs,
			enabledDurationSecs: overrides?.enabledDurationSecs,
			longEnabledWarningThresholdSecs: 604_800n,
			longEnabledWarningActive: false,
			longEnabledWarningSilenced: false,
			humanControlAllowed: true
		});
	}

	let currentMcpState = makeMcpState({ enabled: false, revision: 'rev-14' });
	let activeStage = $state<Stage>('access');
	let mcpEnabled = $state(false);
	let planGenerated = $state(false);
	let secretValue = $state('');
	let handoffCompleted = $state(false);

	// ponytail: in-memory MCP controller double serves only the live enable/disable transitions shown here.
	const mcpController = {
		async getState(): Promise<McpAccessState> {
			return currentMcpState;
		},
		async setEnabled(
			enabled: boolean,
			_confirm: boolean,
			_expectedRevision: string
		): Promise<McpAccessState> {
			currentMcpState = makeMcpState({
				enabled,
				revision: enabled ? 'rev-15' : 'rev-16',
				enabledAtUnixSecs: enabled ? 1_786_994_240n : undefined,
				enabledDurationSecs: enabled ? 12n : undefined
			});
			mcpEnabled = enabled;
			return currentMcpState;
		},
		async silenceLongEnabledWarning(_expectedRevision: string): Promise<McpAccessState> {
			return currentMcpState;
		}
	};

	function handleMcpStateChange(next: McpAccessState): void {
		mcpEnabled = next.enabled;
	}

	function runDryRunPlan(): void {
		planGenerated = true;
	}

	function submitSecretHandoff(event: SubmitEvent): void {
		event.preventDefault();
		if (secretValue.trim().length === 0) return;
		handoffCompleted = true;
	}
</script>

<main
	data-paper-scenario="settings.desktop.integrations"
	data-demo-mcp
	data-demo-mcp-complete={handoffCompleted ? 'true' : undefined}
	class="flex h-[720px] w-[1280px] overflow-hidden bg-ground text-foreground [font-synthesis:none]"
>
	<DesktopPaperRail active="settings" />

	<section class="flex min-h-0 min-w-0 flex-1 flex-col">
		<header
			class="flex h-14 shrink-0 items-center justify-between border-b border-hairline bg-surface px-6"
		>
			<div class="flex items-center gap-3">
				<span
					class="grid size-8 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
					aria-hidden="true"
				>
					<BotIcon class="size-4" />
				</span>
				<div>
					<h1 class="text-sm font-semibold">Settings · MCP Server</h1>
					<p class="font-mono text-2xs tracking-caps text-text-faint">
						HUMAN-GATED ENABLE · DRY-RUN DIFFS · LOOPBACK SECRET HANDOFF
					</p>
				</div>
			</div>

			<nav class="flex items-center gap-1.5" aria-label="MCP workflow stages">
				<button
					type="button"
					data-demo-action="tab-access"
					aria-pressed={activeStage === 'access'}
					class="inline-flex h-8 items-center gap-1.5 rounded-sm border px-3 text-xs font-medium {activeStage ===
					'access'
						? 'border-primary bg-primary text-on-primary'
						: 'border-hairline bg-raised text-text-muted'}"
					onclick={() => (activeStage = 'access')}
				>
					<ShieldCheckIcon class="size-3.5" /> 1. Access &amp; boundary
				</button>
				<button
					type="button"
					data-demo-action="tab-plan"
					aria-pressed={activeStage === 'plan'}
					class="inline-flex h-8 items-center gap-1.5 rounded-sm border px-3 text-xs font-medium {activeStage ===
					'plan'
						? 'border-primary bg-primary text-on-primary'
						: 'border-hairline bg-raised text-text-muted'}"
					onclick={() => (activeStage = 'plan')}
				>
					<FileDiffIcon class="size-3.5" /> 2. Dry-run diff
				</button>
				<button
					type="button"
					data-demo-action="tab-handoff"
					aria-pressed={activeStage === 'handoff'}
					class="inline-flex h-8 items-center gap-1.5 rounded-sm border px-3 text-xs font-medium {activeStage ===
					'handoff'
						? 'border-primary bg-primary text-on-primary'
						: 'border-hairline bg-raised text-text-muted'}"
					onclick={() => (activeStage = 'handoff')}
				>
					<KeyRoundIcon class="size-3.5" /> 3. Secret handoff
				</button>
			</nav>
		</header>

		<div class="min-h-0 flex-1 overflow-y-auto p-5">
			{#if activeStage === 'access'}
				<div class="space-y-4">
					<div class="overflow-hidden rounded-md border border-hairline bg-surface">
						<McpAccessPanel controller={mcpController} onstatechange={handleMcpStateChange} />
					</div>

					<section
						aria-label="Read-only MCP tool boundary"
						data-demo-mcp-boundary
						class="grid gap-4 rounded-md border border-hairline bg-surface p-5 lg:grid-cols-3"
					>
						<div class="space-y-1.5">
							<p class="font-mono text-2xs tracking-caps text-healthy">
								25 READ-ONLY &amp; DRY-RUN TOOLS
							</p>
							<p class="text-xs leading-5 text-text-muted">
								<code class="font-mono text-foreground">get_server_health</code>,
								<code class="font-mono text-foreground">get_configuration</code>,
								<code class="font-mono text-foreground">search_logs</code>, and
								<code class="font-mono text-foreground">plan_configuration_change</code> inspect status
								and preview changes without touching disk.
							</p>
						</div>
						<div class="space-y-1.5">
							<p class="font-mono text-2xs tracking-caps text-text-faint">
								SECRET REDACTION ACTIVE
							</p>
							<p class="text-xs leading-5 text-text-muted">
								Every response passes through <code class="font-mono text-foreground"
									>SecretRedactor</code
								>. Raw passwords never appear in logs, diffs, or assistant context — only
								<code class="font-mono text-foreground">{'{secret:KEY}'}</code> references.
							</p>
						</div>
						<div class="space-y-1.5">
							<p class="font-mono text-2xs tracking-caps text-primary-soft">
								LOCAL STDIO BRIDGE READY
							</p>
							<pre
								class="overflow-x-auto rounded-sm border border-hairline bg-raised px-3 py-2 font-mono text-[11px] leading-4 text-foreground"
								>keeppeek mcp --read-only</pre
							>
							<p class="text-[11px] text-text-faint">
								{mcpEnabled
									? 'POST /mcp is live with read-only defaults enforced.'
									: 'Enable MCP as a human Administrator above to open POST /mcp.'}
							</p>
						</div>
					</section>
				</div>
			{:else if activeStage === 'plan'}
				<div class="grid h-full grid-cols-[minmax(0,0.92fr)_minmax(0,1.08fr)] gap-4">
					<section
						aria-label="MCP read-only inspection"
						class="flex flex-col gap-3 rounded-md border border-hairline bg-surface p-5"
					>
						<div class="flex items-center justify-between">
							<h2 class="text-sm font-semibold">1. Read health &amp; config boundary</h2>
							<span
								class="rounded-sm border border-healthy/40 bg-healthy/10 px-2 py-0.5 font-mono text-2xs text-healthy"
							>
								READ-ONLY · NO WRITES
							</span>
						</div>

						<div class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-xs">
							<p class="text-2xs tracking-caps text-text-faint">TOOL · GET_SERVER_HEALTH</p>
							<p class="mt-1.5 text-healthy">
								status: healthy · 3/3 cameras streaming · disk: 41% used
							</p>
						</div>

						<div class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-xs">
							<p class="text-2xs tracking-caps text-text-faint">
								TOOL · GET_CONFIGURATION (REDACTED)
							</p>
							<pre class="mt-1.5 leading-5 text-text-muted"
								>{`[cameras."driveway"]
display_name = "Driveway"
password = "{secret:DRIVEWAY_RTSP_PASS}"

[storage.retention.cameras."driveway"]
continuous_days = 14`}</pre
							>
						</div>

						<div class="mt-auto space-y-2 border-t border-hairline pt-3">
							<p class="text-xs text-text-muted">
								Validate extending Driveway retention to 30 days as a dry-run plan before any write
								flag is enabled.
							</p>
							<Button
								type="button"
								size="sm"
								data-demo-action="run-dry-run-plan"
								onclick={runDryRunPlan}
							>
								<FileDiffIcon class="size-3.5" />
								Run plan_configuration_change
							</Button>
						</div>
					</section>

					<section
						aria-label="Dry-run configuration plan"
						data-demo-mcp-plan-panel
						class="flex flex-col gap-3 rounded-md border border-hairline bg-surface p-5"
					>
						<div class="flex items-center justify-between">
							<h2 class="text-sm font-semibold">2. Server-validated dry-run diff</h2>
							<span class="font-mono text-2xs text-text-faint">
								{planGenerated ? 'PLAN_01J8K9M · REV-15' : 'AWAITING DRY-RUN'}
							</span>
						</div>

						{#if planGenerated}
							<div
								data-demo-mcp-plan="true"
								class="flex flex-1 flex-col gap-3"
								role="status"
								aria-live="polite"
							>
								<div class="grid grid-cols-3 gap-2 text-xs">
									<div class="rounded-sm border border-hairline bg-raised/50 px-3 py-2">
										<p class="font-mono text-2xs text-text-faint">VALIDATION</p>
										<p class="mt-0.5 font-medium text-healthy">0 errors</p>
									</div>
									<div class="rounded-sm border border-hairline bg-raised/50 px-3 py-2">
										<p class="font-mono text-2xs text-text-faint">RECONNECT IMPACT</p>
										<p class="mt-0.5 font-medium text-foreground">Live apply · 0 restarts</p>
									</div>
									<div class="rounded-sm border border-hairline bg-raised/50 px-3 py-2">
										<p class="font-mono text-2xs text-text-faint">CONFIG WRITES</p>
										<p class="mt-0.5 font-medium text-activity">Gated off (dry-run)</p>
									</div>
								</div>

								<pre
									class="flex-1 overflow-auto rounded-sm border border-hairline bg-ground p-3.5 font-mono text-xs leading-6"
									>{`--- config.toml (rev-15)
+++ config.toml (planned)
 [cameras."driveway"]
 display_name = "Driveway"
 password = "{secret:DRIVEWAY_RTSP_PASS}"
 [storage.retention.cameras."driveway"]
-continuous_days = 14
+continuous_days = 30`}</pre
								>

								<p class="flex items-center gap-2 text-xs text-healthy">
									<CheckIcon class="size-3.5 shrink-0" />
									Dry-run succeeded with secrets preserved as references. Nothing written to disk.
								</p>
							</div>
						{:else}
							<div
								class="flex flex-1 items-center justify-center rounded-sm border border-dashed border-hairline bg-raised/30 p-6 text-center text-xs text-text-muted"
							>
								Click <strong class="mx-1 text-foreground">Run plan_configuration_change</strong> to
								preview a server-validated diff without mutating
								<code class="mx-1 font-mono">config.toml</code>.
							</div>
						{/if}
					</section>
				</div>
			{:else}
				<div class="grid h-full grid-cols-[minmax(0,0.95fr)_minmax(0,1.05fr)] gap-4">
					<section
						aria-label="Assistant secret handoff request"
						class="flex flex-col gap-3 rounded-md border border-hairline bg-surface p-5"
					>
						<div class="flex items-center justify-between">
							<h2 class="text-sm font-semibold">AI assistant · Zero passwords in chat</h2>
							<span
								class="inline-flex items-center gap-1 rounded-sm border border-primary/40 bg-primary/10 px-2 py-0.5 font-mono text-2xs text-primary-soft"
							>
								<LockIcon class="size-3" /> LOOPBACK ONLY
							</span>
						</div>

						<div class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-xs">
							<p class="text-2xs tracking-caps text-text-faint">TOOL · REQUEST_SECRET_ENTRY</p>
							<p class="mt-1.5 text-text-muted">
								Requested key: <span class="text-foreground">DRIVEWAY_RTSP_PASS</span>
							</p>
							<p class="mt-1 break-all text-primary-soft">
								http://127.0.0.1:8081/mcp/secret-entry?token=kp_9e4c7a2f18b0
							</p>
							<p class="mt-1.5 text-[11px] text-text-faint">
								Single-use 256-bit token · 180s TTL · Remote proxies rejected (403)
							</p>
						</div>

						<div
							data-demo-mcp-handoff-status
							class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-xs"
						>
							<p class="text-2xs tracking-caps text-text-faint">TOOL · GET_SECRET_ENTRY_STATUS</p>
							{#if handoffCompleted}
								<p class="mt-1.5 font-semibold text-healthy">
									status: "completed" · configured_keys: ["DRIVEWAY_RTSP_PASS"]
								</p>
								<p class="mt-1 text-[11px] text-text-muted">
									Token invalidated immediately · secrets.toml reloaded live · 0 secret values
									returned to assistant.
								</p>
							{:else}
								<p class="mt-1.5 text-activity">
									status: "pending" · waiting for local operator browser submission
								</p>
							{/if}
						</div>

						<p class="mt-auto text-xs leading-5 text-text-muted">
							KeepPeek never accepts raw camera passwords in MCP arguments. The assistant only sees
							key names and completion status.
						</p>
					</section>

					<section
						aria-label="Loopback secret entry page"
						data-demo-secret-entry-form
						class="flex flex-col gap-4 rounded-md border border-hairline bg-surface p-5"
					>
						<div class="flex items-center justify-between border-b border-hairline pb-3">
							<div>
								<p class="font-mono text-2xs tracking-caps text-text-faint">
									127.0.0.1:8081/MCP/SECRET-ENTRY
								</p>
								<h2 class="mt-0.5 text-sm font-semibold">Local Secret Entry Handoff</h2>
							</div>
							<span class="font-mono text-2xs text-text-muted">CHMOD 0600 · ATOMIC</span>
						</div>

						{#if handoffCompleted}
							<div
								role="status"
								class="flex flex-1 flex-col items-center justify-center gap-3 rounded-sm border border-healthy/40 bg-healthy/10 p-6 text-center"
							>
								<span
									class="grid size-10 place-items-center rounded-full bg-healthy/20 text-healthy"
								>
									<CheckIcon class="size-5" />
								</span>
								<p class="text-sm font-semibold text-foreground">
									Saved DRIVEWAY_RTSP_PASS to secrets.toml
								</p>
								<p class="max-w-sm text-xs leading-5 text-text-muted">
									This one-time loopback link is now burned. Your AI assistant can probe cameras
									using <code class="font-mono text-foreground"
										>{'{secret:DRIVEWAY_RTSP_PASS}'}</code
									> without ever seeing the password.
								</p>
							</div>
						{:else}
							<form class="flex flex-1 flex-col gap-4" onsubmit={submitSecretHandoff}>
								<div class="space-y-1.5">
									<label
										for="demo-mcp-secret-value"
										class="block font-mono text-xs font-medium text-foreground"
									>
										DRIVEWAY_RTSP_PASS
									</label>
									<input
										id="demo-mcp-secret-value"
										type="password"
										data-demo-action="secret-input"
										bind:value={secretValue}
										placeholder="Enter camera password locally"
										autocomplete="off"
										class="h-10 w-full rounded-sm border border-hairline-strong bg-raised px-3 font-mono text-sm text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
									/>
									<p class="text-xs text-text-faint">
										Written directly to <code class="font-mono">secrets.toml</code> with owner-only permissions.
										Never echoed or sent to the LLM.
									</p>
								</div>

								<div
									class="mt-auto flex items-center justify-between border-t border-hairline pt-4"
								>
									<span class="font-mono text-2xs text-text-faint">
										CACHE-CONTROL: NO-STORE · X-FRAME-OPTIONS: DENY
									</span>
									<Button
										type="submit"
										size="sm"
										data-demo-action="submit-secret"
										disabled={secretValue.trim().length === 0}
									>
										<KeyRoundIcon class="size-3.5" />
										Save to secrets.toml
									</Button>
								</div>
							</form>
						{/if}
					</section>
				</div>
			{/if}
		</div>
	</section>
</main>
