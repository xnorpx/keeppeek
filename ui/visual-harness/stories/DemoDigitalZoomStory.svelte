<script lang="ts">
	import DesktopPaperRail from '$lib/components/DesktopPaperRail.svelte';
	import FocusedMediaViewport from '$lib/components/FocusedMediaViewport.svelte';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
	import { DEMO_MEDIA_FRAMES } from '../demo-media';

	let viewportHost = $state<HTMLDivElement | null>(null);
	let scale = $state(1);
	let peakScale = $state(1);
	let panX = $state(0);
	let panY = $state(0);
	let hasPanned = $state(false);
	let panUpdates = $state(0);

	let completedCycle = $derived(peakScale >= 4 && hasPanned && scale === 1);

	function handleZoomChange(nextScale: number): void {
		scale = nextScale;
		if (nextScale > peakScale) peakScale = nextScale;
	}

	function parseTransformPan(transform: string): { x: number; y: number } {
		const match = /translate\(\s*([-\d.]+)px,\s*([-\d.]+)px\)/.exec(transform);
		if (!match) return { x: 0, y: 0 };
		return { x: Number(match[1]) || 0, y: Number(match[2]) || 0 };
	}

	$effect(() => {
		const host = viewportHost;
		if (!host) return;
		const layer = host.querySelector<HTMLElement>('[data-focused-media-layer]');
		if (!layer) return;

		const syncTransform = () => {
			const next = parseTransformPan(layer.style.transform);
			if (next.x !== panX || next.y !== panY) {
				panX = next.x;
				panY = next.y;
				if (Math.abs(next.x) > 1 || Math.abs(next.y) > 1) {
					hasPanned = true;
					panUpdates += 1;
				}
			}
		};

		syncTransform();
		const observer = new MutationObserver(syncTransform);
		observer.observe(layer, { attributes: true, attributeFilter: ['style'] });
		return () => observer.disconnect();
	});
</script>

<main
	data-paper-scenario="peek.desktop.live-wall"
	data-demo-digital-zoom
	data-demo-digital-zoom-complete={completedCycle ? 'true' : undefined}
	class="flex h-[800px] w-[1280px] overflow-hidden bg-ground text-foreground [font-synthesis:none]"
>
	<DesktopPaperRail active="viewer" paperFull />

	<section class="flex min-h-0 min-w-0 flex-1 flex-col">
		<header
			class="flex h-14 shrink-0 items-center justify-between gap-4 border-b border-hairline bg-surface px-5"
		>
			<div class="flex min-w-0 items-center gap-3">
				<span class="size-2 shrink-0 rounded-full bg-healthy"></span>
				<h1 class="truncate text-sm font-semibold">Front Driveway</h1>
				<span class="font-mono text-2xs text-text-faint">192.0.2.41 · VIEWER</span>
			</div>
			<div class="flex items-center gap-2 font-mono text-2xs">
				<span
					class="inline-flex items-center gap-1.5 rounded-sm border border-healthy/40 bg-healthy/10 px-2.5 py-1 text-healthy"
				>
					<ShieldCheckIcon class="size-3.5" aria-hidden="true" />
					PHYSICAL PTZ: UNTOUCHED
				</span>
				<span class="rounded-sm border border-hairline bg-raised px-2.5 py-1 text-text-muted">
					DECODED 3840×2160 · H.264
				</span>
				<span
					class="rounded-sm border border-primary/40 bg-primary/10 px-2.5 py-1 text-primary-soft tabular-nums"
				>
					DIGITAL {scale.toFixed(1)}x
				</span>
			</div>
		</header>

		<div
			bind:this={viewportHost}
			class="min-h-0 flex-1 overflow-hidden bg-video"
			style="--focused-media-toolbar-height: 3rem; --focused-media-control-size: 2rem; --focused-media-control-padding: 0.1875rem;"
		>
			<FocusedMediaViewport
				mediaKey="front-driveway-live"
				aspectRatio={16 / 9}
				controlsPosition="top-left"
				onzoomchange={handleZoomChange}
			>
				{#snippet toolbar()}
					<div class="flex items-center gap-2 pr-3 font-mono text-2xs">
						<span class="rounded-sm bg-live/90 px-2 py-1 font-semibold tracking-caps text-white">
							LIVE
						</span>
						<span class="rounded-sm border border-hairline bg-surface px-2.5 py-1 text-text-muted">
							History
						</span>
						<span class="rounded-sm border border-hairline bg-surface px-2.5 py-1 text-text-muted">
							Main · 4K · 25 FPS
						</span>
						<span class="text-text-faint">
							Drag to pan · Arrows 40 px · 0 / Esc resets · Browser-side only
						</span>
					</div>
				{/snippet}

				<div class="relative size-full bg-black select-none">
					<img
						src={DEMO_MEDIA_FRAMES.drivewayCar}
						alt="Front Driveway live frame showing two passenger vehicles crossing the asphalt lane"
						draggable="false"
						class="block size-full object-cover"
					/>
					<div
						class="pointer-events-none absolute top-4 left-4 rounded-sm bg-black/75 px-3 py-2 font-mono text-white"
					>
						<p class="text-sm font-semibold tabular-nums">2026-08-18 06:37:23 UTC</p>
						<p class="mt-0.5 text-2xs text-slate-300">FRONT DRIVEWAY · 3840×2160 · 25 FPS</p>
					</div>
				</div>
			</FocusedMediaViewport>
		</div>

		<footer
			class="flex h-12 shrink-0 items-center justify-between border-t border-hairline bg-surface px-5 font-mono text-2xs text-text-muted"
		>
			<div class="flex items-center gap-4">
				<span>MAGNIFICATION: <strong class="text-foreground">{scale.toFixed(1)}x</strong></span>
				<span>
					PAN OFFSET:
					<strong class="text-foreground tabular-nums">
						{Math.round(panX)}px, {Math.round(panY)}px
					</strong>
				</span>
				<span>PTZ COMMANDS SENT: <strong class="text-healthy">0</strong></span>
			</div>
			<div class="flex items-center gap-3">
				{#if completedCycle}
					<span class="text-healthy">1.0x RESET VERIFIED</span>
				{:else if panUpdates > 0}
					<span class="text-primary-soft">BOUNDED PAN ACTIVE</span>
				{:else}
					<span class="text-text-faint">ORIGINAL STREAM &amp; EXPORTS UNCHANGED</span>
				{/if}
			</div>
		</footer>
	</section>
</main>
