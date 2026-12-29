<script lang="ts">
	import { untrack } from 'svelte';
	import { Portal } from 'bits-ui';
	import { Button } from '$lib/components/ui/button/index.js';
	import { Input } from '$lib/components/ui/input/index.js';
	import {
		buildCameraDiscussionDraft,
		buildGitHubDiscussionUrl,
		DISCUSSION_FEATURE_ITEMS,
		DISCUSSION_STATUS_OPTIONS,
		formatCameraDiscussionMarkdown,
		type CameraDiscussionDraft,
		type DiscussionFeatureKey,
		type DiscussionFeatureState
	} from '$lib/camera-discussion-export';
	import type { CameraHealth, CameraListItem, CameraSettings } from '$lib/types';
	import CheckIcon from '@lucide/svelte/icons/check';
	import CopyIcon from '@lucide/svelte/icons/copy';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import XIcon from '@lucide/svelte/icons/x';

	type Props = {
		camera: CameraListItem;
		health: CameraHealth | null;
		settings: CameraSettings | null;
		onclose: () => void;
	};

	let { camera, health, settings, onclose }: Props = $props();
	let draft = $state<CameraDiscussionDraft>(
		untrack(() => buildCameraDiscussionDraft(camera, health, settings))
	);
	let dialog = $state<HTMLDialogElement | null>(null);
	let closeButton = $state<HTMLButtonElement | HTMLAnchorElement | null>(null);
	let copied = $state(false);
	let copyError = $state<string | null>(null);
	let dialogMounted = false;

	let markdown = $derived(formatCameraDiscussionMarkdown(draft));
	let discussionLink = $derived(buildGitHubDiscussionUrl(draft, markdown));

	$effect(() => {
		const element = dialog;
		if (!element) return;
		dialogMounted = true;
		const previousFocus =
			document.activeElement instanceof HTMLElement ? document.activeElement : null;
		element.showModal();
		untrack(() => closeButton?.focus());
		return () => {
			dialogMounted = false;
			if (element.open) element.close();
			queueMicrotask(() => {
				if (previousFocus?.isConnected) previousFocus.focus();
			});
		};
	});

	function setFeatureState(key: DiscussionFeatureKey, nextState: DiscussionFeatureState): void {
		draft.features = {
			...draft.features,
			[key]: nextState
		};
	}

	async function copyMarkdown(): Promise<void> {
		copyError = null;
		if (!navigator.clipboard?.writeText) {
			copyError = 'Clipboard is unavailable. Select and copy the text below.';
			return;
		}
		try {
			await navigator.clipboard.writeText(markdown);
			copied = true;
			window.setTimeout(() => {
				copied = false;
			}, 2000);
		} catch {
			copyError = 'Copy failed. Select and copy the text below.';
		}
	}
</script>

<Portal>
	<dialog
		bind:this={dialog}
		data-camera-discussion-export-dialog
		class="m-auto max-h-[88dvh] w-[calc(100%-2rem)] max-w-[720px] overflow-auto rounded-md border border-hairline bg-surface p-0 text-foreground shadow-xl backdrop:bg-black/55"
		aria-labelledby="discussion-export-dialog-title"
		aria-describedby="discussion-export-dialog-description"
		oncancel={(event) => {
			event.preventDefault();
			onclose();
		}}
		onkeydown={(event) => {
			if (event.key === 'Escape') {
				event.stopPropagation();
			}
		}}
		onclose={() => {
			if (!dialogMounted) return;
			onclose();
		}}
	>
		<header
			class="flex min-h-14 items-center gap-3 border-b border-hairline px-4 py-4 sm:px-[18px]"
		>
			<div class="min-w-0 flex-1">
				<h2 id="discussion-export-dialog-title" class="text-lg-plus leading-[22px] font-semibold">
					Export camera info for Hardware discussion
				</h2>
				<p id="discussion-export-dialog-description" class="mt-1 text-xs leading-4 text-text-muted">
					Private IPs, passwords, serial numbers, and UIDs are replaced before export.
				</p>
			</div>
			<Button
				bind:ref={closeButton}
				variant="ghost"
				size="icon-sm"
				class="max-md:size-11"
				onclick={onclose}
				aria-label="Close discussion export dialog"
				title="Close discussion export dialog"
			>
				<XIcon class="size-4" />
			</Button>
		</header>

		<div class="space-y-4 p-4 text-xs sm:p-[18px]">
			<div class="grid gap-3 sm:grid-cols-2">
				<label class="grid gap-1.5 font-medium" for="discussion-export-camera-name">
					Camera model
					<Input
						id="discussion-export-camera-name"
						bind:value={draft.cameraName}
						autocomplete="off"
					/>
				</label>
				<label class="grid gap-1.5 font-medium" for="discussion-export-protocol">
					Protocol
					<Input id="discussion-export-protocol" bind:value={draft.protocol} autocomplete="off" />
				</label>
			</div>

			<fieldset class="space-y-1.5">
				<legend class="font-medium">Overall status tag</legend>
				<div class="flex flex-wrap gap-2">
					{#each DISCUSSION_STATUS_OPTIONS as option (option.value)}
						<button
							type="button"
							aria-pressed={draft.status === option.value}
							class="inline-flex min-h-9 items-center rounded-sm border px-3 text-xs font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {draft.status ===
							option.value
								? 'border-primary bg-primary text-on-primary'
								: 'border-hairline-strong bg-raised text-foreground hover:bg-muted'}"
							onclick={() => (draft.status = option.value)}
						>
							{option.label}
						</button>
					{/each}
				</div>
			</fieldset>

			<fieldset class="space-y-2">
				<legend class="font-medium">Feature tags (Working / Not working / N/A)</legend>
				<div class="grid gap-2 sm:grid-cols-2">
					{#each DISCUSSION_FEATURE_ITEMS as item (item.key)}
						{const state = $derived(draft.features[item.key])}
						<div
							class="flex items-center justify-between gap-2 rounded-sm border border-hairline bg-raised px-2.5 py-2"
						>
							<span class="min-w-0 truncate text-xs font-medium">{item.label}</span>
							<div
								class="inline-flex shrink-0 overflow-hidden rounded-xs border border-hairline-strong"
								role="group"
								aria-label={`${item.label} status`}
							>
								<button
									type="button"
									aria-pressed={state === 'working'}
									class="px-2 py-1 text-[11px] font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {state ===
									'working'
										? 'bg-emerald-600 text-white'
										: 'bg-surface text-text-muted hover:text-foreground'}"
									onclick={() => setFeatureState(item.key, 'working')}
								>
									Working
								</button>
								<button
									type="button"
									aria-pressed={state === 'not-working'}
									class="border-l border-hairline-strong px-2 py-1 text-[11px] font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {state ===
									'not-working'
										? 'bg-destructive text-white'
										: 'bg-surface text-text-muted hover:text-foreground'}"
									onclick={() => setFeatureState(item.key, 'not-working')}
								>
									Not working
								</button>
								<button
									type="button"
									aria-pressed={state === 'na'}
									class="border-l border-hairline-strong px-2 py-1 text-[11px] font-medium focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {state ===
									'na'
										? 'bg-muted text-foreground'
										: 'bg-surface text-text-muted hover:text-foreground'}"
									onclick={() => setFeatureState(item.key, 'na')}
								>
									N/A
								</button>
							</div>
						</div>
					{/each}
				</div>
			</fieldset>

			<label class="grid gap-1.5 font-medium" for="discussion-export-notes">
				Notes (optional)
				<Input
					id="discussion-export-notes"
					bind:value={draft.notes}
					placeholder="Short compatibility notes or caveats"
					autocomplete="off"
				/>
			</label>

			<div class="space-y-1.5">
				<p class="font-medium">Sanitized Hardware discussion post</p>
				<pre
					data-discussion-export-preview
					class="max-h-64 overflow-auto rounded-sm border border-hairline bg-raised p-3 font-mono text-[11px] leading-5 whitespace-pre-wrap text-foreground"
					>{markdown}</pre
				>
			</div>

			{#if copyError}
				<p role="alert" class="text-xs text-destructive">{copyError}</p>
			{/if}
			<p class="sr-only" aria-live="polite">
				{copied ? 'Hardware discussion post copied to clipboard.' : ''}
			</p>
		</div>

		<footer
			class="flex flex-wrap items-center justify-between gap-2 border-t border-hairline px-4 py-3 sm:px-[18px]"
		>
			<p class="text-[11px] text-text-muted">
				{discussionLink.bodyIncluded
					? 'Opens GitHub Discussions with title and sanitized body pre-filled.'
					: 'Copy the post first, then paste it into the new GitHub Discussion.'}
			</p>
			<div class="flex flex-wrap items-center gap-2">
				<Button
					variant="outline"
					size="sm"
					class="max-md:min-h-11"
					onclick={() => void copyMarkdown()}
				>
					{#if copied}
						<CheckIcon class="size-3.5" />
						Copied
					{:else}
						<CopyIcon class="size-3.5" />
						Copy post
					{/if}
				</Button>
				<!-- eslint-disable svelte/no-navigation-without-resolve -->
				<a
					href={discussionLink.url}
					target="_blank"
					rel="noopener noreferrer"
					class="inline-flex h-8 items-center gap-1.5 rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none max-md:min-h-11"
				>
					<ExternalLinkIcon class="size-3.5" />
					Open GitHub Discussion
				</a>
				<!-- eslint-enable svelte/no-navigation-without-resolve -->
			</div>
		</footer>
	</dialog>
</Portal>
