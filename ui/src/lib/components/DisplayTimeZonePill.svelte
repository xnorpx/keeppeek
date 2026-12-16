<script lang="ts">
	import GlobeIcon from '@lucide/svelte/icons/globe';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import {
		formatTimeZoneBadge,
		resolveDisplayTimeZone,
		type DisplayTimeZonePreference
	} from '$lib/display-timezone';

	type Props = {
		referenceMs?: number | null;
		compact?: boolean;
	};

	let { referenceMs = null, compact = false }: Props = $props();
	const appearance = useOptionalAppearanceState();

	const modes: ReadonlyArray<{ value: DisplayTimeZonePreference; label: string }> = [
		{ value: 'utc', label: 'UTC' },
		{ value: 'site', label: 'Site' },
		{ value: 'browser', label: 'Browser' }
	];

	let preference = $derived<DisplayTimeZonePreference>(appearance?.timeZonePreference ?? 'utc');
	let resolved = $derived(
		resolveDisplayTimeZone(
			preference,
			appearance?.serverTimeZoneName ?? null,
			appearance?.browserTimeZone ?? null,
			referenceMs ?? Date.now()
		)
	);
	let badge = $derived(
		referenceMs !== null && Number.isFinite(referenceMs)
			? formatTimeZoneBadge(referenceMs, resolved.timeZone)
			: resolved.shortLabel
	);

	function modeTitle(mode: DisplayTimeZonePreference): string {
		if (mode === 'utc') return 'Display timestamps in UTC';
		if (mode === 'site') {
			return appearance?.serverTimeZoneName
				? `Display timestamps in site time zone (${appearance.serverTimeZoneName})`
				: 'Site time zone unavailable (falls back to UTC)';
		}
		return appearance?.browserTimeZone
			? `Display timestamps in browser time zone (${appearance.browserTimeZone})`
			: 'Browser time zone unavailable (falls back to UTC)';
	}
</script>

<div
	data-display-timezone-pill
	data-display-timezone={resolved.timeZone}
	data-display-timezone-mode={preference}
	class="inline-flex shrink-0 items-center gap-1.5 rounded-sm border border-hairline bg-raised p-0.5 {compact
		? 'text-2xs'
		: 'text-2xs'}"
	role="group"
	aria-label="Display time zone"
>
	<span
		data-display-timezone-badge
		class="inline-flex items-center gap-1 px-1.5 font-mono text-2xs whitespace-nowrap text-text-muted"
		title={resolved.fallbackReason ?? resolved.label}
	>
		<GlobeIcon class="size-3 shrink-0 text-text-faint" aria-hidden="true" />
		<span>{badge}</span>
	</span>
	<span class="inline-flex items-center">
		{#each modes as option (option.value)}
			<button
				type="button"
				data-display-timezone-mode-button={option.value}
				class="rounded-xs px-2 font-semibold whitespace-nowrap focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {compact
					? 'h-9 text-2xs'
					: 'h-11 min-w-11 text-2xs md:h-7 md:min-w-0'} {preference === option.value
					? 'bg-primary text-on-primary'
					: 'text-text-muted hover:text-foreground'}"
				aria-pressed={preference === option.value}
				title={modeTitle(option.value)}
				onclick={() => appearance?.setTimeZonePreference(option.value)}
			>
				{option.label}
			</button>
		{/each}
	</span>
</div>
