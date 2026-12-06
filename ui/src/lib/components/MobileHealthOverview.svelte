<script lang="ts">
	import { resolve } from '$app/paths';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { rankHealthFindings, runningVersion } from '$lib/health-presentation';
	import { isBatterySleeping } from '$lib/peek-camera';
	import type { CameraHealth, HealthIssue, ServerHealthResponse } from '$lib/types';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import SunIcon from '@lucide/svelte/icons/sun';

	type Props = {
		health: ServerHealthResponse;
		paperFrame?: boolean;
		refreshing?: boolean;
		onrefresh?: () => void;
	};

	let { health, paperFrame = false, refreshing = false, onrefresh }: Props = $props();

	const appearance = useOptionalAppearanceState();
	let findings = $derived(rankHealthFindings(health));
	let primary = $derived(findings[0] ?? null);
	let visibleFindings = $derived(paperFrame ? findings.slice(0, 3) : findings);
	let recordingDisk = $derived(health.system.disks.find((disk) => disk.stores_recordings) ?? null);
	let byteFormatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 });

	function diagnosisHref(camera: CameraHealth): string {
		return `${resolve('/system-health')}/camera/${encodeURIComponent(camera.id)}`;
	}

	function cameraHref(camera: CameraHealth): string {
		return `${resolve('/camera')}?camera=${encodeURIComponent(camera.id)}`;
	}

	function formatDuration(seconds: number): string {
		const days = Math.floor(seconds / 86_400);
		const hours = Math.floor((seconds % 86_400) / 3_600);
		const minutes = Math.floor((seconds % 3_600) / 60);
		if (days > 0) return `${days}d ${hours.toString().padStart(2, '0')}h`;
		if (hours > 0) return `${hours}h ${minutes}m`;
		return `${minutes}m`;
	}

	function formatBytes(bytes: number): string {
		const units = ['B', 'KiB', 'MiB', 'GiB', 'TiB'];
		let value = bytes;
		let index = 0;
		while (value >= 1024 && index < units.length - 1) {
			value /= 1024;
			index += 1;
		}
		return `${byteFormatter.format(value)} ${units[index]}`;
	}

	function findingDetail(issue: HealthIssue, camera: CameraHealth | null): string {
		if (!camera) return issue.scope;
		if (camera.detail) return camera.detail;
		const stream = camera.streams[0];
		if (stream?.reconnects !== undefined) return `${stream.reconnects} reconnect attempts`;
		if (camera.last_error) return camera.last_error;
		return `Current state: ${camera.state}`;
	}

	function primaryTitle(camera: CameraHealth | null, issue: HealthIssue): string {
		if (!camera) return issue.message;
		return /^[a-z]/.test(issue.message)
			? `${camera.name} ${issue.message}`
			: `${camera.name} · ${issue.message}`;
	}

	function findingTitle(issue: HealthIssue, camera: CameraHealth | null): string {
		if (!camera) return issue.message;
		return camera.state === 'degraded'
			? `${camera.name} ${issue.message}`
			: `${camera.name} ${cameraStateLabel(camera)}`;
	}

	function findingMetric(camera: CameraHealth | null): string {
		if (!camera) return '';
		const stream = camera.streams[0];
		if (stream?.report_age_ms !== undefined && stream.report_age_ms > 0) {
			return formatDuration(Math.round(stream.report_age_ms / 1_000));
		}
		if (stream?.fps !== undefined && stream.expected_fps) {
			return `${Math.max(0, Math.round((1 - stream.fps / stream.expected_fps) * 100))}%`;
		}
		return '';
	}

	function issueColor(issue: HealthIssue): string {
		if (issue.severity === 'critical') return 'bg-live';
		if (issue.severity === 'warning') return 'bg-activity';
		return 'bg-sky-500';
	}

	function priorityCardClasses(issue: HealthIssue): string {
		if (issue.severity === 'critical') return 'border-live/40 bg-live/10';
		if (issue.severity === 'warning') return 'border-activity/40 bg-activity/10';
		return 'border-hairline bg-surface';
	}

	function priorityTextClass(issue: HealthIssue): string {
		if (issue.severity === 'critical') return 'text-live-text';
		if (issue.severity === 'warning') return 'text-activity';
		return 'text-text-muted';
	}

	function cameraStateLabel(camera: CameraHealth): string {
		return isBatterySleeping(camera) ? 'Sleeping' : camera.state;
	}

	function cameraStateColor(camera: CameraHealth): string {
		if (isBatterySleeping(camera)) return 'bg-muted-foreground';
		if (camera.state === 'healthy') return 'bg-healthy';
		if (camera.state === 'offline') return 'bg-live';
		if (
			camera.state === 'degraded' ||
			camera.state === 'stale' ||
			camera.state === 'reconnecting'
		) {
			return 'bg-activity';
		}
		return 'bg-sky-500';
	}

	function cameraSummary(camera: CameraHealth): string {
		if (camera.last_error) return camera.last_error;
		if (camera.detail) return camera.detail;
		const main = camera.streams.find((stream) => stream.type === 'main') ?? camera.streams[0];
		if (!main) return `${camera.ip} · no active stream reports`;
		const fps = main.fps === undefined ? '— fps' : `${main.fps.toFixed(1)} fps`;
		return `${camera.ip} · ${main.type} ${fps}`;
	}

	function count(value: number | undefined): string {
		return value === undefined ? '—' : `${value}`;
	}
</script>

<section
	data-mobile-health-overview
	class="flex w-full flex-col {paperFrame
		? 'h-[702px]'
		: 'min-h-[calc(100svh-78px)] pb-6'} md:hidden"
	aria-label="Mobile health overview"
>
	<header
		class="flex h-[52px] shrink-0 items-center justify-between gap-2 border-b border-hairline px-4"
	>
		<h1 class="text-xl leading-6 font-bold">Health</h1>
		<div class="flex items-center gap-1">
			<span class="font-mono text-2xs leading-3 text-text-muted uppercase">
				Up {formatDuration(health.system.system_uptime_seconds)}
			</span>
			{#if !paperFrame && onrefresh}
				<button
					type="button"
					class="grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					aria-label="Refresh health snapshot"
					title="Refresh health snapshot"
					disabled={refreshing}
					onclick={onrefresh}
				>
					<RefreshCwIcon class="size-4 {refreshing ? 'animate-spin' : ''}" />
				</button>
			{/if}
			{#if !paperFrame && appearance}
				<button
					type="button"
					class="-mr-2.5 grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					aria-label={appearance.effectiveTheme === 'dark'
						? 'Switch to light theme'
						: 'Switch to dark theme'}
					title={appearance.effectiveTheme === 'dark'
						? 'Switch to light theme'
						: 'Switch to dark theme'}
					onclick={() => appearance.toggleEffectiveTheme()}
				>
					{#if appearance.effectiveTheme === 'dark'}
						<SunIcon class="size-4" strokeWidth={1.75} />
					{:else}
						<MoonIcon class="size-4" strokeWidth={1.75} />
					{/if}
				</button>
			{/if}
		</div>
	</header>

	<div class="flex flex-col gap-[14px] p-4 {paperFrame ? 'h-[650px] shrink-0' : ''}">
		{#if primary}
			<section
				class="flex flex-col gap-2.5 rounded-md border p-4 {priorityCardClasses(
					primary.issue
				)} {paperFrame ? 'h-[196px] shrink-0' : ''}"
				aria-label="Highest priority health issue"
				data-health-priority
			>
				<p
					class="flex items-center gap-2 font-mono text-2xs leading-3 tracking-[0.08em] uppercase {priorityTextClass(
						primary.issue
					)}"
				>
					<span class="size-[7px] rounded-full {issueColor(primary.issue)}"></span>
					{primary.issue.severity}
				</p>
				<h2 class="text-xl leading-6 font-semibold">
					{primaryTitle(primary.camera, primary.issue)}
				</h2>
				<p class="text-sm leading-[19.5px] text-text-muted {paperFrame ? 'line-clamp-2' : ''}">
					{primary.camera?.last_error ?? `Server-authored ${primary.issue.scope} evidence.`}
				</p>
				<div class="mt-auto flex items-center gap-2 {paperFrame ? 'h-8' : 'pt-1'}">
					{#if primary.camera}
						<a
							href={diagnosisHref(primary.camera)}
							class="inline-flex items-center rounded-sm bg-primary font-semibold text-on-primary {paperFrame
								? 'ml-[84px] h-8 px-3 text-xs-plus leading-4'
								: 'min-h-11 px-4 text-sm leading-4'}"
							aria-label={`Diagnose ${primary.camera.name}`}
						>
							Diagnose
						</a>
					{/if}
				</div>
			</section>
		{/if}

		<div class="flex min-h-5 shrink-0 items-center justify-between">
			<h2 class="text-lg leading-5 font-semibold">Open issues</h2>
			<span class="font-mono text-2xs leading-3 text-text-muted">{findings.length}</span>
		</div>

		{#if visibleFindings.length === 0}
			<p class="rounded-md border border-hairline bg-surface px-3.5 py-3 text-sm text-text-muted">
				All cameras and server checks look healthy.
			</p>
		{:else}
			<div
				class="rounded-md border border-hairline bg-surface {paperFrame
					? 'h-[181px] shrink-0 overflow-hidden'
					: 'divide-y divide-hairline'}"
			>
				{#each visibleFindings as finding, index (`${finding.issue.scope}-${finding.issue.message}-${index}`)}
					<div
						class="flex gap-2.5 border-hairline p-[13px] {paperFrame
							? 'h-[60px] border-b last:border-b-0'
							: 'min-h-[60px]'}"
					>
						<span class="mt-[5px] size-[7px] shrink-0 rounded-full {issueColor(finding.issue)}"
						></span>
						<div class="flex min-w-0 flex-1 flex-col gap-[3px]">
							<div class="flex items-center justify-between gap-3">
								<p class="truncate text-sm leading-4 font-semibold">
									{findingTitle(finding.issue, finding.camera)}
								</p>
								<span class="shrink-0 font-mono text-2xs leading-3 text-text-muted">
									{findingMetric(finding.camera)}
								</span>
							</div>
							<p class="{paperFrame ? 'truncate' : ''} text-xs leading-[15px] text-text-muted">
								{findingDetail(finding.issue, finding.camera)}
							</p>
						</div>
					</div>
				{/each}
			</div>
		{/if}

		<div
			class="grid grid-cols-5 gap-px overflow-hidden rounded-sm border border-hairline bg-hairline {paperFrame
				? 'h-[59px] shrink-0'
				: 'min-h-[59px]'}"
			aria-label="Camera health dimensions"
		>
			{#each [['CONFIG', count(health.totals.configured_cameras)], ['LINK', count(health.totals.connected_cameras)], ['FRESH', count(health.totals.fresh_cameras)], ['DECODE', count(health.totals.decodable_cameras)], ['RECORD', count(health.totals.recording_cameras)]] as dimension (dimension[0])}
				<div class="flex min-w-0 flex-col gap-0.5 bg-surface px-1 py-2.5 text-center">
					<span class="truncate font-mono text-2xs leading-3 text-text-muted">{dimension[0]}</span>
					<span class="font-mono text-sm leading-5 font-semibold">{dimension[1]}</span>
				</div>
			{/each}
		</div>

		{#if !paperFrame}
			<section class="space-y-2.5" aria-label="Mobile camera health list">
				<div class="flex items-center justify-between">
					<h2 class="text-lg leading-5 font-semibold">Cameras</h2>
					<span class="font-mono text-2xs leading-3 text-text-muted">
						{health.totals.connected_cameras} / {health.cameras.length} connected
					</span>
				</div>
				{#if health.cameras.length === 0}
					<p
						class="rounded-md border border-hairline bg-surface px-3.5 py-3 text-sm text-text-muted"
					>
						No cameras configured.
					</p>
				{:else}
					<ul class="divide-y divide-hairline rounded-md border border-hairline bg-surface">
						{#each health.cameras as camera (camera.id)}
							<li class="flex flex-col gap-2 px-3.5 py-3">
								<div class="flex items-center justify-between gap-2">
									<div class="flex min-w-0 items-center gap-2">
										<span class="size-2 shrink-0 rounded-full {cameraStateColor(camera)}"></span>
										<span class="truncate text-sm font-semibold">{camera.name}</span>
									</div>
									<span class="shrink-0 font-mono text-2xs text-text-muted uppercase">
										{camera.transport
											? `${camera.transport} · ${cameraStateLabel(camera)}`
											: `state · ${cameraStateLabel(camera)}`}
									</span>
								</div>
								<p class="text-xs leading-4 break-words text-text-muted">
									{cameraSummary(camera)}
								</p>
								<div class="flex flex-wrap gap-2">
									<a
										href={diagnosisHref(camera)}
										class="inline-flex min-h-11 items-center rounded-sm border border-hairline-strong bg-raised px-3.5 text-xs font-medium text-text hover:border-primary/50"
										aria-label={`Inspect ${camera.name} diagnosis`}
									>
										Diagnose
									</a>
									<a
										href={cameraHref(camera)}
										class="inline-flex min-h-11 items-center rounded-sm border border-hairline px-3.5 text-xs font-medium text-text hover:bg-raised"
										aria-label={`Open ${camera.name} camera page`}
									>
										Live camera
									</a>
								</div>
							</li>
						{/each}
					</ul>
				{/if}
			</section>

			<section class="space-y-2.5" aria-label="Mobile server summary">
				<h2 class="text-lg leading-5 font-semibold">Server &amp; WebRTC</h2>
				<dl
					class="divide-y divide-hairline rounded-md border border-hairline bg-surface px-3.5 text-xs"
				>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Host</dt>
						<dd class="truncate font-mono"
							>{health.system.host_name ?? 'Local host'} · v{runningVersion(health) ??
								health.version}</dd
						>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">CPU / RAM</dt>
						<dd class="font-mono">
							{Math.round(health.system.system_cpu_percent)}% · {formatBytes(
								health.system.memory.used_bytes
							)}
							/ {formatBytes(health.system.memory.total_bytes)}
						</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">Recording disk</dt>
						<dd class="font-mono">
							{recordingDisk
								? `${formatBytes(recordingDisk.available_bytes)} free / ${formatBytes(recordingDisk.total_bytes)}`
								: 'Unavailable'}
						</dd>
					</div>
					<div class="flex items-center justify-between gap-3 py-2.5">
						<dt class="text-text-muted">WebRTC sessions</dt>
						<dd class="font-mono">
							{health.webrtc.active_sessions} · {health.webrtc.session_queues.length} queues
						</dd>
					</div>
				</dl>
			</section>
		{/if}
	</div>
</section>
