<script lang="ts">
	import { resolve } from '$app/paths';
	import { onMount, tick } from 'svelte';
	import { presentCameraFleetRow, type CameraFleetPresentation } from '$lib/camera-fleet';
	import { presentCameraTalkback } from '$lib/talkback';
	import CameraFleetRow from '$lib/components/CameraFleetRow.svelte';
	import CameraFleetSkeleton from '$lib/components/CameraFleetSkeleton.svelte';
	import CapabilityGate from '$lib/components/CapabilityGate.svelte';
	import FleetConfigurationManager from '$lib/components/FleetConfigurationManager.svelte';
	import RemoveCameraDialog from '$lib/components/RemoveCameraDialog.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import { recoverRemoveCameraError } from '$lib/camera-inventory';
	import { useCapabilityState } from '$lib/capability-context';
	import { useControlClient } from '$lib/control-context';
	import { fixedRowWindow } from '$lib/fixed-row-virtualizer';
	import { isBatterySleeping } from '$lib/peek-camera';
	import {
		PUBLIC_DEMO_CAMERAS,
		addPublicDemoCameras,
		formatPublicDemoSummary
	} from '$lib/public-demo-cameras';
	import { useLivePeer } from '$lib/stream-peer-context';
	import type {
		CameraHealth,
		CameraListItem,
		CameraSettings,
		ServerHealthResponse
	} from '$lib/types';
	import CheckIcon from '@lucide/svelte/icons/check';
	import GlobeIcon from '@lucide/svelte/icons/globe';
	import LoaderCircleIcon from '@lucide/svelte/icons/loader-circle';
	import SearchIcon from '@lucide/svelte/icons/search';
	import SlidersHorizontalIcon from '@lucide/svelte/icons/sliders-horizontal';

	const rowHeight = 56;
	const HEALTH_REFRESH_INTERVAL_MS = 2_000;
	const virtualOptions = { rowHeight, overscan: 7, maxItems: 24 } as const;
	const controlClient = useControlClient();
	const livePeer = useLivePeer();
	const capabilities = useCapabilityState();

	let cameras = $state.raw<CameraListItem[]>([]);
	let serverHealth = $state.raw<ServerHealthResponse | null>(null);
	let settingsById = $state.raw<ReadonlyMap<string, CameraSettings>>(new Map());
	let settingsByIp = $state.raw<ReadonlyMap<string, CameraSettings>>(new Map());
	let lastEventsById = $state.raw<ReadonlyMap<string, { label: string; timestampMs: number }>>(
		new Map()
	);
	let error: string | null = $state(null);
	let loading = $state(true);
	let searchTerm = $state('');
	let unhealthyOnly = $state(false);
	let selectedIds = $state.raw<ReadonlySet<string>>(new Set());
	let focusedCameraId = $state<string | null>(null);
	let viewportElement = $state<HTMLElement | null>(null);
	let viewportHeight = $state(560);
	let scrollTop = $state(0);
	type RemoveTarget = {
		id: string;
		ip: string;
		name: string;
		revision?: string;
	};

	let configurationOpen = $state(false);
	let administrator = $state(false);
	let removeTarget = $state.raw<RemoveTarget | null>(null);
	let removingCamera = $state(false);
	let removeCameraError = $state<string | null>(null);
	let addingDemoCameras = $state(false);
	let demoProgressLabel = $state<string | null>(null);
	let demoStatusMessage = $state<string | null>(null);
	let demoErrorMessage = $state<string | null>(null);
	let removeSequence = 0;
	let fleetReloadController: AbortController | null = null;
	let healthRefreshInFlight = false;
	let healthById = $derived(
		new Map((serverHealth?.cameras ?? []).map((health) => [health.id, health]))
	);

	function isEventOnlyMode(settings: CameraSettings | undefined): boolean {
		const mode = settings?.recording_mode as string | undefined;
		return mode === 'event-only' || mode === 'event_only';
	}

	function cleanEncoding(value: string | null | undefined): string | null {
		const trimmed = value?.trim();
		if (!trimmed || trimmed.toLowerCase() === 'unknown') return null;
		return trimmed;
	}

	function sanitizeCameraProfiles(
		camera: CameraListItem,
		health: CameraHealth | null
	): CameraListItem {
		const useConfiguredFallback = health !== null && health.streams.length === 0;
		const sleeping = isBatterySleeping(health);
		return {
			...camera,
			profiles: camera.profiles.map((profile) => {
				if (useConfiguredFallback) {
					const configured = health.configured_profiles.find(
						(candidate) => candidate.stream === profile.stream
					);
					if (configured) {
						return {
							...profile,
							encoding: cleanEncoding(configured.encoding),
							resolution: configured.resolution ?? profile.resolution
						};
					}
					if (sleeping && profile.resolution === null && profile.bitrate_kbps === null) {
						return {
							...profile,
							encoding: null
						};
					}
				}
				return {
					...profile,
					encoding: cleanEncoding(profile.encoding)
				};
			})
		};
	}

	function presentFleetCamera(
		camera: CameraListItem,
		health: CameraHealth | null,
		settings: CameraSettings | undefined
	): CameraFleetPresentation {
		const base = presentCameraFleetRow(sanitizeCameraProfiles(camera, health), health);
		const sleeping = isBatterySleeping(health);
		const eventOnly =
			health !== null &&
			isEventOnlyMode(settings) &&
			health.privacy?.active !== true &&
			!health.dimensions?.recording_requested;
		return {
			...base,
			statusDetail: sleeping
				? base.statusDetail.replace(/^STOPPED\b/, 'SLEEPING')
				: base.statusDetail,
			recording: eventOnly ? 'Event-only' : base.recording,
			recordingState: eventOnly ? 'healthy' : base.recordingState
		};
	}

	let rows = $derived(
		cameras.map((camera) => {
			const health = healthById.get(camera.id) ?? null;
			const settings = settingsById.get(camera.id) ?? settingsByIp.get(camera.ip);
			return {
				camera,
				settings,
				batterySleeping: isBatterySleeping(health),
				presentation: presentFleetCamera(camera, health, settings)
			};
		})
	);
	let unhealthyCount = $derived(
		rows.filter((row) => !row.batterySleeping && row.presentation.state !== 'healthy').length
	);
	let normalizedSearch = $derived(searchTerm.trim().toLocaleLowerCase());
	let filteredRows = $derived(
		rows.filter((row) => {
			const camera = row.camera;
			const talkback = presentCameraTalkback(camera.capabilities);
			const matchesSearch = [
				camera.name,
				camera.id,
				camera.ip,
				camera.manufacturer,
				camera.model,
				talkback.label,
				talkback.badgeLabel,
				talkback.reason
			]
				.filter((value): value is string => value !== null)
				.some((value) => value.toLocaleLowerCase().includes(normalizedSearch));
			return (
				matchesSearch &&
				(!unhealthyOnly || (!row.batterySleeping && row.presentation.state !== 'healthy'))
			);
		})
	);
	let rowWindow = $derived(
		fixedRowWindow(filteredRows.length, scrollTop, viewportHeight, virtualOptions)
	);
	let visibleRows = $derived(filteredRows.slice(rowWindow.startIndex, rowWindow.endIndex));
	let allFilteredSelected = $derived(
		filteredRows.length > 0 && filteredRows.every((row) => selectedIds.has(row.camera.id))
	);
	let configurationSupported = $derived(capabilities.supports('keeppeek.configuration.v1'));

	$effect(() => {
		void livePeer.configure([]).catch((cause) => {
			console.error('Unable to clear shared live view for camera fleet', cause);
		});
	});

	$effect(() => {
		const viewport = viewportElement;
		if (viewport === null) return;
		const measure = () => {
			viewportHeight = viewport.clientHeight;
		};
		measure();
		const observer = new ResizeObserver(measure);
		observer.observe(viewport);
		return () => observer.disconnect();
	});

	onMount(() => {
		const controller = new AbortController();
		const closeAccessState =
			typeof controlClient.onAccessState === 'function'
				? controlClient.onAccessState((state) => {
						administrator = state.session?.role === 'administrator';
						if (!administrator) {
							removeSequence += 1;
							removeTarget = null;
							removingCamera = false;
							removeCameraError = null;
						}
					})
				: () => {};
		void loadFleet(controller.signal);
		const healthTimer = window.setInterval(() => {
			void refreshFleetHealth(controller.signal);
		}, HEALTH_REFRESH_INTERVAL_MS);
		return () => {
			window.clearInterval(healthTimer);
			closeAccessState();
			controller.abort();
			fleetReloadController?.abort();
		};
	});

	async function refreshFleetHealth(signal: AbortSignal): Promise<void> {
		if (signal.aborted || healthRefreshInFlight) return;
		healthRefreshInFlight = true;
		try {
			const nextHealth = await controlClient.getHealth();
			if (signal.aborted) return;
			serverHealth = nextHealth;
		} catch {
			// Retain the last authoritative health snapshot until the next poll succeeds.
		} finally {
			healthRefreshInFlight = false;
		}
	}

	async function loadLastEvents(
		targetCameras: readonly CameraListItem[],
		signal: AbortSignal
	): Promise<void> {
		if (targetCameras.length === 0 || typeof controlClient.searchEventMetadata !== 'function') {
			return;
		}
		try {
			const endMs = Date.now();
			const startMs = endMs - 30 * 86_400_000;
			const newest = new Map<string, { label: string; timestampMs: number }>();
			const maxConcurrent = 4;
			let nextIndex = 0;
			const worker = async () => {
				while (nextIndex < targetCameras.length && !signal.aborted) {
					const camera = targetCameras[nextIndex++];
					if (!camera) continue;
					try {
						const page = await controlClient.searchEventMetadata({
							sourceIds: [camera.id],
							streamId: 'main',
							startMs,
							endMs,
							pageSize: 1,
							signal
						});
						const hit = page.hits[0];
						if (hit) {
							newest.set(camera.id, {
								label: hit.eventType.replaceAll('_', ' '),
								timestampMs: hit.startMs
							});
						}
					} catch {
						// Ignore individual camera event lookup failures so other cameras still report.
					}
				}
			};
			await Promise.all(
				Array.from({ length: Math.min(maxConcurrent, targetCameras.length) }, () => worker())
			);
			if (signal.aborted) return;
			lastEventsById = newest;
		} catch {
			// Preserve the fallback indicator when event history is unavailable.
		}
	}

	async function loadFleet(signal: AbortSignal): Promise<void> {
		try {
			const camerasPromise = controlClient.getCameras().then((nextCameras) => {
				if (signal.aborted) return nextCameras;
				cameras = nextCameras;
				void loadLastEvents(nextCameras, signal);
				return nextCameras;
			});
			const settingsPromise =
				typeof controlClient.getCameraSettings === 'function'
					? controlClient.getCameraSettings()
					: Promise.resolve([] as CameraSettings[]);
			const [camerasResult, healthResult, settingsResult] = await Promise.allSettled([
				camerasPromise,
				controlClient.getHealth(),
				settingsPromise
			]);
			if (signal.aborted) return;
			if (camerasResult.status === 'rejected') throw camerasResult.reason;
			serverHealth = healthResult.status === 'fulfilled' ? healthResult.value : null;
			if (settingsResult.status === 'fulfilled') {
				settingsById = new Map(settingsResult.value.map((setting) => [setting.id, setting]));
				settingsByIp = new Map(settingsResult.value.map((setting) => [setting.ip, setting]));
			}
			error = null;
		} catch (cause) {
			if (signal.aborted) return;
			error = cause instanceof Error ? cause.message : 'Failed to load cameras';
		} finally {
			if (!signal.aborted) loading = false;
		}
	}

	function resetScroll(): void {
		focusedCameraId = null;
		scrollTop = 0;
		viewportElement?.scrollTo({ top: 0 });
	}

	function handleSearch(event: Event): void {
		searchTerm = (event.currentTarget as HTMLInputElement).value;
		resetScroll();
	}

	function toggleUnhealthy(): void {
		unhealthyOnly = !unhealthyOnly;
		resetScroll();
	}

	function handleScroll(event: Event): void {
		scrollTop = (event.currentTarget as HTMLElement).scrollTop;
	}

	function toggleCamera(cameraId: string, selected: boolean): void {
		const next = new Set(selectedIds);
		if (selected) next.add(cameraId);
		else next.delete(cameraId);
		selectedIds = next;
	}

	function toggleAllFiltered(): void {
		const next = new Set(selectedIds);
		for (const row of filteredRows) {
			if (allFilteredSelected) next.delete(row.camera.id);
			else next.add(row.camera.id);
		}
		selectedIds = next;
	}

	function clearSelection(): void {
		selectedIds = new Set();
	}

	function openRemoveCamera(camera: CameraListItem, settings: CameraSettings | undefined): void {
		if (!administrator || removingCamera) return;
		removeCameraError = null;
		removeTarget = {
			id: camera.id,
			ip: settings?.ip ?? camera.ip,
			name: camera.name ?? settings?.display_name ?? camera.id,
			revision: settings?.configuration_revision
		};
	}

	function cancelRemoveCamera(): void {
		if (removingCamera) return;
		removeTarget = null;
		removeCameraError = null;
	}

	function pruneRemovedCamera(target: RemoveTarget): void {
		cameras = cameras.filter((entry) => entry.id !== target.id && entry.ip !== target.ip);
		if (selectedIds.has(target.id)) {
			const next = new Set(selectedIds);
			next.delete(target.id);
			selectedIds = next;
		}
		if (focusedCameraId === target.id) focusedCameraId = null;
		const nextSettingsById = new Map(settingsById);
		nextSettingsById.delete(target.id);
		settingsById = nextSettingsById;
		const nextSettingsByIp = new Map(settingsByIp);
		nextSettingsByIp.delete(target.ip);
		settingsByIp = nextSettingsByIp;
		if (lastEventsById.has(target.id)) {
			const nextLastEvents = new Map(lastEventsById);
			nextLastEvents.delete(target.id);
			lastEventsById = nextLastEvents;
		}
	}

	async function confirmRemoveCamera(): Promise<void> {
		const target = removeTarget;
		if (!administrator || !target || removingCamera) return;
		const sequence = ++removeSequence;
		removingCamera = true;
		removeCameraError = null;
		try {
			await controlClient.removeCamera(target.ip, target.revision);
			if (sequence !== removeSequence || removeTarget?.id !== target.id || !administrator) return;
			pruneRemovedCamera(target);
			removeTarget = null;
			fleetReloadController?.abort();
			fleetReloadController = new AbortController();
			void loadFleet(fleetReloadController.signal);
		} catch (cause) {
			if (sequence !== removeSequence || removeTarget?.id !== target.id) return;
			if (!administrator) {
				removeTarget = null;
				removeCameraError = null;
				return;
			}
			const outcome = await recoverRemoveCameraError(
				cause,
				typeof controlClient.getCameraSettings === 'function'
					? () => controlClient.getCameraSettings()
					: undefined,
				target.revision
			);
			if (sequence !== removeSequence || removeTarget?.id !== target.id) return;
			if (!administrator) {
				removeTarget = null;
				removeCameraError = null;
				return;
			}
			if (outcome.refreshedSettings !== null) {
				settingsById = new Map(outcome.refreshedSettings.map((setting) => [setting.id, setting]));
				settingsByIp = new Map(outcome.refreshedSettings.map((setting) => [setting.ip, setting]));
				const refreshed = outcome.refreshedSettings.find(
					(candidate) => candidate.id === target.id || candidate.ip === target.ip
				);
				removeTarget = {
					...target,
					revision: refreshed?.configuration_revision ?? outcome.conflictRevision
				};
			} else if (outcome.conflictRevision) {
				removeTarget = { ...target, revision: outcome.conflictRevision };
			}
			removeCameraError = outcome.message;
		} finally {
			if (sequence === removeSequence) removingCamera = false;
		}
	}

	async function waitForAbortableDelay(ms: number, signal: AbortSignal): Promise<boolean> {
		if (signal.aborted) return false;
		return new Promise((resolveDelay) => {
			const timer = setTimeout(() => {
				signal.removeEventListener('abort', onAbort);
				resolveDelay(true);
			}, ms);
			const onAbort = () => {
				clearTimeout(timer);
				resolveDelay(false);
			};
			signal.addEventListener('abort', onAbort, { once: true });
		});
	}

	async function addFreeDemoCameras(): Promise<void> {
		if (addingDemoCameras) return;
		addingDemoCameras = true;
		demoStatusMessage = null;
		demoErrorMessage = null;
		demoProgressLabel = `Adding 0 / ${PUBLIC_DEMO_CAMERAS.length}…`;
		try {
			const existingIps = new Set([...cameras.map((camera) => camera.ip), ...settingsByIp.keys()]);
			const result = await addPublicDemoCameras(
				existingIps,
				(ip, update) => controlClient.updateCamera(ip, update),
				(progress) => {
					demoProgressLabel =
						progress.completed < progress.total
							? `Adding ${progress.completed + 1} / ${progress.total}…`
							: 'Refreshing fleet…';
				}
			);
			demoStatusMessage = formatPublicDemoSummary(result);
			if (result.failed.length > 0) {
				demoErrorMessage = result.failed
					.map((entry) => `${entry.name}: ${entry.error}`)
					.join(' · ');
			}
			fleetReloadController?.abort();
			const controller = new AbortController();
			fleetReloadController = controller;
			if (result.added.length > 0) {
				// Reconnect the control session so cached initialCapabilities refreshes with newly added cameras.
				if (typeof controlClient.close === 'function') {
					await controlClient.close().catch(() => undefined);
				}
				const expectedIps = new Set(
					PUBLIC_DEMO_CAMERAS.filter((camera) => result.added.includes(camera.name)).map(
						(camera) => camera.ip
					)
				);
				for (let attempt = 0; attempt < 8 && !controller.signal.aborted; attempt += 1) {
					if (attempt > 0) {
						const shouldContinue = await waitForAbortableDelay(750, controller.signal);
						if (!shouldContinue) break;
						if (typeof controlClient.close === 'function') {
							await controlClient.close().catch(() => undefined);
						}
					}
					await loadFleet(controller.signal);
					const presentIps = new Set(cameras.map((camera) => camera.ip));
					if ([...expectedIps].every((ip) => presentIps.has(ip))) break;
				}
			} else {
				await loadFleet(controller.signal);
			}
		} catch (cause) {
			demoErrorMessage =
				cause instanceof Error ? cause.message : 'Unable to add free demo cameras.';
		} finally {
			addingDemoCameras = false;
			demoProgressLabel = null;
		}
	}

	async function moveFleetFocus(event: KeyboardEvent, cameraId: string): Promise<void> {
		if (event.key === ' ') {
			event.preventDefault();
			toggleCamera(cameraId, !selectedIds.has(cameraId));
			return;
		}
		if (event.key !== 'ArrowUp' && event.key !== 'ArrowDown') return;
		event.preventDefault();
		const currentIndex = filteredRows.findIndex((row) => row.camera.id === cameraId);
		const nextIndex = Math.max(
			0,
			Math.min(filteredRows.length - 1, currentIndex + (event.key === 'ArrowDown' ? 1 : -1))
		);
		const next = filteredRows[nextIndex];
		if (!next) return;
		focusedCameraId = next.camera.id;
		const nextTop = nextIndex * rowHeight;
		if (nextTop < scrollTop || nextTop + rowHeight > scrollTop + viewportHeight) {
			scrollTop = Math.max(0, nextTop - Math.floor(viewportHeight / 2));
			viewportElement?.scrollTo({ top: scrollTop });
		}
		await tick();
		const nextFocusTarget = [
			...document.querySelectorAll<HTMLElement>(
				`[data-fleet-focus="${CSS.escape(next.camera.id)}"]`
			)
		].find((element) => element.getClientRects().length > 0);
		nextFocusTarget?.focus();
	}
</script>

<svelte:head>
	<title>Cameras - KeepPeek</title>
</svelte:head>

<div class="flex h-full min-h-0 flex-col gap-3 overflow-y-auto px-4 py-3 md:overflow-hidden md:p-4">
	<header class="flex min-h-10 shrink-0 flex-wrap items-center gap-3">
		<div class="flex items-baseline gap-3">
			<h1 class="text-xl font-semibold">Cameras</h1>
			<span class="font-mono text-2xs tracking-caps text-text-muted">
				{filteredRows.length} OF {cameras.length} SOURCES
			</span>
		</div>
		<div class="min-w-2 flex-1"></div>
		<label class="relative min-w-48 flex-1 md:max-w-[17.5rem]">
			<SearchIcon
				class="pointer-events-none absolute top-1/2 left-2.5 size-3.5 -translate-y-1/2 text-text-faint"
			/>
			<span class="sr-only">Search cameras</span>
			<input
				type="search"
				class="h-11 w-full rounded-sm border border-hairline bg-raised pr-3 pl-8 text-xs outline-none placeholder:text-text-faint focus:border-ring focus:ring-1 focus:ring-ring md:h-8"
				placeholder="Name, address, model…"
				value={searchTerm}
				oninput={handleSearch}
			/>
		</label>
		<button
			type="button"
			class="inline-flex h-11 items-center gap-2 rounded-sm border px-2.5 text-xs md:h-8 {unhealthyOnly
				? 'border-live bg-live/10 text-foreground'
				: 'border-hairline-strong bg-raised text-text-muted'} focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
			aria-pressed={unhealthyOnly}
			onclick={toggleUnhealthy}
		>
			<span class="size-1.5 rounded-full bg-live"></span>
			Not healthy
			<span class="font-mono text-2xs text-text-faint">{unhealthyCount}</span>
		</button>
		{#if configurationSupported}
			<Button
				variant="outline"
				size="sm"
				class="h-11 md:h-8"
				onclick={() => (configurationOpen = true)}
			>
				<SlidersHorizontalIcon />
				Configuration
			</Button>
		{:else}
			<CapabilityGate action="Configuration" capability="keeppeek.configuration.v1" />
		{/if}
		{#if administrator}
			<Button
				variant="outline"
				size="sm"
				class="h-11 md:h-8"
				disabled={addingDemoCameras}
				onclick={() => void addFreeDemoCameras()}
			>
				{#if addingDemoCameras}
					<LoaderCircleIcon class="animate-spin" />
					{demoProgressLabel ?? 'Adding demo cameras…'}
				{:else}
					<GlobeIcon />
					Add free demo cameras
				{/if}
			</Button>
		{/if}
		<a
			href={resolve('/cameras/new')}
			class="inline-flex h-11 items-center rounded-sm bg-primary px-3 text-xs font-semibold text-on-primary focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-8"
		>
			Add camera
		</a>
	</header>

	{#if demoStatusMessage || demoErrorMessage}
		<div
			class="flex flex-wrap items-center justify-between gap-2 rounded-sm border px-3 py-2 text-xs {demoErrorMessage
				? 'border-activity/40 bg-activity/10 text-foreground'
				: 'border-healthy/40 bg-healthy/10 text-foreground'}"
			role="status"
		>
			<div class="space-y-0.5">
				{#if demoStatusMessage}
					<p class="font-medium">{demoStatusMessage}</p>
				{/if}
				{#if demoErrorMessage}
					<p class="text-text-muted">{demoErrorMessage}</p>
				{/if}
			</div>
			<button
				type="button"
				class="text-xs text-text-muted underline hover:text-foreground"
				onclick={() => {
					demoStatusMessage = null;
					demoErrorMessage = null;
				}}
			>
				Dismiss
			</button>
		</div>
	{/if}

	{#if loading}
		<CameraFleetSkeleton cameraCount={cameras.length} />
	{:else if error}
		<div
			class="border-y border-destructive/40 bg-destructive/10 px-4 py-3 text-sm text-destructive"
			role="alert"
		>
			{error}
		</div>
	{:else if cameras.length === 0}
		<div class="grid min-h-64 place-items-center border-y border-hairline text-center">
			<div>
				<p class="text-sm font-medium">No cameras configured.</p>
				<p class="mt-1 text-xs text-text-muted">Add a camera to begin building the fleet.</p>
				{#if administrator}
					<div class="mt-4 flex justify-center">
						<Button
							variant="outline"
							size="sm"
							disabled={addingDemoCameras}
							onclick={() => void addFreeDemoCameras()}
						>
							{#if addingDemoCameras}
								<LoaderCircleIcon class="animate-spin" />
								{demoProgressLabel ?? 'Adding demo cameras…'}
							{:else}
								<GlobeIcon />
								Add {PUBLIC_DEMO_CAMERAS.length} free demo cameras
							{/if}
						</Button>
					</div>
				{/if}
			</div>
		</div>
	{:else}
		<div
			data-fleet-table-scroll
			class="min-w-0 overflow-x-hidden overflow-y-hidden border-y border-hairline md:min-h-0 md:flex-1 md:overflow-x-auto"
		>
			<div class="md:flex md:h-full md:min-h-0 md:min-w-[1314px] md:flex-col">
				<div
					class="grid h-[44px] shrink-0 grid-cols-[44px_12px_minmax(0,1fr)_44px] items-center border-b border-hairline-strong font-mono text-2xs tracking-caps text-text-faint md:hidden"
				>
					<label class="relative grid size-11 cursor-pointer place-items-center">
						<input
							type="checkbox"
							class="peer absolute inset-0 size-11 cursor-pointer opacity-0"
							aria-label="Select all filtered cameras"
							checked={allFilteredSelected}
							onchange={toggleAllFiltered}
						/>
						<span
							class="pointer-events-none grid size-[13px] place-items-center rounded-xs border border-hairline-strong bg-raised peer-focus-visible:ring-2 peer-focus-visible:ring-ring"
						>
							{#if allFilteredSelected}<CheckIcon
									class="size-3 text-primary"
									strokeWidth={3}
								/>{/if}
						</span>
					</label>
					<span></span>
					<span class="pl-2">CAMERA AND HEALTH</span>
					<span></span>
				</div>
				<div
					class="hidden h-[34px] shrink-0 grid-cols-[32px_20px_216px_120px_184px_196px_112px_94px_80px_158px_88px] items-center border-b border-hairline-strong font-mono text-2xs tracking-caps text-text-faint md:grid"
				>
					<div>
						<input
							type="checkbox"
							class="size-[13px] accent-primary"
							aria-label="Select all filtered cameras"
							checked={allFilteredSelected}
							onchange={toggleAllFiltered}
						/>
					</div>
					<span></span>
					<span>CAMERA</span>
					<span>TRANSPORT</span>
					<span>TALKBACK</span>
					<span>STREAMS</span>
					<span>RECORDING</span>
					<span>THROUGHPUT</span>
					<span>GB / DAY</span>
					<span>LAST EVENT</span>
					<span></span>
				</div>

				{#if filteredRows.length === 0}
					<div class="grid h-56 place-items-center text-sm text-text-muted">
						No cameras match the current filters.
					</div>
				{:else}
					<div
						bind:this={viewportElement}
						data-fleet-viewport
						data-fleet-total={filteredRows.length}
						class="h-[560px] max-h-[calc(100svh-12rem)] min-h-56 overflow-y-auto md:h-auto md:max-h-none md:min-h-0 md:flex-1"
						onscroll={handleScroll}
					>
						<div class="relative" style:height={`${rowWindow.totalHeight}px`}>
							<div
								class="absolute inset-x-0 top-0"
								style:transform={`translateY(${rowWindow.offsetTop}px)`}
							>
								{#each visibleRows as row (row.camera.id)}
									<CameraFleetRow
										camera={row.camera}
										presentation={row.presentation}
										batterySleeping={row.batterySleeping}
										lastEvent={lastEventsById.get(row.camera.id) ?? null}
										selected={selectedIds.has(row.camera.id)}
										tabindex={focusedCameraId === row.camera.id ||
										(focusedCameraId === null && filteredRows[0]?.camera.id === row.camera.id)
											? 0
											: -1}
										onselect={(selected) => toggleCamera(row.camera.id, selected)}
										onfocus={() => (focusedCameraId = row.camera.id)}
										onkeydown={(event) => void moveFleetFocus(event, row.camera.id)}
										onremove={administrator && (row.settings?.ip || row.camera.ip)
											? () => openRemoveCamera(row.camera, row.settings)
											: undefined}
									/>
								{/each}
							</div>
						</div>
					</div>
				{/if}
			</div>
		</div>

		<div class="flex min-h-11 shrink-0 flex-wrap items-center gap-3">
			{#if selectedIds.size > 0}
				<div
					class="flex items-center gap-3 rounded-md border border-hairline-strong bg-raised px-3 py-1.5"
				>
					<span class="text-xs font-medium">{selectedIds.size} selected</span>
					<button
						type="button"
						class="text-xs text-text-muted hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none max-md:min-h-11 max-md:px-2"
						onclick={clearSelection}
					>
						Clear
					</button>
				</div>
			{/if}
			{#if selectedIds.size > 0}
				{#if configurationSupported}
					<Button
						variant="outline"
						size="sm"
						class="max-md:min-h-11"
						onclick={() => (configurationOpen = true)}
					>
						<SlidersHorizontalIcon />
						Manage selected
					</Button>
				{:else}
					<CapabilityGate action="Manage selected" capability="keeppeek.configuration.v1" />
				{/if}
			{/if}
			<div class="min-w-2 flex-1"></div>
			<span class="font-mono text-2xs tracking-caps text-text-faint">
				VIRTUALISED · 56PX ROWS · RENDERS {visibleRows.length} OF {filteredRows.length}
			</span>
		</div>
	{/if}
</div>

{#if configurationOpen}
	<FleetConfigurationManager
		selectedCameraIds={[...selectedIds]}
		filteredCameraIds={filteredRows.map((row) => row.camera.id)}
		onclose={() => (configurationOpen = false)}
	/>
{/if}

{#if administrator && removeTarget}
	<RemoveCameraDialog
		cameraName={removeTarget.name}
		cameraIp={removeTarget.ip}
		removing={removingCamera}
		error={removeCameraError}
		oncancel={cancelRemoveCamera}
		onconfirm={() => void confirmRemoveCamera()}
	/>
{/if}
