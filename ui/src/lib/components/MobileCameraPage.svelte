<script lang="ts">
	import type { Snippet } from 'svelte';
	import { resolve } from '$app/paths';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { presentCameraControl } from '$lib/camera-control';
	import CameraPtzControl from '$lib/components/CameraPtzControl.svelte';
	import LiveVideo from '$lib/components/LiveVideo.svelte';
	import { isBatteryCamera, isBatterySleeping } from '$lib/peek-camera';
	import type {
		CameraHealth,
		CameraListItem,
		CameraRecordingMode,
		RecordingEvent
	} from '$lib/types';

	export type MobileRecentEvent = Pick<RecordingEvent, 'id' | 'kind' | 'start_time_ms'>;
	import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
	import EllipsisIcon from '@lucide/svelte/icons/ellipsis';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import MicIcon from '@lucide/svelte/icons/mic';
	import MicOffIcon from '@lucide/svelte/icons/mic-off';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import RadioIcon from '@lucide/svelte/icons/radio';
	import SettingsIcon from '@lucide/svelte/icons/settings-2';
	import SlidersIcon from '@lucide/svelte/icons/sliders-horizontal';
	import SunIcon from '@lucide/svelte/icons/sun';
	import SpeakerIcon from '@lucide/svelte/icons/volume-2';
	import VolumeXIcon from '@lucide/svelte/icons/volume-x';

	export type MobileCameraMode = 'live' | 'ptz' | 'settings';

	type Props = {
		camera: CameraListItem;
		health: CameraHealth | null;
		stream: 'main' | 'sub';
		previewAvailable: boolean;
		batterySleeping?: boolean;
		recordingMode?: CameraRecordingMode | null;
		privacyActive?: boolean;
		catalogUrl?: string | null;
		recentEvents?: readonly MobileRecentEvent[];
		commandTransportAvailable: boolean;
		mode: MobileCameraMode;
		paperFrame?: boolean;
		listenMuted?: boolean;
		talkbackSupported?: boolean;
		talkbackActive?: boolean;
		talkbackError?: string | null;
		ontoggletalkback?: () => Promise<void> | void;
		ontogglelisten?: () => void;
		onmode?: (mode: MobileCameraMode) => void;
		details?: Snippet;
	};

	let {
		camera,
		health,
		stream,
		previewAvailable,
		batterySleeping = false,
		recordingMode = null,
		privacyActive = false,
		catalogUrl = null,
		recentEvents = [],
		commandTransportAvailable,
		mode,
		paperFrame = false,
		listenMuted = false,
		talkbackSupported = false,
		talkbackActive = false,
		talkbackError = null,
		ontoggletalkback,
		ontogglelisten,
		onmode,
		details
	}: Props = $props();
	const appearance = useOptionalAppearanceState();
	let control = $derived(presentCameraControl(camera, commandTransportAvailable));
	let videoStream = $derived(
		health?.streams.find((candidate) => candidate.type.includes(stream)) ??
			health?.streams[0] ??
			null
	);
	let listenAvailable = $derived(
		!paperFrame &&
			previewAvailable &&
			!privacyActive &&
			(camera.capabilities?.audio === true ||
				(health?.streams.some((candidate) => candidate.type.includes('audio')) ?? false))
	);
	let talkAvailable = $derived(
		!paperFrame && previewAvailable && !privacyActive && talkbackSupported
	);
	let talkActionError = $state<string | null>(null);
	let activeCodecLabel = $derived(
		(videoStream?.codec ?? profile(stream)?.encoding)?.toUpperCase() ?? null
	);
	let activeResolutionLabel = $derived(
		videoStream?.resolution ?? profile(stream)?.resolution ?? null
	);
	let sleeping = $derived(batterySleeping || (!previewAvailable && isBatterySleeping(health)));
	let eventOnlyRecording = $derived(
		recordingMode === 'event-only' ||
			(recordingMode as string | null | undefined) === 'event_only' ||
			(recordingMode === null &&
				isBatteryCamera(health) &&
				health?.dimensions?.recording_requested === false)
	);
	let stateLabel = $derived(sleeping ? 'Sleeping' : (health?.state ?? 'unknown'));
	let recordingSummaryLabel = $derived(
		eventOnlyRecording ? 'Event-only' : recordingMode === 'off' ? 'Off' : 'Server managed'
	);
	let recordingStatusHeaderLabel = $derived(
		eventOnlyRecording ? 'Event-only' : recordingMode === 'off' ? 'Recording off' : 'Recording'
	);

	function profile(streamId: 'main' | 'sub') {
		return camera.profiles.find((candidate) => candidate.stream === streamId) ?? null;
	}

	function videoLabel(): string {
		return (
			[activeResolutionLabel, activeCodecLabel].filter(Boolean).join(' · ') || 'Format unavailable'
		);
	}

	async function triggerTalk(): Promise<void> {
		talkActionError = null;
		try {
			await ontoggletalkback?.();
		} catch (cause) {
			talkActionError = cause instanceof Error ? cause.message : 'Talkback could not start.';
		}
	}

	function formatBitrate(kbps: number | undefined): string {
		return kbps === undefined ? '—' : `${(kbps / 1_000).toFixed(1)} Mb/s`;
	}

	function portSummary(): string {
		const entries = [
			camera.ports?.rtsp && `RTSP ${camera.ports.rtsp}`,
			camera.ports?.onvif && `ONVIF ${camera.ports.onvif}`
		].filter(Boolean);
		return entries.length > 0 ? entries.join(' · ') : 'Not reported';
	}
</script>

<section
	data-mobile-camera-page={mode}
	class="flex w-full flex-col md:hidden"
	aria-label={`Mobile camera ${mode}`}
>
	<header
		class="flex h-[52px] shrink-0 items-center justify-between gap-3 border-b border-hairline px-4"
	>
		<div class="flex min-w-0 items-center gap-2">
			{#if mode === 'live'}
				<a
					href={resolve('/')}
					class="grid shrink-0 place-items-center rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {paperFrame
						? 'size-[18px]'
						: '-ml-2 size-11'}"
					aria-label="Return to Peek"
				>
					<ChevronLeftIcon class="size-[18px]" strokeWidth={2} />
				</a>
			{:else}
				<button
					type="button"
					class="grid shrink-0 place-items-center rounded-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {paperFrame
						? 'size-[18px]'
						: '-ml-2 size-11'}"
					aria-label="Back to camera live view"
					onclick={() => onmode?.('live')}
				>
					<ChevronLeftIcon class="size-[18px]" strokeWidth={2} />
				</button>
			{/if}
			<div class="min-w-0">
				<h1 class="truncate text-lg leading-5 font-semibold">
					{camera.name ?? camera.id}{mode === 'ptz'
						? ' · PTZ'
						: mode === 'settings'
							? ' · Settings'
							: ''}
				</h1>
				{#if mode !== 'settings'}
					<p class="mt-0.5 font-mono text-2xs leading-3 text-text-faint uppercase">
						{mode === 'ptz'
							? 'Manual control · User allowed'
							: `${stateLabel} · ${recordingStatusHeaderLabel}`}
					</p>
				{:else}
					<p class="mt-0.5 font-mono text-2xs leading-3 text-healthy">READ ONLY · API EVIDENCE</p>
				{/if}
			</div>
		</div>
		<div class="flex shrink-0 items-center gap-1">
			{#if !paperFrame && appearance}
				<button
					type="button"
					class="grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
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
			{#if mode === 'live'}
				{#if catalogUrl}
					<a
						href={catalogUrl}
						target="_blank"
						rel="noopener noreferrer"
						class="grid shrink-0 place-items-center rounded-sm border border-hairline text-text-faint focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {paperFrame
							? 'size-8'
							: 'size-11'}"
						title="Open CCTV Database"
						aria-label={`Open ${[camera.manufacturer, camera.model].filter(Boolean).join(' ') || 'camera'} on CCTV Database`}
					>
						<ExternalLinkIcon class="size-[18px]" />
					</a>
				{:else if paperFrame}
					<EllipsisIcon class="size-[18px] text-text-faint" />
				{:else}
					<button
						type="button"
						class="-mr-2 grid size-11 shrink-0 place-items-center rounded-sm text-text-faint hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
						aria-label="Jump to camera details"
						title="Camera details"
						onclick={() =>
							document
								.getElementById('mobile-camera-details')
								?.scrollIntoView({ behavior: 'smooth' })}
					>
						<EllipsisIcon class="size-[18px]" />
					</button>
				{/if}
			{:else if mode === 'ptz'}
				<span
					class="rounded-full border border-hairline px-2.5 py-1 font-mono text-2xs leading-3 text-text-faint"
				>
					{Math.round(videoStream?.fps ?? profile(stream)?.framerate ?? 0)} FPS
				</span>
			{:else}
				<span class="font-mono text-2xs leading-3 text-text-faint">NO BULK SAVE API</span>
			{/if}
		</div>
	</header>

	{#if mode === 'live'}
		<div
			class="flex flex-col gap-[14px] p-[15px] {paperFrame
				? 'h-[652px] shrink-0'
				: 'min-h-0 flex-1 pb-6'}"
		>
			<div class="relative h-[252px] shrink-0 overflow-hidden rounded-sm bg-video">
				{#if privacyActive}
					<div class="grid size-full place-items-center px-6 text-center">
						<div>
							<RadioIcon class="mx-auto size-5 text-primary-soft" />
							<p class="mt-2 text-xs font-medium text-white">Privacy active</p>
							<p class="mt-1 text-2xs text-text-muted">Media delivery is blocked by the server.</p>
						</div>
					</div>
				{:else if sleeping}
					<div class="grid size-full place-items-center bg-surface px-6 text-center">
						<div class="space-y-1.5">
							<MoonIcon class="mx-auto size-5 text-text-muted" />
							<p class="text-xs font-semibold text-foreground">Sleeping</p>
							<p class="text-2xs text-text-muted">
								Sleeping to save battery. Wake to start a live preview.
							</p>
						</div>
					</div>
				{:else if previewAvailable}
					<LiveVideo
						cameraId={camera.id}
						cameraName={camera.name || camera.id}
						{stream}
						quality="auto"
						audioEnabled={!listenMuted}
						class="size-full overflow-hidden"
					/>
					<div
						class="pointer-events-none absolute inset-x-2 bottom-2 flex items-center gap-1.5 font-mono text-2xs leading-3 text-white/85"
					>
						<span class="shrink-0 rounded-sm bg-video/85 px-1.5 py-0.5">● LIVE</span>
						<span class="min-w-0 truncate rounded-sm bg-video/85 px-1.5 py-0.5">{videoLabel()}</span
						>
						<span class="ml-auto shrink-0 rounded-sm bg-video/85 px-1.5 py-0.5 text-white/75"
							>{formatBitrate(videoStream?.kbps)}</span
						>
					</div>
				{:else}
					<div class="grid size-full place-items-center text-center">
						<div>
							<RadioIcon class="mx-auto size-5 text-text-faint" />
							<p class="mt-2 text-xs text-text-muted">Live preview unavailable</p>
						</div>
					</div>
				{/if}
			</div>

			<div
				class="grid h-[53px] shrink-0 grid-cols-3 gap-px overflow-hidden rounded-sm border border-hairline bg-hairline"
			>
				<div class="flex min-w-0 flex-col gap-[3px] bg-surface p-2.5">
					<span class="font-mono text-2xs leading-3 text-text-faint">QUALITY</span><span
						class="truncate text-xs-plus leading-4"
						>{activeCodecLabel ?? profile('main')?.encoding?.toUpperCase() ?? 'Unknown'}</span
					>
				</div>
				<div class="flex min-w-0 flex-col gap-[3px] bg-surface p-2.5">
					<span class="font-mono text-2xs leading-3 text-text-faint">RECORDING</span><span
						class="truncate text-xs-plus leading-4 {recordingMode === 'off'
							? 'text-text-muted'
							: 'text-healthy'}">{recordingSummaryLabel}</span
					>
				</div>
				<div class="flex min-w-0 flex-col gap-[3px] bg-surface p-2.5">
					<span class="font-mono text-2xs leading-3 text-text-faint">PTZ</span><span
						class="truncate text-xs-plus leading-4"
						>{control.showPtz ? 'Available' : 'Unavailable'}</span
					>
				</div>
			</div>

			<div class="flex min-h-11 shrink-0 items-center justify-between">
				<h2 class="text-lg leading-5 font-semibold">Recent at this camera</h2>
				<a
					href={resolve('/events')}
					class="inline-flex min-h-11 items-center text-xs-plus leading-4 text-primary-soft"
					>All events</a
				>
			</div>
			{#if !paperFrame && recentEvents.length > 0}
				<div class="space-y-1.5" data-mobile-recent-events>
					{#each recentEvents.slice(0, 3) as event (event.id)}
						{const label = $derived(event.kind.replaceAll(/[-_]/g, ' ').trim())}
						<!-- eslint-disable svelte/no-navigation-without-resolve -->
						<a
							href={`${resolve('/keep')}?camera=${encodeURIComponent(camera.id)}&t=${event.start_time_ms}`}
							class="flex min-h-11 items-center justify-between gap-3 rounded-sm border border-hairline bg-surface px-3 py-2 text-xs hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
						>
							<span class="min-w-0 truncate font-medium capitalize">{label || 'Event'}</span>
							<span class="shrink-0 font-mono text-2xs text-text-faint tabular-nums">
								{new Date(event.start_time_ms).toISOString().slice(11, 19)} UTC
							</span>
						</a>
						<!-- eslint-enable svelte/no-navigation-without-resolve -->
					{/each}
				</div>
			{:else}
				<div
					class="grid h-[74px] shrink-0 place-items-center rounded-sm border border-hairline bg-surface text-center"
				>
					<div>
						<p class="text-sm leading-4 font-medium">Recent event evidence unavailable</p>
						<p class="mt-1 text-xs leading-[14px] text-text-muted">
							Open Events for server-backed results.
						</p>
					</div>
				</div>
			{/if}
			{#if !paperFrame && details}
				<div id="mobile-camera-details" class="space-y-4 pt-1">
					{@render details()}
				</div>
			{/if}
		</div>

		{#if talkActionError ?? talkbackError}
			<p
				role="alert"
				class="mx-3 mb-2 rounded-sm border border-destructive/40 bg-popover/95 px-3 py-2 text-xs text-destructive"
			>
				{talkActionError ?? talkbackError}
			</p>
		{/if}

		<footer
			class="flex shrink-0 items-start justify-center gap-1 border-t border-hairline bg-surface pt-2.5 {paperFrame
				? 'h-[76px]'
				: 'sticky bottom-0 z-20 min-h-[76px] pb-[max(0.625rem,env(safe-area-inset-bottom))]'}"
		>
			{#each [{ id: 'ptz', label: 'PTZ', icon: SlidersIcon, enabled: control.showPtz, active: control.showPtz, title: control.showPtz ? 'PTZ controls' : 'PTZ control unavailable', onclick: () => onmode?.('ptz') }, { id: 'talk', label: talkbackActive ? 'Stop talk' : 'Talk', icon: talkbackActive ? MicOffIcon : MicIcon, enabled: talkAvailable, active: talkbackActive, title: talkAvailable ? (talkbackActive ? 'Stop talkback' : 'Talkback') : 'Talk control unavailable', onclick: () => void triggerTalk() }, { id: 'listen', label: 'Listen', icon: listenAvailable && listenMuted ? VolumeXIcon : SpeakerIcon, enabled: listenAvailable, active: listenAvailable && !listenMuted, title: listenAvailable ? (listenMuted ? 'Unmute camera audio' : 'Mute camera audio') : 'Listen control unavailable', onclick: () => ontogglelisten?.() }, { id: 'settings', label: 'Settings', icon: SettingsIcon, enabled: true, active: false, title: 'Settings', onclick: () => onmode?.('settings') }] as action (action.id)}
				<button
					type="button"
					class="flex h-[50px] w-[83px] flex-col items-center gap-1 text-xs leading-[14px] focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {action.enabled
						? 'text-text-faint hover:text-foreground'
						: 'text-text-faint/40'}"
					disabled={!action.enabled}
					aria-pressed={action.id === 'talk' || action.id === 'listen' ? action.active : undefined}
					title={action.title}
					onclick={action.onclick}
				>
					<span
						class="grid size-8 place-items-center rounded-sm {action.enabled && action.active
							? 'bg-primary text-on-primary'
							: 'border border-hairline-strong bg-raised'}"><action.icon class="size-4" /></span
					>
					{action.label}
				</button>
			{/each}
		</footer>
	{:else if mode === 'ptz'}
		<div class="flex h-[728px] shrink-0 flex-col gap-[14px] p-[15px]">
			<div class="relative h-[220px] shrink-0 overflow-hidden rounded-sm bg-video">
				{#if privacyActive}
					<div class="grid size-full place-items-center px-6 text-center">
						<div>
							<RadioIcon class="mx-auto size-5 text-primary-soft" />
							<p class="mt-2 text-xs font-medium text-white">Privacy active</p>
							<p class="mt-1 text-2xs text-text-muted">PTZ and live media are blocked.</p>
						</div>
					</div>
				{:else if previewAvailable}
					<LiveVideo
						cameraId={camera.id}
						cameraName={camera.name || camera.id}
						{stream}
						quality="auto"
						audioEnabled={!listenMuted}
						class="size-full overflow-hidden"
					/>
				{:else}
					<div class="grid size-full place-items-center">
						<RadioIcon class="size-5 text-text-faint" />
					</div>
				{/if}
				<div
					class="pointer-events-none absolute inset-x-2.5 bottom-2.5 flex justify-between font-mono text-2xs leading-3 text-white/60"
				>
					<span>LIVE</span><span
						>{stream.toUpperCase()} · {profile(stream)?.encoding?.toUpperCase() ?? 'UNKNOWN'}</span
					>
				</div>
			</div>
			{#if !privacyActive}
				<CameraPtzControl
					cameraId={camera.id}
					commandAvailable={control.commandAvailable}
					reason={control.reason}
					variant="mobile"
				/>
			{:else}
				<div
					class="flex h-[42px] items-center rounded-sm border border-primary/35 bg-primary/10 px-3 text-xs leading-4 text-text-muted"
				>
					PTZ is blocked while server privacy is active.
				</div>
			{/if}
			<div
				class="flex h-[42px] shrink-0 items-center gap-2 rounded-sm border border-healthy/35 bg-healthy/10 px-3 text-xs leading-4 text-text-muted"
			>
				<span class="size-1.5 rounded-full bg-healthy"></span>Control stays available to User role.
			</div>
		</div>
	{:else}
		<div class="flex h-[674px] shrink-0 flex-col gap-[14px] p-4">
			<section class="h-[143px] shrink-0 rounded-md border border-hairline bg-surface p-[14px]">
				<div class="flex h-5 items-center justify-between">
					<h2 class="text-md leading-5 font-semibold">Connection</h2>
					<span class="font-mono text-2xs leading-3 text-healthy">CURRENT</span>
				</div>
				<dl class="mt-2 divide-y divide-hairline text-xs-plus leading-4">
					<div class="flex h-8 items-center justify-between">
						<dt class="text-text-muted">Address</dt>
						<dd class="font-mono">{camera.ip} · {portSummary()}</dd>
					</div>
					<div class="flex h-[41px] items-center justify-between">
						<dt class="text-text-muted">Sign-in</dt>
						<dd class="text-right font-mono">
							Secrets write-only<br /><span class="text-text-faint">Inheritance unknown</span>
						</dd>
					</div>
				</dl>
			</section>
			<section class="h-[142px] shrink-0 rounded-md border border-hairline bg-surface p-[14px]">
				<h2 class="h-5 text-md leading-5 font-semibold">Streams & roles</h2>
				{#each [profile('main'), profile('sub')] as current, index (index)}
					<div
						class="flex h-9 items-center justify-between border-b border-hairline last:border-b-0"
					>
						<span class="text-xs-plus leading-4">{index === 0 ? 'Main' : 'Sub'}</span><span
							class="font-mono text-xs leading-[14px] text-text-muted"
							>{current
								? `${current.resolution ?? '—'} · ${current.encoding?.toUpperCase() ?? '—'}`
								: 'Not reported'}</span
						>
					</div>
				{/each}
			</section>
			<section class="h-[120px] shrink-0 rounded-md border border-hairline bg-surface p-[14px]">
				<div class="flex h-5 items-center justify-between">
					<h2 class="text-md leading-5 font-semibold">Recording</h2>
					<span class="font-mono text-2xs leading-3 text-text-faint">SERVER MANAGED</span>
				</div>
				<div
					class="mt-2 grid h-[34px] grid-cols-3 overflow-hidden rounded-sm border border-hairline text-center text-xs leading-4"
				>
					<span
						class="grid place-items-center {!eventOnlyRecording &&
						recordingMode !== 'event-boost' &&
						recordingMode !== 'off'
							? 'bg-raised'
							: 'text-text-faint'}">Continuous</span
					><span
						class="grid place-items-center {eventOnlyRecording || recordingMode === 'event-boost'
							? 'bg-raised'
							: 'text-text-faint'}">Events</span
					><span
						class="grid place-items-center {recordingMode === 'off'
							? 'bg-raised'
							: 'text-text-faint'}">Off</span
					>
				</div>
				<p class="mt-2 text-xs leading-4 text-text-faint">
					Per-camera retention and inheritance are not exposed.
				</p>
			</section>
			<div class="flex h-[43px] shrink-0 items-center justify-between border-b border-hairline">
				<span class="text-sm leading-[18px]">Events, Audio, Advanced</span><span
					class="font-mono text-2xs leading-[14px] text-text-faint">SECTIONS BELOW</span
				>
			</div>
		</div>
		<footer
			class="flex h-[54px] shrink-0 items-center justify-center border-t border-hairline bg-surface font-mono text-xs leading-4 text-text-faint"
		>
			Read-only camera evidence
		</footer>
	{/if}
</section>
