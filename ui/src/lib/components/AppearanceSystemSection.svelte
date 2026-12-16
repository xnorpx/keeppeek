<script lang="ts">
	import { onMount } from 'svelte';
	import { resolve } from '$app/paths';
	import { useAppearanceState } from '$lib/appearance-context';
	import {
		appearanceSystemEvidence,
		COLOR_SCHEME_OPTIONS,
		resolveDisplayTimeZone,
		type DisplayTimeZonePreference,
		type ThemePreference
	} from '$lib/appearance-system';
	import type { CameraCatalogInfo, ServerHealthResponse, UpdateCheckResult } from '$lib/types';
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import CircleAlertIcon from '@lucide/svelte/icons/circle-alert';
	import DownloadIcon from '@lucide/svelte/icons/download';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import FileTextIcon from '@lucide/svelte/icons/file-text';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import SunMoonIcon from '@lucide/svelte/icons/sun-moon';
	import ReportBugButton from './ReportBugButton.svelte';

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
		onrestart: () => void;
		ondownloaddiagnostics?: () => void | Promise<void>;
		oncheckupdates?: () => Promise<UpdateCheckResult>;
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
		onrestart,
		ondownloaddiagnostics,
		oncheckupdates
	}: Props = $props();
	const appearance = useAppearanceState();
	let browserTimeZone = $state<string | null>(null);
	let prefersReducedMotion = $state<boolean | null>(null);
	let checkingUpdates = $state(false);
	let updateCheckResult = $state<UpdateCheckResult | null>(null);
	let updateCheckError = $state<string | null>(null);
	let evidence = $derived(appearanceSystemEvidence(health));
	$effect(() => {
		if (health?.system) {
			appearance.syncServerTimeZone(
				health.system.timezone_name ?? null,
				health.system.timezone_offset_seconds ?? null
			);
		}
	});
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
		{ value: 'site', label: 'Site' },
		{ value: 'browser', label: 'Browser' },
		{ value: 'utc', label: 'UTC' }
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

	function updateChannelDisplay(): { label: string; muted: boolean } {
		const supervisor = evidence.supervisor;
		if (!supervisor) return { label: 'Unavailable', muted: true };
		if (!supervisor.supervised) {
			return {
				label: supervisor.configured_channel
					? `Standalone (configured: ${supervisor.configured_channel})`
					: 'Standalone (unsupervised)',
				muted: false
			};
		}
		const active = supervisor.active_channel ?? 'release';
		const suffix =
			supervisor.configured_channel && supervisor.configured_channel !== active
				? ` · configured: ${supervisor.configured_channel}`
				: '';
		return { label: `${active} (${supervisor.update_mode})${suffix}`, muted: false };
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
	let channelDisplay = $derived(updateChannelDisplay());
	let lastCheckedLabel = $derived(
		formatCheckedAt(
			updateCheckResult?.checked_at_unix_ms ?? evidence.supervisor?.last_checked_unix_ms ?? null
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
						{@const selected = appearance.colorScheme === scheme.id}
						{@const swatch = scheme.swatches[appearance.effectiveTheme]}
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
			<dl class="divide-y divide-hairline border-y border-hairline text-xs">
				<div class="flex justify-between gap-3 py-2.5">
					<dt class="text-text-muted">Version</dt>
					<dd class="font-mono">{evidence.system.version ?? 'Unavailable'}</dd>
				</div>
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

			{#if evidence.supervisor?.supervised && evidence.supervisor.update_check_supported && oncheckupdates}
				<div class="space-y-2">
					<button
						type="button"
						class="inline-flex h-8 w-full items-center justify-center gap-2 rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium disabled:cursor-not-allowed disabled:opacity-50 max-md:min-h-11"
						disabled={checkingUpdates}
						onclick={() => void runUpdateCheck()}
					>
						<RefreshCwIcon class="size-3.5 {checkingUpdates ? 'animate-spin' : ''}" />
						{checkingUpdates ? 'Checking for updates' : 'Check for updates'}
					</button>
					{#if updateCheckError}
						<p class="text-xs leading-5 text-live-text" role="alert">{updateCheckError}</p>
					{:else if updateCheckResult}
						<div class="rounded-sm border border-hairline bg-raised px-3 py-2 text-xs leading-5">
							{#if updateCheckResult.requires_fresh_install && updateCheckResult.newer_major_version}
								<p class="font-medium text-activity">
									Major version {updateCheckResult.newer_major_version} requires a fresh supervisor install.
								</p>
							{:else if updateCheckResult.update_available}
								<p class="font-medium text-primary-soft">
									Update available on {updateCheckResult.channel}:
									{updateCheckResult.compatible_tag ?? updateCheckResult.compatible_version}
									(current {updateCheckResult.current_version}).
								</p>
							{:else if updateCheckResult.not_modified}
								<p class="text-text-muted">
									Remote {updateCheckResult.channel} feed is unchanged since the last check (current
									{updateCheckResult.current_version}).
								</p>
							{:else}
								<p class="text-text-muted">
									Up to date on {updateCheckResult.channel} ({updateCheckResult.current_version}).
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
