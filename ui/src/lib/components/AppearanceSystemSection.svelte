<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { useAppearanceState } from '$lib/appearance-context';
	import {
		appearanceSystemEvidence,
		COLOR_SCHEME_OPTIONS,
		deriveAboutSystemStatus,
		formatSupervisorChannelSummary,
		isCheckResultCurrent,
		resolveDisplayTimeZone,
		resolveRemoteUpdateChannel,
		resolveUpdatePolicyChoice,
		UPDATE_POLICY_OPTIONS,
		updateSettingsForPolicy,
		type AboutUpdateBadgeTone,
		type DisplayTimeZonePreference,
		type ThemePreference,
		type UpdatePolicyChoice
	} from '$lib/appearance-system';
	import type {
		CameraCatalogInfo,
		ServerHealthResponse,
		SupervisorUpdateMode,
		UpdateCheckResult
	} from '$lib/types';
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import CircleAlertIcon from '@lucide/svelte/icons/circle-alert';
	import DownloadIcon from '@lucide/svelte/icons/download';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import FileTextIcon from '@lucide/svelte/icons/file-text';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import SunMoonIcon from '@lucide/svelte/icons/sun-moon';
	import ReportBugButton from './ReportBugButton.svelte';

	type UpdateActionFeedback = {
		tone: 'success' | 'error';
		message: string;
	};

	type Props = {
		health: ServerHealthResponse | null;
		healthError?: string | null;
		catalogInfo?: CameraCatalogInfo | null;
		restarting?: boolean;
		timeZoneOverride?: string | null;
		reducedMotionOverride?: boolean | null;
		downloadingDiagnostics?: boolean;
		diagnosticsError?: string | null;
		recordingMaintenanceSupported?: boolean;
		canManageAccess?: boolean;
		updatePolicyBusy?: boolean;
		applyUpdateBusy?: boolean;
		updatePollTimedOut?: boolean;
		updatePolicyFeedback?: UpdateActionFeedback | null;
		applyUpdateFeedback?: UpdateActionFeedback | null;
		onrestart: () => void;
		ondownloaddiagnostics?: () => void | Promise<void>;
		oncheckupdates?: () => Promise<UpdateCheckResult>;
		onSetUpdatePolicy?: (
			channel: 'release' | 'main' | undefined,
			mode: SupervisorUpdateMode
		) => void | Promise<void>;
		onApplyUpdate?: (channel?: 'release' | 'main') => boolean | void | Promise<boolean | void>;
	};

	let {
		health,
		healthError = null,
		catalogInfo = null,
		restarting = false,
		timeZoneOverride,
		reducedMotionOverride,
		downloadingDiagnostics = false,
		diagnosticsError = null,
		recordingMaintenanceSupported = false,
		canManageAccess = true,
		updatePolicyBusy = false,
		applyUpdateBusy = false,
		updatePollTimedOut = false,
		updatePolicyFeedback = null,
		applyUpdateFeedback = null,
		onrestart,
		ondownloaddiagnostics,
		oncheckupdates,
		onSetUpdatePolicy,
		onApplyUpdate
	}: Props = $props();
	const appearance = useAppearanceState();
	let browserTimeZone = $state<string | null>(null);
	let prefersReducedMotion = $state<boolean | null>(null);
	let checkingUpdates = $state(false);
	let updateCheckResult = $state<UpdateCheckResult | null>(null);
	let updateCheckError = $state<string | null>(null);
	let evidence = $derived(appearanceSystemEvidence(health));
	let effectiveBrowserTimeZone = $derived(browserTimeZone ?? appearance.browserTimeZone);
	let resolvedTimeZone = $derived(
		resolveDisplayTimeZone(
			appearance.timeZonePreference,
			evidence.timeZoneName ?? appearance.serverTimeZoneName,
			effectiveBrowserTimeZone
		)
	);
	const displayTimeZoneOptions: ReadonlyArray<{
		value: DisplayTimeZonePreference;
		label: string;
	}> = [
		{ value: 'utc', label: 'UTC' },
		{ value: 'site', label: 'Site' },
		{ value: 'browser', label: 'Browser' }
	];

	onMount(() => {
		browserTimeZone =
			timeZoneOverride === undefined
				? Intl.DateTimeFormat().resolvedOptions().timeZone || null
				: timeZoneOverride;
		prefersReducedMotion =
			reducedMotionOverride === undefined
				? window.matchMedia('(prefers-reduced-motion: reduce)').matches
				: reducedMotionOverride;
	});

	function formatDuration(seconds: number | null): string {
		if (seconds === null) return 'Unavailable';
		const days = Math.floor(seconds / 86_400);
		const hours = Math.floor((seconds % 86_400) / 3_600);
		const minutes = Math.floor((seconds % 3_600) / 60);
		if (days > 0) return `${days}d ${hours}h ${minutes}m`;
		if (hours > 0) return `${hours}h ${minutes}m`;
		return `${minutes}m`;
	}

	function formatCheckedAt(unixMs: number | null): string | null {
		if (unixMs === null) return null;
		return new Date(unixMs).toLocaleString();
	}

	function badgeToneClass(tone: AboutUpdateBadgeTone): string {
		if (tone === 'healthy') return 'border-healthy/45 bg-healthy/10 text-healthy-text';
		if (tone === 'accent') return 'border-primary/45 bg-primary/10 text-primary-soft';
		if (tone === 'warning') return 'border-activity/50 bg-activity/10 text-activity-text';
		if (tone === 'danger') return 'border-live/50 bg-live/10 text-live-text';
		return 'border-hairline-strong bg-surface text-text-muted';
	}

	async function runUpdateCheck(): Promise<void> {
		if (!oncheckupdates || checkingUpdates) return;
		checkingUpdates = true;
		updateCheckError = null;
		try {
			updateCheckResult = await oncheckupdates();
		} catch (cause) {
			updateCheckError = cause instanceof Error ? cause.message : 'Unable to check for updates.';
		} finally {
			checkingUpdates = false;
		}
	}

	async function selectUpdatePolicy(policy: UpdatePolicyChoice): Promise<void> {
		if (
			!onSetUpdatePolicy ||
			!canManageAccess ||
			updatePolicyBusy ||
			applyUpdateBusy ||
			policy === selectedUpdatePolicy
		) {
			return;
		}
		const next = updateSettingsForPolicy(policy);
		updateCheckResult = null;
		updateCheckError = null;
		await onSetUpdatePolicy(next.channel, next.mode);
	}

	async function triggerApplyUpdate(): Promise<void> {
		if (
			!onApplyUpdate ||
			!canManageAccess ||
			applyUpdateBusy ||
			updatePolicyBusy ||
			!canApplyUpdate
		) {
			return;
		}
		updateCheckError = null;
		const applied = await onApplyUpdate(currentRemoteChannel);
		if (applied !== false) {
			updateCheckResult = null;
		}
	}

	const themeOptions: Array<{ value: ThemePreference; label: string }> = [
		{ value: 'dark', label: 'Dark' },
		{ value: 'light', label: 'Light' },
		{ value: 'system', label: 'Match system' }
	];
	let activeColorSchemeLabel = $derived(
		COLOR_SCHEME_OPTIONS.find((option) => option.id === appearance.colorScheme)?.label ??
			'KeepPeek Paper'
	);

	function handleColorSchemeKeydown(event: KeyboardEvent, currentIndex: number): void {
		const isNext = event.key === 'ArrowDown' || event.key === 'ArrowRight';
		const isPrevious = event.key === 'ArrowUp' || event.key === 'ArrowLeft';
		if (!isNext && !isPrevious) return;
		event.preventDefault();
		const count = COLOR_SCHEME_OPTIONS.length;
		const nextIndex = isNext ? (currentIndex + 1) % count : (currentIndex - 1 + count) % count;
		const nextOption = COLOR_SCHEME_OPTIONS[nextIndex];
		if (!nextOption) return;
		appearance.setColorScheme(nextOption.id);
		const radiogroup = (event.currentTarget as HTMLElement | null)?.closest('[role="radiogroup"]');
		radiogroup
			?.querySelector<HTMLButtonElement>(`[data-color-scheme-option="${nextOption.id}"]`)
			?.focus();
	}
	let activeUpdateCheckResult = $derived(
		isCheckResultCurrent(updateCheckResult, evidence.supervisor) ? updateCheckResult : null
	);
	let about = $derived(deriveAboutSystemStatus(health, activeUpdateCheckResult, checkingUpdates));
	let controlsLockedByTransition = $derived(about.isTransitioning && !updatePollTimedOut);
	let channelDisplay = $derived(formatSupervisorChannelSummary(evidence.supervisor));
	let currentRemoteChannel = $derived(resolveRemoteUpdateChannel(evidence.supervisor));
	let selectedUpdatePolicy = $derived(resolveUpdatePolicyChoice(evidence.supervisor));
	let selectedPolicyOption = $derived(
		UPDATE_POLICY_OPTIONS.find((option) => option.id === selectedUpdatePolicy) ?? null
	);
	let canApplyUpdate = $derived(
		Boolean(
			onApplyUpdate &&
			evidence.supervisor?.supervised &&
			!about.requiresFreshInstall &&
			(about.updateAvailable || about.isStaged || applyUpdateBusy)
		)
	);
	let lastCheckedLabel = $derived(
		formatCheckedAt(
			activeUpdateCheckResult?.checked_at_unix_ms ??
				evidence.supervisor?.last_checked_unix_ms ??
				null
		)
	);
</script>

<section
	id="appearance"
	class="scroll-mt-4 overflow-hidden rounded-md border border-hairline bg-surface"
	aria-labelledby="appearance-system-heading"
>
	<header class="flex flex-wrap items-end justify-between gap-4 border-b border-hairline px-5 py-5">
		<div class="max-w-2xl">
			<p class="font-mono text-2xs tracking-caps text-primary-soft">APPEARANCE · SYSTEM · LOGS</p>
			<h2 id="appearance-system-heading" class="mt-1 text-xl font-semibold">
				Appearance, system, and diagnostics
			</h2>
			<p class="mt-1 text-sm leading-6 text-text-muted">
				Theme and display time zone are stored in this browser. Server timezone, active
				configuration path, supervisor channel, and update checks come from live server health.
			</p>
		</div>
		{#if health}
			<span
				class="rounded-full border border-activity/45 bg-activity/5 px-3 py-1 font-mono text-2xs tracking-caps text-text-muted"
			>
				PRE-1.0 · {health.version}
			</span>
		{/if}
	</header>

	<div class="grid lg:grid-cols-3">
		<article class="space-y-4 border-b border-hairline p-5 lg:border-r lg:border-b-0">
			<h3 class="flex items-center gap-2 text-base font-semibold">
				<SunMoonIcon class="size-4" /> Appearance & time
			</h3>
			<div>
				<p class="font-mono text-2xs tracking-caps text-text-faint">THEME</p>
				<div
					class="mt-2 grid grid-cols-3 overflow-hidden rounded-sm border border-hairline-strong"
					role="group"
					aria-label="Theme preference"
				>
					{#each themeOptions as option (option.value)}
						<button
							type="button"
							class="h-9 border-r border-hairline text-xs last:border-r-0 max-md:min-h-11 {appearance.preference ===
							option.value
								? 'bg-primary font-semibold text-on-primary'
								: 'bg-raised text-text-muted'}"
							aria-pressed={appearance.preference === option.value}
							onclick={() => appearance.setPreference(option.value)}
						>
							{option.label}
						</button>
					{/each}
				</div>
				<p class="mt-2 text-xs text-text-faint">
					Effective theme: {appearance.effectiveTheme} ({activeColorSchemeLabel}). Video surfaces
					stay dark in all modes and schemes.
				</p>
			</div>

			<div>
				<p class="font-mono text-2xs tracking-caps text-text-faint">COLOR SCHEME</p>
				<div class="mt-2 space-y-1.5" role="radiogroup" aria-label="Color scheme">
					{#each COLOR_SCHEME_OPTIONS as scheme, index (scheme.id)}
						{const selected = $derived(appearance.colorScheme === scheme.id)}
						{const swatch = $derived(scheme.swatches[appearance.effectiveTheme])}
						<button
							type="button"
							role="radio"
							aria-checked={selected}
							tabindex={selected ? 0 : -1}
							data-color-scheme-option={scheme.id}
							class="flex w-full items-center justify-between gap-3 rounded-sm border px-3 py-2 text-left transition-colors max-md:min-h-11 {selected
								? 'border-primary bg-primary/10 text-text'
								: 'border-hairline bg-raised text-text-muted hover:border-hairline-strong hover:text-text'}"
							onclick={() => appearance.setColorScheme(scheme.id)}
							onkeydown={(event) => handleColorSchemeKeydown(event, index)}
						>
							<span class="min-w-0">
								<span class="block text-xs font-semibold text-text">{scheme.label}</span>
								<span class="block truncate text-2xs text-text-faint">{scheme.description}</span>
							</span>
							<span class="flex shrink-0 items-center gap-1" aria-hidden="true">
								<span
									class="size-3.5 rounded-xs border border-hairline-strong"
									style:background-color={swatch.ground}
								></span>
								<span
									class="size-3.5 rounded-xs border border-hairline-strong"
									style:background-color={swatch.surface}
								></span>
								<span
									class="size-3.5 rounded-xs border border-hairline-strong"
									style:background-color={swatch.primary}
								></span>
							</span>
						</button>
					{/each}
				</div>
			</div>

			<div>
				<p class="font-mono text-2xs tracking-caps text-text-faint">DISPLAY TIME ZONE</p>
				<div
					class="mt-2 grid grid-cols-3 overflow-hidden rounded-sm border border-hairline-strong"
					role="group"
					aria-label="Display time zone"
				>
					{#each displayTimeZoneOptions as option (option.value)}
						<button
							type="button"
							data-display-timezone-option={option.value}
							class="h-9 border-r border-hairline text-xs last:border-r-0 max-md:min-h-11 {appearance.timeZonePreference ===
							option.value
								? 'bg-primary font-semibold text-on-primary'
								: 'bg-raised text-text-muted'}"
							aria-pressed={appearance.timeZonePreference === option.value}
							onclick={() => appearance.setTimeZonePreference(option.value)}
						>
							{option.label}
						</button>
					{/each}
				</div>
				<p class="mt-2 text-xs text-text-faint" data-display-timezone-summary>
					Active display time zone: <span class="font-mono text-text-muted"
						>{resolvedTimeZone.label}</span
					>.
					{#if resolvedTimeZone.fallbackReason}
						{resolvedTimeZone.fallbackReason}
					{/if}
				</p>
			</div>

			<dl class="divide-y divide-hairline border-y border-hairline text-xs">
				<div class="py-3">
					<div class="flex justify-between gap-3">
						<dt class="text-text-muted">Server time zone</dt>
						<dd class="font-mono {evidence.timeZone ? '' : 'text-text-faint'}">
							{evidence.timeZone ?? 'Unavailable'}
						</dd>
					</div>
					<p class="mt-1 text-text-faint">
						{#if evidence.timeZone}
							Browser reports {browserTimeZone ?? 'unavailable'}.
						{:else}
							Browser reports {browserTimeZone ?? 'unavailable'}; server health is unavailable.
						{/if}
					</p>
				</div>
				<div class="flex justify-between gap-3 py-3">
					<dt class="text-text-muted">Language</dt>
					<dd class="font-mono">{evidence.language} only</dd>
				</div>
				<div class="flex justify-between gap-3 py-3">
					<dt class="text-text-muted">Browser reduced motion</dt>
					<dd class="font-mono">
						{prefersReducedMotion === null
							? 'Unavailable'
							: prefersReducedMotion
								? 'Reduce'
								: 'No preference'}
					</dd>
				</div>
			</dl>
			<p class="text-xs leading-5 text-text-faint">
				Keep and Events display timestamps in your selected time zone while storage and APIs remain
				UTC. Shared guest links always use UTC. Activity Analytics week-start is configured under
				[analytics] and on the Activity page.
			</p>
		</article>

		<article
			id="system"
			class="scroll-mt-4 space-y-4 border-b border-hairline p-5 lg:border-r lg:border-b-0"
		>
			<h3 class="flex items-center gap-2 text-base font-semibold">
				<ActivityIcon class="size-4" /> System & updates
			</h3>
			{#if healthError && !health}
				<p
					class="rounded-sm border border-activity/45 bg-activity/5 px-3 py-2.5 text-xs text-text-muted"
				>
					{healthError}
				</p>
			{/if}
			<div
				class="space-y-2.5 rounded-sm border border-hairline bg-raised/60 p-3"
				data-about-keeppeek
			>
				<div class="flex flex-wrap items-center justify-between gap-2">
					<h4 class="font-mono text-2xs tracking-caps text-text-faint">ABOUT KEEPPEEK</h4>
					<span
						data-update-status-badge
						data-update-status={about.badge.kind}
						class="inline-flex items-center rounded-full border px-2 py-0.5 font-mono text-2xs tracking-caps {badgeToneClass(
							about.badge.tone
						)}"
					>
						{about.badge.label}
					</span>
				</div>
				<dl class="divide-y divide-hairline border-t border-hairline text-xs">
					<div class="flex justify-between gap-3 py-2">
						<dt class="text-text-muted">Version</dt>
						<dd class="text-right font-mono">{about.runningVersion ?? 'Unavailable'}</dd>
					</div>
					{#if about.buildChannelLabel}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Build channel</dt>
							<dd class="text-right font-mono">{about.buildChannelLabel}</dd>
						</div>
					{/if}
					{#if about.shortCommitSha}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Commit</dt>
							<dd class="text-right font-mono" title={about.commitSha ?? undefined}>
								{about.shortCommitSha}
							</dd>
						</div>
					{/if}
					{#if about.buildSeq !== null}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Build</dt>
							<dd class="text-right font-mono">#{about.buildSeq}</dd>
						</div>
					{/if}
					{#if about.supervisorVersion}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Supervisor</dt>
							<dd class="text-right font-mono">{about.supervisorVersion}</dd>
						</div>
					{/if}
					{#if about.runningSlot}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Active slot</dt>
							<dd class="max-w-[65%] text-right font-mono break-all">{about.runningSlot}</dd>
						</div>
					{/if}
					{#if about.runnerProtocolVersion !== null}
						<div class="flex justify-between gap-3 py-2">
							<dt class="text-text-muted">Runner protocol</dt>
							<dd class="text-right font-mono">v{about.runnerProtocolVersion}</dd>
						</div>
					{/if}
				</dl>
				{#if about.requiresFreshInstall}
					<div
						role="alert"
						data-installer-required-notice
						class="rounded-sm border border-activity/50 bg-activity/10 px-3 py-2 text-xs leading-5"
					>
						<p class="text-activity-text font-medium">Windows installer update required</p>
						<p class="mt-1 text-text-muted">
							{about.breakingReason ??
								'This update includes a breaking runner or supervisor change and requires the Windows installer.'}
						</p>
						{#if about.installerUrl}
							<a
								href={about.installerUrl}
								target="_blank"
								rel="noopener noreferrer"
								class="mt-1.5 inline-flex items-center gap-1 font-medium text-primary-soft underline underline-offset-2 hover:text-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							>
								Download Windows installer <ExternalLinkIcon class="size-3" />
							</a>
						{/if}
					</div>
				{:else if about.badge.kind === 'error' && about.lastError}
					<p class="text-xs leading-5 text-live-text" role="alert">{about.lastError}</p>
				{:else if about.badge.kind === 'update-available' && about.targetSummary && !activeUpdateCheckResult}
					<p class="text-xs leading-5 text-primary-soft">Available: {about.targetSummary}</p>
				{:else if about.badge.detail && (about.badge.kind === 'checking' || about.badge.kind === 'downloading' || about.badge.kind === 'staged' || about.badge.kind === 'applying')}
					<p class="text-xs leading-5 text-text-muted" role="status">{about.badge.detail}</p>
				{/if}
			</div>

			<dl class="divide-y divide-hairline border-y border-hairline text-xs">
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Host</dt>
					<dd class="font-mono">{evidence.system.hostName ?? 'Unavailable'}</dd>
				</div>
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Operating system</dt>
					<dd class="font-mono">{evidence.system.operatingSystem ?? 'Unavailable'}</dd>
				</div>
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Process</dt>
					<dd class="font-mono">{evidence.system.processName ?? 'Unavailable'}</dd>
				</div>
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Uptime</dt>
					<dd class="font-mono">{formatDuration(evidence.system.uptimeSeconds)}</dd>
				</div>
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Update channel</dt>
					<dd class="text-right font-mono {channelDisplay.muted ? 'text-text-faint' : ''}">
						{channelDisplay.label}
					</dd>
				</div>
				{#if evidence.supervisor?.pending_version}
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Staged update</dt>
						<dd class="font-mono text-primary-soft">{evidence.supervisor.pending_version}</dd>
					</div>
				{/if}
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Config file</dt>
					<dd
						class="max-w-[65%] text-right font-mono break-all {evidence.configFilePath
							? ''
							: 'text-text-faint'}"
					>
						{evidence.configFilePath ?? (health ? 'Not backed by config.toml' : 'Unavailable')}
					</dd>
				</div>
				{#if catalogInfo}
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Camera catalog</dt>
						<dd class="font-mono">{catalogInfo.version}</dd>
					</div>
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Catalog cameras</dt>
						<dd class="font-mono">{catalogInfo.camera_count.toLocaleString()}</dd>
					</div>
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Catalog generated</dt>
						<dd class="max-w-[65%] text-right font-mono break-all text-text-faint">
							{catalogInfo.generated_at}
						</dd>
					</div>
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Catalog source</dt>
						<dd>
							<a
								href={catalogInfo.website_url}
								target="_blank"
								rel="noreferrer"
								class="inline-flex items-center gap-1 text-primary-soft hover:text-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
							>
								CCTV Database <ExternalLinkIcon class="size-3" />
							</a>
						</dd>
					</div>
				{:else}
					<div class="flex justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Camera catalog</dt>
						<dd class="font-mono text-text-faint">Unavailable</dd>
					</div>
				{/if}
			</dl>

			{#if evidence.supervisor && onSetUpdatePolicy}
				<div class="space-y-2" data-update-policy>
					<p class="font-mono text-2xs tracking-caps text-text-faint">UPDATE POLICY</p>
					<div
						class="grid grid-cols-3 overflow-hidden rounded-sm border border-hairline-strong"
						role="group"
						aria-label="Update policy"
					>
						{#each UPDATE_POLICY_OPTIONS as option (option.id)}
							<button
								type="button"
								data-update-policy-option={option.id}
								class="min-h-9 border-r border-hairline px-2 py-1.5 text-xs leading-tight last:border-r-0 disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11 {selectedUpdatePolicy ===
								option.id
									? 'bg-primary font-semibold text-on-primary'
									: 'bg-raised text-text-muted'}"
								aria-pressed={selectedUpdatePolicy === option.id}
								disabled={!canManageAccess ||
									updatePolicyBusy ||
									applyUpdateBusy ||
									controlsLockedByTransition}
								onclick={() => void selectUpdatePolicy(option.id)}
							>
								{option.label}
							</button>
						{/each}
					</div>
					<p class="text-xs leading-5 text-text-faint">
						{#if selectedPolicyOption}
							{selectedPolicyOption.description}
						{:else if evidence.supervisor.update_mode === 'notify'}
							Notify-only mode is active in config.toml ({currentRemoteChannel}). Choose a policy
							above to switch.
						{/if}
						{#if !evidence.supervisor.supervised}
							Saved to config.toml for future supervised runs; standalone binaries do not
							self-update.
						{/if}
						{#if !canManageAccess}
							Administrator access is required to change update policy.
						{/if}
					</p>
					{#if updatePolicyFeedback}
						<p
							class="text-xs leading-5 {updatePolicyFeedback.tone === 'error'
								? 'text-live-text'
								: 'text-healthy-text'}"
							role={updatePolicyFeedback.tone === 'error' ? 'alert' : 'status'}
						>
							{updatePolicyFeedback.message}
						</p>
					{/if}
				</div>
			{/if}

			{#if evidence.supervisor?.supervised && evidence.supervisor.update_check_supported && oncheckupdates}
				<div class="space-y-2">
					<div class="flex flex-wrap gap-2">
						<button
							type="button"
							class="inline-flex h-8 min-w-0 flex-1 items-center justify-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11"
							disabled={checkingUpdates ||
								applyUpdateBusy ||
								updatePolicyBusy ||
								controlsLockedByTransition}
							onclick={() => void runUpdateCheck()}
						>
							<RefreshCwIcon class="size-3.5 {checkingUpdates ? 'animate-spin' : ''}" />
							{checkingUpdates ? 'Checking for updates' : 'Check for updates'}
						</button>
						{#if canApplyUpdate}
							<button
								type="button"
								class="inline-flex h-8 min-w-0 flex-1 items-center justify-center gap-2 rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11"
								disabled={!canManageAccess ||
									updatePolicyBusy ||
									applyUpdateBusy ||
									checkingUpdates ||
									controlsLockedByTransition}
								onclick={() => void triggerApplyUpdate()}
							>
								<DownloadIcon
									class="size-3.5 {applyUpdateBusy || controlsLockedByTransition
										? 'animate-pulse'
										: ''}"
								/>
								{applyUpdateBusy || (controlsLockedByTransition && about.badge.kind === 'applying')
									? 'Applying update'
									: controlsLockedByTransition && about.badge.kind === 'downloading'
										? 'Downloading update'
										: 'Update now'}
							</button>
						{/if}
					</div>
					{#if applyUpdateFeedback}
						<p
							class="text-xs leading-5 {applyUpdateFeedback.tone === 'error'
								? 'text-live-text'
								: 'text-healthy-text'}"
							role={applyUpdateFeedback.tone === 'error' ? 'alert' : 'status'}
						>
							{applyUpdateFeedback.message}
						</p>
					{/if}
					{#if updateCheckError}
						<p class="text-xs leading-5 text-live-text" role="alert">{updateCheckError}</p>
					{:else if activeUpdateCheckResult && !activeUpdateCheckResult.requires_fresh_install}
						<div class="rounded-sm border border-hairline bg-raised px-3 py-2 text-xs leading-5">
							{#if activeUpdateCheckResult.update_available}
								<p class="font-medium text-primary-soft">
									Update available on {activeUpdateCheckResult.channel}:
									{activeUpdateCheckResult.compatible_tag ??
										activeUpdateCheckResult.compatible_version}
									(current {activeUpdateCheckResult.current_version}).
								</p>
							{:else if activeUpdateCheckResult.not_modified}
								<p class="text-text-muted">
									Remote {activeUpdateCheckResult.channel} feed is unchanged since the last check (current
									{activeUpdateCheckResult.current_version}).
								</p>
							{:else}
								<p class="text-text-muted">
									Up to date on {activeUpdateCheckResult.channel} ({activeUpdateCheckResult.current_version}).
								</p>
							{/if}
						</div>
					{/if}
					{#if lastCheckedLabel}
						<p class="text-xs text-text-faint">Last checked: {lastCheckedLabel}</p>
					{/if}
				</div>
			{:else if evidence.supervisor}
				<div class="rounded-sm border border-hairline bg-raised px-3 py-2.5 text-xs leading-5">
					<p class="font-medium text-text-muted">
						{evidence.supervisor.supervised
							? 'Remote update check inactive'
							: 'Manual upgrades only'}
					</p>
					<p class="mt-1 text-text-faint">
						{evidence.supervisor.update_check_unavailable_reason ??
							'Running as a standalone binary; stop the process and replace the executable manually to upgrade.'}
					</p>
				</div>
			{:else}
				<p class="text-xs leading-5 text-text-faint">
					Update status requires server health evidence.
				</p>
			{/if}

			<div class="border-t border-hairline pt-3">
				<p class="font-mono text-2xs tracking-caps text-live-text">RUNTIME COMMAND</p>
				<div class="mt-2 flex items-center justify-between gap-3">
					<div>
						<p class="text-sm font-medium">Restart the recorder</p>
						<p class="mt-1 text-xs text-text-faint">
							All camera recordings may have a brief gap.
						</p>
					</div>
					<button
						type="button"
						class="inline-flex h-8 shrink-0 items-center gap-2 rounded-sm border border-live/60 px-3 text-xs font-medium text-live-text disabled:opacity-45 max-md:min-h-11"
						disabled={restarting}
						onclick={onrestart}
					>
						<RotateCcwIcon class="size-3.5 {restarting ? 'animate-spin' : ''}" />
						{restarting ? 'Restarting' : 'Restart'}
					</button>
				</div>
			</div>
			{#if recordingMaintenanceSupported}
				<div class="flex items-center justify-between gap-3 border-t border-hairline pt-3">
					<div>
						<p class="text-sm font-medium">Recording maintenance</p>
						<p class="mt-1 text-xs text-text-faint">
							Preview, confirm, and delete scoped recordings safely.
						</p>
					</div>
					<a
						href={resolve('/recordings/maintenance')}
						class="inline-flex h-8 shrink-0 items-center justify-center rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium max-md:min-h-11"
					>
						Open maintenance
					</a>
				</div>
			{/if}
		</article>

		<article id="logs" class="scroll-mt-4 space-y-4 p-5">
			<h3 class="flex items-center gap-2 text-base font-semibold">
				<FileTextIcon class="size-4" /> Logs & diagnostics
			</h3>
			<div class="rounded-sm border border-healthy/35 bg-healthy/5 px-3 py-3">
				<p class="text-sm font-medium">Live server and browser logs</p>
				<p class="mt-1 text-xs leading-5 text-text-muted">
					The dedicated viewer supports replay, streaming, filters, pause/resume, clear, and
					redacted JSONL export.
				</p>
			</div>
			<div class="grid grid-cols-2 gap-2">
				<a
					href={resolve('/settings/logs')}
					class="inline-flex h-8 items-center justify-center gap-2 rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary max-md:min-h-11"
				>
					<FileTextIcon class="size-3.5" /> Open logs
				</a>
				<a
					href={resolve('/system-health')}
					class="inline-flex h-8 items-center justify-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium max-md:min-h-11"
				>
					<ActivityIcon class="size-3.5" /> Open health
				</a>
			</div>
			<div class="rounded-sm border border-healthy/35 bg-healthy/5 px-3 py-3">
				<div class="flex items-center gap-2 font-mono text-2xs tracking-caps text-healthy">
					<CircleAlertIcon class="size-3.5" /> SCRUBBED DIAGNOSTICS PACKAGE
				</div>
				<p class="mt-1.5 text-xs leading-5 text-text-muted">
					Includes the complete retained server log buffer, current browser logs, health, runtime
					configuration, metrics, and collection metadata. Private values are scrubbed before
					compression; review the package before sharing.
				</p>
			</div>
			<button
				type="button"
				class="inline-flex h-8 w-full items-center justify-center gap-2 rounded-sm border border-hairline bg-raised px-3 text-xs text-text-muted disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11"
				disabled={!ondownloaddiagnostics || downloadingDiagnostics}
				onclick={() => void ondownloaddiagnostics?.()}
			>
				<DownloadIcon class="size-3.5 {downloadingDiagnostics ? 'animate-pulse' : ''}" />
				{downloadingDiagnostics ? 'Building package' : 'Download diagnostics'}
			</button>
			<ReportBugButton />
			{#if diagnosticsError}
				<p class="text-xs leading-5 text-live-text" role="alert">{diagnosticsError}</p>
			{/if}
			<div class="border-t border-hairline pt-3 text-xs leading-5 text-text-faint">
				<p>
					Executable: <span class="font-mono break-all"
						>{evidence.system.executable ?? 'Unavailable'}</span
					>
				</p>
				<p>
					Working directory: <span class="font-mono break-all"
						>{evidence.system.workingDirectory ?? 'Unavailable'}</span
					>
				</p>
			</div>
		</article>
	</div>
</section>
