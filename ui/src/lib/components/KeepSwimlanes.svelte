<script lang="ts">
	import { untrack } from 'svelte';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import {
		civilDayBounds,
		formatTimeOfDay,
		formatTimeZoneBadge,
		sanitizeTimeZone
	} from '$lib/display-timezone';
	import { useControlClient } from '$lib/control-context';
	import { createSwimlaneWindow, MAX_SWIMLANE_CAMERAS } from '$lib/keep-modes';
	import type { CameraListItem, RecordingEvent, RecordingSegment } from '$lib/types';
	import CheckIcon from '@lucide/svelte/icons/check';
	import Rows3Icon from '@lucide/svelte/icons/rows-3';

	type Props = {
		cameras: readonly CameraListItem[];
		selectedCameraId: string;
		date: string;
		anchorMs: number;
		playheadMs?: number | null;
		lanes?: readonly LaneData[];
		paperFrame?: boolean;
		timeZone?: string;
		onselect: (cameraId: string, timestampMs: number) => void;
	};

	type LaneData = {
		camera: CameraListItem;
		segments: RecordingSegment[];
		events: RecordingEvent[];
	};

	let {
		cameras,
		selectedCameraId,
		date,
		anchorMs,
		playheadMs = null,
		lanes,
		paperFrame = false,
		timeZone,
		onselect
	}: Props = $props();
	const appearance = useOptionalAppearanceState();
	let effectiveTimeZone = $derived(
		paperFrame ? 'UTC' : sanitizeTimeZone(timeZone ?? appearance?.displayTimeZone ?? 'UTC')
	);
	const controlClient = useControlClient();
	const maxLanes = untrack(() => (paperFrame ? 8 : MAX_SWIMLANE_CAMERAS));
	const initialCameraIds = untrack(() => cameras.slice(0, maxLanes).map((camera) => camera.id));
	let selectedIds = $state.raw<ReadonlySet<string>>(new Set(initialCameraIds));
	let cameraPickerOpen = $state(false);
	let laneData = $state.raw<LaneData[]>([]);
	let loading = $state(false);
	let loadError = $state<string | null>(null);
	let requestVersion = 0;
	let selectedCameras = $derived(
		cameras.filter((camera) => selectedIds.has(camera.id)).slice(0, maxLanes)
	);
	let window = $derived(
		createSwimlaneWindow(
			laneData.map((lane) => ({ cameraId: lane.camera.id, segments: lane.segments })),
			anchorMs,
			maxLanes
		)
	);
	let ticks = $derived(
		Array.from({ length: 5 }, (_, index) => ({
			leftPercent: index * 25,
			timestampMs: window.startMs + index * 15 * 60_000
		}))
	);
	let windowZoneBadge = $derived(formatTimeZoneBadge(window.startMs, effectiveTimeZone));

	function formatTickTime(timestampMs: number): string {
		return formatTimeOfDay(timestampMs, effectiveTimeZone, {
			seconds: false,
			includeFoldOffset: !paperFrame
		});
	}

	function cameraLabel(camera: CameraListItem): string {
		return camera.name ?? camera.id;
	}

	function leftPercent(timestampMs: number): number {
		return Math.max(
			0,
			Math.min(100, ((timestampMs - window.startMs) / (window.endMs - window.startMs)) * 100)
		);
	}

	function widthPercent(startMs: number, endMs: number): number {
		return Math.max(0.3, leftPercent(endMs) - leftPercent(startMs));
	}

	function paperPlayheadPercent(timestampMs: number): number {
		return ((150 + 1_288 * (leftPercent(timestampMs) / 100)) / 1_438) * 100;
	}

	function toggleCamera(cameraId: string): void {
		const next = new Set(selectedIds);
		if (next.has(cameraId)) {
			if (next.size === 1) return;
			next.delete(cameraId);
		} else {
			if (next.size >= maxLanes) return;
			next.add(cameraId);
		}
		selectedIds = next;
	}

	async function loadLanes(
		cameraList: readonly CameraListItem[],
		selectedDate: string,
		anchorTimestampMs: number,
		tz: string,
		signal: AbortSignal,
		version: number
	): Promise<void> {
		const bounds = civilDayBounds(selectedDate, tz);
		const dayStartMs = bounds.startMs;
		const dayEndMs = bounds.endMs;
		const requestedWindow = createSwimlaneWindow([], anchorTimestampMs, maxLanes);
		const startMs = Math.max(dayStartMs, requestedWindow.startMs);
		const endMs = Math.min(dayEndMs, requestedWindow.endMs);
		const sourceIds = cameraList.map((camera) => camera.id);
		const [timeline, eventPage] = await Promise.all([
			controlClient.queryStoredTimeline({
				sourceIds,
				startMs,
				endMs,
				availabilityBucketMs: 60_000,
				includeEvents: false,
				includeAttachments: false,
				signal
			}),
			controlClient.searchEventMetadata({
				sourceIds,
				streamId: 'main',
				startMs,
				endMs,
				pageSize: 128,
				signal
			})
		]);
		const segmentsByCamera = new Map<string, RecordingSegment[]>();
		for (const range of timeline.ranges) {
			if (range.streamId !== 'main' && range.streamId !== 'sub') continue;
			const segments = segmentsByCamera.get(range.sourceId) ?? [];
			segments.push({
				stream: range.streamId,
				date: selectedDate,
				hour: new Date(range.startMs).toISOString().slice(11, 13),
				filename: `indexed-${range.startMs}.mp4`,
				url: `indexed:${range.sourceId}:${range.streamId}:${range.startMs}`,
				start_time_ms: range.startMs,
				end_time_ms: range.endMs,
				duration_ms: range.endMs - range.startMs
			});
			segmentsByCamera.set(range.sourceId, segments);
		}
		const eventsByCamera = new Map<string, RecordingEvent[]>();
		for (const hit of eventPage.hits) {
			const cameraEvents = eventsByCamera.get(hit.sourceId) ?? [];
			cameraEvents.push({
				id: hit.eventId,
				source_id: hit.sourceId,
				source: hit.origin,
				kind: hit.eventType,
				start_time_ms: hit.startMs,
				end_time_ms: hit.endMs,
				confidence: hit.confidence,
				bbox: hit.bbox,
				zone: hit.zone,
				text: hit.text,
				thumbnail_url: null,
				attachments: []
			});
			eventsByCamera.set(hit.sourceId, cameraEvents);
		}
		const loaded = cameraList.map<LaneData>((camera) => ({
			camera,
			segments: segmentsByCamera.get(camera.id) ?? [],
			events: eventsByCamera.get(camera.id) ?? []
		}));
		if (!signal.aborted && version === requestVersion) laneData = loaded;
	}

	$effect(() => {
		const cameraList = selectedCameras;
		const selectedDate = date;
		const selectedAnchorMs = anchorMs;
		const tz = effectiveTimeZone;
		const providedLanes = lanes;
		const version = ++requestVersion;
		if (providedLanes !== undefined) {
			laneData = [...providedLanes];
			loading = false;
			loadError = null;
			return;
		}
		if (!selectedDate || cameraList.length === 0) {
			laneData = [];
			loading = false;
			loadError = null;
			return;
		}

		const controller = new AbortController();
		loading = true;
		loadError = null;
		void loadLanes(cameraList, selectedDate, selectedAnchorMs, tz, controller.signal, version)
			.catch((cause: unknown) => {
				if (controller.signal.aborted || version !== requestVersion) return;
				if (cause instanceof DOMException && cause.name === 'AbortError') return;
				laneData = [];
				loadError =
					cause instanceof Error && cause.message.trim()
						? cause.message
						: 'Unable to load camera swimlanes.';
			})
			.finally(() => {
				if (!controller.signal.aborted && version === requestVersion) loading = false;
			});

		return () => controller.abort();
	});
</script>

<section
	data-keep-swimlanes-owner
	class={paperFrame
		? 'flex h-[363px] w-[1440px] shrink-0 flex-col gap-5 overflow-hidden border-t border-hairline pt-10 [font-synthesis:none]'
		: 'space-y-3'}
	aria-label="Shared-clock swimlanes"
>
	<header
		class={paperFrame
			? 'flex h-[34px] shrink-0 items-baseline gap-3.5'
			: 'flex flex-wrap items-center gap-3'}
	>
		{#if paperFrame}
			<h2 class="text-[28px] leading-[34px] font-semibold">Swimlanes</h2>
			<p class="text-sm leading-[18px] text-text-muted">
				Compare indexed footage and reported events on one shared camera clock.
			</p>
		{:else}
			<div class="flex items-center gap-2">
				<Rows3Icon class="size-4 text-primary-soft" />
				<h2 class="text-sm font-semibold">Swimlanes</h2>
				<span class="font-mono text-2xs tracking-caps text-text-faint">
					{selectedCameras.length} OF {Math.min(cameras.length, maxLanes)} LANES · {windowZoneBadge}
				</span>
			</div>
			<div class="min-w-2 flex-1"></div>
			<details bind:open={cameraPickerOpen} class="relative">
				<summary
					class="flex h-11 cursor-pointer list-none items-center rounded-sm border border-hairline-strong bg-raised px-3 text-xs focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8"
				>
					Choose cameras
				</summary>
				{#if cameraPickerOpen}
					<div
						class="absolute top-12 right-0 z-50 max-h-72 w-64 overflow-y-auto rounded-md border border-hairline-strong bg-surface p-1.5 shadow-lg md:top-10"
					>
						{#each cameras as camera (camera.id)}
							<button
								type="button"
								class="flex min-h-11 w-full items-center gap-2 rounded-sm px-2 text-left text-xs hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:opacity-45 md:min-h-9"
								disabled={!selectedIds.has(camera.id) && selectedIds.size >= maxLanes}
								aria-pressed={selectedIds.has(camera.id)}
								onclick={() => toggleCamera(camera.id)}
							>
								<span
									class="grid size-4 shrink-0 place-items-center rounded-xs border border-hairline-strong {selectedIds.has(
										camera.id
									)
										? 'bg-primary text-on-primary'
										: ''}"
								>
									{#if selectedIds.has(camera.id)}<CheckIcon class="size-3" />{/if}
								</span>
								<span class="truncate">{cameraLabel(camera)}</span>
							</button>
						{/each}
					</div>
				{/if}
			</details>
		{/if}
	</header>

	<div
		data-swimlane-scroll
		class="border border-hairline bg-surface {paperFrame
			? 'h-[212px] w-[1440px] shrink-0 overflow-hidden rounded-lg'
			: 'overflow-x-auto rounded-md'}"
	>
		<div class={paperFrame ? 'relative min-w-0' : 'relative min-w-[46rem]'}>
			<div class="grid h-[34px] grid-cols-[150px_minmax(0,1fr)] border-b border-hairline">
				<div
					class="flex items-center border-r border-hairline px-3 font-mono text-2xs tracking-caps text-text-faint"
				>
					CAMERA
				</div>
				<div class="relative {paperFrame ? '' : 'mx-3'}">
					{#each ticks as tick (tick.timestampMs)}
						<span
							class="absolute top-1/2 -translate-x-1/2 -translate-y-1/2 font-mono text-2xs text-text-faint first:translate-x-0 last:-translate-x-full"
							style:left={`${tick.leftPercent}%`}
						>
							{formatTickTime(tick.timestampMs)}
						</span>
					{/each}
				</div>
			</div>

			{#if loading && laneData.length === 0}
				<div class="grid h-44 place-items-center text-xs text-text-muted">
					Loading camera lanes…
				</div>
			{:else if loadError}
				<div
					role="alert"
					class="grid h-44 place-items-center px-4 text-center text-xs text-destructive"
				>
					{loadError}
				</div>
			{:else}
				{#each laneData as lane (lane.camera.id)}
					{const laneWindow = $derived(
						window.lanes.find((item) => item.cameraId === lane.camera.id)
					)}
					<div
						data-swimlane={lane.camera.id}
						class="grid h-11 grid-cols-[150px_minmax(0,1fr)] border-b border-hairline last:border-b-0"
					>
						<div
							class="flex min-w-0 items-center border-r border-hairline px-3 text-xs {lane.camera
								.id === selectedCameraId
								? 'font-semibold text-foreground'
								: 'text-text-muted'}"
						>
							<span class="truncate">{cameraLabel(lane.camera)}</span>
						</div>
						<div
							class="relative mx-3 my-[15px] h-3.5 rounded-[2px] {paperFrame
								? 'bg-availability'
								: 'bg-raised'}"
						>
							{#if laneWindow}
								{#each laneWindow.availability.available as range (`${range.startMs}-${range.endMs}`)}
									<button
										type="button"
										class="absolute inset-y-0 rounded-[2px] bg-availability hover:bg-primary-soft focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
										style:left={`${leftPercent(range.startMs)}%`}
										style:width={`${widthPercent(range.startMs, range.endMs)}%`}
										aria-label={`Review ${cameraLabel(lane.camera)} at ${formatTickTime((range.startMs + range.endMs) / 2)} ${formatTimeZoneBadge((range.startMs + range.endMs) / 2, effectiveTimeZone)}`}
										onclick={() => onselect(lane.camera.id, (range.startMs + range.endMs) / 2)}
									></button>
								{/each}
								{#each laneWindow.availability.gaps as gap (`${gap.startMs}-${gap.endMs}`)}
									<span
										data-swimlane-gap
										class="pointer-events-none absolute inset-y-0 border-x border-dashed border-hairline-strong bg-ground"
										style:left={`${leftPercent(gap.startMs)}%`}
										style:width={`${widthPercent(gap.startMs, gap.endMs)}%`}
										title={`No footage ${formatTickTime(gap.startMs)}–${formatTickTime(gap.endMs)} ${formatTimeZoneBadge(gap.startMs, effectiveTimeZone)}`}
									></span>
								{/each}
							{/if}
							{#each lane.events.filter((event) => event.start_time_ms >= window.startMs && event.start_time_ms <= window.endMs) as event (event.id)}
								{#if event.end_time_ms !== null && event.end_time_ms > event.start_time_ms}
									<span
										class="pointer-events-none absolute inset-y-0 rounded-[2px] bg-activity"
										style:left={`${leftPercent(event.start_time_ms)}%`}
										style:width={`${widthPercent(event.start_time_ms, event.end_time_ms)}%`}
									></span>
								{/if}
								<button
									type="button"
									data-swimlane-event={event.id}
									class="absolute top-1/2 z-20 size-2.5 -translate-x-1/2 -translate-y-1/2 rounded-full border-2 border-surface bg-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
									style:left={`${leftPercent(event.start_time_ms)}%`}
									aria-label={`${cameraLabel(lane.camera)} ${event.kind} event at ${formatTickTime(event.start_time_ms)} ${formatTimeZoneBadge(event.start_time_ms, effectiveTimeZone)}`}
									onclick={() => onselect(lane.camera.id, event.start_time_ms)}
								></button>
							{/each}
						</div>
					</div>
				{:else}
					<div class="grid h-44 place-items-center text-xs text-text-muted">
						No camera lanes available.
					</div>
				{/each}
			{/if}
			{#if paperFrame && playheadMs !== null}
				<span
					data-swimlane-playhead
					class="pointer-events-none absolute top-0 z-30 h-[210px] w-0.5 bg-foreground"
					style:left={`${paperPlayheadPercent(playheadMs)}%`}
				></span>
			{:else if !paperFrame && playheadMs !== null && playheadMs >= window.startMs && playheadMs <= window.endMs}
				<div class="pointer-events-none absolute inset-y-0 right-0 left-[150px] z-30">
					<div class="relative mx-3 h-full">
						<span
							data-swimlane-playhead
							class="absolute inset-y-0 w-0.5 -translate-x-1/2 bg-live"
							style:left={`${leftPercent(playheadMs)}%`}
						></span>
					</div>
				</div>
			{/if}
		</div>
	</div>
	{#if paperFrame}
		<div data-swimlane-legend class="flex h-9 w-[1440px] shrink-0 gap-6">
			<div
				class="flex w-[464px] shrink-0 items-start gap-2.5 text-xs leading-[18px] text-text-muted"
			>
				<span class="mt-0.5 h-3 w-5 shrink-0 rounded-[2px] bg-availability"></span>
				<span>Available ranges come directly from the indexed recording timeline.</span>
			</div>
			<div
				class="flex w-[464px] shrink-0 items-start gap-2.5 text-xs leading-[18px] text-text-muted"
			>
				<span class="mt-0.5 h-3 w-5 shrink-0 border-x border-dashed border-hairline-strong"></span>
				<span>Dashed intervals are explicit gaps between returned ranges.</span>
			</div>
			<div
				class="flex w-[464px] shrink-0 items-start gap-2.5 text-xs leading-[18px] text-text-muted"
			>
				<span class="mt-1 size-[9px] shrink-0 rounded-full bg-primary"></span>
				<span>Lanes are capped at eight; additional cameras remain selectable.</span>
			</div>
		</div>
	{:else}
		<p class="text-xs leading-5 text-text-muted">
			All lanes share one hour. Missing footage remains dashed, and up to {maxLanes} cameras can be mounted
			at once.
		</p>
	{/if}
</section>
