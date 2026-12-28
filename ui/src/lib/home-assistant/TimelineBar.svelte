<script lang="ts">
	import Pause from '@lucide/svelte/icons/pause';
	import Play from '@lucide/svelte/icons/play';
	import RotateCcw from '@lucide/svelte/icons/rotate-ccw';
	import RotateCw from '@lucide/svelte/icons/rotate-cw';
	import type { TimelineCoverageRange, TimelineEventMarker } from './direct-stored-media';

	const speeds = [0.5, 1, 2, 4, 8] as const;
	const windows = [
		{ label: '1h', hours: 1 },
		{ label: '6h', hours: 6 },
		{ label: '24h', hours: 24 }
	] as const;

	type Props = {
		startMs: number;
		endMs: number;
		currentTimeMs: number;
		playing: boolean;
		playbackRate: number;
		windowHours: number;
		ranges: readonly TimelineCoverageRange[];
		events: readonly TimelineEventMarker[];
		loading?: boolean;
		message?: string | null;
		ontoggleplay: () => void;
		onseek: (timestampMs: number) => void;
		onscrub: (timestampMs: number) => void;
		onratechange: (rate: number) => void;
		onwindowchange: (hours: number) => void;
		onlive: () => void;
	};

	let {
		startMs,
		endMs,
		currentTimeMs,
		playing,
		playbackRate,
		windowHours,
		ranges,
		events,
		loading = false,
		message = null,
		ontoggleplay,
		onseek,
		onscrub,
		onratechange,
		onwindowchange,
		onlive
	}: Props = $props();

	let trackElement: HTMLElement | undefined = $state();
	let dragging = $state(false);
	let hoverTimeMs = $state<number | null>(null);
	let lastScrubAt = 0;

	let spanMs = $derived(Math.max(1, endMs - startMs));
	let displayTimeMs = $derived(dragging && hoverTimeMs !== null ? hoverTimeMs : currentTimeMs);
	let playheadPct = $derived(clampPct(((displayTimeMs - startMs) / spanMs) * 100));

	function clampPct(value: number): number {
		return Math.max(0, Math.min(100, value));
	}

	function timeForClientX(clientX: number): number {
		if (!trackElement) return currentTimeMs;
		const rect = trackElement.getBoundingClientRect();
		const ratio = rect.width > 0 ? Math.max(0, Math.min(1, (clientX - rect.left) / rect.width)) : 0;
		return Math.round(startMs + ratio * spanMs);
	}

	function formatClock(ms: number): string {
		return new Date(ms).toLocaleTimeString([], {
			hour: '2-digit',
			minute: '2-digit',
			second: '2-digit'
		});
	}

	function eventClass(eventType: string): string {
		const lower = eventType.toLowerCase();
		if (lower.includes('person')) return 'marker-person';
		if (lower.includes('car') || lower.includes('vehicle')) return 'marker-vehicle';
		if (lower.includes('doorbell') || lower.includes('ring')) return 'marker-doorbell';
		if (lower.includes('animal') || lower.includes('pet')) return 'marker-animal';
		return 'marker-motion';
	}

	function handlePointerDown(event: PointerEvent) {
		dragging = true;
		const next = timeForClientX(event.clientX);
		hoverTimeMs = next;
		try {
			(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
		} catch {
			// Ignore capture failures on synthetic events.
		}
		lastScrubAt = performance.now();
		onscrub(next);
	}

	function handlePointerMove(event: PointerEvent) {
		const next = timeForClientX(event.clientX);
		hoverTimeMs = next;
		if (!dragging) return;
		const now = performance.now();
		if (now - lastScrubAt >= 120) {
			lastScrubAt = now;
			onscrub(next);
		}
	}

	function handlePointerUp(event: PointerEvent) {
		if (!dragging) return;
		dragging = false;
		const target = timeForClientX(event.clientX);
		hoverTimeMs = null;
		onseek(target);
	}

	function handlePointerLeave() {
		if (!dragging) hoverTimeMs = null;
	}

	function handleTrackKeydown(event: KeyboardEvent) {
		if (event.key === 'ArrowLeft') {
			event.preventDefault();
			event.stopPropagation();
			onseek(Math.max(startMs, currentTimeMs - 10_000));
		} else if (event.key === 'ArrowRight') {
			event.preventDefault();
			event.stopPropagation();
			onseek(Math.min(endMs, currentTimeMs + 10_000));
		}
	}
</script>

<section class="timeline-bar" aria-label="Recorded timeline playback">
	<div class="timeline-controls">
		<button
			type="button"
			class="hud-button"
			aria-label={playing ? 'Pause recording' : 'Play recording'}
			onclick={ontoggleplay}
		>
			{#if playing}<Pause size={16} />{:else}<Play size={16} />{/if}
		</button>
		<button
			type="button"
			class="hud-button"
			aria-label="Skip back 10 seconds"
			onclick={() => onseek(Math.max(startMs, currentTimeMs - 10_000))}
		>
			<RotateCcw size={14} />
		</button>
		<button
			type="button"
			class="hud-button"
			aria-label="Skip forward 10 seconds"
			onclick={() => onseek(Math.min(endMs, currentTimeMs + 10_000))}
		>
			<RotateCw size={14} />
		</button>
		<select
			class="timeline-select"
			aria-label="Playback speed"
			value={String(playbackRate)}
			onchange={(event) => onratechange(Number(event.currentTarget.value))}
		>
			{#each speeds as speed (speed)}
				<option value={String(speed)}>{speed}×</option>
			{/each}
		</select>
		<select
			class="timeline-select"
			aria-label="Timeline range"
			value={String(windowHours)}
			onchange={(event) => onwindowchange(Number(event.currentTarget.value))}
		>
			{#each windows as option (option.hours)}
				<option value={String(option.hours)}>{option.label}</option>
			{/each}
		</select>
		<span class="timeline-clock">{formatClock(displayTimeMs)}</span>
		<button type="button" class="live-pill" onclick={onlive}>LIVE</button>
	</div>
	<div
		bind:this={trackElement}
		class="timeline-track"
		role="slider"
		tabindex="0"
		aria-label="Scrub recorded timeline"
		aria-valuemin={startMs}
		aria-valuemax={endMs}
		aria-valuenow={displayTimeMs}
		aria-valuetext={formatClock(displayTimeMs)}
		onpointerdown={handlePointerDown}
		onpointermove={handlePointerMove}
		onpointerup={handlePointerUp}
		onpointercancel={handlePointerUp}
		onpointerleave={handlePointerLeave}
		onkeydown={handleTrackKeydown}
	>
		{#each ranges as range (`${range.startMs}-${range.endMs}`)}
			{const left = $derived(clampPct(((range.startMs - startMs) / spanMs) * 100))}
			{const right = $derived(clampPct(((range.endMs - startMs) / spanMs) * 100))}
			<div
				class="coverage-segment"
				style:left={`${left}%`}
				style:width={`${Math.max(0.4, right - left)}%`}
			></div>
		{/each}
		{#each events as marker (marker.eventId)}
			{const left = $derived(clampPct(((marker.startMs - startMs) / spanMs) * 100))}
			<div
				class={`event-marker ${eventClass(marker.eventType)}`}
				style:left={`${left}%`}
				title={`${marker.eventType} · ${formatClock(marker.startMs)}`}
			></div>
		{/each}
		<div class="playhead" style:left={`${playheadPct}%`}></div>
		{#if hoverTimeMs !== null}
			<div
				class="timeline-tooltip"
				style:left={`${clampPct(((hoverTimeMs - startMs) / spanMs) * 100)}%`}
			>
				{formatClock(hoverTimeMs)}
			</div>
		{/if}
	</div>
	{#if loading}
		<p class="timeline-note">Loading timeline…</p>
	{:else if message}
		<p class="timeline-note">{message}</p>
	{/if}
</section>
