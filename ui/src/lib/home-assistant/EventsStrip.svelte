<script lang="ts">
	import Play from '@lucide/svelte/icons/play';
	import X from '@lucide/svelte/icons/x';
	import type { CardLiveEvent } from './direct-events';

	type Props = {
		events: readonly CardLiveEvent[];
		sourceTitle: (sourceId: string) => string;
		canJumpToRecording: (sourceId: string) => boolean;
		onjump: (event: CardLiveEvent) => void;
		onclose: () => void;
	};

	let { events, sourceTitle, canJumpToRecording, onjump, onclose }: Props = $props();
	let activeFilter = $state('all');

	let eventTypes = $derived.by(() => {
		const seen = new Set<string>();
		for (const event of events) {
			seen.add(event.eventType.toLowerCase());
			if (seen.size >= 8) break;
		}
		return ['all', ...seen];
	});

	let filtered = $derived(
		activeFilter === 'all'
			? events.slice(0, 24)
			: events.filter((event) => event.eventType.toLowerCase() === activeFilter).slice(0, 24)
	);

	function formatTime(ms: number): string {
		return new Date(ms).toLocaleTimeString([], {
			hour: '2-digit',
			minute: '2-digit',
			second: '2-digit'
		});
	}
</script>

<section class="events-strip" aria-label="Recent camera events">
	<div class="events-header">
		<div class="event-filters" role="group" aria-label="Filter events">
			{#each eventTypes as type (type)}
				<button
					type="button"
					class={['filter-chip', { active: activeFilter === type }]}
					aria-pressed={activeFilter === type}
					onclick={() => {
						activeFilter = type;
					}}
				>
					{type === 'all' ? 'All' : type}
				</button>
			{/each}
		</div>
		<button type="button" class="icon-button" aria-label="Close events" onclick={onclose}>
			<X size={16} />
		</button>
	</div>
	{#if filtered.length === 0}
		<p class="events-empty">No recent events.</p>
	{:else}
		<div class="events-list">
			{#each filtered as event (event.eventId)}
				{const jumpable = $derived(canJumpToRecording(event.sourceId))}
				<div class="event-row">
					<span class="event-kind">{event.eventType}</span>
					<span class="event-source">{sourceTitle(event.sourceId)}</span>
					{#if event.confidence !== null}
						<span class="event-meta">{Math.round(event.confidence * 100)}%</span>
					{/if}
					<span class="event-time">{formatTime(event.startMs)}</span>
					{#if jumpable}
						<button
							type="button"
							class="jump-btn"
							aria-label={`Play ${event.eventType} event from ${sourceTitle(event.sourceId)}`}
							onclick={() => onjump(event)}
						>
							<Play size={12} />Play
						</button>
					{/if}
				</div>
			{/each}
		</div>
	{/if}
</section>
