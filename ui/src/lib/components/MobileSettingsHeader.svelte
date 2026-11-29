<script lang="ts">
	import { useAppearanceState } from '$lib/appearance-context';
	import ChevronLeftIcon from '@lucide/svelte/icons/chevron-left';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import SunIcon from '@lucide/svelte/icons/sun';

	type Props = {
		title: string;
		backHref?: string;
		trailing?: string;
	};

	let { title, backHref, trailing }: Props = $props();

	function optionalAppearance() {
		try {
			return useAppearanceState();
		} catch {
			return null;
		}
	}

	const appearance = optionalAppearance();
</script>

<header
	data-mobile-settings-header
	class="flex h-[52px] shrink-0 items-center justify-between gap-2 border-b border-hairline bg-background px-4 md:hidden"
>
	<div class="flex min-w-0 items-center gap-2">
		{#if backHref}
			<a
				href={backHref}
				class="-ml-2.5 grid size-11 shrink-0 place-items-center rounded-sm text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				aria-label="Back to settings sections"
			>
				<ChevronLeftIcon class="size-[18px]" strokeWidth={2} />
			</a>
		{/if}
		<h1
			class="truncate {backHref
				? 'text-lg leading-5 font-semibold'
				: 'text-xl leading-6 font-bold'}"
		>
			{title}
		</h1>
	</div>
	<div class="flex shrink-0 items-center gap-1.5">
		{#if appearance}
			<button
				type="button"
				class="grid size-11 shrink-0 place-items-center rounded-sm text-text-muted hover:text-text focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				aria-label={appearance.effectiveTheme === 'dark'
					? 'Switch to light theme'
					: 'Switch to dark theme'}
				title={appearance.effectiveTheme === 'dark'
					? 'Switch to light theme'
					: 'Switch to dark theme'}
				onclick={() => appearance.toggleEffectiveTheme()}
			>
				{#if appearance.effectiveTheme === 'dark'}
					<SunIcon class="size-4" strokeWidth={1.75} />
				{:else}
					<MoonIcon class="size-4" strokeWidth={1.75} />
				{/if}
			</button>
		{/if}
		{#if trailing}
			<span class="shrink-0 font-mono text-2xs leading-3 text-text-muted uppercase">{trailing}</span
			>
		{:else}
			<span
				class="grid size-7 shrink-0 place-items-center rounded-full bg-primary text-xs leading-[14px] font-semibold text-on-primary"
				aria-label="Local connection"
				title="Local connection"
			>
				L
			</span>
		{/if}
	</div>
</header>
