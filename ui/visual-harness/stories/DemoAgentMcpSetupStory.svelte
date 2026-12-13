<script lang="ts">
	import DesktopPaperRail from '$lib/components/DesktopPaperRail.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import BotIcon from '@lucide/svelte/icons/bot';
	import CheckIcon from '@lucide/svelte/icons/check';
	import KeyRoundIcon from '@lucide/svelte/icons/key-round';
	import LockIcon from '@lucide/svelte/icons/lock';
	import PlayIcon from '@lucide/svelte/icons/play';
	import SendIcon from '@lucide/svelte/icons/send';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
	import TerminalIcon from '@lucide/svelte/icons/terminal';
	import { DEMO_MEDIA_FRAMES } from '../demo-media';

	type SetupPhase = 'connect' | 'discover' | 'handoff' | 'review' | 'live';

	let phase = $state<SetupPhase>('connect');
	let promptText = $state('');
	let secretPassword = $state('');

	const step1Done = $derived(phase !== 'connect');
	const step2Done = $derived(phase === 'handoff' || phase === 'review' || phase === 'live');
	const step3Done = $derived(phase === 'review' || phase === 'live');
	const step4Done = $derived(phase === 'live');

	function connectAgent(): void {
		phase = 'discover';
	}

	function sendAgentPrompt(event: SubmitEvent): void {
		event.preventDefault();
		if (promptText.trim().length === 0) return;
		phase = 'handoff';
	}

	function saveLoopbackSecret(event: SubmitEvent): void {
		event.preventDefault();
		if (secretPassword.trim().length === 0) return;
		phase = 'review';
	}

	function approveAndApply(): void {
		phase = 'live';
	}
</script>

<main
	data-paper-scenario="settings.desktop.integrations"
	data-demo-agent-mcp-setup
	data-demo-agent-setup-complete={step4Done ? 'true' : undefined}
	class="flex h-[720px] w-[1280px] overflow-hidden bg-ground text-foreground [font-synthesis:none]"
>
	<DesktopPaperRail active="settings" />

	<section class="flex min-h-0 min-w-0 flex-1 flex-col">
		<header
			class="flex h-14 shrink-0 items-center justify-between border-b border-hairline bg-surface px-5"
		>
			<div class="flex items-center gap-3">
				<span
					class="grid size-8 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
					aria-hidden="true"
				>
					<BotIcon class="size-4" />
				</span>
				<div>
					<h1 class="text-sm font-semibold">Set Up KeepPeek with an AI Agent &amp; MCP</h1>
					<p class="font-mono text-2xs tracking-caps text-text-faint">
						CLAUDE · CODEX · CURSOR · GEMINI · ZERO PASSWORDS IN CHAT
					</p>
				</div>
			</div>

			<div class="flex items-center gap-2">
				<span
					class="inline-flex items-center gap-1.5 rounded-sm border border-hairline bg-raised px-2.5 py-1 font-mono text-2xs text-text-muted"
				>
					<ShieldCheckIcon class="size-3 text-primary-soft" />
					SKILLS/KEEPPEEK-MCP
				</span>
				{#if step1Done}
					<span
						class="inline-flex items-center gap-1.5 rounded-sm border border-healthy/40 bg-healthy/10 px-2.5 py-1 font-mono text-2xs text-healthy"
					>
						<CheckIcon class="size-3" />
						STDIO MCP CONNECTED
					</span>
				{/if}
				{#if step4Done}
					<span
						class="inline-flex items-center gap-1.5 rounded-sm border border-healthy/50 bg-healthy/15 px-2.5 py-1 font-mono text-2xs text-healthy"
					>
						<PlayIcon class="size-3" />
						CAMERA LIVE &amp; RECORDING
					</span>
				{/if}
			</div>
		</header>

		<ol
			data-agent-setup-steps
			aria-label="Agent MCP setup steps"
			class="grid shrink-0 grid-cols-4 gap-2 border-b border-hairline bg-surface/60 px-4 py-2"
		>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-2.5 py-1.5 font-mono text-2xs',
					step1Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: 'border-primary/40 bg-primary/10 text-primary-soft'
				]}
			>
				<span class="font-semibold">1.</span>
				<span>Export skill &amp; connect</span>
				{#if step1Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-2.5 py-1.5 font-mono text-2xs',
					step2Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: step1Done
							? 'border-primary/40 bg-primary/10 text-primary-soft'
							: 'border-hairline bg-raised text-text-faint'
				]}
			>
				<span class="font-semibold">2.</span>
				<span>Discover &amp; match catalog</span>
				{#if step2Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-2.5 py-1.5 font-mono text-2xs',
					step3Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: step2Done
							? 'border-primary/40 bg-primary/10 text-primary-soft'
							: 'border-hairline bg-raised text-text-faint'
				]}
			>
				<span class="font-semibold">3.</span>
				<span>Loopback secret handoff</span>
				{#if step3Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-2.5 py-1.5 font-mono text-2xs',
					step4Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: step3Done
							? 'border-primary/40 bg-primary/10 text-primary-soft'
							: 'border-hairline bg-raised text-text-faint'
				]}
			>
				<span class="font-semibold">4.</span>
				<span>Approve diff &amp; go live</span>
				{#if step4Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
		</ol>

		<div class="grid min-h-0 flex-1 grid-cols-[minmax(0,1.04fr)_minmax(0,0.96fr)] gap-3 p-3">
			<section
				aria-label="AI coding agent conversation"
				data-agent-chat-pane
				class="flex min-h-0 flex-col rounded-md border border-hairline bg-surface p-4"
			>
				<div class="flex items-center justify-between border-b border-hairline pb-2.5">
					<div class="flex items-center gap-2">
						<TerminalIcon class="size-4 text-primary-soft" />
						<div>
							<h2 class="text-xs font-semibold">AI Assistant (MCP Client)</h2>
							<p class="font-mono text-2xs text-text-faint">
								BRIDGE: keeppeek mcp · BUNDLED SKILL LOADED
							</p>
						</div>
					</div>
					<span
						class="rounded-sm border border-hairline bg-raised px-2 py-0.5 font-mono text-2xs text-text-muted"
					>
						0 SECRETS IN CONTEXT
					</span>
				</div>

				<div class="min-h-0 flex-1 space-y-2.5 overflow-y-auto py-3 text-xs">
					{#if phase === 'connect'}
						<div class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-[11px]">
							<p class="text-2xs tracking-caps text-primary-soft">
								1. EXPORT BUNDLED AGENT SKILL
							</p>
							<pre class="mt-1.5 text-foreground"
								>$ keeppeek mcp skill --output ./skills/keeppeek-mcp</pre
							>
						</div>

						<div class="rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-[11px]">
							<p class="text-2xs tracking-caps text-primary-soft">
								2. ADD KEEPPEEK MCP TO CLAUDE / CODEX / CURSOR / GEMINI
							</p>
							<pre class="mt-1.5 leading-5 text-text-muted"
								>{`{
  "mcpServers": {
    "keeppeek": {
      "command": "keeppeek",
      "args": ["mcp"]
    }
  }
}`}</pre
							>
						</div>

						<p class="text-xs leading-5 text-text-muted">
							Once a human Administrator enables <code class="font-mono text-foreground"
								>POST /mcp</code
							> in Settings, your assistant connects over local stdio with secret redaction enforced on
							every tool call.
						</p>
					{:else}
						{#if step2Done}
							<div class="rounded-sm border border-primary/30 bg-primary/10 px-3 py-2">
								<p class="font-mono text-2xs text-primary-soft">YOU</p>
								<p class="mt-1 text-foreground">
									{promptText ||
										'Set up my Reolink camera on 192.0.2.50 with event-boost recording and verify live video.'}
								</p>
							</div>

							<div
								class="space-y-1.5 rounded-sm border border-hairline bg-raised/60 p-3 font-mono text-[11px]"
							>
								<p class="text-2xs tracking-caps text-healthy">
									AGENT TOOL TRACE · ZERO PLAINTEXT CREDENTIALS
								</p>
								<p class="text-text-muted">
									<span class="text-foreground">discover_cameras()</span> → found
									<span class="text-primary-soft">192.0.2.50</span> (ONVIF :8000, HTTP :80)
								</p>
								<p class="text-text-muted">
									<span class="text-foreground">search_camera_catalog("Reolink RLC-810A")</span> →
									backend <span class="text-foreground">reo-proto</span> + stream hints
								</p>
								<p class="text-text-muted">
									<span class="text-foreground">list_secret_keys()</span> →
									<span class="text-activity">FRONT_CAM_PASS missing</span>
								</p>
								<p class="text-text-muted">
									<span class="text-foreground">request_secret_entry(["FRONT_CAM_PASS"])</span> →
									opened single-use loopback link on
									<span class="text-primary-soft">127.0.0.1</span>
								</p>
								{#if step3Done}
									<p class="text-healthy">
										get_secret_entry_status() → status: "completed" (0 bytes exposed)
									</p>
									<p class="text-healthy">
										probe_camera_streams(&#123;secret:FRONT_CAM_PASS&#125;) → VIDEO + KEYFRAME
										VERIFIED
									</p>
								{/if}
								{#if step4Done}
									<p class="text-healthy">
										manage_camera(action: "upsert") → saved rev-16 · get_server_health() → HEALTHY
									</p>
								{/if}
							</div>
						{:else}
							<div class="rounded-sm border border-healthy/30 bg-healthy/10 px-3 py-2.5 text-xs">
								<p class="font-mono text-2xs text-healthy">KEEPPEEK MCP READY</p>
								<p class="mt-1 text-text-muted">
									Skill loaded (<code class="font-mono text-foreground">keeppeek-mcp</code>). Ask
									your assistant to discover, probe, and configure your camera.
								</p>
							</div>
						{/if}
					{/if}
				</div>

				<div class="border-t border-hairline pt-3">
					{#if phase === 'connect'}
						<div class="flex items-center justify-between gap-2">
							<span class="font-mono text-2xs text-text-faint">
								LOCAL STDIO · HUMAN-GATED POST /MCP
							</span>
							<Button
								type="button"
								size="sm"
								data-demo-action="connect-mcp-agent"
								onclick={connectAgent}
							>
								<BotIcon class="size-3.5" />
								Connect agent via keeppeek mcp
							</Button>
						</div>
					{:else if phase === 'discover'}
						<form class="flex items-center gap-2" onsubmit={sendAgentPrompt}>
							<input
								type="text"
								aria-label="Prompt AI agent"
								data-demo-action="agent-prompt-input"
								bind:value={promptText}
								placeholder="Ask your agent to set up a camera..."
								class="h-9 min-w-0 flex-1 rounded-sm border border-hairline-strong bg-raised px-3 text-xs text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							/>
							<Button
								type="submit"
								size="sm"
								data-demo-action="send-agent-prompt"
								disabled={promptText.trim().length === 0}
							>
								<SendIcon class="size-3.5" />
								Send
							</Button>
						</form>
					{:else}
						<p class="font-mono text-2xs text-text-faint">
							{step4Done
								? 'Setup complete: Front Door (192.0.2.50) verified live and recording with event-boost.'
								: step3Done
									? 'Awaiting explicit human approval before calling manage_camera.'
									: 'Waiting for operator to submit FRONT_CAM_PASS in the loopback browser tab.'}
						</p>
					{/if}
				</div>
			</section>

			<section
				aria-label="KeepPeek server and security boundary"
				data-keeppeek-server-pane
				class="flex min-h-0 flex-col rounded-md border border-hairline bg-surface p-4"
			>
				{#if phase === 'connect' || phase === 'discover'}
					<div class="flex items-center justify-between border-b border-hairline pb-2.5">
						<div>
							<p class="font-mono text-2xs tracking-caps text-text-faint">
								KEEPPEEK SERVER · 127.0.0.1:8081
							</p>
							<h2 class="mt-0.5 text-xs font-semibold">Fresh Server · 0 Cameras Configured</h2>
						</div>
						<span
							class="rounded-sm border border-healthy/40 bg-healthy/10 px-2 py-0.5 font-mono text-2xs text-healthy"
						>
							{step1Done ? 'MCP ACTIVE' : 'READY'}
						</span>
					</div>

					<div class="mt-3 space-y-2.5 text-xs">
						<div class="rounded-sm border border-hairline bg-raised/60 p-3">
							<p class="font-mono text-2xs text-text-faint">SECURITY GUARANTEES</p>
							<ul class="mt-2 space-y-1.5 text-text-muted">
								<li>
									• <strong class="text-foreground">Human-gated enable:</strong> MCP stays off until a
									local Administrator confirms.
								</li>
								<li>
									• <strong class="text-foreground">Zero plaintext policy:</strong> raw passwords in MCP
									tool calls are rejected.
								</li>
								<li>
									• <strong class="text-foreground">Verified video proof:</strong> streams must deliver
									H.264/H.265 keyframes before save.
								</li>
								<li>
									• <strong class="text-foreground">Explicit approval:</strong> inspect redacted
									diffs before writing <code class="font-mono">config.toml</code>.
								</li>
							</ul>
						</div>

						<div class="rounded-sm border border-hairline bg-raised/40 p-3 font-mono text-[11px]">
							<p class="text-2xs text-text-faint">CONFIG FILES (SINGLE SOURCE OF TRUTH)</p>
							<p class="mt-1.5 text-foreground"
								>config.toml · settings &amp; &#123;secret:KEY&#125; refs</p
							>
							<p class="mt-1 text-text-muted">secrets.toml · chmod 0600 · live reload</p>
						</div>
					</div>
				{:else if phase === 'handoff'}
					<div class="flex items-center justify-between border-b border-hairline pb-2.5">
						<div>
							<p class="font-mono text-2xs tracking-caps text-primary-soft">
								127.0.0.1:8081/MCP/SECRET-ENTRY
							</p>
							<h2 class="mt-0.5 text-xs font-semibold">Loopback Secret Handoff (Zero Chat Leak)</h2>
						</div>
						<span
							class="inline-flex items-center gap-1 rounded-sm border border-primary/40 bg-primary/10 px-2 py-0.5 font-mono text-2xs text-primary-soft"
						>
							<LockIcon class="size-3" /> CHMOD 0600
						</span>
					</div>

					<form
						data-agent-secret-form
						class="mt-3 flex flex-1 flex-col gap-3"
						onsubmit={saveLoopbackSecret}
					>
						<p class="text-xs leading-5 text-text-muted">
							Your agent requested <code class="font-mono text-foreground">FRONT_CAM_PASS</code>
							using a single-use loopback token (180 s TTL). Remote proxies are rejected with HTTP 403.
						</p>

						<div class="space-y-1.5">
							<label
								for="agent-secret-input"
								class="block font-mono text-2xs font-medium text-foreground"
							>
								FRONT_CAM_PASS (Reolink RLC-810A · 192.0.2.50)
							</label>
							<input
								id="agent-secret-input"
								type="password"
								data-demo-action="agent-secret-input"
								bind:value={secretPassword}
								placeholder="Enter camera password locally"
								autocomplete="off"
								class="h-10 w-full rounded-sm border border-hairline-strong bg-raised px-3 font-mono text-sm text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							/>
							<p class="text-2xs text-text-faint">
								Saved directly to <code class="font-mono">secrets.toml</code> and reloaded live. Never
								returned to the LLM.
							</p>
						</div>

						<div class="mt-auto flex items-center justify-between border-t border-hairline pt-3">
							<span class="font-mono text-2xs text-text-faint">SINGLE-USE · BURNS ON SAVE</span>
							<Button
								type="submit"
								size="sm"
								data-demo-action="agent-save-secret"
								disabled={secretPassword.trim().length === 0}
							>
								<KeyRoundIcon class="size-3.5" />
								Save to secrets.toml
							</Button>
						</div>
					</form>
				{:else if phase === 'review'}
					<div class="flex items-center justify-between border-b border-hairline pb-2.5">
						<div>
							<p class="font-mono text-2xs tracking-caps text-healthy">
								STREAM PROOF VERIFIED · REDACTED PLAN
							</p>
							<h2 class="mt-0.5 text-xs font-semibold">Approve Camera Registration</h2>
						</div>
						<span
							class="rounded-sm border border-healthy/40 bg-healthy/10 px-2 py-0.5 font-mono text-2xs text-healthy"
						>
							VIDEO + KEYFRAME
						</span>
					</div>

					<div data-agent-diff-panel class="mt-3 flex flex-1 flex-col gap-3">
						<div class="grid grid-cols-2 gap-2 font-mono text-2xs">
							<div class="rounded-sm border border-hairline bg-raised/60 px-2.5 py-2">
								<p class="text-text-faint">MAIN STREAM</p>
								<p class="mt-0.5 text-healthy">H.264 3840×2160 · Keyframe OK</p>
							</div>
							<div class="rounded-sm border border-hairline bg-raised/60 px-2.5 py-2">
								<p class="text-text-faint">SUB STREAM</p>
								<p class="mt-0.5 text-healthy">H.264 640×360 · Keyframe OK</p>
							</div>
						</div>

						<pre
							class="flex-1 overflow-auto rounded-sm border border-hairline bg-ground p-3 font-mono text-[11px] leading-5"
							>{`+ [cameras."192.0.2.50"]
+ display_name = "Front Door"
+ backend = "reo-proto"
+ transport = "tcp"
+ username = "{secret:FRONT_CAM_USER}"
+ password = "{secret:FRONT_CAM_PASS}"
+ recording_mode = "event-boost"
+ event_pre_recording_duration_secs = 10`}</pre
						>

						<div class="flex items-center justify-between border-t border-hairline pt-3">
							<span class="font-mono text-2xs text-text-faint">0 RESTARTS · LIVE APPLY</span>
							<Button
								type="button"
								size="sm"
								data-demo-action="agent-approve-apply"
								onclick={approveAndApply}
							>
								<CheckIcon class="size-3.5" />
								Approve &amp; apply plan
							</Button>
						</div>
					</div>
				{:else}
					<div class="flex items-center justify-between border-b border-hairline pb-2.5">
						<div>
							<p class="font-mono text-2xs tracking-caps text-healthy">
								KEEPPEEK DASHBOARD · VERIFIED VIA GET_SERVER_HEALTH
							</p>
							<h2 class="mt-0.5 text-xs font-semibold">Front Door — Live &amp; Recording</h2>
						</div>
						<span
							class="rounded-sm border border-healthy/40 bg-healthy/10 px-2 py-0.5 font-mono text-2xs text-healthy"
						>
							HEALTHY
						</span>
					</div>

					<div
						data-agent-live-card
						class="mt-3 flex flex-1 flex-col justify-between overflow-hidden rounded-md border border-healthy/40 bg-ground"
					>
						<div class="relative aspect-video w-full overflow-hidden bg-black">
							<img
								src={DEMO_MEDIA_FRAMES.frontDoorPerson}
								alt="Front Door camera live in KeepPeek after agent MCP setup"
								class="h-full w-full object-cover"
							/>
							<span
								class="absolute top-2.5 left-2.5 inline-flex items-center gap-1.5 rounded-sm bg-black/75 px-2.5 py-1 font-mono text-2xs text-healthy"
							>
								<span class="size-1.5 rounded-full bg-healthy"></span>
								LIVE WEBRTC · RECORDING (EVENT-BOOST)
							</span>
						</div>
						<div class="grid grid-cols-3 gap-2 p-3 font-mono text-2xs">
							<div class="rounded-sm border border-hairline bg-surface px-2.5 py-1.5">
								<p class="text-text-faint">BACKEND</p>
								<p class="mt-0.5 text-foreground">reo-proto · TCP</p>
							</div>
							<div class="rounded-sm border border-hairline bg-surface px-2.5 py-1.5">
								<p class="text-text-faint">SECRETS</p>
								<p class="mt-0.5 text-healthy">{'{secret:FRONT_CAM_PASS}'}</p>
							</div>
							<div class="rounded-sm border border-hairline bg-surface px-2.5 py-1.5">
								<p class="text-text-faint">CHAT LEAK</p>
								<p class="mt-0.5 text-healthy">0 bytes</p>
							</div>
						</div>
					</div>
				{/if}
			</section>
		</div>
	</section>
</main>
