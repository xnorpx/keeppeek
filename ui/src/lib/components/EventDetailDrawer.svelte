<script lang="ts">
	import { resolve } from '$app/paths';
	import { useOptionalAppearanceState } from '$lib/appearance-context';
	import { formatFullTimestamp, sanitizeTimeZone } from '$lib/display-timezone';
	import { capabilityActions } from '$lib/capability-actions';
	import {
		eventHasImage,
		eventKeepSearchParams,
		type EventBrowserRecord,
		type EventPreviewState
	} from '$lib/event-browser';
	import { orderedEventAttachments } from '$lib/event-presentation';
	import ExternalLinkIcon from '@lucide/svelte/icons/external-link';
	import CheckCircleIcon from '@lucide/svelte/icons/circle-check';
	import FilmIcon from '@lucide/svelte/icons/film';
	import ImagesIcon from '@lucide/svelte/icons/images';
	import PinIcon from '@lucide/svelte/icons/pin';
	import PinOffIcon from '@lucide/svelte/icons/pin-off';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
	import XIcon from '@lucide/svelte/icons/x';
	import { useCapabilityState } from '$lib/capability-context';
	import { useControlClient } from '$lib/control-context';
	import {
		RETENTION_BOOKMARKS_CAPABILITY,
		type RetentionBookmark
	} from '$lib/control-client-retention-bookmarks';
	import CapabilityGate from './CapabilityGate.svelte';
	import EventClipPlayer from './EventClipPlayer.svelte';
	import EventPreview from './EventPreview.svelte';
	import EventIcon from './EventIcon.svelte';
	import CopyMomentLink from './CopyMomentLink.svelte';
	import GuestShareExportButton from './GuestShareExportButton.svelte';
	import type { ControlClient } from '$lib/control-client';
	import EventWorkflowControls from './EventWorkflowControls.svelte';
	import EventWorkflowNotice from './EventWorkflowNotice.svelte';
	import type { EventWorkflow } from '$lib/event-workflow.svelte';
	import type { EventWorkflowIdentity } from '$lib/event-workflow';

	type Props = {
		record: EventBrowserRecord;
		previewState?: EventPreviewState;
		paperFrame?: boolean;
		timeZone?: string;
		playClip?: boolean;
		returnHref?: string | null;
		alreadyExported?: boolean;
		sharingController?: ControlClient;
		onclose?: () => void;
		onpreviewretry?: () => void;
		workflow?: EventWorkflow;
		workflowIdentity?: EventWorkflowIdentity | null;
		onworkflowchanged?: () => void;
	};

	let {
		record,
		previewState = 'idle',
		paperFrame = false,
		timeZone,
		playClip = false,
		returnHref = null,
		alreadyExported = false,
		sharingController,
		onclose,
		onpreviewretry,
		workflow,
		workflowIdentity = null,
		onworkflowchanged
	}: Props = $props();

	const appearance = useOptionalAppearanceState();
	let effectiveTimeZone = $derived(
		paperFrame ? 'UTC' : sanitizeTimeZone(timeZone ?? appearance?.displayTimeZone ?? 'UTC')
	);
	let mediaModeOverride = $state<{ key: string; mode: 'clip' | 'snapshot' } | null>(null);
	let closeButton = $state<HTMLButtonElement | null>(null);
	let drawerElement = $state<HTMLElement | null>(null);
	const capabilityState = useCapabilityState();
	let fallbackControlClient: ControlClient | null = null;
	try {
		fallbackControlClient = useControlClient();
	} catch {
		fallbackControlClient = null;
	}
	let bookmarkClient = $derived(sharingController ?? fallbackControlClient);
	let bookmarksSupported = $derived(capabilityState.supports(RETENTION_BOOKMARKS_CAPABILITY));
	let retentionBookmark = $state.raw<RetentionBookmark | null>(null);
	let retentionLoading = $state(false);
	let retentionBusy = $state(false);
	let retentionError = $state<string | null>(null);
	let retentionVersion = 0;
	let retentionMutationToken = 0;

	let eventSpanEndMs = $derived(
		record.event.end_time_ms !== null &&
			Number.isFinite(record.event.end_time_ms) &&
			record.event.end_time_ms >= record.event.start_time_ms
			? record.event.end_time_ms
			: record.event.start_time_ms
	);

	let canUnpinRetention = $derived(
		!retentionBookmark ||
			!workflowIdentity ||
			workflowIdentity.administrator ||
			retentionBookmark.createdBy === workflowIdentity.actorId
	);

	async function loadRetentionBookmark(
		client: ControlClient,
		sourceId: string,
		eventId: string,
		startMs: number,
		endMs: number
	): Promise<void> {
		if (typeof client.listRetentionBookmarks !== 'function') return;
		const version = ++retentionVersion;
		retentionLoading = true;
		retentionError = null;
		try {
			const page = await client.listRetentionBookmarks({
				sourceIds: [sourceId],
				startMs,
				endMs,
				pageSize: 16
			});
			if (version !== retentionVersion) return;
			retentionBookmark =
				page.bookmarks.find((item) => item.eventId === eventId) ??
				page.bookmarks.find((item) => item.startMs <= startMs && item.endMs >= endMs) ??
				null;
		} catch (cause) {
			if (version !== retentionVersion) return;
			retentionBookmark = null;
			retentionError =
				cause instanceof Error ? cause.message : 'Retention protection state could not be loaded.';
		} finally {
			if (version === retentionVersion) retentionLoading = false;
		}
	}

	$effect(() => {
		const client = bookmarkClient;
		const sourceId = record.camera.id;
		const eventId = record.event.id;
		const startMs = record.event.start_time_ms;
		const endMs = eventSpanEndMs;
		retentionBookmark = null;
		retentionError = null;
		retentionBusy = false;
		if (paperFrame || !bookmarksSupported || !client) {
			retentionVersion += 1;
			retentionMutationToken += 1;
			retentionLoading = false;
			return;
		}
		void loadRetentionBookmark(client, sourceId, eventId, startMs, endMs);
		return () => {
			retentionVersion += 1;
			retentionMutationToken += 1;
			retentionBusy = false;
		};
	});

	async function toggleRetentionPin(): Promise<void> {
		const client = bookmarkClient;
		if (!client || retentionBusy || !bookmarksSupported) return;
		const token = ++retentionMutationToken;
		retentionBusy = true;
		retentionError = null;
		try {
			if (retentionBookmark) {
				if (typeof client.deleteRetentionBookmark !== 'function') {
					throw new Error('Retention bookmark removal is unavailable.');
				}
				await client.deleteRetentionBookmark(retentionBookmark.id);
				if (token !== retentionMutationToken) return;
				await loadRetentionBookmark(
					client,
					record.camera.id,
					record.event.id,
					record.event.start_time_ms,
					eventSpanEndMs
				);
			} else {
				if (typeof client.createRetentionBookmark !== 'function') {
					throw new Error('Retention bookmark creation is unavailable.');
				}
				const created = await client.createRetentionBookmark({
					sourceId: record.camera.id,
					startMs: record.event.start_time_ms,
					endMs: eventSpanEndMs,
					eventId: record.event.id,
					label: eventLabel()
				});
				if (token !== retentionMutationToken) return;
				retentionBookmark = created;
			}
		} catch (cause) {
			if (token !== retentionMutationToken) return;
			retentionError =
				cause instanceof Error ? cause.message : 'Retention protection change failed.';
		} finally {
			if (token === retentionMutationToken) retentionBusy = false;
		}
	}

	function focusableControls(container: HTMLElement): HTMLElement[] {
		return [
			...container.querySelectorAll<HTMLElement>(
				'button:not([disabled]), a[href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])'
			)
		].filter((element) => {
			const bounds = element.getBoundingClientRect();
			return bounds.width > 0 && bounds.height > 0;
		});
	}

	$effect(() => {
		const container = drawerElement;
		if (!container || paperFrame || !onclose) return;
		const previous =
			document.activeElement instanceof HTMLElement &&
			!document.activeElement.closest('[data-event-detail]')
				? document.activeElement
				: null;
		queueMicrotask(() => {
			if (!container.isConnected) return;
			if (!container.contains(document.activeElement)) {
				closeButton?.focus({ preventScroll: true });
			}
		});
		const onKeydown = (event: KeyboardEvent) => {
			if (document.querySelector('dialog[open]') !== null) return;
			if (event.key === 'Escape' && !event.defaultPrevented) {
				event.preventDefault();
				onclose();
				return;
			}
			if (event.key !== 'Tab') return;
			const controls = focusableControls(container);
			if (controls.length === 0) return;
			const first = controls[0]!;
			const last = controls[controls.length - 1]!;
			const active = document.activeElement;
			if (event.shiftKey) {
				if (!container.contains(active) || active === first) {
					event.preventDefault();
					last.focus();
				}
			} else if (!container.contains(active) || active === last) {
				event.preventDefault();
				first.focus();
			}
		};
		window.addEventListener('keydown', onKeydown);
		return () => {
			window.removeEventListener('keydown', onKeydown);
			queueMicrotask(() => {
				if (!document.querySelector('[data-event-detail]') && previous?.isConnected) {
					previous.focus({ preventScroll: true });
				}
			});
		};
	});
	let unavailableClipKeys = $state.raw<ReadonlySet<string>>(new Set());
	let eventMediaKey = $derived(`${record.camera.id}:${record.event.id}`);
	let clipUnavailable = $derived(unavailableClipKeys.has(eventMediaKey));
	let mediaMode = $derived<'clip' | 'snapshot'>(
		mediaModeOverride?.key === eventMediaKey && !clipUnavailable
			? mediaModeOverride.mode
			: 'snapshot'
	);
	let hasClipWindow = $derived(Number.isFinite(record.event.start_time_ms));

	function selectMediaMode(mode: 'clip' | 'snapshot'): void {
		mediaModeOverride = { key: eventMediaKey, mode };
	}

	function markClipUnavailable(key: string): void {
		const next = new Set(unavailableClipKeys);
		if (next.size >= 64) {
			const oldest = next.values().next().value;
			if (oldest !== undefined) next.delete(oldest);
		}
		next.add(key);
		unavailableClipKeys = next;
		if (mediaModeOverride?.key === key) {
			mediaModeOverride = { key, mode: 'snapshot' };
		}
	}
	let attachmentSlots = $derived(
		paperFrame
			? [
					...orderedEventAttachments(record.event).slice(0, 4),
					...Array.from(
						{ length: Math.max(0, 4 - (record.event.attachments?.length ?? 0)) },
						() => null
					)
				].slice(0, 4)
			: orderedEventAttachments(record.event)
	);
	function cameraLabel(): string {
		return record.camera.name ?? record.camera.id;
	}

	function eventLabel(): string {
		const label = record.event.kind.replaceAll(/[-_]/g, ' ').trim();
		return label ? label.charAt(0).toUpperCase() + label.slice(1) : 'Event';
	}

	function sourceLabel(): string {
		return record.event.source === 'camera' ? 'Camera event source' : 'KeepPeek event pipeline';
	}

	function confidenceLabel(): string {
		return record.event.confidence === null ? 'Not reported' : record.event.confidence.toFixed(2);
	}

	function bboxLabel(): string {
		return record.event.bbox === null
			? 'Not reported'
			: record.event.bbox.map((value) => value.toFixed(3)).join(', ');
	}

	function revisionLabel(): string {
		return record.event.revision === undefined ? 'Not reported' : String(record.event.revision);
	}

	function attachmentLabel(): string {
		const count = record.event.attachments?.length ?? 0;
		return count === 0 ? 'Not reported' : `${count} reported`;
	}

	function paperTimestamp(): string {
		return new Date(record.event.start_time_ms).toISOString().slice(11, 23);
	}

	function recordKey(): string {
		return `${encodeURIComponent(record.camera.id)}:${encodeURIComponent(record.event.id)}`;
	}

	function keepHref(mode?: 'export'): string {
		const search = eventKeepSearchParams(
			record,
			mode ?? 'timeline',
			returnHref,
			resolve('/events')
		);
		return `${resolve('/keep')}?${search}`;
	}
</script>

<aside
	bind:this={drawerElement}
	data-event-detail={recordKey()}
	class="z-[90] flex flex-col overflow-hidden border border-hairline-strong bg-surface {paperFrame
		? 'h-[628px] w-[560px] shrink-0 rounded-lg'
		: 'fixed inset-y-0 right-0 w-full max-w-[35rem] overflow-y-auto border-y-0 border-r-0 shadow-2xl'}"
	aria-label="Event detail"
>
	<header
		class="z-20 flex shrink-0 items-center gap-3 border-b border-hairline bg-surface px-4 {paperFrame
			? 'h-[47px]'
			: 'sticky top-0 min-h-14'}"
	>
		<div class="min-w-0 flex-1">
			<h2 class="truncate text-sm font-semibold">{eventLabel()}</h2>
			{#if !paperFrame}<p class="font-mono text-2xs text-text-faint">
					EVENT ID · {record.event.id}
				</p>{/if}
		</div>
		<span class="font-mono text-[10px] tracking-[0.08em] text-text-faint">
			REVISION {revisionLabel().toUpperCase()}
		</span>
		<button
			bind:this={closeButton}
			type="button"
			class="grid size-11 place-items-center rounded-sm text-text-muted hover:bg-raised hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:size-8"
			aria-label="Close event detail"
			onclick={() => onclose?.()}
		>
			<XIcon class="size-4" />
		</button>
	</header>

	<div
		class="relative grid shrink-0 place-items-center overflow-hidden bg-video {paperFrame
			? 'h-[250px]'
			: 'h-[210px] sm:h-[232px]'}"
	>
		{#if paperFrame && record.event.thumbnail_url}
			<span class="font-mono text-[10px] tracking-[0.12em] text-text-faint">
				ONE THUMBNAIL URL
			</span>
		{:else if playClip && !paperFrame && hasClipWindow && mediaMode === 'clip' && !clipUnavailable}
			<EventClipPlayer
				sourceId={record.camera.id}
				startTimeMs={record.event.start_time_ms}
				endTimeMs={record.event.end_time_ms}
				fallbackFrameUrl={record.event.thumbnail_url}
				mediaFit="contain"
				controls
				muted={false}
				onunavailable={() => markClipUnavailable(eventMediaKey)}
			/>
		{:else}
			<EventPreview
				event={record.event}
				cameraLabel={cameraLabel()}
				{previewState}
				fit="contain"
				showBoundingBox
				digitalZoom
				loading="eager"
				onretry={onpreviewretry}
			/>
		{/if}
		{#if playClip && !paperFrame && hasClipWindow && !clipUnavailable}
			<div
				class="absolute top-2.5 right-2.5 z-20 inline-flex overflow-hidden rounded-sm border border-white/15 bg-video/85 font-mono text-2xs tracking-caps text-white shadow-sm"
				role="group"
				aria-label="Event media view"
			>
				<button
					type="button"
					aria-pressed={mediaMode === 'clip'}
					class="inline-flex h-7 items-center gap-1 px-2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {mediaMode ===
					'clip'
						? 'bg-primary text-on-primary'
						: 'text-white/80 hover:text-white'}"
					onclick={() => selectMediaMode('clip')}
				>
					<FilmIcon class="size-3" aria-hidden="true" />
					<span>Clip</span>
				</button>
				<button
					type="button"
					aria-pressed={mediaMode === 'snapshot'}
					class="inline-flex h-7 items-center gap-1 px-2 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {mediaMode ===
					'snapshot'
						? 'bg-primary text-on-primary'
						: 'text-white/80 hover:text-white'}"
					onclick={() => selectMediaMode('snapshot')}
				>
					<ImagesIcon class="size-3" aria-hidden="true" />
					<span>Snapshot</span>
				</button>
			</div>
		{/if}
		{#if paperFrame}
			<span class="absolute bottom-3 left-3 font-mono text-[10px] tracking-[0.1em] text-text-faint">
				{record.event.thumbnail_url
					? 'ONE THUMBNAIL URL'
					: eventHasImage(record.event)
						? 'THUMBNAIL REPORTED'
						: 'NO ATTACHMENT'}
			</span>
		{/if}
	</div>

	{#if paperFrame || attachmentSlots.length > 0}
		<div
			class="flex shrink-0 gap-1.5 border-b border-hairline px-4 py-2.5 {paperFrame
				? 'h-[65px]'
				: ''}"
		>
			{#each attachmentSlots as attachment, index (`${attachment?.id ?? 'empty'}:${index}`)}
				<div
					data-event-attachment={attachment?.id ?? undefined}
					title={attachment ? `${attachment.type}, position ${attachment.ordinal + 1}` : undefined}
					class="grid h-11 place-items-center overflow-hidden rounded-sm border {paperFrame
						? 'min-w-0 flex-1'
						: 'w-20 shrink-0'} {attachment?.id === record.event.canonical_attachment_id
						? 'border-primary bg-video'
						: 'border-hairline bg-ground'}"
				>
					{#if !paperFrame && attachment?.id === record.event.canonical_attachment_id && record.event.thumbnail_url}
						<img src={record.event.thumbnail_url} alt="" class="size-full object-cover" />
					{:else if attachment}
						<EventIcon
							iconKey={record.event.icon_key}
							eventType={record.event.kind}
							class="size-3.5 text-text-faint"
						/>
					{/if}
				</div>
			{/each}
		</div>
	{/if}

	{#if !paperFrame && workflow && workflowIdentity && record.event.workflow}
		<div class="shrink-0 border-b border-hairline px-4 py-2">
			<EventWorkflowControls
				value={record.event.workflow}
				{workflow}
				identity={workflowIdentity}
				detail
				onchanged={onworkflowchanged}
			/>
			<EventWorkflowNotice {workflow} onchanged={onworkflowchanged} />
		</div>
	{/if}

	<div class="flex flex-col {paperFrame ? 'h-[264px] shrink-0 gap-3 p-4' : 'gap-2.5 p-3 sm:p-4'}">
		<dl
			class={paperFrame
				? 'flex h-[31px] shrink-0 gap-5 text-xs'
				: 'grid grid-cols-1 gap-3 text-xs sm:grid-cols-[minmax(0,1.4fr)_minmax(0,0.8fr)_minmax(0,0.9fr)]'}
		>
			<div>
				<dt class="font-mono text-[10px] tracking-caps text-text-faint">WHEN</dt>
				<dd class="font-mono whitespace-nowrap tabular-nums">
					<time datetime={new Date(record.event.start_time_ms).toISOString()}>
						{paperFrame
							? paperTimestamp()
							: formatFullTimestamp(record.event.start_time_ms, effectiveTimeZone)}
					</time>
				</dd>
			</div>
			<div>
				<dt class="font-mono text-[10px] tracking-caps text-text-faint">CAMERA</dt>
				<dd>{cameraLabel()}</dd>
			</div>
			<div>
				<dt class="font-mono text-[10px] tracking-caps text-text-faint">REPORTED BY</dt>
				<dd>{sourceLabel()}</dd>
			</div>
		</dl>

		{#if paperFrame}
			<section
				class="h-[127px] shrink-0 rounded-md bg-raised p-3 font-mono text-[11px] leading-[17px] text-text-muted"
				aria-label="Event API evidence"
			>
				<p class="font-mono text-[10px] leading-3 tracking-caps text-text-faint">
					REST EVENT EVIDENCE
				</p>
				<p>confidence: {confidenceLabel()} · zone: {record.event.zone ?? 'Not reported'}</p>
				<p>bounding_box: {bboxLabel()}</p>
				<p>attachments[]: {attachmentLabel()}</p>
				<p>revision: {revisionLabel()} · source_id: {record.event.source_id ?? 'Not reported'}</p>
				<p>payload: Not reported by REST API</p>
			</section>
		{:else}
			{#if record.event.object || record.event.carrier || record.event.carrying_package}
				<section
					data-event-object-section
					class="shrink-0 rounded-md border border-hairline bg-raised p-3 text-xs"
					aria-label="Detected object and identity"
				>
					<p class="font-mono text-[10px] tracking-caps text-text-faint uppercase">
						Detected object &amp; identity
					</p>
					<div class="mt-2 flex flex-wrap items-center gap-1.5">
						{#if record.event.object && (!record.event.object.person || record.event.object.person.identity_status !== 'known' || (record.event.object.label ?? record.event.object.class_name) !== (record.event.object.person.name ?? record.event.object.person.person_id))}
							<span class="rounded-sm bg-surface px-2 py-0.5 font-medium text-foreground">
								{record.event.object.label ?? record.event.object.class_name}
							</span>
						{/if}
						{#if record.event.object?.person}
							<span
								class="rounded-sm border px-2 py-0.5 font-mono text-2xs {record.event.object.person
									.identity_status === 'known'
									? 'border-healthy/40 bg-healthy/10 text-healthy'
									: 'border-hairline bg-surface text-text-muted'}"
							>
								{#if record.event.object.person.identity_status === 'known'}
									{record.event.object.person.name ??
										record.event.object.person.person_id ??
										'Known'}
									{#if record.event.object.person.match_confidence !== null}
										· {Math.round(record.event.object.person.match_confidence * 100)}%
									{/if}
								{:else if record.event.object.person.identity_status === 'unknown'}
									Unknown person
								{:else}
									Identity not evaluated
								{/if}
							</span>
						{/if}
						{#if record.event.object?.package?.carrier || record.event.carrier}
							<span
								class="rounded-sm border border-primary/40 bg-primary/10 px-2 py-0.5 font-mono text-2xs text-primary"
							>
								{(
									record.event.object?.package?.carrier ??
									record.event.carrier ??
									''
								).toUpperCase()}
							</span>
						{/if}
						{#if record.event.object?.package || record.event.carrying_package}
							<span class="rounded-sm bg-surface px-2 py-0.5 font-mono text-2xs text-foreground">
								Package{record.event.object?.package?.state
									? ` · ${record.event.object.package.state}`
									: ''}
							</span>
						{/if}
						{#if record.event.object?.vehicle?.license_plate}
							<span class="rounded-sm bg-surface px-2 py-0.5 font-mono text-2xs text-foreground">
								Plate {record.event.object.vehicle.license_plate}
							</span>
						{/if}
					</div>
				</section>
			{/if}

			{#if record.event.scene || (record.event.visual_questions?.length ?? 0) > 0}
				<section
					data-event-scene-section
					class="shrink-0 rounded-md border border-hairline bg-raised p-3 text-xs"
					aria-label="Scene description and visual answers"
				>
					<p class="font-mono text-[10px] tracking-caps text-text-faint uppercase">
						Scene &amp; visual Q&amp;A
					</p>
					{#if record.event.scene}
						<p class="mt-1.5 font-medium text-foreground">{record.event.scene.summary}</p>
						{#if record.event.scene.detail}
							<p class="mt-1 text-text-muted">{record.event.scene.detail}</p>
						{/if}
						{#if record.event.scene.tags.length > 0}
							<div class="mt-2 flex flex-wrap gap-1">
								{#each record.event.scene.tags as tag (tag)}
									<span
										class="rounded-sm bg-surface px-1.5 py-0.5 font-mono text-2xs text-text-muted"
									>
										#{tag}
									</span>
								{/each}
							</div>
						{/if}
					{/if}
					{#if (record.event.visual_questions?.length ?? 0) > 0}
						<dl class="mt-2 space-y-1 {record.event.scene ? 'border-t border-hairline pt-2' : ''}">
							{#each record.event.visual_questions ?? [] as qa, index (`${qa.id}:${index}`)}
								<div class="flex items-baseline justify-between gap-2">
									<dt class="min-w-0 text-text-muted">{qa.question}</dt>
									<dd
										class="max-w-[55%] text-right font-mono text-2xs break-words {qa.matched
											? 'font-semibold text-primary'
											: 'text-text-muted'}"
									>
										{qa.answer}
										{#if qa.confidence !== null}
											({Math.round(qa.confidence * 100)}%)
										{/if}
									</dd>
								</div>
							{/each}
						</dl>
					{/if}
				</section>
			{/if}

			<section class="shrink-0" aria-label="Event API evidence">
				<div
					class="grid grid-cols-2 gap-px overflow-hidden rounded-md border border-hairline bg-hairline text-xs"
				>
					{#each [['confidence', confidenceLabel()], ['zone', record.event.zone ?? 'Not reported'], ['bounding_box', bboxLabel()], ['attachments[]', attachmentLabel()], ['payload', 'Not reported by REST API'], ['revision', revisionLabel()], ['source_id', record.event.source_id ?? 'Not reported']] as evidence (evidence[0])}
						<div class="bg-surface px-3 py-1.5 {evidence[0] === 'source_id' ? 'col-span-2' : ''}">
							<p class="font-mono text-[10px] tracking-caps text-primary-soft">{evidence[0]}</p>
							<p class="mt-0.5 truncate text-text-muted">{evidence[1]}</p>
						</div>
					{/each}
				</div>
			</section>
		{/if}

		{#if alreadyExported}
			<p
				data-event-export-status="ready"
				class="flex h-5 shrink-0 items-center gap-1.5 font-mono text-[10px] tracking-caps text-healthy"
			>
				<CheckCircleIcon class="size-3.5" /> Already exported
			</p>
		{/if}
		<div class="flex min-h-[50px] shrink-0 flex-wrap items-center gap-2.5">
			<a
				href={keepHref()}
				class="inline-flex h-11 shrink-0 items-center gap-1.5 rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-9"
			>
				<ExternalLinkIcon class="size-3.5" />Open at this moment
			</a>
			<CopyMomentLink getLink={() => new URL(keepHref(), window.location.origin).href} />
			{#if sharingController}
				<GuestShareExportButton
					inline
					controller={sharingController}
					range={{
						client: sharingController,
						target: {
							sourceId: record.camera.id,
							startMs: record.event.start_time_ms,
							endMs: record.event.end_time_ms
						}
					}}
				/>
			{/if}
			<CapabilityGate {...capabilityActions.exportMoment}>
				<a
					href={keepHref('export')}
					class="inline-flex h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline px-3 text-xs font-semibold focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-9"
				>
					<ExternalLinkIcon class="size-3.5" /> Export event
				</a>
			</CapabilityGate>
			{#if paperFrame}
				{#if !workflowIdentity}<CapabilityGate
						{...capabilityActions.bookmarkMoment}
						class="min-w-0 flex-1"
					/>{/if}
			{:else if !workflowIdentity || bookmarksSupported}
				<CapabilityGate {...capabilityActions.bookmarkMoment} class="min-w-0 flex-1">
					<div class="flex min-w-0 flex-1 flex-wrap items-center gap-2">
						{#if retentionBookmark}
							<span
								data-retention-pin-status="protected"
								class="inline-flex h-11 items-center gap-1.5 rounded-sm border border-healthy/40 bg-healthy/10 px-2.5 text-xs font-medium text-healthy md:h-9"
							>
								<ShieldCheckIcon class="size-3.5 shrink-0" />
								<span>
									Protected from retention{retentionBookmark.protectedFiles > 0
										? ` · ${retentionBookmark.protectedFiles} ${retentionBookmark.protectedFiles === 1 ? 'file' : 'files'}`
										: ''}
								</span>
							</span>
							<button
								type="button"
								data-retention-pin-toggle="unpin"
								aria-pressed="true"
								aria-label="Remove retention protection"
								title={!canUnpinRetention
									? 'Only the pin creator or an administrator can remove this retention pin'
									: 'Remove retention protection'}
								disabled={retentionBusy ||
									retentionLoading ||
									!canUnpinRetention ||
									!bookmarkClient}
								class="inline-flex h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline px-3 text-xs font-semibold hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-40 md:h-9"
								onclick={() => void toggleRetentionPin()}
							>
								<PinOffIcon class="size-3.5" />
								<span>{retentionBusy ? 'Updating…' : 'Unpin recording'}</span>
							</button>
						{:else}
							<button
								type="button"
								data-retention-pin-toggle="pin"
								aria-pressed="false"
								aria-label="Protect recording from retention"
								title="Protect recording from automatic retention cleanup"
								disabled={retentionBusy ||
									retentionLoading ||
									typeof bookmarkClient?.createRetentionBookmark !== 'function'}
								class="inline-flex h-11 shrink-0 items-center gap-1.5 rounded-sm border border-hairline px-3 text-xs font-semibold hover:bg-raised focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-40 md:h-9"
								onclick={() => void toggleRetentionPin()}
							>
								<PinIcon class="size-3.5" />
								<span>{retentionBusy ? 'Pinning…' : 'Pin recording'}</span>
							</button>
						{/if}
					</div>
				</CapabilityGate>
			{/if}
		</div>
		{#if !paperFrame && retentionError}
			<p role="alert" data-retention-pin-error class="text-xs text-destructive">
				{retentionError}
			</p>
		{/if}
	</div>
</aside>
