<script module lang="ts">
	const compactTimeFormatters = new Map<string, Intl.DateTimeFormat>();

	function getCompactTimeFormatter(
		timeZone: string | undefined,
		includeSeconds: boolean
	): Intl.DateTimeFormat {
		const key = `${timeZone ?? ''}:${includeSeconds ? 's' : 'm'}`;
		let formatter = compactTimeFormatters.get(key);
		if (!formatter) {
			formatter = new Intl.DateTimeFormat('en-GB', {
				hour: '2-digit',
				minute: '2-digit',
				second: includeSeconds ? '2-digit' : undefined,
				hour12: false,
				timeZone
			});
			compactTimeFormatters.set(key, formatter);
		}
		return formatter;
	}
</script>

<script lang="ts">
	import { resolve } from '$app/paths';
	import { observeGridVisibility, type GridTileVisibility } from '$lib/grid-visibility';
	import { videoFrameIsVisible } from '$lib/video-visibility';
	import { videoResolutionMatches } from '$lib/video-resolution';
	import type { GridTileAdmission } from '$lib/grid-stream-scheduler';
	import { unsupportedLiveTileMessage } from '$lib/recorded-playback-policy';
	import {
		stableNativeRatio,
		type PeekMediaFit,
		type PeekTileShape
	} from '$lib/peek-wall-preferences';
	import type { CameraHealth, CameraListItem } from '$lib/types';
	import {
		presentPeekCamera,
		presentPeekRecordingDiagnostics,
		peekCameraStateColorClass
	} from '$lib/peek-camera';
	import CameraIcon from '@lucide/svelte/icons/camera';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import MoveIcon from '@lucide/svelte/icons/move';
	import PlayIcon from '@lucide/svelte/icons/play';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import VideoOffIcon from '@lucide/svelte/icons/video-off';
	import EventClipPlayer from './EventClipPlayer.svelte';
	import FirstKeyframeState from './FirstKeyframeState.svelte';
	import LiveVideo from './LiveVideo.svelte';

	type BatteryEventClip = {
		eventId: string;
		eventType: string;
		startTimeMs: number;
		endTimeMs: number | null;
	};

	type Props = {
		camera: CameraListItem;
		health?: CameraHealth | null;
		stream: 'main' | 'sub';
		tileShape?: PeekTileShape;
		mediaFit?: PeekMediaFit;
		cornerRadiusPx?: number;
		admission?: GridTileAdmission;
		mobileFeatured?: boolean;
		desktopPaperFrame?: boolean;
		layoutMode?: boolean;
		layoutSelected?: boolean;
		layoutSize?: string;
		compactStatus?: boolean;
		compactLiveBorder?: 'hairline' | 'strong';
		compactNowMs?: number;
		compactTimeZone?: string;
		firstFrameElapsedMsOverride?: number;
		fallbackFrameUrl?: string | null;
		batteryCamera?: boolean;
		batterySleeping?: boolean;
		onbatterysleeptoggle?: (cameraId: string) => void;
		activeEventClip?: BatteryEventClip | null;
		oneventclipended?: (cameraId: string, eventId: string, capturedFrameUrl?: string) => void;
		onfocus: (cameraId: string) => void;
		onfocusptz?: (cameraId: string) => void;
		onframepresented?: (cameraId: string) => void;
		onframeactivitychange?: (cameraId: string, active: boolean) => void;
		onvisibilitychange?: (visibility: GridTileVisibility) => void;
		onlayoutpointerdown?: (event: PointerEvent) => void;
		onlayoutpointermove?: (event: PointerEvent) => void;
		onlayoutpointerup?: (event: PointerEvent) => void;
		onlayoutpointercancel?: (event: PointerEvent) => void;
		onlayoutlostpointercapture?: (event: PointerEvent) => void;
		onlayoutkeydown?: (event: KeyboardEvent) => void;
	};

	let {
		camera,
		health = null,
		stream,
		tileShape,
		mediaFit = 'contain',
		cornerRadiusPx,
		admission,
		mobileFeatured = false,
		desktopPaperFrame = false,
		layoutMode = false,
		layoutSelected = false,
		layoutSize,
		compactStatus = false,
		compactLiveBorder = 'strong',
		compactNowMs = Date.now(),
		compactTimeZone,
		firstFrameElapsedMsOverride,
		fallbackFrameUrl = null,
		batteryCamera = false,
		batterySleeping = false,
		onbatterysleeptoggle,
		activeEventClip = null,
		oneventclipended,
		onfocus,
		onfocusptz,
		onframepresented,
		onframeactivitychange,
		onvisibilitychange,
		onlayoutpointerdown,
		onlayoutpointermove,
		onlayoutpointerup,
		onlayoutpointercancel,
		onlayoutlostpointercapture,
		onlayoutkeydown
	}: Props = $props();
	let tileElement: HTMLElement | null = $state(null);
	let nativeRatio = $state<number | null>(null);
	let tileRatio = $derived(
		tileShape === '4:3' ? 4 / 3 : tileShape === 'native' ? (nativeRatio ?? 16 / 9) : 16 / 9
	);
	const admissionLabels = {
		queued: 'Waiting for a stream slot',
		capacity: 'Device stream budget reached',
		offscreen: 'Offscreen stream paused',
		hidden: 'Hidden page paused',
		unsupported: 'No browser-compatible stream',
		unavailable: 'Stream unavailable'
	};
	let suspensionReason = $derived(
		admission && admission !== 'admitted'
			? admission === 'unsupported'
				? unsupportedLiveTileMessage(camera.profiles)
				: admissionLabels[admission]
			: null
	);
	let presentation = $derived(presentPeekCamera(camera, health));
	let privacyActive = $derived(health?.privacy?.active === true);
	let hasRecentFrames = $state(false);
	let playingSleepingEventClip = $derived(
		batterySleeping &&
			!privacyActive &&
			presentation.state !== 'offline' &&
			!layoutMode &&
			activeEventClip !== null
	);
	let capturedClipFrame = $state.raw<{ eventId: string; url: string } | undefined>(undefined);
	let activeClipMaxDurationMs = $derived.by(() => {
		if (!activeEventClip) return null;
		const { startTimeMs, endTimeMs } = activeEventClip;
		if (endTimeMs !== null && endTimeMs > startTimeMs) {
			return Math.min(90_000, Math.max(15_000, endTimeMs - startTimeMs + 10_000));
		}
		return 25_000;
	});
	function finishActiveEventClip(): void {
		if (!activeEventClip) return;
		const frameUrl =
			capturedClipFrame?.eventId === activeEventClip.eventId ? capturedClipFrame.url : undefined;
		oneventclipended?.(camera.id, activeEventClip.eventId, frameUrl);
	}
	let rendersVideo = $derived(
		!privacyActive &&
			!batterySleeping &&
			presentation.state !== 'offline' &&
			(presentation.state !== 'stopped' || batteryCamera)
	);
	let showsCachedFrame = $derived(rendersVideo && !hasRecentFrames && fallbackFrameUrl !== null);
	let waitingForFirstFrame = $derived(
		rendersVideo &&
			(admission === undefined || admission === 'admitted') &&
			(showsCachedFrame ||
				(presentation.state === 'healthy' &&
					camera.profiles.some((profile) => profile.encoding !== null) &&
					!hasRecentFrames))
	);
	let firstFrameElapsedMs = $state(0);
	let effectiveFirstFrameElapsedMs = $derived(firstFrameElapsedMsOverride ?? firstFrameElapsedMs);
	let visualState = $derived(presentation.state);
	let canonicalStateLabel = $derived(presentation.state.toUpperCase());
	let label = $derived(camera.name ?? camera.id);
	let canFocus = $derived(
		(batteryCamera && !privacyActive && visualState !== 'offline') ||
			visualState === 'starting' ||
			visualState === 'healthy' ||
			visualState === 'degraded' ||
			visualState === 'stale' ||
			visualState === 'reconnecting'
	);
	let mobileSizeClass = $derived(
		tileShape
			? 'size-full'
			: compactStatus
				? 'h-full min-w-0 flex-1 basis-0'
				: desktopPaperFrame
					? 'size-full'
					: layoutMode
						? 'size-full'
						: mobileFeatured
							? 'col-span-2 aspect-video md:col-span-1'
							: 'aspect-[174/110] md:aspect-video'
	);
	let mobileCompactFlexClass = $derived(
		desktopPaperFrame || layoutMode || mobileFeatured ? 'flex' : 'hidden md:flex'
	);
	let mobileCompactInlineFlexClass = $derived(
		desktopPaperFrame || layoutMode || mobileFeatured ? 'inline-flex' : 'hidden md:inline-flex'
	);
	let mobileCompactBlockHiddenClass = $derived(
		desktopPaperFrame || layoutMode || mobileFeatured ? '' : 'hidden md:block'
	);
	let stateColor = $derived(peekCameraStateColorClass(visualState));
	let borderColor = $derived(
		layoutMode && layoutSelected
			? 'border-primary ring-1 ring-primary'
			: compactStatus &&
				  (visualState === 'degraded' || visualState === 'stale' || visualState === 'reconnecting')
				? 'border-2 border-activity'
				: compactStatus && visualState === 'offline'
					? 'border-2 border-live'
					: compactStatus
						? compactLiveBorder === 'hairline'
							? 'border-hairline'
							: 'border-hairline-strong'
						: visualState === 'degraded' ||
							  visualState === 'stale' ||
							  visualState === 'reconnecting'
							? 'border-activity'
							: visualState === 'offline'
								? 'border-hairline-strong border-dashed'
								: 'border-hairline'
	);
	let tileSurface = $derived(
		presentation.state === 'offline' ||
			(presentation.state === 'stopped' && !batteryCamera) ||
			(batterySleeping && !fallbackFrameUrl && !playingSleepingEventClip)
			? 'bg-surface'
			: 'bg-video'
	);
	let headerSurface = $derived(
		presentation.state === 'offline' ||
			(presentation.state === 'stopped' && !batteryCamera) ||
			(batterySleeping && !fallbackFrameUrl && !playingSleepingEventClip)
			? 'bg-raised text-foreground'
			: 'bg-video/75 text-white'
	);
	let compactObservedAtMs = $derived.by(() => {
		const latestStream = health?.streams.reduce<(typeof health.streams)[number] | null>(
			(latest, candidate) =>
				latest === null || candidate.report_age_ms < latest.report_age_ms ? candidate : latest,
			null
		);
		if (!latestStream) return null;
		return latestStream.updated_at_ms >= Date.UTC(2000, 0, 1)
			? latestStream.updated_at_ms
			: compactNowMs - latestStream.report_age_ms;
	});
	let compactObservedTime = $derived(formatCompactTime(compactObservedAtMs, true));
	let compactObservedMinute = $derived(formatCompactTime(compactObservedAtMs, false));
	let compactStateDetail = $derived(
		presentation.detail?.replace(/^(\d+)% frames dropped$/i, '$1% of frames dropped') ??
			'Camera health evidence unavailable'
	);
	let recordingDiagnostics = $derived(presentPeekRecordingDiagnostics(health));

	$effect(() => {
		if (!waitingForFirstFrame || firstFrameElapsedMsOverride !== undefined) {
			firstFrameElapsedMs = 0;
			return;
		}
		const startedAt = performance.now();
		const updateElapsed = () => {
			firstFrameElapsedMs = Math.max(0, performance.now() - startedAt);
		};
		updateElapsed();
		const timer = window.setInterval(updateElapsed, 100);
		return () => window.clearInterval(timer);
	});

	$effect(() => {
		if (!tileElement || !onvisibilitychange) return;
		return observeGridVisibility(tileElement, camera.id, onvisibilitychange);
	});

	function cameraHref(): string {
		return `${resolve('/camera')}?camera=${encodeURIComponent(camera.id)}`;
	}

	function formatCompactTime(timestampMs: number | null, includeSeconds: boolean): string {
		if (timestampMs === null) return '—';
		return getCompactTimeFormatter(compactTimeZone, includeSeconds).format(new Date(timestampMs));
	}

	function handleFrameActivity(active: boolean): void {
		if (active) return;
		setFrameReady(false);
	}

	function handleFramePresented(frame: {
		width: number;
		height: number;
		stream: 'main' | 'sub';
		status: 'queued' | 'connecting' | 'live' | 'unavailable';
	}): void {
		if (frame.status !== 'live') {
			setFrameReady(false);
			return;
		}
		if (frame.stream !== stream) {
			setFrameReady(false);
			return;
		}
		const expectedResolution = camera.profiles.find(
			(profile) => profile.stream === stream
		)?.resolution;
		if (!videoResolutionMatches(expectedResolution, frame.width, frame.height)) {
			setFrameReady(false);
			return;
		}
		if (!hasRecentFrames) {
			const video = tileElement?.querySelector<HTMLVideoElement>('video');
			if (!video || !videoFrameIsVisible(video)) {
				setFrameReady(false);
				return;
			}
		}
		onframepresented?.(camera.id);
		setFrameReady(true);
	}

	function setFrameReady(ready: boolean): void {
		if (hasRecentFrames === ready) return;
		hasRecentFrames = ready;
		onframeactivitychange?.(camera.id, ready);
	}
</script>

{#snippet wallHealthEvidence()}
	{#if !showsCachedFrame && (presentation.state === 'degraded' || presentation.state === 'stale')}
		<div
			data-peek-camera-region="evidence"
			role="status"
			class="w-full rounded-sm border border-activity bg-black/80 px-2 py-1 text-2xs leading-[14px] text-white"
		>
			{canonicalStateLabel}
			{'\u2014'} <span>{presentation.detail}</span>
		</div>
	{/if}
{/snippet}

<article
	bind:this={tileElement}
	data-peek-camera={camera.id}
	data-peek-tile-shape={tileShape}
	data-peek-media-fit={mediaFit}
	data-peek-admission={admission}
	style:--peek-tile-ratio={tileShape ? tileRatio : undefined}
	style:border-radius={cornerRadiusPx === undefined ? undefined : `${cornerRadiusPx}px`}
	style:border-width={cornerRadiusPx === 0 && rendersVideo ? '0px' : undefined}
	style:outline={cornerRadiusPx === 0 &&
	(visualState === 'degraded' || visualState === 'stale' || visualState === 'reconnecting')
		? '1px solid var(--color-activity)'
		: undefined}
	style:outline-offset={cornerRadiusPx === 0 ? '-1px' : undefined}
	data-peek-camera-state={visualState}
	data-peek-camera-privacy={privacyActive ? 'active' : undefined}
	data-peek-camera-size={layoutMode ? 'layout' : mobileFeatured ? 'featured' : 'compact'}
	class="group relative min-w-0 overflow-hidden rounded-lg border md:col-span-1 {tileSurface} {borderColor} {mobileSizeClass}"
>
	{#if privacyActive}
		<div class="absolute inset-0 grid place-items-center bg-surface px-4 text-center">
			<div class="space-y-1.5">
				<VideoOffIcon class="mx-auto size-5 text-primary-soft" />
				<p class="text-sm font-semibold">Privacy active</p>
				<p class="text-xs text-text-muted">Server media delivery is blocked.</p>
			</div>
		</div>
	{:else if batterySleeping && presentation.state !== 'offline'}
		{#if activeEventClip && !layoutMode}
			<div data-peek-battery-event-clip={activeEventClip.eventId} class="absolute inset-0 bg-video">
				{#key activeEventClip.eventId}
					<EventClipPlayer
						sourceId={camera.id}
						startTimeMs={activeEventClip.startTimeMs}
						endTimeMs={activeEventClip.endTimeMs}
						{fallbackFrameUrl}
						{mediaFit}
						muted
						controls={false}
						maxPlayDurationMs={activeClipMaxDurationMs}
						onframecaptured={(url) =>
							(capturedClipFrame = { eventId: activeEventClip.eventId, url })}
						onended={finishActiveEventClip}
						onunavailable={finishActiveEventClip}
					/>
				{/key}
				{#if !compactStatus}
					<span
						class="pointer-events-none absolute top-2.5 left-2.5 z-20 inline-flex items-center gap-1.5 rounded-sm bg-video/85 px-2 py-1 font-mono text-2xs tracking-caps text-white"
					>
						<span class="size-1.5 rounded-full bg-activity"></span>
						EVENT · {activeEventClip.eventType.toUpperCase()}
					</span>
				{/if}
			</div>
		{:else if fallbackFrameUrl}
			<div data-peek-battery-sleeping="true" class="absolute inset-0 bg-video">
				<img
					data-peek-sleeping-frame
					src={fallbackFrameUrl}
					alt=""
					class="pointer-events-none size-full"
					style:object-fit={mediaFit}
				/>
				<div class="pointer-events-none absolute inset-0 bg-black/25"></div>
				{#if !compactStatus && !layoutMode}
					<span
						class="pointer-events-none absolute top-2.5 left-2.5 z-20 inline-flex items-center gap-1.5 rounded-sm bg-video/80 px-2 py-1 font-mono text-2xs tracking-caps text-white/90"
					>
						<MoonIcon class="size-3" strokeWidth={1.75} />
						SLEEPING
					</span>
				{/if}
			</div>
		{:else}
			<div
				data-peek-battery-sleeping="true"
				class="absolute inset-0 grid place-items-center bg-surface px-4 text-center"
			>
				<div class="space-y-1.5">
					<MoonIcon class="mx-auto size-5 text-text-muted" strokeWidth={1.75} />
					<p class="text-sm font-semibold text-foreground">Sleeping</p>
					<p class="text-xs text-text-muted">Sleeping on dashboard to save battery.</p>
				</div>
			</div>
		{/if}
	{:else if rendersVideo}
		<LiveVideo
			cameraId={camera.id}
			cameraName={label}
			{stream}
			audioEnabled={false}
			{fallbackFrameUrl}
			{mediaFit}
			mediaAspectRatio={tileShape ? tileRatio : undefined}
			{suspensionReason}
			showFreshness={admission !== undefined}
			statusOverlay={admission === undefined ? undefined : wallHealthEvidence}
			onvideosizechange={({ width, height }) => {
				nativeRatio = stableNativeRatio(nativeRatio, width, height);
			}}
			showDiagnostics={!compactStatus && !layoutMode}
			showTalkbackError={false}
			diagnosticsLabel={!compactStatus && !layoutMode ? label : undefined}
			diagnosticsStatusClass={stateColor}
			diagnosticsRecording={recordingDiagnostics}
			onframeactivitychange={handleFrameActivity}
			onframepresented={handleFramePresented}
			class="size-full overflow-hidden rounded-[inherit]"
		/>
	{:else}
		<div class="absolute inset-0 bg-surface"></div>
	{/if}

	{#if compactStatus}
		<div
			data-peek-camera-region="compact-status"
			class="pointer-events-none absolute inset-0 z-20 flex flex-col justify-between p-3 {presentation.state ===
				'offline' || presentation.state === 'stopped'
				? 'text-foreground'
				: 'text-white'}"
		>
			<div class="flex items-center justify-between gap-2 font-mono text-2xs">
				<span
					class="inline-flex h-[22px] min-w-[76px] items-center justify-center gap-1.5 self-start rounded-xs px-2 leading-3 tracking-[0.08em] text-white {presentation.state ===
					'offline'
						? 'min-w-28 bg-live'
						: presentation.state === 'healthy'
							? 'bg-[#237A58E6]'
							: presentation.state === 'unknown' || presentation.state === 'stopped'
								? 'bg-text-muted'
								: 'bg-[#A87310E6]'}"
				>
					<span class="tracking-[0.08em]">
						{canonicalStateLabel}
					</span>
				</span>
				{#if presentation.state !== 'offline'}
					<span
						class="leading-3 {presentation.state === 'stopped'
							? 'text-text-muted'
							: 'text-[#FFFFFFD1]'}"
					>
						{compactObservedTime}
					</span>
				{/if}
			</div>

			{#if presentation.state === 'offline'}
				<div class="space-y-1.5 text-center">
					<p class="text-lg leading-5 font-semibold">
						{presentation.detail ?? 'Camera transport is offline'}
					</p>
					<p class="font-mono text-2xs leading-3 tracking-caps text-live-text uppercase">
						Last report {compactObservedMinute}
					</p>
					<span
						class="pointer-events-auto inline-flex h-[30px] w-[86px] items-center justify-center rounded-sm bg-primary text-sm leading-4 font-semibold text-on-primary"
					>
						Diagnose
					</span>
				</div>
			{/if}

			<div class="flex items-center justify-between gap-2">
				<div class="flex min-w-0 flex-1 flex-col gap-[5px]">
					<p class="truncate text-md leading-[18px] font-semibold">{label}</p>
					{#if presentation.state !== 'healthy' && presentation.state !== 'offline'}
						<p
							class="font-mono text-2xs leading-3 tracking-caps uppercase {presentation.state ===
							'stopped'
								? 'text-text-muted'
								: 'text-white/70'}"
						>
							{compactStateDetail}
						</p>
					{/if}
				</div>
				{#if presentation.state === 'healthy' || presentation.state === 'offline'}
					<span
						class="shrink-0 font-mono text-2xs leading-3 {presentation.state === 'offline'
							? 'text-text-faint'
							: 'text-white/60'}"
					>
						{presentation.state === 'offline'
							? `LAST REPORT ${compactObservedTime}`
							: `${stream.toUpperCase()} · ${Math.round(presentation.fps ?? 0)}FPS`}
					</span>
				{/if}
			</div>
		</div>
	{:else}
		<div
			data-peek-camera-region="header"
			class="pointer-events-none absolute inset-x-0 top-0 z-20 flex items-start justify-between gap-2 p-2.5"
		>
			{#if layoutMode}
				<span
					data-peek-camera-label
					class="flex min-w-0 items-center gap-2 rounded-sm px-2.5 py-1.5 text-xs font-medium {headerSurface}"
				>
					<span class="size-1.5 shrink-0 rounded-full {stateColor}"></span>
					<span class="truncate">{label}</span>
					<span class="font-mono text-2xs tracking-caps">{canonicalStateLabel}</span>
				</span>
			{/if}
			{#if layoutMode && layoutSize && layoutSelected}
				<span
					class="flex shrink-0 items-center rounded-sm bg-primary px-2.5 py-1.5 font-mono text-2xs font-semibold tracking-caps text-on-primary"
				>
					{layoutSize}
				</span>
			{/if}
			{#if !layoutMode && !rendersVideo}
				<span
					data-peek-camera-label
					class="ml-auto flex min-w-0 items-center gap-2 rounded-sm px-2.5 py-1.5 text-xs font-medium {headerSurface}"
				>
					<span class="size-1.5 shrink-0 rounded-full {stateColor}"></span>
					<span class="truncate">{label}</span>
				</span>
			{/if}
		</div>
	{/if}

	{#if waitingForFirstFrame}
		<FirstKeyframeState
			{label}
			elapsedMs={effectiveFirstFrameElapsedMs}
			frameUrl={fallbackFrameUrl}
			{mediaFit}
			class="absolute inset-0 z-20"
		/>
	{/if}

	{#if !batterySleeping && admission === undefined && !showsCachedFrame && !compactStatus && (presentation.state === 'degraded' || presentation.state === 'stale')}
		<div
			data-peek-camera-region="evidence"
			class="pointer-events-none absolute right-2.5 left-2.5 z-20 rounded-sm border border-activity bg-black/75 font-medium text-white backdrop-blur-xs {mobileFeatured
				? 'bottom-9 px-2.5 py-2 text-xs'
				: 'bottom-2 px-2 py-1.5 text-2xs'} md:bottom-9 md:px-2.5 md:py-2 md:text-xs"
			role="status"
		>
			{#if mobileFeatured}<span>{canonicalStateLabel} —</span>{:else}<span class="hidden md:inline"
					>{canonicalStateLabel} —</span
				>{/if}{' '}{presentation.detail}
		</div>
	{:else if !batterySleeping && !showsCachedFrame && !compactStatus && (presentation.state === 'reconnecting' || presentation.state === 'starting')}
		<div
			class="pointer-events-none absolute inset-0 z-20 grid place-items-center px-3 pt-8 text-center md:px-6 md:pt-0"
		>
			<div data-peek-camera-region="evidence" class="space-y-1 text-white md:space-y-2">
				<RefreshCwIcon
					class="mx-auto size-5 text-text-muted {mobileCompactBlockHiddenClass}"
					strokeWidth={1.75}
				/>
				<p class="text-sm font-medium">{canonicalStateLabel}</p>
				<p class="text-xs text-white/70">{presentation.detail}</p>
			</div>
		</div>
	{:else if !showsCachedFrame && !compactStatus && presentation.state === 'offline'}
		<div
			class="absolute inset-0 z-20 grid place-items-center px-3 pt-8 text-center md:px-6 md:pt-0"
		>
			<div data-peek-camera-region="evidence" class="space-y-1 md:space-y-2">
				<VideoOffIcon
					class="mx-auto size-5 text-live {mobileCompactBlockHiddenClass}"
					strokeWidth={1.75}
				/>
				<p class="text-sm font-semibold text-foreground">Offline</p>
				<p class="text-xs text-text-muted {mobileCompactBlockHiddenClass}">
					{presentation.detail}
				</p>
				<a
					href={resolve('/system-health')}
					class="relative z-30 h-8 items-center rounded-sm border border-hairline-strong bg-raised px-3 text-xs font-medium text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {mobileCompactInlineFlexClass}"
				>
					Diagnose
				</a>
			</div>
		</div>
	{:else if !batterySleeping && !rendersVideo && !showsCachedFrame && !compactStatus && (presentation.state === 'unknown' || presentation.state === 'stopped')}
		<div
			class="absolute inset-0 z-20 grid place-items-center px-3 pt-8 text-center md:px-6 md:pt-0"
		>
			<div data-peek-camera-region="evidence" class="space-y-1 md:space-y-2">
				<VideoOffIcon class="mx-auto size-5 text-text-muted" strokeWidth={1.75} />
				<p class="text-sm font-semibold text-foreground">{canonicalStateLabel}</p>
				<p class="text-xs text-text-muted">{presentation.detail}</p>
			</div>
		</div>
	{/if}

	{#if layoutMode}
		<button
			type="button"
			class="absolute inset-0 z-10 rounded-[inherit] focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
			aria-label={`Select ${label} layout tile`}
			aria-pressed={layoutSelected}
			onclick={() => onfocus(camera.id)}
			onpointerdown={onlayoutpointerdown}
			onpointermove={onlayoutpointermove}
			onpointerup={onlayoutpointerup}
			onpointercancel={onlayoutpointercancel}
			onlostpointercapture={onlayoutlostpointercapture}
			onkeydown={onlayoutkeydown}
		></button>
	{:else if canFocus}
		<button
			type="button"
			data-peek-focus={camera.id}
			class="absolute inset-0 z-10 rounded-[inherit] focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none focus-visible:ring-inset"
			aria-label={`Focus ${label} live view`}
			onclick={() => onfocus(camera.id)}
		></button>
	{/if}

	{#if !layoutMode}
		<a
			href={cameraHref()}
			class="absolute top-2.5 right-2.5 z-30 hidden size-7 translate-y-9 place-items-center rounded-sm bg-video/75 text-white opacity-0 transition-opacity group-hover:opacity-100 focus:opacity-100 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:grid"
			title={`Open ${label} camera`}
		>
			<CameraIcon class="size-3.5" strokeWidth={1.75} />
			<span class="sr-only">Open {label} camera</span>
		</a>
		{#if camera.capabilities?.ptz && !batterySleeping && !privacyActive && onfocusptz}
			<button
				type="button"
				data-peek-tile-ptz={camera.id}
				aria-label={`Open ${label} with PTZ controls`}
				title="PTZ controls"
				class="absolute top-2.5 right-2.5 z-30 hidden size-7 translate-y-[74px] place-items-center rounded-sm bg-video/75 text-white opacity-0 transition-opacity group-focus-within:opacity-100 group-hover:opacity-100 hover:bg-video focus:opacity-100 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:grid"
				onclick={(event) => {
					event.stopPropagation();
					onfocusptz(camera.id);
				}}
			>
				<MoveIcon class="size-3.5" strokeWidth={1.75} />
			</button>
		{/if}
		{#if batteryCamera && !compactStatus && !privacyActive && presentation.state !== 'offline' && onbatterysleeptoggle}
			<button
				type="button"
				data-peek-battery-toggle={camera.id}
				data-peek-battery-sleeping={batterySleeping ? 'true' : 'false'}
				aria-label={batterySleeping
					? `Wake ${label} live stream`
					: `Put ${label} to sleep to save battery`}
				title={batterySleeping ? 'Wake live stream' : 'Sleep to save battery'}
				class="absolute right-2.5 bottom-2.5 z-30 inline-flex min-h-8 items-center gap-1.5 rounded-sm px-2.5 py-1 text-xs font-medium shadow-sm focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {batterySleeping
					? 'bg-primary text-on-primary hover:bg-primary/90'
					: 'border border-white/15 bg-video/80 text-white hover:bg-video'}"
				onclick={() => onbatterysleeptoggle(camera.id)}
			>
				{#if batterySleeping}
					<PlayIcon class="size-3.5" strokeWidth={1.75} />
					<span>Wake</span>
				{:else}
					<MoonIcon class="size-3.5" strokeWidth={1.75} />
					<span>Sleep</span>
				{/if}
			</button>
		{/if}
	{/if}

	{#if !compactStatus && (layoutMode || desktopPaperFrame)}
		<div
			data-peek-camera-region="footer"
			class="pointer-events-none absolute inset-x-0 bottom-0 z-20 items-end justify-between gap-2 p-2.5 font-mono text-2xs text-white/80 {mobileCompactFlexClass}"
		>
			{#if layoutMode && layoutSize}
				<span class="tracking-caps">
					{layoutSelected ? stream.toUpperCase() : `${layoutSize} · ${stream.toUpperCase()}`}
				</span>
				<span class="tracking-caps">{layoutSelected ? '16:9 LOCKED' : ''}</span>
			{:else}
				{#if desktopPaperFrame && compactObservedTime}<span>{compactObservedTime}</span>{/if}
				{#if desktopPaperFrame && camera.capabilities?.ptz}
					<span class="rounded-sm bg-primary px-2.5 py-1.5 font-semibold tracking-caps text-white"
						>PTZ</span
					>
				{/if}
			{/if}
		</div>
	{/if}
</article>
