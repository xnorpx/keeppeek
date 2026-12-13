<script lang="ts">
	import { resolve } from '$app/paths';
	import type { CameraDiagnosisEvidence } from '$lib/health-presentation';
	import type { CameraLoginProbeResult } from '$lib/types';
	import { cameraUiHref, isBatterySleeping } from '$lib/peek-camera';
	import CameraIcon from '@lucide/svelte/icons/camera';
	import ChevronRightIcon from '@lucide/svelte/icons/chevron-right';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import FileTextIcon from '@lucide/svelte/icons/file-text';
	import KeyRoundIcon from '@lucide/svelte/icons/key-round';
	import NetworkIcon from '@lucide/svelte/icons/network';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RouterIcon from '@lucide/svelte/icons/router';
	import CapabilityGate from './CapabilityGate.svelte';

	type Props = {
		evidence: CameraDiagnosisEvidence;
		runtimeConfigSupported?: boolean;
		updatingTransport?: boolean;
		probingLogin?: boolean;
		loginProbeResult?: CameraLoginProbeResult | null;
		loginProbeError?: string | null;
		loginProbeAllowed?: boolean;
		statusMessage?: string | null;
		errorMessage?: string | null;
		onswitchtotcp?: () => void | Promise<void>;
		ontestlogin?: () => void | Promise<void>;
	};

	let {
		evidence,
		runtimeConfigSupported = false,
		updatingTransport = false,
		probingLogin = false,
		loginProbeResult = null,
		loginProbeError = null,
		loginProbeAllowed = true,
		statusMessage = null,
		errorMessage = null,
		onswitchtotcp,
		ontestlogin
	}: Props = $props();

	let primaryMessage = $derived(
		evidence.camera.detail ??
			evidence.relatedIssues[0]?.message ??
			evidence.camera.last_error ??
			'Camera health evidence is unavailable'
	);
	let dimensions = $derived(evidence.camera.dimensions ?? null);
	let sleeping = $derived(isBatterySleeping(evidence.camera));
	let deviceUrl = $derived(cameraUiHref(evidence.camera));
	let configuredStreams = $derived(
		evidence.camera.configured_profiles.map((profile) => profile.stream).join(' + ') ||
			'profiles unavailable'
	);

	function cameraHref(): string {
		return `${resolve('/camera')}?camera=${encodeURIComponent(evidence.camera.id)}`;
	}

	function formatCounter(value: number | null): string {
		return value === null ? 'Unavailable' : new Intl.NumberFormat().format(value);
	}

	function cameraCountLabel(value: number): string {
		return `${value} ${value === 1 ? 'camera' : 'cameras'}`;
	}

	function formatObservationTime(value: number | null): string {
		return value === null ? 'No stream report available' : new Date(value).toLocaleString();
	}

	function stateClasses(): string {
		if (evidence.camera.state === 'healthy') return 'border-healthy/40 bg-healthy/10 text-healthy';
		if (
			evidence.camera.state === 'degraded' ||
			evidence.camera.state === 'stale' ||
			evidence.camera.state === 'reconnecting'
		) {
			return 'border-activity/50 bg-activity/10 text-activity';
		}
		if (evidence.camera.state === 'offline') return 'border-live/40 bg-live/10 text-live-text';
		return 'border-hairline-strong bg-raised text-text-muted';
	}

	function evidenceBorderClass(): string {
		if (evidence.camera.state === 'healthy') return 'border-healthy/40';
		if (
			evidence.camera.state === 'degraded' ||
			evidence.camera.state === 'stale' ||
			evidence.camera.state === 'reconnecting'
		) {
			return 'border-activity/50';
		}
		if (evidence.camera.state === 'offline') return 'border-live/40';
		return 'border-hairline-strong';
	}

	function evidenceHeaderBgClass(): string {
		if (evidence.camera.state === 'healthy') return 'bg-healthy/5';
		if (
			evidence.camera.state === 'degraded' ||
			evidence.camera.state === 'stale' ||
			evidence.camera.state === 'reconnecting'
		) {
			return 'bg-activity/10';
		}
		if (evidence.camera.state === 'offline') return 'bg-live/10';
		return 'bg-raised/40';
	}

	function evidenceValueClass(label: string): string {
		if (label === 'CURRENT') return 'text-healthy';
		if (label === 'MISSING') return 'text-live-text';
		if (label === 'NOT REQUESTED') return 'text-activity';
		return 'text-text-muted';
	}

	function evidenceLabel(value: boolean | null | undefined): string {
		if (value === true) return 'CURRENT';
		if (value === false) return 'MISSING';
		return 'UNKNOWN';
	}

	let transportValue = $derived(
		sleeping ? 'SLEEPING' : evidenceLabel(dimensions?.transport_connected)
	);
	let framesValue = $derived(sleeping ? 'SLEEPING' : evidenceLabel(dimensions?.frames_fresh));
	let decodableValue = $derived(sleeping ? 'SLEEPING' : evidenceLabel(dimensions?.decodable));
	let recordingValue = $derived(recordingLabel());

	function recordingLabel(): string {
		if (dimensions?.recording_requested === false) return 'NOT REQUESTED';
		if (dimensions?.recording_requested !== true) return 'UNKNOWN';
		return evidenceLabel(dimensions.recording_progressing);
	}

	function formatAgeMs(value: number | null | undefined): string {
		if (value === null || value === undefined) return 'Unavailable';
		if (value < 1_000) return `${value} ms`;
		return `${Math.round(value / 1_000)}s ago`;
	}
</script>

<div data-desktop-camera-diagnosis>
	<header
		data-camera-diagnosis-context
		class="flex min-h-[52px] flex-wrap items-center gap-3 border-b border-hairline bg-surface px-4 py-2 md:h-[52px] md:px-5 md:py-0"
	>
		<a
			href={resolve('/system-health')}
			class="text-sm leading-4 text-text-muted"
			aria-label="Back to Health"
		>
			Health
		</a>
		<ChevronRightIcon class="size-3 shrink-0 text-text-faint" strokeWidth={1.75} />
		<h1 class="truncate text-xl leading-6 font-semibold">{evidence.camera.name}</h1>
		<span class="rounded-full border px-2.5 py-1 font-mono text-2xs uppercase {stateClasses()}"
			>{sleeping ? 'Sleeping' : evidence.camera.state}</span
		>
		<p
			class="hidden truncate font-mono text-xs leading-[14px] tracking-caps text-text-faint uppercase lg:block"
		>
			{evidence.camera.ip} · {evidence.camera.manufacturer ?? 'Unknown manufacturer'}
			{evidence.camera.model ?? ''} · {configuredStreams}
		</p>
		<div class="ml-auto flex flex-wrap gap-2">
			<a
				href={cameraHref()}
				class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium"
			>
				<CameraIcon class="size-3.5" /> Open camera page
			</a>
			<button
				type="button"
				class="inline-flex h-8 items-center gap-2 rounded-sm border border-transparent bg-primary px-3 text-xs font-semibold text-on-primary disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
				disabled
				title="The server does not expose a camera retry command"
			>
				<RefreshCwIcon class="size-3.5" /> Retry now
			</button>
		</div>
	</header>

	{#if errorMessage}<p
			class="mx-4 mt-4 rounded-sm border border-live/40 bg-live/5 px-3 py-2 text-xs text-live-text md:mx-6"
			role="alert"
		>
			{errorMessage}
		</p>{/if}
	{#if statusMessage}<p
			class="mx-4 mt-4 rounded-sm border border-healthy/40 bg-healthy/5 px-3 py-2 text-xs text-text-muted md:mx-6"
			role="status"
		>
			{statusMessage}
		</p>{/if}

	<div
		data-camera-diagnosis-body
		class="grid items-start gap-4 p-4 md:p-6 lg:grid-cols-[minmax(0,1fr)_minmax(320px,420px)] lg:gap-6 xl:grid-cols-[840px_464px]"
	>
		<div class="min-w-0 space-y-5">
			<section
				class="overflow-hidden rounded-lg border bg-surface xl:h-[197px] {evidenceBorderClass()}"
				aria-labelledby="diagnosis-heading"
			>
				<header
					class="min-h-[105px] border-b border-hairline px-5 py-[18px] {evidenceHeaderBgClass()}"
				>
					<p class="font-mono text-2xs tracking-caps text-foreground">
						SERVER-OBSERVED CAMERA EVIDENCE
					</p>
					<h2 id="diagnosis-heading" class="mt-1 text-lg font-semibold text-foreground">
						{primaryMessage}
					</h2>
					<p class="mt-1 text-xs leading-5 text-text-muted">
						Reason {evidence.camera.reason ?? 'unknown'} · Latest report {formatObservationTime(
							evidence.latestStreamReportAtMs
						)}
					</p>
				</header>
				<dl class="grid sm:h-[90px] sm:grid-cols-4">
					{#each [['TRANSPORT', transportValue], ['FRAMES', framesValue], ['DECODABLE', decodableValue], ['RECORDING', recordingValue]] as const as [label, value], index (label)}
						<div
							class="border-hairline px-4 py-3 {index < 3
								? 'border-b sm:border-r sm:border-b-0'
								: ''}"
						>
							<dt class="font-mono text-2xs tracking-caps text-text-faint">{label}</dt>
							<dd class="mt-1 text-sm font-medium {evidenceValueClass(value)}">
								{value}
							</dd>
						</div>
					{/each}
				</dl>
			</section>

			<section
				class="overflow-hidden rounded-lg border border-hairline bg-surface xl:min-h-[457px]"
				aria-labelledby="steps-heading"
			>
				<header
					class="flex h-[57px] flex-wrap items-center justify-between gap-2 border-b border-hairline px-5"
				>
					<h2 id="steps-heading" class="text-lg font-semibold">Try in this order</h2>
					<span class="font-mono text-2xs tracking-caps text-text-faint"
						>CHEAPEST EVIDENCE FIRST</span
					>
				</header>
				<ol class="divide-y divide-hairline">
					<li
						class="grid min-h-[95px] gap-3 px-5 py-4 sm:grid-cols-[24px_minmax(0,1fr)_auto] sm:items-start"
					>
						<span
							class="grid size-6 place-items-center rounded-full border border-hairline-strong bg-raised font-mono text-2xs"
							>1</span
						>
						<div>
							<h3 class="text-lg leading-5 font-semibold">Open the camera on this network</h3>
							<p class="mt-1 text-sm leading-[19px] text-text-muted">
								Confirms power and address before changing KeepPeek configuration.
							</p>
						</div>
						{#if deviceUrl}
							<!-- eslint-disable svelte/no-navigation-without-resolve -->
							<a
								href={deviceUrl}
								target="_blank"
								rel="noreferrer"
								class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium"
							>
								<ExternalLinkIcon class="size-3.5" /> Open {evidence.camera.ip}
							</a>
							<!-- eslint-enable svelte/no-navigation-without-resolve -->
						{:else}
							<span
								class="inline-flex h-8 items-center rounded-sm border border-hairline bg-raised px-3 text-xs text-text-muted"
							>
								No web UI
							</span>
						{/if}
					</li>
					<li
						class="grid min-h-[95px] gap-3 px-5 py-4 sm:grid-cols-[24px_minmax(0,1fr)_auto] sm:items-start"
					>
						<span
							class="grid size-6 place-items-center rounded-full border border-hairline-strong bg-raised font-mono text-2xs"
							>2</span
						>
						<div class="min-w-0">
							<h3 class="text-lg leading-5 font-semibold">Test the configured login</h3>
							<p class="mt-1 text-sm leading-[19px] text-text-muted">
								{loginProbeAllowed
									? 'Checks saved camera credentials on the server without exposing secrets.'
									: 'Administrator role required to run a saved-credential login check.'}
							</p>
							{#if loginProbeError}
								<p
									class="mt-2 rounded-sm border border-live/40 bg-live/5 px-2.5 py-1.5 text-xs text-live-text"
									role="alert"
									data-login-probe-result="error"
								>
									{loginProbeError}
								</p>
							{:else if loginProbeResult}
								<p
									class="mt-2 rounded-sm border px-2.5 py-1.5 text-xs {loginProbeResult.ok
										? 'border-healthy/40 bg-healthy/10 text-healthy'
										: 'border-live/40 bg-live/5 text-live-text'}"
									role={loginProbeResult.ok ? 'status' : 'alert'}
									data-login-probe-result={loginProbeResult.ok ? 'ok' : 'failed'}
								>
									<span class="font-mono uppercase">
										{loginProbeResult.ok
											? `${loginProbeResult.method} OK`
											: (loginProbeResult.failure_kind ?? 'failed')}
									</span>
									· {loginProbeResult.summary}
								</p>
							{/if}
						</div>
						<button
							type="button"
							class="inline-flex h-8 items-center gap-2 rounded-sm border border-transparent bg-primary px-3 text-xs font-semibold text-on-primary disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
							disabled={probingLogin || !loginProbeAllowed || ontestlogin === undefined}
							onclick={() => void ontestlogin?.()}
						>
							<KeyRoundIcon class="size-3.5" />
							{probingLogin ? 'Testing login' : loginProbeAllowed ? 'Test login' : 'Admin required'}
						</button>
					</li>
					<li
						class="grid min-h-[114px] gap-3 px-5 py-4 sm:grid-cols-[24px_minmax(0,1fr)_auto] sm:items-start {evidence.canSuggestTcp
							? 'bg-activity/5'
							: ''}"
					>
						<span
							class="grid size-6 place-items-center rounded-full border border-hairline-strong bg-raised font-mono text-2xs"
							>3</span
						>
						<div>
							<h3 class="text-lg leading-5 font-semibold">
								{evidence.canSuggestTcp ? 'Test TCP transport' : 'Review transport and ports'}
							</h3>
							<p class="mt-1 text-sm leading-[19px] text-text-muted">
								{evidence.canSuggestTcp
									? 'The current camera setting is UDP. This action changes transport only.'
									: `The current camera setting is ${evidence.camera.transport ?? 'unavailable'}; health does not justify a transport change.`}
							</p>
						</div>
						{#if evidence.canSuggestTcp}
							{#if runtimeConfigSupported}
								<button
									type="button"
									class="inline-flex h-8 items-center gap-2 rounded-sm border border-transparent bg-primary px-3 text-xs font-semibold text-on-primary disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
									disabled={updatingTransport || onswitchtotcp === undefined}
									onclick={() => void onswitchtotcp?.()}
								>
									<NetworkIcon class="size-3.5" />
									{updatingTransport ? 'Saving' : 'Test TCP'}
								</button>
							{:else}
								<CapabilityGate action="Test TCP" capability="keeppeek.runtime-config.v1" />
							{/if}
						{:else}
							<a
								href={cameraHref()}
								class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium"
								><RouterIcon class="size-3.5" /> Review settings</a
							>
						{/if}
					</li>
					<li
						class="grid min-h-[94px] gap-3 px-5 py-4 sm:grid-cols-[24px_minmax(0,1fr)_auto] sm:items-start"
					>
						<span
							class="grid size-6 place-items-center rounded-full border border-hairline-strong bg-raised font-mono text-2xs"
							>4</span
						>
						<div>
							<h3 class="text-lg leading-5 font-semibold">Inspect redacted logs</h3>
							<p class="mt-1 text-sm leading-[19px] text-text-muted">
								Use browser/server logs only after the direct device checks above.
							</p>
						</div>
						<a
							href={resolve('/settings/logs')}
							class="inline-flex h-8 items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium"
							><FileTextIcon class="size-3.5" /> Open logs</a
						>
					</li>
				</ol>
			</section>
		</div>

		<aside class="min-w-0 space-y-5" aria-label="Diagnosis evidence summary">
			<section
				class="min-h-[279px] rounded-lg border border-hairline bg-surface p-[18px] xl:h-[279px]"
				aria-labelledby="stream-evidence-heading"
			>
				<h2 id="stream-evidence-heading" class="flex items-center gap-2 text-base font-semibold">
					<NetworkIcon class="size-4" /> Stream evidence
				</h2>
				<dl class="mt-3 divide-y divide-hairline border-y border-hairline text-xs">
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Drops</dt>
						<dd class="font-mono">{formatCounter(evidence.drops)}</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Errors</dt>
						<dd class="font-mono">{formatCounter(evidence.errors)}</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Configured profiles</dt>
						<dd class="font-mono">{evidence.camera.configured_profiles.length}</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Fresh video streams</dt>
						<dd class="font-mono">{dimensions?.fresh_video_streams ?? 'Unknown'}</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Decodable video streams</dt>
						<dd class="font-mono">{dimensions?.decodable_video_streams ?? 'Unknown'}</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Recording progress age</dt>
						<dd class="font-mono">{formatAgeMs(dimensions?.recording_progress_age_ms)}</dd>
					</div>
				</dl>
			</section>

			<section
				class="min-h-[185px] rounded-lg border border-hairline bg-surface p-[18px] xl:h-[185px]"
				aria-labelledby="scope-heading"
			>
				<h2 id="scope-heading" class="flex items-center gap-2 text-base font-semibold">
					<RouterIcon class="size-4" /> Is anything else affected?
				</h2>
				<div class="mt-3 space-y-2 text-xs text-text-muted">
					<p class="flex items-center gap-2">
						<span class="size-1.5 rounded-full bg-healthy"></span>{cameraCountLabel(
							evidence.reportingNormally
						)} currently {evidence.reportingNormally === 1 ? 'is' : 'are'} healthy
					</p>
					<p class="flex items-center gap-2">
						<span
							class="size-1.5 rounded-full {evidence.otherUnhealthyCameras === 0
								? 'bg-healthy'
								: 'bg-activity'}"
						></span>{#if evidence.otherUnhealthyCameras === 0}All other cameras are healthy{:else}{cameraCountLabel(
								evidence.otherUnhealthyCameras
							)} other than this one {evidence.otherUnhealthyCameras === 1 ? 'is' : 'are'} not healthy{/if}
					</p>
				</div>
			</section>

			<section
				class="min-h-[130px] rounded-lg border border-hairline bg-surface p-[18px] xl:h-[130px]"
				aria-labelledby="impact-heading"
			>
				<p class="font-mono text-2xs tracking-caps text-text-faint">RECORDING IMPACT</p>
				<h2 id="impact-heading" class="mt-1 text-base font-semibold">{recordingLabel()}</h2>
				<p class="mt-1 text-xs leading-5 text-text-muted">
					{dimensions?.recording_requested === false
						? 'Recording is not requested for this camera.'
						: `Latest writer progress: ${formatAgeMs(dimensions?.recording_progress_age_ms)}.`}
				</p>
			</section>
		</aside>
	</div>
</div>
