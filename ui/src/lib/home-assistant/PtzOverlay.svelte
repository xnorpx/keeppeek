<script lang="ts">
	import ArrowDown from '@lucide/svelte/icons/arrow-down';
	import ArrowLeft from '@lucide/svelte/icons/arrow-left';
	import ArrowRight from '@lucide/svelte/icons/arrow-right';
	import ArrowUp from '@lucide/svelte/icons/arrow-up';
	import Minus from '@lucide/svelte/icons/minus';
	import Plus from '@lucide/svelte/icons/plus';
	import X from '@lucide/svelte/icons/x';
	import type { PtzMovement, PtzPresetChoice } from './connection-manager';

	type Props = {
		title: string;
		canContinuous: boolean;
		canZoom: boolean;
		canPresets: boolean;
		onmove: (movement: PtzMovement) => void;
		onstop: () => void;
		onlistpresets: () => Promise<PtzPresetChoice[]>;
		ongotopreset: (presetId: number) => void;
		onclose: () => void;
	};

	let {
		title,
		canContinuous,
		canZoom,
		canPresets,
		onmove,
		onstop,
		onlistpresets,
		ongotopreset,
		onclose
	}: Props = $props();

	let presets = $state.raw<PtzPresetChoice[]>([]);
	let loadingPresets = $state(false);
	let moving = false;

	function startMove(event: PointerEvent, movement: PtzMovement) {
		event.stopPropagation();
		if (moving) return;
		moving = true;
		const target = event.currentTarget as HTMLElement;
		try {
			target.setPointerCapture(event.pointerId);
		} catch {
			// Ignore capture failures on synthetic events.
		}
		onmove(movement);
	}

	function handleKeyMove(event: KeyboardEvent, movement: PtzMovement) {
		if (event.key !== 'Enter' && event.key !== ' ') return;
		event.preventDefault();
		event.stopPropagation();
		if (event.repeat || moving) return;
		moving = true;
		onmove(movement);
	}

	function handleKeyStop(event: KeyboardEvent) {
		if (event.key !== 'Enter' && event.key !== ' ') return;
		event.preventDefault();
		stopMove(event);
	}

	function stopMove(event?: Event) {
		event?.stopPropagation();
		if (!moving) return;
		moving = false;
		onstop();
	}

	$effect(() => {
		if (!canPresets) return;
		let cancelled = false;
		loadingPresets = true;
		void onlistpresets()
			.then((items) => {
				if (!cancelled) presets = items;
			})
			.catch(() => {
				if (!cancelled) presets = [];
			})
			.finally(() => {
				if (!cancelled) loadingPresets = false;
			});
		return () => {
			cancelled = true;
		};
	});

	$effect(() => {
		const handleBlur = () => stopMove();
		const handleVisibility = () => {
			if (document.visibilityState === 'hidden') stopMove();
		};
		window.addEventListener('blur', handleBlur);
		document.addEventListener('visibilitychange', handleVisibility);
		return () => {
			window.removeEventListener('blur', handleBlur);
			document.removeEventListener('visibilitychange', handleVisibility);
			stopMove();
		};
	});
</script>

<div class="ptz-overlay" role="group" aria-label={`PTZ controls for ${title}`}>
	<div class="ptz-header">
		<span>PTZ</span>
		<button
			type="button"
			class="hud-button"
			aria-label="Close PTZ controls"
			title="Close PTZ controls"
			onclick={onclose}
		>
			<X size={16} />
		</button>
	</div>
	{#if canContinuous}
		<div class="ptz-pad">
			<button
				type="button"
				class="ptz-btn ptz-up"
				aria-label="Tilt up"
				onpointerdown={(event) => startMove(event, { pan: 0, tilt: 0.6, zoom: 0 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: 0, tilt: 0.6, zoom: 0 })}
				onkeyup={handleKeyStop}
			>
				<ArrowUp size={18} />
			</button>
			<button
				type="button"
				class="ptz-btn ptz-left"
				aria-label="Pan left"
				onpointerdown={(event) => startMove(event, { pan: -0.6, tilt: 0, zoom: 0 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: -0.6, tilt: 0, zoom: 0 })}
				onkeyup={handleKeyStop}
			>
				<ArrowLeft size={18} />
			</button>
			<button
				type="button"
				class="ptz-btn ptz-right"
				aria-label="Pan right"
				onpointerdown={(event) => startMove(event, { pan: 0.6, tilt: 0, zoom: 0 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: 0.6, tilt: 0, zoom: 0 })}
				onkeyup={handleKeyStop}
			>
				<ArrowRight size={18} />
			</button>
			<button
				type="button"
				class="ptz-btn ptz-down"
				aria-label="Tilt down"
				onpointerdown={(event) => startMove(event, { pan: 0, tilt: -0.6, zoom: 0 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: 0, tilt: -0.6, zoom: 0 })}
				onkeyup={handleKeyStop}
			>
				<ArrowDown size={18} />
			</button>
		</div>
	{/if}
	{#if canZoom}
		<div class="ptz-zoom">
			<button
				type="button"
				class="ptz-btn"
				aria-label="Optical zoom out"
				onpointerdown={(event) => startMove(event, { pan: 0, tilt: 0, zoom: -0.6 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: 0, tilt: 0, zoom: -0.6 })}
				onkeyup={handleKeyStop}
			>
				<Minus size={16} />
			</button>
			<button
				type="button"
				class="ptz-btn"
				aria-label="Optical zoom in"
				onpointerdown={(event) => startMove(event, { pan: 0, tilt: 0, zoom: 0.6 })}
				onpointerup={stopMove}
				onpointercancel={stopMove}
				onlostpointercapture={stopMove}
				onkeydown={(event) => handleKeyMove(event, { pan: 0, tilt: 0, zoom: 0.6 })}
				onkeyup={handleKeyStop}
			>
				<Plus size={16} />
			</button>
		</div>
	{/if}
	{#if canPresets && (loadingPresets || presets.length > 0)}
		<select
			class="ptz-presets"
			aria-label="PTZ presets"
			value=""
			disabled={loadingPresets}
			onchange={(event) => {
				const value = Number(event.currentTarget.value);
				if (Number.isInteger(value) && value >= 0) ongotopreset(value);
				event.currentTarget.value = '';
			}}
		>
			<option value="">{loadingPresets ? 'Loading…' : 'Presets'}</option>
			{#each presets as preset (preset.id)}
				<option value={String(preset.id)}>{preset.name || `Preset ${preset.id}`}</option>
			{/each}
		</select>
	{/if}
</div>
