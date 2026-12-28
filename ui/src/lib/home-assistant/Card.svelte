<script lang="ts">
	import ArrowLeft from '@lucide/svelte/icons/arrow-left';
	import ChevronLeft from '@lucide/svelte/icons/chevron-left';
	import ChevronRight from '@lucide/svelte/icons/chevron-right';
	import Copy from '@lucide/svelte/icons/copy';
	import ExternalLink from '@lucide/svelte/icons/external-link';
	import History from '@lucide/svelte/icons/history';
	import List from '@lucide/svelte/icons/list';
	import RefreshCw from '@lucide/svelte/icons/refresh-cw';
	import ShieldOff from '@lucide/svelte/icons/shield-off';
	import X from '@lucide/svelte/icons/x';
	import { defaultFeatures, type CardAction, type CardSource } from './config';
	import {
		sourceKey,
		type PtzMovement,
		type PtzPresetChoice,
		type TimelinePlaybackHandle
	} from './connection-manager';
	import type { CardLiveEvent } from './direct-events';
	import type { VideoTileStats } from './direct-peer';
	import type {
		StoredPlaybackStatus,
		TimelineCoverageRange,
		TimelineEventMarker,
		TimelineQueryData
	} from './direct-stored-media';
	import type { CardView } from './elements.svelte';
	import EventsStrip from './EventsStrip.svelte';
	import { isSourcePrivate, resolveBadgeText } from './ha-bridge';
	import TimelineBar from './TimelineBar.svelte';
	import VideoTile from './VideoTile.svelte';

	type Props = {
		state: CardView;
		onretry: () => void;
		ondemand: (sources: CardSource[]) => void;
		onaudio?: (sourceIds: string[]) => void;
		onevents?: (sourceIds: string[]) => void;
		onquerytimeline?: (
			sourceId: string,
			startMs: number,
			endMs: number
		) => Promise<TimelineQueryData>;
		onopentimeline?: (
			sourceId: string,
			timestampMs: number,
			endTimeMs: number,
			playbackRate: number,
			onstatus: (status: StoredPlaybackStatus) => void
		) => Promise<TimelinePlaybackHandle | null>;
		onmute?: (sourceId: string, muted: boolean) => void;
		onstarttalkback?: (sourceId: string) => void;
		onstoptalkback?: () => void;
		onplayreply?: (sourceId: string, assetId: string) => void;
		onplaychime?: (sourceId: string, assetId: string) => void;
		onptzmove?: (sourceId: string, movement: PtzMovement) => void;
		onptzstop?: (sourceId: string) => void;
		onlistpresets?: (sourceId: string) => Promise<PtzPresetChoice[]>;
		ongotopreset?: (sourceId: string, presetId: number) => void;
		onsnapshot?: (sourceId: string) => Promise<{ dataUrl: string; contentType: string } | null>;
		ongetstats?: (key: string) => Promise<VideoTileStats | null>;
		onaction?: (action: CardAction) => void;
		ondismisstrigger?: () => void;
	};

	let {
		state: view,
		onretry,
		ondemand,
		onaudio,
		onevents,
		onquerytimeline,
		onopentimeline,
		onmute,
		onstarttalkback,
		onstoptalkback,
		onplayreply,
		onplaychime,
		onptzmove,
		onptzstop,
		onlistpresets,
		ongotopreset,
		onsnapshot,
		ongetstats,
		onaction,
		ondismisstrigger
	}: Props = $props();

	let cardElement: HTMLElement | undefined = $state();
	let manualFocusId = $state<string | null>(null);
	let selectedSourceId = $state<string | null>(null);
	let dismissedNotice = $state<string | null>(null);
	let unmutedSourceId = $state<string | null>(null);
	let originCopied = $state(false);
	let activeZoomScale = $state(1);
	let swipeStartX = $state<number | null>(null);
	let eventsOpen = $state(false);
	let timelineOpen = $state(false);
	let timelineHours = $state(6);
	let timelineStartMs = $state(0);
	let timelineEndMs = $state(0);
	let timelineRanges = $state.raw<TimelineCoverageRange[]>([]);
	let timelineEvents = $state.raw<TimelineEventMarker[]>([]);
	let timelineLoading = $state(false);
	let timelineMessage = $state<string | null>(null);
	let timelineStatus = $state.raw<StoredPlaybackStatus | null>(null);
	let timelineRate = $state(1);
	let timelinePlaying = $state(true);
	let timelineHandle: TimelinePlaybackHandle | null = null;
	let timelineSourceId = $state<string | null>(null);
	let timelineRequestSeq = 0;
	let pendingConfiguredTimeline = false;
	let localTalkbackActive = false;
	let originCopyTimer: ReturnType<typeof setTimeout> | undefined;
	let configuredViewApplied: string | null = null;

	let config = $derived(view.config);
	let features = $derived(config?.features ?? defaultFeatures);
	let allSources = $derived(config?.sources ?? []);
	let activeSources = $derived(
		allSources.filter((source) => !isSourcePrivate(source, view.watchedStates))
	);
	let hiddenPrivacyCount = $derived(allSources.length - activeSources.length);
	let layout = $derived(config?.layout ?? 'grid');
	let triggeredSource = $derived(
		activeSources.find((source) => source.source_id === view.triggeredSourceId) ?? null
	);
	let focused = $derived(
		layout === 'grid'
			? (triggeredSource ??
					activeSources.find((source) => source.source_id === manualFocusId) ??
					null)
			: null
	);
	let selectedSource = $derived(
		activeSources.find((source) => source.source_id === selectedSourceId) ?? null
	);
	let primarySource = $derived(
		layout === 'single' || layout === 'hero'
			? (triggeredSource ?? selectedSource ?? activeSources[0] ?? null)
			: focused
	);
	let stripSources = $derived(
		layout === 'hero' && activeSources.length > 1
			? activeSources.filter((source) => source.source_id !== primarySource?.source_id)
			: []
	);
	let demandedSources = $derived.by(() => {
		const list =
			layout === 'single' || focused ? (primarySource ? [primarySource] : []) : activeSources;
		return list.map((source) => {
			const isPrimary = source.source_id === primarySource?.source_id;
			const targetQuality = isPrimary
				? (source.focus_quality ?? config?.focus_quality ?? source.quality)
				: source.quality;
			return targetQuality === source.quality ? source : { ...source, quality: targetQuality };
		});
	});
	let isSingleView = $derived(layout === 'single' || Boolean(focused));
	let showCycleControls = $derived(isSingleView && activeSources.length > 1);
	let headerHidden = $derived(
		Boolean(config?.hide_header) && !view.snapshot?.message && !view.triggeredSourceId
	);
	let activeCompatibilityNotice = $derived(
		view.snapshot?.compatibilityNotice && view.snapshot.compatibilityNotice !== dismissedNotice
			? view.snapshot.compatibilityNotice
			: null
	);
	let liveEvents = $derived(view.snapshot?.events ?? []);
	let canAnyTimeline = $derived(
		features.timeline &&
			activeSources.some((source) => Boolean(sourceCapabilities(source)?.hasRecording))
	);
	let timelineTarget = $derived(primarySource ?? activeSources[0] ?? null);

	$effect(() => {
		const nextView = config?.view ?? 'live';
		if (nextView === configuredViewApplied) return;
		configuredViewApplied = nextView;
		if (nextView === 'events') eventsOpen = true;
		else if (nextView === 'timeline') {
			timelineOpen = true;
			pendingConfiguredTimeline = true;
		}
	});

	$effect(() => {
		if (
			pendingConfiguredTimeline &&
			view.visible &&
			timelineTarget &&
			onquerytimeline &&
			onopentimeline
		) {
			pendingConfiguredTimeline = false;
			void openTimelineFor(timelineTarget.source_id);
		}
	});

	$effect(() => {
		if (timelineSourceId && primarySource && primarySource.source_id !== timelineSourceId) {
			exitTimeline();
		} else if (
			timelineSourceId &&
			!activeSources.some((source) => source.source_id === timelineSourceId)
		) {
			exitTimeline();
		}
	});

	$effect(() => {
		const activeTalkback = view.snapshot?.talkbackSourceId ?? null;
		if (!activeTalkback) {
			localTalkbackActive = false;
			return;
		}
		if (
			localTalkbackActive &&
			!activeSources.some((source) => source.source_id === activeTalkback)
		) {
			stopTalkback();
		} else if (
			localTalkbackActive &&
			(isSingleView || layout === 'hero') &&
			primarySource &&
			primarySource.source_id !== activeTalkback
		) {
			stopTalkback();
		}
	});

	$effect(() => {
		return () => {
			clearTimeout(originCopyTimer);
			originCopyTimer = undefined;
		};
	});

	$effect(() => {
		const ids =
			features.events && view.visible && (eventsOpen || activeSources.length > 0)
				? activeSources.map((source) => source.source_id)
				: [];
		onevents?.(ids);
	});

	$effect(() => {
		if (!timelineOpen || !view.visible) {
			void closeTimelinePlayback();
		}
	});

	$effect(() => {
		return () => {
			void closeTimelinePlayback();
		};
	});

	$effect(() => {
		ondemand(demandedSources);
	});

	$effect(() => {
		const ids = unmutedSourceId && view.visible ? [unmutedSourceId] : [];
		onaudio?.(ids);
	});

	let hasMultipleSources = $derived(activeSources.length >= 2);
	let talkbackActive = $derived(Boolean(view.snapshot?.talkbackSourceId));
	let zoomActive = $derived(activeZoomScale > 1.01);

	$effect(() => {
		const cycleSeconds = config?.cycle_seconds ?? 0;
		if (
			cycleSeconds < 5 ||
			!view.visible ||
			!hasMultipleSources ||
			(layout !== 'single' && layout !== 'hero') ||
			Boolean(view.triggeredSourceId) ||
			talkbackActive ||
			zoomActive
		) {
			return;
		}
		const timer = setInterval(() => stepCamera(1), cycleSeconds * 1000);
		return () => clearInterval(timer);
	});

	function sourceTitle(source: CardSource): string {
		return (
			source.title ??
			view.snapshot?.cameras.find((camera) => camera.source_id === source.source_id)?.title ??
			source.source_id
		);
	}

	function sourceCapabilities(source: CardSource) {
		return view.snapshot?.cameras.find((camera) => camera.source_id === source.source_id)
			?.capabilities;
	}

	function sourceBadges(source: CardSource) {
		return (source.badges ?? [])
			.map((badge) => resolveBadgeText(badge, view.watchedStates))
			.filter((item): item is NonNullable<typeof item> => item !== null);
	}

	function demandedFor(source: CardSource): CardSource {
		return demandedSources.find((item) => item.source_id === source.source_id) ?? source;
	}

	function recentEventFor(sourceId: string) {
		const now = Date.now();
		const match = liveEvents.find(
			(item) => item.sourceId === sourceId && now - item.startMs <= 30_000
		);
		return match ? { eventType: match.eventType, confidence: match.confidence } : null;
	}

	function canJumpToRecording(sourceId: string): boolean {
		return Boolean(
			features.timeline &&
			view.snapshot?.cameras.find((camera) => camera.source_id === sourceId)?.capabilities
				?.hasRecording
		);
	}

	async function closeTimelinePlayback() {
		timelineRequestSeq += 1;
		const handle = timelineHandle;
		timelineHandle = null;
		timelineSourceId = null;
		timelineStatus = null;
		if (handle) await handle.close().catch(() => undefined);
	}

	async function openTimelineFor(sourceId: string, seekMs?: number, hours = timelineHours) {
		if (!onquerytimeline || !onopentimeline) return;
		await closeTimelinePlayback();
		const seq = timelineRequestSeq;
		pendingConfiguredTimeline = false;
		timelineOpen = true;
		if (layout === 'hero' || layout === 'single') selectedSourceId = sourceId;
		else manualFocusId = sourceId;
		timelineSourceId = sourceId;
		timelineHours = hours;
		const endMs = Date.now();
		const startMs = endMs - hours * 3_600_000;
		timelineStartMs = startMs;
		timelineEndMs = endMs;
		timelineLoading = true;
		timelineMessage = null;
		try {
			const data = await onquerytimeline(sourceId, startMs, endMs);
			if (seq !== timelineRequestSeq) return;
			timelineRanges = data.ranges;
			timelineEvents = data.events;
			const lastRange = data.ranges[data.ranges.length - 1];
			const targetMs =
				seekMs ??
				(lastRange ? Math.max(lastRange.startMs, lastRange.endMs - 60_000) : endMs - 60_000);
			if (data.ranges.length === 0) {
				timelineMessage = 'No recordings in this time range.';
				return;
			}
			timelinePlaying = true;
			const handle = await onopentimeline(sourceId, targetMs, endMs, timelineRate, (status) => {
				if (seq === timelineRequestSeq) timelineStatus = status;
			});
			if (seq !== timelineRequestSeq) {
				if (handle) await handle.close().catch(() => undefined);
				return;
			}
			timelineHandle = handle;
		} catch {
			if (seq === timelineRequestSeq) {
				timelineMessage = 'Timeline is unavailable for this camera.';
			}
		} finally {
			if (seq === timelineRequestSeq) {
				timelineLoading = false;
			}
		}
	}

	function exitTimeline() {
		timelineOpen = false;
		void closeTimelinePlayback();
	}

	function jumpToEvent(event: CardLiveEvent) {
		eventsOpen = false;
		void openTimelineFor(event.sourceId, Math.max(0, event.startMs - 3_000));
	}

	function stepCamera(delta: number) {
		if (activeSources.length < 2) return;
		const currentIndex = Math.max(
			0,
			activeSources.findIndex((source) => source.source_id === primarySource?.source_id)
		);
		const nextIndex = (currentIndex + delta + activeSources.length) % activeSources.length;
		const nextId = activeSources[nextIndex]!.source_id;
		if (layout === 'hero' || layout === 'single') selectedSourceId = nextId;
		else manualFocusId = nextId;
		ondismisstrigger?.();
	}

	function startTalkback(sourceId: string) {
		localTalkbackActive = true;
		onstarttalkback?.(sourceId);
	}

	function stopTalkback() {
		localTalkbackActive = false;
		onstoptalkback?.();
	}

	function toggleMute(sourceId: string) {
		const next = unmutedSourceId === sourceId ? null : sourceId;
		if (unmutedSourceId && unmutedSourceId !== next) onmute?.(unmutedSourceId, true);
		unmutedSourceId = next;
		if (next) onmute?.(next, false);
	}

	function copyOrigin() {
		const origin = globalThis.location?.origin;
		if (!origin || !navigator.clipboard?.writeText) return;
		void navigator.clipboard
			.writeText(origin)
			.then(() => {
				originCopied = true;
				clearTimeout(originCopyTimer);
				originCopyTimer = setTimeout(() => {
					originCopied = false;
					originCopyTimer = undefined;
				}, 1800);
			})
			.catch(() => undefined);
	}

	function handleKeydown(event: KeyboardEvent) {
		const target = event.target instanceof Element ? event.target : null;
		if (event.key === 'Escape' && manualFocusId && !target?.closest('input, select, textarea')) {
			manualFocusId = null;
			ondismisstrigger?.();
			return;
		}
		if (
			target?.closest('button, input, select, textarea, a, [role="slider"], [role="application"]')
		) {
			return;
		}
		if (event.key === 'ArrowLeft' && showCycleControls && activeZoomScale <= 1.01) {
			stepCamera(-1);
		} else if (event.key === 'ArrowRight' && showCycleControls && activeZoomScale <= 1.01) {
			stepCamera(1);
		} else if (event.key.toLowerCase() === 'm' && primarySource) {
			toggleMute(primarySource.source_id);
		}
	}

	function handlePointerDown(event: PointerEvent) {
		if (!showCycleControls || activeZoomScale > 1.01 || event.pointerType !== 'touch') return;
		swipeStartX = event.clientX;
	}

	function handlePointerUp(event: PointerEvent) {
		if (swipeStartX === null) return;
		const deltaX = event.clientX - swipeStartX;
		swipeStartX = null;
		if (Math.abs(deltaX) < 56) return;
		stepCamera(deltaX < 0 ? 1 : -1);
	}
	$effect(() => {
		const element = cardElement;
		if (!element) return;
		const controller = new AbortController();
		const options = { signal: controller.signal };
		element.addEventListener('keydown', handleKeydown, options);
		element.addEventListener('pointerdown', handlePointerDown, options);
		element.addEventListener('pointerup', handlePointerUp, options);
		return () => controller.abort();
	});
</script>

<ha-card
	bind:this={cardElement}
	class={['keeppeek-card', { kiosk: headerHidden }]}
	aria-label={config?.title ?? 'KeepPeek cameras'}
>
	{#if view.incomplete}
		<div class="onboarding-state">
			<h2>Set up KeepPeek</h2>
			<ol>
				<li>Open the card visual editor.</li>
				<li>Enter your KeepPeek endpoint and dedicated User access key.</li>
				<li>Select <strong>Load sources</strong> and add your cameras.</li>
			</ol>
		</div>
	{:else}
		{#if !headerHidden}
			<header class="card-heading">
				{#if focused && layout !== 'single'}
					<button
						type="button"
						class="icon-button"
						title="Show all cameras"
						aria-label="Show all cameras"
						onclick={() => {
							manualFocusId = null;
							ondismisstrigger?.();
						}}
					>
						<ArrowLeft size={18} />
					</button>
				{/if}
				<h2>{config?.title ?? 'KeepPeek'}</h2>
				{#if view.triggeredSourceId}
					<button
						type="button"
						class="trigger-pill"
						aria-label="Dismiss triggered camera"
						onclick={() => {
							manualFocusId = null;
							ondismisstrigger?.();
						}}
					>
						Triggered <X size={14} />
					</button>
				{/if}
				{#if showCycleControls}
					<button
						type="button"
						class="icon-button"
						aria-label="Previous camera"
						title="Previous camera"
						onclick={() => stepCamera(-1)}
					>
						<ChevronLeft size={18} />
					</button>
					<button
						type="button"
						class="icon-button"
						aria-label="Next camera"
						title="Next camera"
						onclick={() => stepCamera(1)}
					>
						<ChevronRight size={18} />
					</button>
				{/if}
				{#if config?.keeppeek_link && config.endpoint}
					<a
						class="icon-button link-button"
						href={config.endpoint}
						target="_blank"
						rel="noopener noreferrer"
						aria-label="Open KeepPeek"
						title="Open KeepPeek"
					>
						<ExternalLink size={16} />
					</a>
				{/if}
				{#if features.events && activeSources.length > 0}
					<button
						type="button"
						class={['icon-button header-toggle', { active: eventsOpen }]}
						aria-label="Toggle events"
						aria-pressed={eventsOpen}
						title="Recent events"
						onclick={() => {
							eventsOpen = !eventsOpen;
						}}
					>
						<List size={16} />
					</button>
				{/if}
				{#if canAnyTimeline && timelineTarget}
					<button
						type="button"
						class={['icon-button header-toggle', { active: timelineOpen }]}
						aria-label="Toggle timeline playback"
						aria-pressed={timelineOpen}
						title="Timeline playback"
						onclick={() => {
							if (timelineOpen) exitTimeline();
							else void openTimelineFor(timelineTarget.source_id);
						}}
					>
						<History size={16} />
					</button>
				{/if}
				<span class="connection-status" role="status" aria-live="polite">
					{!view.visible
						? 'Paused'
						: view.snapshot?.status === 'ready'
							? 'Live'
							: view.snapshot?.status === 'error'
								? 'Offline'
								: 'Connecting'}
				</span>
				{#if view.snapshot?.message}
					<button
						type="button"
						class="icon-button"
						title="Reconnect"
						aria-label="Reconnect"
						onclick={onretry}
					>
						<RefreshCw size={18} />
					</button>
				{/if}
			</header>
		{/if}
		{#if view.snapshot?.message}
			<div class="connection-error" role="alert">
				<p>{view.snapshot.message}</p>
				<button type="button" class="copy-origin-btn" onclick={copyOrigin}>
					<Copy size={14} />{originCopied ? 'Origin copied' : 'Copy origin'}
				</button>
			</div>
		{/if}
		{#if activeCompatibilityNotice && !view.snapshot?.message}
			<div class="compatibility-notice" role="status">
				<span>{activeCompatibilityNotice}</span>
				<button
					type="button"
					class="icon-button"
					aria-label="Dismiss version notice"
					onclick={() => {
						dismissedNotice = activeCompatibilityNotice;
					}}
				>
					<X size={14} />
				</button>
			</div>
		{/if}
		{#if layout === 'single' && activeSources.length > 1}
			<label class="camera-picker">
				Camera
				<select
					value={primarySource?.source_id ?? ''}
					onchange={(event) => {
						selectedSourceId = event.currentTarget.value;
						ondismisstrigger?.();
					}}
				>
					{#each activeSources as source (source.source_id)}
						<option value={source.source_id}>{sourceTitle(source)}</option>
					{/each}
				</select>
			</label>
		{/if}
		{#if activeSources.length === 0 && hiddenPrivacyCount > 0}
			<div class="privacy-empty" role="status">
				<ShieldOff size={20} />
				<span>All cameras are hidden by privacy rules.</span>
			</div>
		{:else if layout === 'hero' && primarySource}
			{const primaryDemanded = $derived(demandedFor(primarySource))}
			{const primaryKey = $derived(sourceKey(primaryDemanded))}
			<div class="hero-layout">
				<VideoTile
					title={sourceTitle(primarySource)}
					state={view.visible ? view.snapshot?.streams.get(primaryKey) : undefined}
					audioState={view.snapshot?.audioStreams?.get(primarySource.source_id)}
					capabilities={sourceCapabilities(primarySource)}
					recentEvent={recentEventFor(primarySource.source_id)}
					playbackUrl={timelineOpen && timelineSourceId === primarySource.source_id
						? (timelineStatus?.url ?? null)
						: null}
					playbackPlaying={timelinePlaying}
					playbackRate={timelineRate}
					isAdmin={view.snapshot?.isAdmin ?? false}
					talkbackActive={view.snapshot?.talkbackSourceId === primarySource.source_id}
					unmuted={unmutedSourceId === primarySource.source_id}
					ratio={config?.aspect_ratio ?? '16:9'}
					fit={config?.fit ?? 'contain'}
					controlsMode={config?.controls_mode ?? 'auto'}
					showName={config?.show_name ?? true}
					showStatus={config?.show_status ?? true}
					showStats={config?.show_stats ?? false}
					focused={true}
					{features}
					badges={sourceBadges(primarySource)}
					actions={primarySource.actions ?? []}
					onplaybacktime={(seconds) => timelineHandle?.updateMediaTime(seconds)}
					ontogglemute={() => toggleMute(primarySource.source_id)}
					onstarttalkback={() => startTalkback(primarySource.source_id)}
					onstoptalkback={stopTalkback}
					onplayreply={(id) => onplayreply?.(primarySource.source_id, id)}
					onplaychime={(id) => onplaychime?.(primarySource.source_id, id)}
					onptzmove={(movement) => onptzmove?.(primarySource.source_id, movement)}
					onptzstop={() => onptzstop?.(primarySource.source_id)}
					onlistpresets={() => onlistpresets?.(primarySource.source_id) ?? Promise.resolve([])}
					ongotopreset={(id) => ongotopreset?.(primarySource.source_id, id)}
					onsnapshot={() => onsnapshot?.(primarySource.source_id) ?? Promise.resolve(null)}
					ongetstats={() => ongetstats?.(primaryKey) ?? Promise.resolve(null)}
					{onaction}
					onzoomchange={(scale) => {
						activeZoomScale = scale;
					}}
				/>
				{#if stripSources.length > 0}
					<div class="hero-strip">
						{#each stripSources as source (source.source_id)}
							{const demanded = $derived(demandedFor(source))}
							{const key = $derived(sourceKey(demanded))}
							<button
								type="button"
								class="strip-item"
								aria-label={`Select ${sourceTitle(source)}`}
								onclick={() => {
									selectedSourceId = source.source_id;
									ondismisstrigger?.();
								}}
							>
								<VideoTile
									title={sourceTitle(source)}
									state={view.visible ? view.snapshot?.streams.get(key) : undefined}
									capabilities={sourceCapabilities(source)}
									ratio={config?.aspect_ratio ?? '16:9'}
									fit={config?.fit ?? 'contain'}
									controlsMode="never"
									showName={config?.show_name ?? true}
									showStatus={false}
									showStats={false}
									focused={false}
									compact={true}
									{features}
								/>
							</button>
						{/each}
					</div>
				{/if}
			</div>
		{:else}
			{const gridSources = $derived(
				isSingleView ? (primarySource ? [primarySource] : []) : activeSources
			)}
			<div
				class="video-grid"
				style:--columns={Math.min(config?.columns ?? 2, Math.max(1, gridSources.length))}
			>
				{#each gridSources as source (source.source_id)}
					{const demanded = $derived(demandedFor(source))}
					{const key = $derived(sourceKey(demanded))}
					<VideoTile
						title={sourceTitle(source)}
						state={view.visible ? view.snapshot?.streams.get(key) : undefined}
						audioState={view.snapshot?.audioStreams?.get(source.source_id)}
						capabilities={sourceCapabilities(source)}
						recentEvent={recentEventFor(source.source_id)}
						playbackUrl={timelineOpen && timelineSourceId === source.source_id
							? (timelineStatus?.url ?? null)
							: null}
						playbackPlaying={timelinePlaying}
						playbackRate={timelineRate}
						isAdmin={view.snapshot?.isAdmin ?? false}
						talkbackActive={view.snapshot?.talkbackSourceId === source.source_id}
						unmuted={unmutedSourceId === source.source_id}
						ratio={config?.aspect_ratio ?? '16:9'}
						fit={config?.fit ?? 'contain'}
						controlsMode={config?.controls_mode ?? 'auto'}
						showName={config?.show_name ?? true}
						showStatus={config?.show_status ?? true}
						showStats={config?.show_stats ?? false}
						focused={isSingleView}
						{features}
						badges={sourceBadges(source)}
						actions={source.actions ?? []}
						onplaybacktime={(seconds) => timelineHandle?.updateMediaTime(seconds)}
						onfocus={gridSources.length > 1
							? () => {
									manualFocusId = source.source_id;
								}
							: undefined}
						ontogglemute={() => toggleMute(source.source_id)}
						onstarttalkback={() => startTalkback(source.source_id)}
						onstoptalkback={stopTalkback}
						onplayreply={(id) => onplayreply?.(source.source_id, id)}
						onplaychime={(id) => onplaychime?.(source.source_id, id)}
						onptzmove={(movement) => onptzmove?.(source.source_id, movement)}
						onptzstop={() => onptzstop?.(source.source_id)}
						onlistpresets={() => onlistpresets?.(source.source_id) ?? Promise.resolve([])}
						ongotopreset={(id) => ongotopreset?.(source.source_id, id)}
						onsnapshot={() => onsnapshot?.(source.source_id) ?? Promise.resolve(null)}
						ongetstats={() => ongetstats?.(key) ?? Promise.resolve(null)}
						{onaction}
						onzoomchange={(scale) => {
							activeZoomScale = scale;
						}}
					/>
				{/each}
			</div>
		{/if}
		{#if timelineOpen && timelineSourceId}
			<TimelineBar
				startMs={timelineStartMs}
				endMs={timelineEndMs}
				currentTimeMs={timelineStatus?.currentTimeMs ?? timelineEndMs}
				playing={timelinePlaying}
				playbackRate={timelineRate}
				windowHours={timelineHours}
				ranges={timelineRanges}
				events={timelineEvents}
				loading={timelineLoading}
				message={timelineMessage ?? timelineStatus?.message ?? null}
				ontoggleplay={() => {
					timelinePlaying = !timelinePlaying;
					void timelineHandle?.setPlaying(timelinePlaying).catch(() => undefined);
				}}
				onseek={(ms) => {
					timelinePlaying = true;
					void timelineHandle?.seek(ms).catch(() => undefined);
				}}
				onscrub={(ms) => {
					void timelineHandle?.scrub(ms).catch(() => undefined);
				}}
				onratechange={(rate) => {
					timelineRate = rate;
					void timelineHandle?.setRate(rate).catch(() => undefined);
				}}
				onwindowchange={(hours) => {
					if (timelineSourceId) void openTimelineFor(timelineSourceId, undefined, hours);
				}}
				onlive={exitTimeline}
			/>
		{/if}
		{#if eventsOpen}
			<EventsStrip
				events={liveEvents}
				sourceTitle={(id) => {
					const found = activeSources.find((source) => source.source_id === id);
					return found ? sourceTitle(found) : id;
				}}
				{canJumpToRecording}
				onjump={jumpToEvent}
				onclose={() => {
					eventsOpen = false;
				}}
			/>
		{/if}
	{/if}
</ha-card>
