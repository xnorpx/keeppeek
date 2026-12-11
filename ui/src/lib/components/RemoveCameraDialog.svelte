<script lang="ts">
	import { untrack } from 'svelte';
	import { Portal } from 'bits-ui';
	import { Button } from '$lib/components/ui/button/index.js';
	import Trash2Icon from '@lucide/svelte/icons/trash-2';
	import XIcon from '@lucide/svelte/icons/x';

	type Props = {
		cameraName: string;
		cameraIp: string;
		removing: boolean;
		error: string | null;
		oncancel: () => void;
		onconfirm: () => void;
	};

	let { cameraName, cameraIp, removing, error, oncancel, onconfirm }: Props = $props();
	let dialog = $state<HTMLDialogElement | null>(null);
	let cancelButton = $state<HTMLButtonElement | HTMLAnchorElement | null>(null);
	let dialogMounted = false;

	$effect(() => {
		const element = dialog;
		if (!element) return;
		dialogMounted = true;
		const previousFocus =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		element.showModal();
		untrack(() => cancelButton?.focus());
		return () => {
			dialogMounted = false;
			if (element.open) element.close();
			queueMicrotask(() => {
				if (previousFocus?.isConnected) previousFocus.focus();
			});
		};
	});
</script>

<Portal>
	<dialog
		bind:this={dialog}
		data-remove-camera-dialog
		class="m-auto max-h-[85dvh] w-[calc(100%-2rem)] max-w-[480px] overflow-auto rounded-md border border-hairline bg-surface p-0 text-foreground shadow-xl backdrop:bg-black/55"
		aria-labelledby="remove-camera-dialog-title"
		aria-describedby="remove-camera-dialog-description"
		oncancel={(event) => {
			event.preventDefault();
			if (!removing) oncancel();
		}}
		onkeydown={(event) => {
			if (event.key === 'Escape') {
				if (removing) event.preventDefault();
				event.stopPropagation();
			}
		}}
		onclose={() => {
			if (!dialogMounted) return;
			if (removing) dialog?.showModal();
			else oncancel();
		}}
	>
		<header
			class="flex min-h-14 items-center gap-3 border-b border-hairline px-4 py-4 sm:px-[18px]"
		>
			<div class="min-w-0 flex-1">
				<h2 id="remove-camera-dialog-title" class="text-lg-plus leading-[22px] font-semibold">
					Remove {cameraName}?
				</h2>
				{#if cameraIp}
					<p class="mt-1 font-mono text-xs leading-4 break-words text-text-muted">{cameraIp}</p>
				{/if}
			</div>
			<Button
				variant="ghost"
				size="icon-sm"
				class="max-md:size-11"
				onclick={oncancel}
				disabled={removing}
				aria-label="Close remove camera confirmation"
				title="Close remove camera confirmation"
			>
				<XIcon class="size-4" />
			</Button>
		</header>
		<div id="remove-camera-dialog-description" class="space-y-3 p-4 text-xs sm:p-[18px]">
			<p class="text-sm font-medium text-foreground">
				Confirm that you want to remove this camera from KeepPeek:
			</p>
			<ul class="list-disc space-y-1.5 pl-4 leading-5 text-text-muted">
				<li>Active streaming, ingest, and recording for this camera will stop immediately.</li>
				<li>
					The camera and any matching <code class="font-mono text-foreground"
						>camera_ingest.sources</code
					>
					entries will be removed from <code class="font-mono text-foreground">config.toml</code>.
				</li>
				<li>Existing recordings and event history on disk will not be deleted.</li>
			</ul>
			{#if error}
				<div
					role="alert"
					class="rounded-sm border border-destructive/40 bg-destructive/10 px-3 py-2 text-xs break-words text-destructive"
				>
					{error}
				</div>
			{/if}
		</div>
		<footer
			class="flex flex-wrap items-center justify-end gap-2 border-t border-hairline px-4 py-3"
		>
			<Button
				bind:ref={cancelButton}
				variant="ghost"
				size="sm"
				class="max-md:min-h-11"
				disabled={removing}
				onclick={oncancel}
			>
				Cancel
			</Button>
			<Button
				variant="destructive"
				size="sm"
				class="max-md:min-h-11"
				disabled={removing}
				onclick={onconfirm}
			>
				<Trash2Icon class="size-3.5" />
				{removing ? 'Removing camera…' : error ? 'Retry removal' : 'Remove camera'}
			</Button>
		</footer>
	</dialog>
</Portal>
