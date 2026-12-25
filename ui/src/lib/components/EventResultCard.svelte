<script module lang="ts">
	const paperTimeFormatter = new Intl.DateTimeFormat('en-GB', {
		timeZone: 'UTC',
		hour: '2-digit',
		minute: '2-digit',
		second: '2-digit',
		hour12: false
	});
</script>

<script lang="ts">
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { formatFullTimestamp, sanitizeTimeZone } from '$lib/display-timezone';
	import {
		eventHasImage,
		type EventBrowserRecord,
		type EventPreviewState
	} from '$lib/event-browser';
	import { onMount } from 'svelte';
	import EventPreview from './EventPreview.svelte';
	import BookmarkIcon from '@lucide/svelte/icons/bookmark';

	type Props = {
		record: EventBrowserRecord;
		previewState?: EventPreviewState;
		selected?: boolean;
		mobileVariant?: 'hero' | 'row';
		paperFrame?: boolean;
		timeZone?: string;
		tabindex?: number;
		onfocus?: () => void;
		onkeydown?: (event: KeyboardEvent) => void;
		onclick?: () => void;
		onpreviewrequest?: () => void;
	};

	let {
		record,
		previewState = 'idle',
		selected = false,
		mobileVariant = 'row',
		paperFrame = false,
		timeZone,
		tabindex = 0,
		onfocus,
		onkeydown,
		onclick,
		onpreviewrequest
	}: Props = $props();
	const appearance = useOptionalAppearanceState();
	let effectiveTimeZone = $derived(
		paperFrame ? 'UTC' : sanitizeTimeZone(timeZone ?? appearance?.displayTimeZone ?? 'UTC')
	);
	let cardElement: HTMLButtonElement | null = null;

	onMount(() => {
		if (
			!cardElement ||
			!onpreviewrequest ||
			record.event.thumbnail_url ||
			!eventHasImage(record.event)
		) {
			return;
		}
		const observer = new IntersectionObserver(
			(entries) => {
				if (!entries.some((entry) => entry.isIntersecting)) return;
				onpreviewrequest();
				observer.disconnect();
			},
			{ rootMargin: '100% 0px' }
		);
		observer.observe(cardElement);
		return () => observer.disconnect();
	});

	function cameraLabel(): string {
		return record.camera.name ?? record.camera.id;
	}

	function eventLabel(): string {
		const label = record.event.kind.replaceAll(/[-_]/g, ' ').trim();
		return label ? label.charAt(0).toUpperCase() + label.slice(1) : 'Event';
	}

	function sourceLabel(): string {
		return record.event.source === 'camera' ? 'Camera event source' : 'KeepPeek event pipeline';
	}

	function paperSourceLabel(): string {
		return record.event.source === 'camera' ? 'CAMERA SOURCE' : 'KEEPPEEK PIPELINE';
	}

	function recordKey(): string {
		return `${encodeURIComponent(record.camera.id)}:${encodeURIComponent(record.event.id)}`;
	}

	function identityBadgeLabel(): string | null {
		const obj = record.event.object;
		if (obj?.person) {
			if (obj.person.identity_status === 'known') {
				return obj.person.name ?? obj.person.person_id ?? 'Known';
			}
			if (obj.person.identity_status === 'unknown') return 'Unknown person';
		}
		const carrier = obj?.package?.carrier ?? record.event.carrier;
		const hasPackage = Boolean(obj?.package) || record.event.carrying_package;
		if (carrier && hasPackage) return `${carrier.toUpperCase()} · Package`;
		if (carrier) return carrier.toUpperCase();
		if (hasPackage) return 'Package';
		if (obj?.label) return obj.label;
		return null;
	}
</script>

<button
	bind:this={cardElement}
	type="button"
	data-event-paper-frame={paperFrame || undefined}
	data-event-card={recordKey()}
	class="group min-w-0 overflow-hidden border bg-surface text-left transition-colors hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {paperFrame
		? 'flex h-full flex-1 flex-col gap-2 rounded-lg p-2'
		: mobileVariant === 'hero'
			? 'rounded-md max-md:h-64 max-md:p-0 md:p-2'
			: 'rounded-md max-md:grid max-md:h-[78px] max-md:grid-cols-[86px_minmax(0,1fr)] max-md:items-center max-md:gap-2.5 max-md:px-2.5 max-md:py-1 md:p-2'} {selected
		? paperFrame
			? 'border-2 border-primary'
			: 'border-primary'
		: 'border-hairline'}"
	aria-label={`Open ${eventLabel()} from ${cameraLabel()}`}
	{tabindex}
	{onfocus}
	{onkeydown}
	{onclick}
>
	<div
		class="relative overflow-hidden rounded-sm {record.event.thumbnail_url || !paperFrame
			? 'bg-video'
			: 'bg-ground'} {paperFrame
			? 'h-[132px] w-full shrink-0'
			: mobileVariant === 'hero'
				? 'max-md:h-[150px] max-md:rounded-b-none md:aspect-video'
				: 'max-md:h-14 max-md:w-[86px] md:aspect-video'}"
	>
		{#if !paperFrame || !record.event.thumbnail_url}
			<EventPreview event={record.event} cameraLabel={cameraLabel()} {previewState} />
		{/if}
		{#if record.event.confidence !== null}
			<span
				class="absolute right-1.5 {paperFrame
					? 'top-1.5'
					: 'bottom-1.5'} rounded-sm bg-video/85 px-1.5 py-0.5 font-mono text-2xs text-white"
				>{record.event.confidence.toFixed(2)}</span
			>
		{/if}
		{#if record.event.kind.toLocaleLowerCase() === 'story'}
			<span
				class="absolute top-1.5 left-1.5 rounded-sm bg-primary px-1.5 py-0.5 font-mono text-2xs font-semibold tracking-caps text-on-primary"
				>STORY</span
			>
		{/if}
		{#if record.event.workflow?.bookmark?.active}
			<span
				class="absolute bottom-1.5 left-1.5 grid size-6 place-items-center rounded-sm bg-video/85 text-white"
				aria-label="Bookmarked event"><BookmarkIcon class="size-3.5" fill="currentColor" /></span
			>
		{/if}
	</div>
	{#if paperFrame}
		<time
			datetime={new Date(record.event.start_time_ms).toISOString()}
			class="block h-[14px] w-full shrink-0 font-mono text-[11px] leading-[14px] text-text-muted"
		>
			{paperTimeFormatter.format(new Date(record.event.start_time_ms))}
		</time>
		<p class="h-4 w-full shrink-0 truncate text-[13px] leading-4 font-medium">{eventLabel()}</p>
		<p class="h-3 w-full shrink-0 truncate font-mono text-[10px] leading-3 text-text-faint">
			{paperSourceLabel()}
		</p>
	{:else}
		<div
			class="{mobileVariant === 'hero'
				? 'space-y-1 max-md:h-[104px] max-md:px-3 max-md:py-2.5'
				: 'max-md:min-w-0 max-md:space-y-0.5 max-md:p-0 md:space-y-1'} md:px-1 md:pt-2 md:pb-1"
		>
			<time
				datetime={new Date(record.event.start_time_ms).toISOString()}
				class="block truncate font-mono text-2xs text-text-muted tabular-nums {mobileVariant ===
				'row'
					? 'max-md:leading-[13px]'
					: ''}"
			>
				{formatFullTimestamp(record.event.start_time_ms, effectiveTimeZone)}
			</time>
			<div class="flex min-w-0 items-center gap-1.5">
				<p
					class="min-w-0 truncate text-sm font-medium {mobileVariant === 'row'
						? 'max-md:leading-[17px]'
						: ''}"
				>
					{eventLabel()}
				</p>
				{#if identityBadgeLabel()}
					<span
						data-event-identity-badge
						class="inline-block max-w-[50%] shrink-0 truncate rounded-sm border border-primary/40 bg-primary/10 px-1.5 py-0.5 font-mono text-2xs leading-tight font-medium text-primary"
					>
						{identityBadgeLabel()}
					</span>
				{/if}
			</div>
			{#if record.event.scene?.summary}
				<p data-event-scene-summary class="truncate text-xs text-text-muted max-md:hidden">
					{record.event.scene.summary}
				</p>
			{/if}
			<p
				class="truncate text-xs text-text-muted {mobileVariant === 'row'
					? 'max-md:leading-[15px]'
					: ''}"
			>
				{cameraLabel()}
			</p>
			<p
				class="truncate font-mono text-2xs tracking-caps text-text-faint uppercase {mobileVariant ===
				'row'
					? 'max-md:leading-[13px]'
					: ''}"
			>
				{sourceLabel()}
			</p>
		</div>
	{/if}
</button>
