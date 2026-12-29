<script lang="ts">
	import { tick } from 'svelte';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import {
		formatAxisTick,
		formatTimeZoneBadge,
		generateTimelineTicks,
		sanitizeTimeZone
	} from '$lib/display-timezone';
	import type { RecordingEvent, RecordingSegment } from '$lib/types';
	import type { TimelineViewport } from '$lib/timeline-repository.svelte';
	import {
		CANONICAL_DETECTION_TYPES,
		detectionLabel,
		normalizeDetectionType
	} from '$lib/detections';
	import { Button } from '$lib/components/ui/button/index.js';
	import { buildTimelineAvailability } from '$lib/timeline-availability';
	import ArrowUpIcon from '@lucide/svelte/icons/arrow-up';
	import TriangleAlertIcon from '@lucide/svelte/icons/triangle-alert';
	import BookmarkIcon from '@lucide/svelte/icons/bookmark';
	import ZoomInIcon from '@lucide/svelte/icons/zoom-in';
	import ZoomOutIcon from '@lucide/svelte/icons/zoom-out';

	const DAY_MS = 86_400_000;
	const MINUTE_MS = 60_000;
	const ZOOM_LEVELS = [
		{
			label: '24h',
			pixelsPerHour: 28,
			tickMs: 60 * MINUTE_MS,
			majorEvery: 6,
			bucketMs: 5 * MINUTE_MS,
			prefetchMs: 0
		},
		{
			label: '6h',
			pixelsPerHour: 112,
			tickMs: 15 * MINUTE_MS,
			majorEvery: 4,
			bucketMs: 5 * MINUTE_MS,
			prefetchMs: 60 * MINUTE_MS
		},
		{
			label: '1h',
			pixelsPerHour: 672,
			tickMs: 5 * MINUTE_MS,
			majorEvery: 3,
			bucketMs: MINUTE_MS,
			prefetchMs: 30 * MINUTE_MS
		},
		{
			label: '15m',
			pixelsPerHour: 2_688,
			tickMs: MINUTE_MS,
			majorEvery: 5,
			bucketMs: 15_000,
			prefetchMs: 10 * MINUTE_MS
		},
		{
			label: '1m',
			pixelsPerHour: 40_320,
			tickMs: 15_000,
			majorEvery: 4,
			bucketMs: 15_000,
			prefetchMs: MINUTE_MS
		}
	] as const;
	const EVENT_FILTERS = ['all', 'person', 'vehicle', 'motion'] as const;
	const ALL_EVENT_FILTERS = ['all', ...CANONICAL_DETECTION_TYPES] as const;
	type TimelineEventFilter = (typeof ALL_EVENT_FILTERS)[number];
	const EVENT_CARD_HEIGHT = 68;
	const EVENT_CLUSTER_GAP = 72;
	const ARROW_SCROLL_PX = 72;
	const INITIAL_VIEWPORT_EXTENT_PX = 400;

	type EventCluster = {
		event: RecordingEvent;
		count: number;
		top: number;
		cardTop: number;
	};

	type Props = {
		segments: RecordingSegment[];
		events?: RecordingEvent[];
		availableEventTypes?: readonly string[];
		selectedUrl: string | null;
		playheadMs: number | null;
		dayStartMs: number;
		dayEndMs?: number;
		timeZone?: string;
		nowMs?: number;
		followRequest?: number;
		mobileFrame?: boolean;
		paperFrame?: boolean;
		loading?: boolean;
		onSeek: (timestampMs: number) => void;
		onEventPreview?: (event: RecordingEvent) => void;
		onScrubStart?: (timestampMs: number) => void;
		onScrub?: (timestampMs: number) => void;
		onScrubEnd?: (timestampMs: number) => void;
		onScrubCancel?: () => void;
		onViewportChange?: (viewport: TimelineViewport) => void;
	};

	let {
		segments,
		events = [],
		availableEventTypes,
		selectedUrl,
		playheadMs,
		dayStartMs,
		dayEndMs: providedDayEndMs,
		timeZone,
		nowMs,
		followRequest = 0,
		mobileFrame = false,
		paperFrame = false,
		loading = false,
		onSeek,
		onEventPreview,
		onScrubStart,
		onScrub,
		onScrubEnd,
		onScrubCancel,
		onViewportChange
	}: Props = $props();

	const appearance = useOptionalAppearanceState();
	let effectiveTimeZone = $derived(
		paperFrame ? 'UTC' : sanitizeTimeZone(timeZone ?? appearance?.displayTimeZone ?? 'UTC')
	);
	let zoomIndex = $state(1);
	let eventFilter = $state<TimelineEventFilter>('all');
	let filterPills = $derived<readonly TimelineEventFilter[]>(
		paperFrame ? EVENT_FILTERS : ALL_EVENT_FILTERS
	);
	let supportedTimelineFilters = $derived.by<ReadonlySet<TimelineEventFilter> | null>(() => {
		if (!availableEventTypes) return null;
		const supported = new Set<TimelineEventFilter>(['all']);
		for (const raw of availableEventTypes) {
			const canonical = normalizeDetectionType(raw);
			if (canonical) supported.add(canonical);
		}
		for (const event of events) {
			const canonical = normalizeDetectionType(event.kind);
			if (canonical) supported.add(canonical);
		}
		return supported;
	});
	let activeEventFilter = $derived<TimelineEventFilter>(
		supportedTimelineFilters && !supportedTimelineFilters.has(eventFilter) ? 'all' : eventFilter
	);
	let clockNowMs = $state(Date.now());
	let activeDayStartMs = $state<number | null>(null);
	let scroller: HTMLDivElement | null = $state(null);
	let seekSurface: HTMLButtonElement | null = $state(null);
	let followPlayhead = $state(true);
	let detachedEndMs = $state<number | null>(null);
	let draggedPlayheadMs = $state<number | null>(null);
	let hoverTopPx = $state<number | null>(null);
	let dragPointerId = $state<number | null>(null);
	let viewportTopPx = $state(0);
	let viewportExtentPx = $state(0);
	let dragOffsetY = 0;
	let zoomLevel = $derived(ZOOM_LEVELS[zoomIndex]);
	let pixelsPerHour = $derived(paperFrame ? 206.67 : zoomLevel.pixelsPerHour);
	let effectiveNowMs = $derived(nowMs ?? clockNowMs);
	let dayEndMs = $derived(
		providedDayEndMs !== undefined && providedDayEndMs > dayStartMs
			? providedDayEndMs
			: dayStartMs + DAY_MS
	);
	let isFoldDay = $derived(dayEndMs - dayStartMs > DAY_MS);
	let liveTimelineEndMs = $derived(
		effectiveNowMs >= dayStartMs && effectiveNowMs < dayEndMs ? effectiveNowMs : dayEndMs
	);
	let timelineEndMs = $derived(detachedEndMs ?? liveTimelineEndMs);
	let timelineStartMs = $derived(dayStartMs);
	let timelineDurationMs = $derived(Math.max(1, timelineEndMs - timelineStartMs));
	let timelineHeight = $derived((pixelsPerHour * timelineDurationMs) / (60 * MINUTE_MS));
	let renderExtentPx = $derived(viewportExtentPx || INITIAL_VIEWPORT_EXTENT_PX);
	let clampedViewportTopPx = $derived(
		Math.max(0, Math.min(Math.max(0, timelineHeight - renderExtentPx), viewportTopPx))
	);
	let renderTopPx = $derived(Math.max(0, clampedViewportTopPx - renderExtentPx));
	let renderBottomPx = $derived(
		Math.min(timelineHeight, clampedViewportTopPx + renderExtentPx * 2)
	);
	let renderStartMs = $derived(timestampAtTop(renderBottomPx));
	let renderEndMs = $derived(Math.max(renderStartMs + 1, timestampAtTop(renderTopPx)));
	let viewportStartMs = $derived(
		timestampAtTop(Math.min(timelineHeight, clampedViewportTopPx + viewportExtentPx))
	);
	let viewportEndMs = $derived(timestampAtTop(Math.max(0, clampedViewportTopPx)));
	let availability = $derived(buildTimelineAvailability(segments, renderStartMs, renderEndMs));
	let isLiveDay = $derived(effectiveNowMs >= dayStartMs && effectiveNowMs < dayEndMs);
	let ticks = $derived.by(() =>
		generateTimelineTicks(
			renderStartMs,
			renderEndMs,
			zoomLevel.tickMs,
			zoomLevel.majorEvery,
			effectiveTimeZone,
			isFoldDay
		).map((entry) => ({
			timestampMs: entry.timestampMs,
			major: entry.major,
			top: timestampTop(entry.timestampMs)
		}))
	);
	let displayedPlayheadMs = $derived(draggedPlayheadMs ?? playheadMs);
	let playheadZoneBadge = $derived(
		formatTimeZoneBadge(displayedPlayheadMs ?? dayStartMs, effectiveTimeZone)
	);
	let playheadTop = $derived(
		displayedPlayheadMs === null ? null : timestampTop(displayedPlayheadMs)
	);
	let visibleEvents = $derived(
		events.filter(
			(event) =>
				event.start_time_ms <= renderEndMs &&
				eventRangeEnd(event) >= renderStartMs &&
				eventMatchesFilter(event.kind)
		)
	);
	let eventClusters = $derived.by(() => {
		const clusters: EventCluster[] = [];
		for (const event of visibleEvents.toSorted(
			(left, right) => right.start_time_ms - left.start_time_ms
		)) {
			const top = timestampTop(event.start_time_ms);
			const cardTop = eventCardTop(top);
			const previous = clusters.at(-1);
			if (previous && cardTop - previous.cardTop < EVENT_CLUSTER_GAP) {
				previous.count += 1;
				const previousBookmarked = previous.event.workflow?.bookmark?.active ?? false;
				const bookmarked = event.workflow?.bookmark?.active ?? false;
				if (
					(!previousBookmarked && bookmarked) ||
					(previousBookmarked === bookmarked &&
						!previous.event.thumbnail_url &&
						event.thumbnail_url)
				)
					previous.event = event;
				continue;
			}
			clusters.push({ event, count: 1, top, cardTop });
		}
		return clusters;
	});

	function timestampTop(timestampMs: number): number {
		const fraction = Math.max(0, Math.min(1, (timelineEndMs - timestampMs) / timelineDurationMs));
		return fraction * timelineHeight;
	}

	function timestampAtTop(topPx: number): number {
		if (timelineHeight <= 0) return timelineEndMs;
		const fraction = Math.max(0, Math.min(1, topPx / timelineHeight));
		return timelineEndMs - fraction * timelineDurationMs;
	}

	function rangeHeight(startMs: number, endMs: number): number {
		return Math.max(1, timestampTop(startMs) - timestampTop(endMs));
	}

	function eventRangeEnd(event: RecordingEvent): number {
		return event.end_time_ms ?? (event.operational ? timelineEndMs : event.start_time_ms);
	}

	function eventCardTop(top: number): number {
		return Math.max(
			2,
			Math.min(timelineHeight - EVENT_CARD_HEIGHT - 2, top - EVENT_CARD_HEIGHT / 2)
		);
	}

	function eventLabel(kind: string): string {
		const label = kind.replaceAll(/[-_]/g, ' ').trim();
		return label ? label.charAt(0).toUpperCase() + label.slice(1) : 'Motion';
	}

	function eventMatchesFilter(kind: string): boolean {
		if (activeEventFilter === 'all') return true;
		if (normalizeDetectionType(kind) === activeEventFilter) return true;
		const normalizedKind = kind.toLocaleLowerCase().replaceAll(/[-_]/g, ' ');
		return normalizedKind.split(/\s+/).includes(activeEventFilter);
	}

	function selectEvent(event: RecordingEvent): void {
		onEventPreview?.(event);
		onSeek(event.start_time_ms);
	}

	function filterLabel(filter: TimelineEventFilter): string {
		if (filter === 'all') return 'All';
		return detectionLabel(filter);
	}

	function seekFromPointer(event: MouseEvent) {
		stopFollowing();
		const target = event.currentTarget as HTMLButtonElement;
		const rect = target.getBoundingClientRect();
		const fraction = Math.max(0, Math.min(1, (event.clientY - rect.top) / rect.height));
		onSeek(timelineEndMs - fraction * timelineDurationMs);
	}

	function scrollFromKeyboard(event: KeyboardEvent): void {
		const node = scroller;
		if (!node) return;
		const maximumScrollTop = Math.max(0, timelineHeight - node.clientHeight);
		const pageStep = Math.max(ARROW_SCROLL_PX, node.clientHeight * 0.8);
		let nextScrollTop: number | null = null;
		if (event.key === 'ArrowUp') nextScrollTop = node.scrollTop - ARROW_SCROLL_PX;
		if (event.key === 'ArrowDown') nextScrollTop = node.scrollTop + ARROW_SCROLL_PX;
		if (event.key === 'PageUp') nextScrollTop = node.scrollTop - pageStep;
		if (event.key === 'PageDown') nextScrollTop = node.scrollTop + pageStep;
		if (event.key === 'Home') nextScrollTop = 0;
		if (event.key === 'End') nextScrollTop = maximumScrollTop;
		if (nextScrollTop === null) return;
		event.preventDefault();
		const clampedScrollTop = Math.max(0, Math.min(maximumScrollTop, nextScrollTop));
		if (clampedScrollTop === node.scrollTop) return;
		stopFollowing();
		node.scrollTop = clampedScrollTop;
		syncViewport(node);
	}

	function pointerTimelineTop(clientY: number): number | null {
		if (!scroller) return null;
		const rect = scroller.getBoundingClientRect();
		return Math.max(0, Math.min(timelineHeight, scroller.scrollTop + clientY - rect.top));
	}

	function timestampFromDrag(clientY: number): number | null {
		const pointerTop = pointerTimelineTop(clientY);
		if (pointerTop === null) return null;
		const top = Math.max(0, Math.min(timelineHeight, pointerTop - dragOffsetY));
		return timelineEndMs - (top / timelineHeight) * timelineDurationMs;
	}

	function beginPlayheadDrag(event: PointerEvent) {
		const startTimestampMs = displayedPlayheadMs;
		if (
			event.button !== 0 ||
			dragPointerId !== null ||
			playheadTop === null ||
			startTimestampMs === null
		) {
			return;
		}
		const pointerTop = pointerTimelineTop(event.clientY);
		if (pointerTop === null) return;
		event.preventDefault();
		event.stopPropagation();
		dragPointerId = event.pointerId;
		dragOffsetY = pointerTop - playheadTop;
		draggedPlayheadMs = displayedPlayheadMs;
		stopFollowing();
		(event.currentTarget as HTMLButtonElement).setPointerCapture(event.pointerId);
		onScrubStart?.(startTimestampMs);
	}

	function movePlayhead(event: PointerEvent) {
		if (event.pointerId !== dragPointerId) return;
		event.preventDefault();
		event.stopPropagation();
		const timestampMs = timestampFromDrag(event.clientY);
		if (timestampMs !== null) {
			draggedPlayheadMs = timestampMs;
			onScrub?.(timestampMs);
		}
	}

	function endPlayheadDrag(event: PointerEvent) {
		if (event.pointerId !== dragPointerId) return;
		event.preventDefault();
		event.stopPropagation();
		const timestampMs = timestampFromDrag(event.clientY) ?? draggedPlayheadMs;
		const target = event.currentTarget as HTMLButtonElement;
		dragPointerId = null;
		dragOffsetY = 0;
		if (target.hasPointerCapture(event.pointerId)) target.releasePointerCapture(event.pointerId);
		if (timestampMs !== null) {
			if (onScrubEnd) onScrubEnd(timestampMs);
			else onSeek(timestampMs);
		}
		draggedPlayheadMs = null;
		stopFollowing();
	}

	function cancelPlayheadDrag(event: PointerEvent) {
		if (event.pointerId !== dragPointerId) return;
		event.stopPropagation();
		dragPointerId = null;
		dragOffsetY = 0;
		draggedPlayheadMs = null;
		stopFollowing();
		onScrubCancel?.();
	}

	async function zoom(direction: number) {
		const nextZoomIndex = Math.max(0, Math.min(ZOOM_LEVELS.length - 1, zoomIndex + direction));
		if (nextZoomIndex === zoomIndex) return;
		const node = scroller;
		const fallbackCenterMs = timestampAtTop(node ? node.scrollTop + node.clientHeight / 2 : 0);
		const playheadAnchorMs =
			displayedPlayheadMs !== null &&
			displayedPlayheadMs >= timelineStartMs &&
			displayedPlayheadMs <= timelineEndMs
				? displayedPlayheadMs
				: null;
		const anchorMs = followPlayhead ? liveTimelineEndMs : (playheadAnchorMs ?? fallbackCenterMs);
		zoomIndex = nextZoomIndex;
		await tick();
		if (!node || node.clientHeight <= 0) return;
		if (followPlayhead) {
			node.scrollTop = 0;
		} else {
			node.scrollTop = Math.max(
				0,
				Math.min(timelineHeight - node.clientHeight, timestampTop(anchorMs) - node.clientHeight / 2)
			);
		}
		syncViewport(node);
	}

	function handleWheel(event: WheelEvent): void {
		seekSurface?.focus({ preventScroll: true });
		stopFollowing();
		if (!event.ctrlKey) return;
		event.preventDefault();
		void zoom(event.deltaY > 0 ? -1 : 1);
	}

	function syncViewport(node: HTMLDivElement): void {
		const nextTop = node.scrollTop;
		const nextExtent = node.clientHeight;
		if (viewportTopPx === nextTop && viewportExtentPx === nextExtent) return;
		viewportTopPx = nextTop;
		viewportExtentPx = nextExtent;
	}

	function handleScroll(event: Event): void {
		const node = event.currentTarget as HTMLDivElement;
		if (followPlayhead && node.scrollTop > 16) stopFollowing();
		syncViewport(node);
	}

	function stopFollowing(): void {
		if (detachedEndMs === null) detachedEndMs = liveTimelineEndMs;
		followPlayhead = false;
	}

	function backToLive(): void {
		detachedEndMs = null;
		followPlayhead = true;
		onSeek(liveTimelineEndMs);
		scroller?.scrollTo({ top: 0, behavior: 'smooth' });
	}

	function formatTime(timestampMs: number): string {
		return formatAxisTick(timestampMs, dayEndMs, effectiveTimeZone, isFoldDay);
	}

	$effect(() => {
		if (followRequest <= 0) return;
		backToLive();
	});

	$effect(() => {
		if (nowMs !== undefined) return;
		// Keep clock freshness without triggering 1Hz viewport reloads against the cache.
		const timer = window.setInterval(() => {
			clockNowMs = Date.now();
		}, 5_000);
		return () => window.clearInterval(timer);
	});

	$effect(() => {
		const selectedDayStartMs = dayStartMs;
		if (activeDayStartMs === null) {
			activeDayStartMs = selectedDayStartMs;
			return;
		}
		if (activeDayStartMs === selectedDayStartMs) return;
		activeDayStartMs = selectedDayStartMs;
		detachedEndMs = null;
		followPlayhead = true;
	});

	$effect(() => {
		const node = scroller;
		if (!node || !followPlayhead) return;
		const frame = requestAnimationFrame(() => {
			node.scrollTo({ top: 0, behavior: 'smooth' });
			syncViewport(node);
		});
		return () => cancelAnimationFrame(frame);
	});

	$effect.pre(() => {
		const node = scroller;
		if (!node) return;
		const update = () => syncViewport(node);
		update();
		const observer = new ResizeObserver(update);
		observer.observe(node);
		return () => observer.disconnect();
	});

	$effect(() => {
		const callback = onViewportChange;
		const extentPx = viewportExtentPx;
		if (!callback || extentPx <= 0) return;
		const viewport: TimelineViewport = {
			startMs: viewportStartMs,
			endMs: viewportEndMs,
			bucketMs: zoomLevel.bucketMs,
			prefetchMs: zoomLevel.prefetchMs,
			viewportExtentPx: extentPx,
			eventTypes: activeEventFilter === 'all' ? [] : [activeEventFilter]
		};
		const frame = requestAnimationFrame(() => callback(viewport));
		return () => cancelAnimationFrame(frame);
	});
</script>

<section
	data-timeline-zoom={zoomLevel.label}
	data-timeline-following={followPlayhead}
	data-timeline-end-ms={timelineEndMs}
	aria-busy={loading}
	class="relative flex min-h-0 flex-col overflow-hidden bg-card/95 {paperFrame
		? 'h-[718px] w-[396px] shrink-0 border-l border-hairline [font-synthesis:none]'
		: mobileFrame
			? 'h-[434px] w-full shrink-0 border-y'
			: 'h-[28rem] w-full rounded-md border lg:h-[calc(100svh-10.5rem)] lg:max-h-[52rem] lg:min-h-[32rem]'}"
	aria-label="Recording timeline"
>
	{#if paperFrame}
		<header
			class="flex h-[52px] w-[395px] shrink-0 items-center gap-[26px] border-b border-hairline px-[18px]"
		>
			<span
				class="flex h-[51px] flex-col justify-center font-mono text-[11px] leading-[14px] font-semibold tracking-[0.14em]"
			>
				TIMELINE<span class="absolute top-[50px] h-0.5 w-[66px] bg-primary"></span>
			</span>
			<span
				class="font-mono text-[11px] leading-[14px] font-semibold tracking-[0.14em] text-text-faint"
				>EVENTS</span
			>
			<span
				class="font-mono text-[11px] leading-[14px] font-semibold tracking-[0.14em] text-text-faint"
				>STORIES</span
			>
		</header>
	{:else}
		<header
			class="{mobileFrame
				? 'hidden'
				: 'flex'} h-12 shrink-0 items-center justify-between border-b px-3"
		>
			<div class="flex items-center gap-2">
				<span class="text-xs font-semibold">Timeline</span>
				<span
					class="rounded-full bg-primary/10 px-2 py-0.5 font-mono text-[10px] text-primary-soft"
				>
					{zoomLevel.label}
				</span>
				<span class="font-mono text-[10px] text-muted-foreground tabular-nums">
					{playheadMs === null
						? `--:-- ${playheadZoneBadge}`
						: `${formatTime(playheadMs)} ${formatTimeZoneBadge(playheadMs, effectiveTimeZone)}`}
				</span>
			</div>
			<div class="flex items-center gap-1">
				{#if isLiveDay}
					<span
						data-timeline-live-badge
						class="mr-1 grid h-4 place-items-center rounded-[2px] bg-live px-1.5 font-mono text-2xs font-semibold tracking-caps text-white"
					>
						LIVE
					</span>
				{/if}
				<Button
					variant="ghost"
					size="icon-sm"
					title="Zoom timeline out"
					aria-label="Zoom timeline out"
					disabled={zoomIndex === 0}
					onclick={() => void zoom(-1)}
				>
					<ZoomOutIcon />
				</Button>
				<Button
					variant="ghost"
					size="icon-sm"
					title="Zoom timeline in"
					aria-label="Zoom timeline in"
					disabled={zoomIndex === ZOOM_LEVELS.length - 1}
					onclick={() => void zoom(1)}
				>
					<ZoomInIcon />
				</Button>
			</div>
		</header>
	{/if}

	<div
		class="{mobileFrame && !paperFrame
			? 'hidden'
			: 'flex'} shrink-0 [scrollbar-width:none] items-center overflow-x-auto border-b border-hairline [&::-webkit-scrollbar]:hidden {paperFrame
			? 'h-[46px] w-[395px] justify-between gap-1.5 px-[18px]'
			: 'h-11 gap-1 px-2.5'}"
		aria-label="Timeline event filters"
	>
		<div class="flex {paperFrame ? 'gap-1.5' : 'gap-1'}">
			{#each filterPills as filter (filter)}
				{const supported = $derived(
					supportedTimelineFilters ? supportedTimelineFilters.has(filter) : true
				)}
				{const label = $derived(filterLabel(filter))}
				<button
					type="button"
					disabled={!supported}
					title={supported ? undefined : `${label} is not available on this camera`}
					class="h-6 shrink-0 rounded-full border text-2xs font-medium {paperFrame
						? 'px-2.5'
						: 'px-2'} {activeEventFilter === filter
						? 'border-primary bg-primary text-on-primary'
						: 'border-hairline-strong text-text-muted hover:text-foreground'} focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-40 disabled:hover:text-text-muted"
					aria-pressed={activeEventFilter === filter}
					onclick={() => (eventFilter = filter)}
				>
					{label}
				</button>
			{/each}
		</div>
		{#if paperFrame}
			<div class="flex items-center gap-2.5">
				<button
					type="button"
					class="grid size-4 place-items-center text-text-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					title="Zoom timeline in"
					aria-label="Zoom timeline in"
					onclick={() => void zoom(1)}><ZoomInIcon class="size-3.5" /></button
				>
				<button
					type="button"
					class="grid size-4 place-items-center text-text-muted focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					title="Zoom timeline out"
					aria-label="Zoom timeline out"
					onclick={() => void zoom(-1)}><ZoomOutIcon class="size-3.5" /></button
				>
			</div>
		{/if}
	</div>

	{#if !followPlayhead}
		<button
			type="button"
			class="absolute top-[6.5rem] left-1/2 z-50 inline-flex h-8 -translate-x-1/2 items-center gap-1.5 rounded-full bg-primary px-3 text-xs font-semibold text-on-primary shadow-md focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
			onclick={backToLive}
		>
			<ArrowUpIcon class="size-3.5" />
			Back to live
		</button>
	{/if}

	<div
		bind:this={scroller}
		class="min-h-0 cursor-default touch-pan-y [scrollbar-width:none] overflow-y-auto overscroll-contain bg-muted/15 [&::-webkit-scrollbar]:hidden {paperFrame
			? 'h-[620px] w-[395px] shrink-0'
			: 'flex-1'}"
		role="region"
		aria-label="Recording timeline scroll viewport"
		onwheel={handleWheel}
		onscroll={handleScroll}
	>
		<div
			class="relative min-w-full {paperFrame ? '' : 'pb-6'}"
			style={`height: ${timelineHeight}px`}
		>
			<button
				bind:this={seekSurface}
				type="button"
				class="absolute inset-x-0 top-0 z-0 cursor-default"
				style={`height: ${timelineHeight}px`}
				aria-label="Scroll recording timeline. Use the mouse wheel or arrow keys. Click to seek."
				onclick={seekFromPointer}
				onpointermove={(event) => {
					if (event.pointerType === 'touch' || dragPointerId !== null) {
						hoverTopPx = null;
						return;
					}
					const top = pointerTimelineTop(event.clientY);
					hoverTopPx = top === null ? null : Math.max(0, Math.min(timelineHeight, top));
				}}
				onpointerleave={() => {
					hoverTopPx = null;
				}}
				onkeydown={scrollFromKeyboard}
			></button>
			{#if !paperFrame && hoverTopPx !== null && dragPointerId === null}
				{const hoverTimestampMs = $derived(timestampAtTop(hoverTopPx))}
				<div
					data-timeline-hover
					class="pointer-events-none absolute inset-x-0 z-20 flex items-center"
					style:top={`${hoverTopPx}px`}
				>
					<span class="h-px w-full bg-foreground/30"></span>
					<span
						class="absolute left-1.5 -translate-y-1/2 rounded-sm border border-hairline-strong bg-surface/95 px-1.5 py-0.5 font-mono text-2xs text-foreground tabular-nums shadow-sm"
					>
						{formatTime(hoverTimestampMs)}
						{formatTimeZoneBadge(hoverTimestampMs, effectiveTimeZone)}
					</span>
				</div>
			{/if}

			{#each ticks as tick (tick.timestampMs)}
				<div
					data-timeline-tick
					class="pointer-events-none absolute left-0 z-10 flex w-14 items-center"
					style={`top: ${tick.top}px`}
				>
					{#if tick.major}
						{const tickLabel = $derived(formatTime(tick.timestampMs))}
						<span
							class="{tickLabel.length > 5
								? 'w-14 text-[9px] whitespace-nowrap'
								: 'w-12 text-[10px]'} {!paperFrame && tick.top < 8
								? 'translate-y-0'
								: '-translate-y-1/2'} pr-1.5 text-right font-mono text-muted-foreground"
						>
							{tickLabel}
						</span>
					{/if}
					<span class="h-px flex-1 {tick.major ? 'bg-border' : 'ml-12 bg-border/40'}"></span>
				</div>
			{/each}

			<div class="absolute top-0 bottom-0 left-14 z-20 w-3.5">
				{#each availability.available as range (`${range.startMs}-${range.endMs}`)}
					<button
						type="button"
						data-timeline-availability
						data-start-ms={range.startMs}
						data-end-ms={range.endMs}
						class="absolute inset-x-0 min-h-px appearance-none bg-availability transition-colors hover:bg-primary-soft focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {selectedUrl !==
							null && range.segmentUrls.includes(selectedUrl)
							? 'ring-1 ring-primary'
							: ''}"
						style:top={`${timestampTop(range.endMs)}px`}
						style:height={`${rangeHeight(range.startMs, range.endMs)}px`}
						title={`Footage ${formatTime(range.startMs)}–${formatTime(range.endMs)}`}
						onclick={() => onSeek((range.startMs + range.endMs) / 2)}
					></button>
				{/each}
				{#each availability.gaps as gap (`${gap.startMs}-${gap.endMs}`)}
					<div
						data-timeline-gap
						data-start-ms={gap.startMs}
						data-end-ms={gap.endMs}
						class="absolute inset-x-0 border-y border-dashed border-hairline-strong bg-ground"
						style:top={`${timestampTop(gap.endMs)}px`}
						style:height={`${rangeHeight(gap.startMs, gap.endMs)}px`}
						title={`No footage ${formatTime(gap.startMs)}–${formatTime(gap.endMs)}`}
					></div>
				{/each}
				{#each visibleEvents as event (event.id)}
					{#if eventRangeEnd(event) > event.start_time_ms}
						<span
							data-timeline-activity={event.id}
							data-timeline-operational-event={event.operational ? event.id : undefined}
							class="pointer-events-none absolute inset-x-0 z-20 min-h-0.5 {event.operational
								?.severity === 'critical'
								? 'bg-live/75'
								: 'bg-activity'}"
							style:top={`${timestampTop(eventRangeEnd(event))}px`}
							style:height={`${Math.max(2, rangeHeight(event.start_time_ms, eventRangeEnd(event)))}px`}
						></span>
					{/if}
					<span
						data-timeline-event-marker={event.id}
						class="pointer-events-none absolute left-1/2 z-30 -translate-x-1/2 rounded-full {event
							.operational?.severity === 'critical'
							? 'bg-live'
							: event.operational
								? 'bg-activity'
								: 'bg-primary'} {displayedPlayheadMs !== null &&
						displayedPlayheadMs >= event.start_time_ms &&
						displayedPlayheadMs <= (event.end_time_ms ?? event.start_time_ms)
							? 'size-3 border-2 border-foreground'
							: 'size-2'}"
						style:top={`${timestampTop(event.start_time_ms) - (displayedPlayheadMs !== null && displayedPlayheadMs >= event.start_time_ms && displayedPlayheadMs <= (event.end_time_ms ?? event.start_time_ms) ? 6 : 4)}px`}
					></span>
				{/each}
			</div>

			{#each eventClusters as cluster (cluster.event.id)}
				<span
					class="pointer-events-none absolute left-[4.375rem] z-20 h-px w-4 bg-hairline-strong"
					style:top={`${cluster.top}px`}
				></span>
				<button
					type="button"
					data-timeline-event={cluster.event.id}
					data-timeline-bookmarked={cluster.event.workflow?.bookmark?.active || undefined}
					class="absolute left-[5.375rem] z-30 flex h-[68px] gap-2 overflow-hidden rounded-sm border bg-surface p-1.5 text-left shadow-sm transition-colors hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {paperFrame
						? 'right-[9px]'
						: 'right-2'} {playheadMs !== null &&
					playheadMs >= cluster.event.start_time_ms &&
					playheadMs <= (cluster.event.end_time_ms ?? cluster.event.start_time_ms)
						? 'border-primary'
						: 'border-hairline'}"
					style={`top: ${cluster.cardTop}px`}
					aria-label={`${eventLabel(cluster.event.kind)} event at ${formatTime(cluster.event.start_time_ms)}`}
					title={`${eventLabel(cluster.event.kind)} · ${formatTime(cluster.event.start_time_ms)}${
						cluster.count > 1 && !paperFrame ? ` (+${cluster.count - 1} clustered)` : ''
					}`}
					onclick={() => selectEvent(cluster.event)}
				>
					<span class="relative h-[53px] w-[94px] shrink-0 overflow-hidden rounded-[2px]">
						{#if cluster.event.operational}
							<span
								class="grid size-full place-items-center border border-activity/60 bg-activity/10 text-activity"
							>
								<TriangleAlertIcon class="size-5" />
							</span>
						{:else if cluster.event.thumbnail_url}
							{#if paperFrame}
								<span class="block size-full bg-video"></span>
							{:else}
								<img
									src={cluster.event.thumbnail_url}
									alt=""
									loading="lazy"
									decoding="async"
									class="size-full object-cover"
								/>
							{/if}
						{:else}
							<span
								class="grid size-full place-items-center border border-dashed border-hairline-strong font-mono text-2xs tracking-caps text-text-faint"
							>
								NO JPEG
							</span>
						{/if}
						{#if cluster.count > 1}
							<span
								class="absolute right-1 bottom-1 rounded-xs bg-black/80 px-1 py-0.5 font-mono text-2xs leading-none font-semibold text-white tabular-nums"
							>
								+{cluster.count - 1}
							</span>
						{/if}
					</span>
					<span class="min-w-0 flex-1 self-center">
						<span class="block font-mono text-2xs text-text-muted tabular-nums">
							{formatTime(cluster.event.start_time_ms)}
						</span>
						<span class="block truncate text-xs font-medium text-foreground">
							{#if cluster.event.workflow?.bookmark?.active}<BookmarkIcon
									class="mr-1 inline size-3 text-primary"
									aria-label="Bookmarked event"
									fill="currentColor"
								/>{/if}{eventLabel(cluster.event.kind)}
						</span>
						<span class="block truncate text-2xs text-text-faint">
							{cluster.event.operational
								? `${cluster.event.operational.affected_streams.join(', ') || 'camera'} · ${cluster.event.operational.recovered ? 'recovered' : 'ongoing'}`
								: `${cluster.event.source}${cluster.event.confidence === null ? '' : ` · ${cluster.event.confidence.toFixed(2)}`}`}
						</span>
					</span>
				</button>
			{/each}

			{#if isLiveDay}
				{#if paperFrame}
					<div class="pointer-events-none absolute inset-x-0 top-0 z-40 flex h-3.5 items-center">
						<span
							class="grid h-3.5 w-12 place-items-center rounded-[2px] bg-live font-mono text-2xs font-semibold tracking-caps text-white"
						>
							LIVE
						</span>
						<span class="h-px flex-1 bg-live"></span>
					</div>
				{:else}
					<div class="pointer-events-none absolute inset-x-0 top-0 z-20 h-px bg-live"></div>
				{/if}
			{/if}

			{#if playheadTop !== null && displayedPlayheadMs !== null}
				<button
					type="button"
					class="absolute left-0 z-40 flex h-7 w-[5.4375rem] {!paperFrame && playheadTop < 14
						? 'translate-y-0'
						: '-translate-y-1/2'} touch-none items-center select-none focus-visible:ring-2 focus-visible:ring-red-500 focus-visible:outline-none {dragPointerId ===
					null
						? 'cursor-grab'
						: 'cursor-grabbing'}"
					style={`top: ${playheadTop}px`}
					data-recording-timeline-playhead-ms={displayedPlayheadMs}
					aria-label={`Playback position at ${formatTime(displayedPlayheadMs)} ${formatTimeZoneBadge(displayedPlayheadMs, effectiveTimeZone)}. Drag vertically to seek.`}
					title="Drag playback position"
					onpointerdown={beginPlayheadDrag}
					onpointermove={movePlayhead}
					onpointerup={endPlayheadDrag}
					onpointercancel={cancelPlayheadDrag}
					onlostpointercapture={cancelPlayheadDrag}
					onkeydown={scrollFromKeyboard}
				>
					<span
						class="min-w-12 rounded-sm bg-red-500 px-1 py-0.5 text-center font-mono text-2xs font-semibold whitespace-nowrap text-white tabular-nums"
					>
						{formatTime(displayedPlayheadMs)}
					</span>
					<span class="h-0.5 flex-1 bg-red-500 shadow-[0_0_5px_rgba(239,68,68,0.7)]"></span>
				</button>
			{/if}
		</div>
	</div>
</section>
