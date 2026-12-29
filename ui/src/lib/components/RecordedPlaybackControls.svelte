<script lang="ts" module>
	export const recordedPlaybackRates = [0.25, 0.5, 1, 1.5, 2, 4, 8];
</script>

<script lang="ts">
	import { onMount, tick } from 'svelte';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { formatPreciseFrameTimeNs, sanitizeTimeZone } from '$lib/display-timezone';
	import { Button } from './ui/button/index.js';
	import PlayIcon from '@lucide/svelte/icons/play';
	import StepBackIcon from '@lucide/svelte/icons/step-back';
	import StepForwardIcon from '@lucide/svelte/icons/step-forward';
	import PauseIcon from '@lucide/svelte/icons/pause';
	import VolumeIcon from '@lucide/svelte/icons/volume-2';
	import VolumeOffIcon from '@lucide/svelte/icons/volume-x';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import RotateCwIcon from '@lucide/svelte/icons/rotate-cw';
	import MaximizeIcon from '@lucide/svelte/icons/maximize';
	import MinimizeIcon from '@lucide/svelte/icons/minimize';

	type Props = {
		playing: boolean;
		muted: boolean;
		volume: number;
		rate: number;
		positionSeconds: number;
		durationSeconds: number;
		disabled: boolean;
		fullscreenTarget: HTMLElement | null;
		ontoggleplay: () => void;
		ontogglemute: () => void;
		onseek: (seconds: number) => void;
		onskip: (seconds: number) => void;
		onvolumechange: (volume: number) => void;
		onratechange: (rate: number) => void;
		onframe?: (direction: -1 | 1) => void;
		frameDisabled?: boolean;
		frameNotice?: string;
		frameLoading?: boolean;
		frameTimeNs?: bigint;
		frameSourceTimeNs?: bigint;
		timeZone?: string;
		onoptions?: () => void;
	};

	let {
		playing,
		muted,
		volume,
		rate,
		positionSeconds,
		durationSeconds,
		disabled,
		fullscreenTarget,
		ontoggleplay,
		ontogglemute,
		onseek,
		onskip,
		onvolumechange,
		onratechange,
		onframe,
		frameDisabled = false,
		frameNotice = '',
		frameLoading = false,
		frameTimeNs,
		frameSourceTimeNs,
		timeZone,
		onoptions
	}: Props = $props();
	const appearance = useOptionalAppearanceState();
	let effectiveTimeZone = $derived(
		sanitizeTimeZone(timeZone ?? appearance?.displayTimeZone ?? 'UTC')
	);
	let fullscreen = $state(false);
	let fullscreenAvailable = $state(false);
	let fullscreenError = $state('');
	let active = false;
	let duration = $derived(Number.isFinite(durationSeconds) ? Math.max(0, durationSeconds) : 0);

	onMount(() => {
		active = true;
		fullscreenAvailable = document.fullscreenEnabled;
		return () => {
			active = false;
		};
	});

	let requestedAnnouncement = $state('');

	async function readFrameTime(): Promise<void> {
		const selected = frameTimeNs;
		if (selected === undefined) return;
		requestedAnnouncement = '';
		await tick();
		requestedAnnouncement = 'Recorded frame ' + preciseFrameTimeDisplay(selected);
	}

	function preciseFrameTimeUtc(ns: bigint): string {
		return formatPreciseFrameTimeNs(ns, 'UTC');
	}

	function preciseFrameTimeDisplay(ns: bigint): string {
		return formatPreciseFrameTimeNs(ns, effectiveTimeZone);
	}

	function formatTime(seconds: number): string {
		const total = Number.isFinite(seconds) ? Math.max(0, Math.floor(seconds)) : 0;
		const hours = Math.floor(total / 3600);
		const minutes = Math.floor((total % 3600) / 60);
		const remainder = String(total % 60).padStart(2, '0');
		return hours > 0
			? `${hours}:${String(minutes).padStart(2, '0')}:${remainder}`
			: `${minutes}:${remainder}`;
	}

	function seekPositionKey(event: KeyboardEvent & { currentTarget: HTMLInputElement }) {
		const input = event.currentTarget;
		const horizontal = getComputedStyle(input).direction === 'rtl' ? -1 : 1;
		const steps: Record<string, number> = {
			ArrowRight: horizontal,
			ArrowLeft: -horizontal,
			ArrowUp: 1,
			ArrowDown: -1
		};
		const step = steps[event.key];
		if (!step || event.altKey || event.ctrlKey || event.metaKey) return;
		event.preventDefault();
		input.valueAsNumber = Math.min(duration, Math.max(0, input.valueAsNumber + step));
		onseek(input.valueAsNumber);
	}

	async function toggleFullscreen() {
		const target = fullscreenTarget;
		if (!target) return;
		fullscreenError = '';
		try {
			if (document.fullscreenElement === target) await document.exitFullscreen();
			else await target.requestFullscreen();
		} catch {
			if (active && target === fullscreenTarget)
				fullscreenError = 'Recording fullscreen is unavailable.';
		}
	}
</script>

<svelte:document
	onfullscreenchange={() => {
		fullscreen = fullscreenTarget !== null && document.fullscreenElement === fullscreenTarget;
	}}
/>

{#snippet frameButtons()}
	{#each [-1, 1] as direction (direction)}
		{const previous = $derived(direction === -1)}
		{const label = $derived(previous ? 'Previous recorded frame' : 'Next recorded frame')}
		<Button
			variant="outline"
			size="icon"
			class="size-11"
			disabled={disabled || frameDisabled}
			aria-label={label}
			title={frameDisabled ? frameNotice || 'Pause on a displayed picture to step frames' : label}
			aria-keyshortcuts={previous ? 'ArrowLeft' : 'ArrowRight'}
			onclick={() => onframe?.(previous ? -1 : 1)}
		>
			{#if previous}<StepBackIcon />{:else}<StepForwardIcon />{/if}
		</Button>
	{/each}
{/snippet}

<div
	data-recorded-playback-controls
	role="group"
	aria-label="Playback controls"
	class="shrink-0 space-y-1 border-b pb-2"
>
	<div
		class="flex flex-wrap items-center gap-1 {onoptions && !fullscreen
			? 'justify-between sm:justify-start'
			: ''}"
	>
		<Button
			variant="outline"
			size="icon"
			class="size-11"
			{disabled}
			aria-label={playing ? 'Pause recording' : 'Play recording'}
			title={playing ? 'Pause recording' : 'Play recording'}
			onclick={ontoggleplay}
		>
			{#if playing}<PauseIcon />{:else}<PlayIcon />{/if}
		</Button>
		{#if onframe && (!onoptions || fullscreen)}{@render frameButtons()}{/if}
		<Button
			variant="outline"
			class="h-11 min-w-11 gap-0.5 px-2 font-mono text-xs tabular-nums"
			{disabled}
			aria-label="Back 10 seconds"
			title="Back 10 seconds"
			onclick={() => onskip(-10)}
		>
			<RotateCcwIcon class="size-3.5" />
			<span>-10s</span>
		</Button>
		<Button
			variant="outline"
			class="h-11 min-w-11 gap-0.5 px-2 font-mono text-xs tabular-nums"
			{disabled}
			aria-label="Forward 10 seconds"
			title="Forward 10 seconds"
			onclick={() => onskip(10)}
		>
			<span>+10s</span>
			<RotateCwIcon class="size-3.5" />
		</Button>
		<Button
			variant="outline"
			size="icon"
			class="size-11"
			{disabled}
			aria-label={muted ? 'Unmute recording' : 'Mute recording'}
			title={muted ? 'Unmute recording' : 'Mute recording'}
			onclick={ontogglemute}
		>
			{#if muted || volume === 0}<VolumeOffIcon />{:else}<VolumeIcon />{/if}
		</Button>
		{#if !onoptions || fullscreen}<input
				type="range"
				aria-label="Recording volume"
				title="Recording volume"
				min="0"
				max="1"
				step="0.05"
				value={volume}
				{disabled}
				class="h-11 w-16 min-w-0 accent-primary focus-visible:outline-2 focus-visible:outline-ring"
				oninput={(event) => onvolumechange(Number(event.currentTarget.value))}
			/>{/if}
		{#if onoptions && !fullscreen}
			<Button
				variant="outline"
				class="h-11 min-w-11 px-2"
				aria-label={`Playback speed ${rate}x, open playback options`}
				onclick={onoptions}>{rate}x</Button
			>
		{:else}<select
				aria-label="Playback speed"
				title="Playback speed"
				value={rate}
				{disabled}
				class="h-11 w-16 rounded-sm border border-input bg-background px-1 text-xs focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				onchange={(event) => onratechange(Number(event.currentTarget.value))}
			>
				{#if !recordedPlaybackRates.includes(rate)}<option value={rate}>{rate}x</option>{/if}
				{#each recordedPlaybackRates as speed (speed)}<option value={speed}>{speed}x</option>{/each}
			</select>{/if}
		<Button
			variant="outline"
			size="icon"
			class="{onoptions && !fullscreen ? '' : 'ml-auto'} size-11"
			disabled={disabled || !fullscreenTarget || !fullscreenAvailable}
			aria-label={fullscreen ? 'Exit recording fullscreen' : 'Enter recording fullscreen'}
			title={fullscreen ? 'Exit recording fullscreen' : 'Enter recording fullscreen'}
			onclick={toggleFullscreen}
		>
			{#if fullscreen}<MinimizeIcon />{:else}<MaximizeIcon />{/if}
		</Button>
	</div>
	<div class="flex items-center gap-3">
		<span
			role="timer"
			aria-label="Playback time"
			aria-live="off"
			class="min-w-32 shrink-0 font-mono text-xs whitespace-nowrap tabular-nums"
		>
			{formatTime(positionSeconds)} / {formatTime(duration)}
		</span>
		<input
			type="range"
			aria-label="Recording position"
			min="0"
			max={duration}
			step="any"
			value={Number.isFinite(positionSeconds)
				? Math.min(duration, Math.max(0, positionSeconds))
				: 0}
			disabled={disabled || duration <= 0}
			class="h-11 min-w-0 flex-1 accent-primary focus-visible:outline-2 focus-visible:outline-ring"
			onkeydown={seekPositionKey}
			onchange={(event) => onseek(Number(event.currentTarget.value))}
		/>
	</div>
	{#if onframe && onoptions && !fullscreen && !playing}
		<div role="group" aria-label="Recorded frames" class="flex items-center gap-1">
			{@render frameButtons()}
		</div>
	{/if}
	{#if frameTimeNs !== undefined}
		<p class="font-mono text-xs tabular-nums">
			Recorded frame <time data-frame-recording-time datetime={preciseFrameTimeUtc(frameTimeNs)}
				>{preciseFrameTimeDisplay(frameTimeNs)}</time
			>
			{#if frameSourceTimeNs !== undefined && frameSourceTimeNs !== frameTimeNs}
				· Source presentation <time
					data-frame-source-time
					datetime={preciseFrameTimeUtc(frameSourceTimeNs)}
					>{preciseFrameTimeDisplay(frameSourceTimeNs)}</time
				>
			{/if}
		</p>
		<Button variant="outline" class="h-11" onclick={readFrameTime}>Read selected frame time</Button>
		<span role="status" aria-label="Requested frame time" class="sr-only"
			>{requestedAnnouncement}</span
		>
	{/if}
	{#if frameLoading}<p class="text-xs text-muted-foreground">Loading recorded picture…</p>{/if}
	{#if frameNotice}<p role="status" class="text-xs text-amber-700 dark:text-amber-300"
			>{frameNotice}</p
		>{/if}
	{#if fullscreenError}<p role="alert" class="text-xs text-destructive">{fullscreenError}</p>{/if}
</div>
