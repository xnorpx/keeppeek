<script lang="ts">
	import Bell from '@lucide/svelte/icons/bell';
	import MessageSquare from '@lucide/svelte/icons/message-square';
	import X from '@lucide/svelte/icons/x';
	import type { CameraAudioAsset } from './connection-manager';

	type Props = {
		title: string;
		quickReplies: readonly CameraAudioAsset[];
		chimes: readonly CameraAudioAsset[];
		onplayreply: (assetId: string) => void;
		onplaychime: (assetId: string) => void;
		onclose: () => void;
	};

	let { title, quickReplies, chimes, onplayreply, onplaychime, onclose }: Props = $props();
	let sentId = $state<string | null>(null);
	let timer: ReturnType<typeof setTimeout> | undefined;

	function trigger(kind: 'reply' | 'chime', id: string) {
		sentId = `${kind}:${id}`;
		if (kind === 'reply') onplayreply(id);
		else onplaychime(id);
		clearTimeout(timer);
		timer = setTimeout(() => {
			sentId = null;
		}, 1200);
	}

	$effect(() => {
		const onKey = (event: KeyboardEvent) => {
			if (event.key === 'Escape') onclose();
		};
		window.addEventListener('keydown', onKey);
		return () => {
			window.removeEventListener('keydown', onKey);
			clearTimeout(timer);
		};
	});
</script>

<div class="doorbell-popover" role="dialog" aria-label={`Doorbell controls for ${title}`}>
	<div class="ptz-header">
		<span>Doorbell</span>
		<button type="button" class="hud-button" aria-label="Close doorbell menu" onclick={onclose}>
			<X size={16} />
		</button>
	</div>
	{#if quickReplies.length > 0}
		<div class="popover-group">
			<span class="popover-label"><MessageSquare size={14} />Quick replies</span>
			{#each quickReplies as reply (reply.id)}
				<button
					type="button"
					class="popover-item"
					class:sent={sentId === `reply:${reply.id}`}
					onclick={() => trigger('reply', reply.id)}
				>
					{sentId === `reply:${reply.id}` ? 'Sent' : reply.label}
				</button>
			{/each}
		</div>
	{/if}
	{#if chimes.length > 0}
		<div class="popover-group">
			<span class="popover-label"><Bell size={14} />Chimes</span>
			{#each chimes as chime (chime.id)}
				<button
					type="button"
					class="popover-item"
					class:sent={sentId === `chime:${chime.id}`}
					onclick={() => trigger('chime', chime.id)}
				>
					{sentId === `chime:${chime.id}` ? 'Playing' : chime.label}
				</button>
			{/each}
		</div>
	{/if}
</div>
