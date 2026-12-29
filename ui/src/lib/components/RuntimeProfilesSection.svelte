<script lang="ts">
	import { onMount } from 'svelte';
	import { useControlClient } from '$lib/control-context';
	import type { ProfileSubscription } from '$lib/runtime-profile-shared-watch';
	import type { CameraSettings } from '$lib/types';
	import {
		maxRuntimeProfiles,
		profileRecordingModes,
		profileOverrideIsEmpty,
		type ActiveRuntimeProfile,
		type CameraProfileOverride,
		type RuntimeProfileCameras,
		type RuntimeProfileRegistry,
		type RuntimeProfileStatus
	} from '$lib/runtime-profiles';

	type Props = {
		cameras: readonly CameraSettings[];
		administrator: boolean;
	};

	let { cameras, administrator }: Props = $props();
	const controlClient = useControlClient();
	let registry = $state.raw<RuntimeProfileRegistry | null>(null);
	let draft = $state.raw<RuntimeProfileRegistry | null>(null);
	let activeProfileId = $state<string | null>(null);
	let activeRevision = $state('0');
	let headerAvailable = $state(false);
	let headerInterrupted = false;
	let headerError = $state<string | null>(null);
	let runtimeStatus = $state.raw<RuntimeProfileStatus | null>(null);
	let activeDefinitionRevision = $state<string | null>();
	let activeUpdates = 0;
	let observationError = $state<string | null>(null);
	let retryObservation = () => {};
	let cameraBindings = $state.raw<RuntimeProfileCameras | null>(null);
	let bindingsForCameras = $state.raw<readonly CameraSettings[] | null>(null);
	let selectedProfileId = $state('');
	let newProfileName = $state('');
	let loading = $state(true);
	let saving = $state(false);
	let activating = $state(false);
	let error = $state<string | null>(null);
	let registryWatchError = $state<string | null>(null);
	let announcement = $state<string | null>(null);
	let dirty = $state(false);
	let deferredRegistry: RuntimeProfileRegistry | null = null;

	const orderedCameras = $derived(
		[...cameras].sort((left, right) => left.id.localeCompare(right.id))
	);
	const selectedProfile = $derived(draft?.profiles[selectedProfileId] ?? null);
	const camerasBySource = $derived(new Map(orderedCameras.map((camera) => [camera.id, camera])));
	const targetsBySource = $derived(
		new Map(Object.entries(cameraBindings ?? {}).map(([target, source]) => [source, target]))
	);
	const cameraBindingsAvailable = $derived(cameraBindings !== null);
	const currentStatus = $derived(
		headerAvailable &&
			runtimeStatus?.revision === activeRevision &&
			runtimeStatus.active_profile_id === activeProfileId &&
			runtimeStatus.definitionRevision === activeDefinitionRevision
			? runtimeStatus
			: null
	);
	const activePolicyNeedsReapply = $derived(
		currentStatus &&
			Object.values(currentStatus.cameras).some((camera) => camera.state !== 'applied')
	);
	const configuredCameraIds = $derived(new Set(Object.keys(cameraBindings ?? {})));
	const missingProfileTargets = $derived.by(() =>
		selectedProfile
			? Object.keys(selectedProfile.cameras)
					.filter((cameraId) => !configuredCameraIds.has(cameraId))
					.sort()
			: []
	);

	function acceptRegistry(next: RuntimeProfileRegistry): RuntimeProfileRegistry {
		if (registry && BigInt(next.revision) < BigInt(registry.revision)) return registry;
		registry = next;
		draft = structuredClone(next);
		return next;
	}

	function acceptActive(active: ActiveRuntimeProfile): void {
		if (headerAvailable && BigInt(active.revision) < BigInt(activeRevision)) return;
		headerAvailable = true;
		activeProfileId = active.profileId;
		activeRevision = active.revision;
		activeDefinitionRevision = active.definitionRevision;
	}

	function acceptRuntimeStatus(next: RuntimeProfileStatus | null): void {
		if (next && runtimeStatus && BigInt(next.revision) < BigInt(runtimeStatus.revision)) return;
		runtimeStatus = next;
	}

	async function releaseWatch(watch?: ProfileSubscription): Promise<void> {
		try {
			await watch?.close();
		} catch {
			// The handle detaches locally before the recorder acknowledges its removal.
		}
	}

	function observeHeader(): () => void {
		headerError = null;
		let stopped = false;
		let watch: ProfileSubscription | undefined;
		const unavailable = (cause?: unknown) => {
			if (stopped) return;
			activeUpdates++;
			headerInterrupted = true;
			headerAvailable = false;
			runtimeStatus = null;
			headerError =
				cause === undefined
					? null
					: cause instanceof Error
						? cause.message
						: 'Active profile header is unavailable.';
		};
		void controlClient.runtimeProfiles
			.watchActive((next) => {
				if (stopped) return;
				if (!next) return unavailable();
				activeUpdates++;
				headerInterrupted = false;
				headerError = null;
				acceptActive(next);
			}, unavailable)
			.then((opened) => {
				if (stopped) void releaseWatch(opened);
				else watch = opened;
			})
			.catch(unavailable);
		return () => {
			stopped = true;
			void releaseWatch(watch);
		};
	}

	function observeStatus(): () => void {
		let stopped = false;
		let received = false;
		let refused = false;
		let watch: ProfileSubscription | undefined;
		runtimeStatus = null;
		observationError = null;
		function unavailable(cause: unknown) {
			runtimeStatus = null;
			observationError = cause instanceof Error ? cause.message : 'Observations are unavailable.';
		}
		void controlClient.runtimeProfiles
			.watchStatus(
				(status) => {
					if (stopped || refused) return;
					received = true;
					observationError = null;
					acceptRuntimeStatus(status);
				},
				(cause: unknown) => {
					if (stopped || refused) return;
					received = true;
					unavailable(cause);
				}
			)
			.then((opened) => {
				if (stopped) void releaseWatch(opened);
				else watch = opened;
			})
			.catch((cause: unknown) => {
				if (stopped) return;
				refused = true;
				unavailable(cause);
			});
		void controlClient.runtimeProfiles
			.getStatus()
			.then((status) => {
				if (!stopped && !received && !refused) acceptRuntimeStatus(status);
			})
			.catch((cause: unknown) => {
				if (!stopped && !received && !refused) unavailable(cause);
			});
		return () => {
			stopped = true;
			void releaseWatch(watch);
		};
	}

	onMount(() => {
		let registryWatch: ProfileSubscription | undefined;
		let stopHeader = observeHeader();
		let stopObserving = observeStatus();
		let disposed = false;
		retryObservation = () => {
			if (disposed) return;
			stopHeader();
			stopObserving();
			stopHeader = observeHeader();
			stopObserving = observeStatus();
		};
		const registryFailure = (cause: unknown) => {
			if (disposed) return;
			registry = null;
			registryWatchError =
				cause instanceof Error ? cause.message : 'Runtime profile registry is unavailable.';
		};
		void load(false);
		if (administrator) {
			void controlClient.runtimeProfiles
				.watchRegistry((next) => {
					if (disposed) return;
					registryWatchError = null;
					// ponytail: Keep only the newest observation while the draft owns its CAS baseline.
					if (dirty) {
						registry ??= next;
						if (!deferredRegistry || BigInt(next.revision) > BigInt(deferredRegistry.revision))
							deferredRegistry = next;
						return;
					}
					acceptRegistry(next);
				}, registryFailure)
				.then((watch) => {
					if (disposed) void releaseWatch(watch);
					else registryWatch = watch;
				})
				.catch(registryFailure);
		}
		return () => {
			disposed = true;
			void releaseWatch(registryWatch);
			stopHeader();
			stopObserving();
		};
	});

	$effect(() => {
		const currentCameras = cameras;
		if (
			!administrator ||
			loading ||
			bindingsForCameras === null ||
			currentCameras === bindingsForCameras
		)
			return;
		let disposed = false;
		cameraBindings = null;
		void controlClient.runtimeProfiles
			.getCameras()
			.then((bindings) => {
				if (disposed) return;
				cameraBindings = bindings;
				bindingsForCameras = currentCameras;
			})
			.catch((cause: unknown) => {
				if (!disposed) setError(cause);
			});
		return () => {
			disposed = true;
		};
	});

	async function load(refreshObservation = true): Promise<boolean> {
		if (refreshObservation) retryObservation();
		loading = true;
		error = null;
		registryWatchError = null;
		cameraBindings = null;
		const currentCameras = cameras;
		try {
			const observed = activeUpdates;
			const active = await controlClient.runtimeProfiles.getActive();
			if (
				!headerInterrupted &&
				(observed === activeUpdates || BigInt(active.revision) > BigInt(activeRevision))
			)
				acceptActive(active);
			if (administrator) {
				const [next, bindings] = await Promise.all([
					controlClient.runtimeProfiles.getRegistry(),
					controlClient.runtimeProfiles.getCameras()
				]);
				if (error || registryWatchError) return false;
				cameraBindings = bindings;
				bindingsForCameras = currentCameras;
				const accepted = acceptRegistry(next);
				selectedProfileId = accepted.active_profile_id ?? Object.keys(accepted.profiles)[0] ?? '';
			}
			return true;
		} catch (cause) {
			registry = null;
			setError(cause);
			return false;
		} finally {
			loading = false;
		}
	}

	async function discardAndReload(): Promise<void> {
		if (await load()) dirty = false;
	}

	function setError(cause: unknown): void {
		error = cause instanceof Error ? cause.message : 'Runtime profile state is unavailable.';
	}

	function cameraStatusLabel(id: string): string {
		const source = cameraBindings?.[id];
		if (!source) return id;
		const name = camerasBySource.get(source)?.display_name;
		return name && name !== source ? `${name} (${source})` : source;
	}

	function updateProfileName(name: string): void {
		if (!draft || !selectedProfile) return;
		draft = {
			...draft,
			profiles: {
				...draft.profiles,
				[selectedProfile.id]: { ...selectedProfile, name }
			}
		};
		dirty = true;
	}

	function updateOverride(
		cameraId: string | null,
		field: keyof CameraProfileOverride,
		value: string
	): void {
		if (!draft || !selectedProfile || !cameraId || !cameraBindingsAvailable) return;
		const cameras = { ...selectedProfile.cameras };
		const override: CameraProfileOverride = { ...cameras[cameraId] };
		if (value === '') delete override[field];
		else if (
			field === 'availability' ||
			field === 'privacy_enforced' ||
			field === 'notifications_suppressed'
		) {
			override[field] = value === 'true';
		} else if (
			field === 'recording_mode' &&
			profileRecordingModes.includes(value as (typeof profileRecordingModes)[number])
		) {
			override.recording_mode = value as (typeof profileRecordingModes)[number];
		}
		if (profileOverrideIsEmpty(override)) delete cameras[cameraId];
		else cameras[cameraId] = override;
		draft = {
			...draft,
			profiles: {
				...draft.profiles,
				[selectedProfile.id]: { ...selectedProfile, cameras }
			}
		};
		dirty = true;
	}

	function removeMissingTarget(cameraId: string): void {
		if (!draft || !selectedProfile || !missingProfileTargets.includes(cameraId)) return;
		const cameras = { ...selectedProfile.cameras };
		delete cameras[cameraId];
		draft = {
			...draft,
			profiles: {
				...draft.profiles,
				[selectedProfile.id]: { ...selectedProfile, cameras }
			}
		};
		dirty = true;
	}

	function createProfile(): void {
		if (
			!draft ||
			newProfileName.trim().length === 0 ||
			Object.keys(draft.profiles).length >= maxRuntimeProfiles
		)
			return;
		const name = newProfileName.trim();
		const stem =
			name
				.normalize('NFKD')
				.toLowerCase()
				.replace(/[^a-z0-9]+/g, '-')
				.replace(/^-|-$/g, '') || 'profile';
		let id = stem;
		let suffix = 2;
		while (draft.profiles[id]) id = `${stem}-${suffix++}`;
		const profile = { id, name, revision: '0', cameras: {} };
		draft = { ...draft, profiles: { ...draft.profiles, [id]: profile } };
		selectedProfileId = id;
		newProfileName = '';
		dirty = true;
	}

	async function saveProfiles(): Promise<void> {
		if (!draft || !registry || !cameraBindingsAvailable) return;
		saving = true;
		error = null;
		announcement = null;
		try {
			const saved = await controlClient.runtimeProfiles.saveRegistry(draft);
			if (!registry) return;
			acceptRegistry(saved);
			if (deferredRegistry) acceptRegistry(deferredRegistry);
			deferredRegistry = null;
			dirty = false;
			announcement = 'Runtime profile changes saved.';
		} catch (cause) {
			setError(cause);
		} finally {
			saving = false;
		}
	}

	async function activate(profileId: string | null, reapply = false): Promise<void> {
		if (
			!administrator ||
			!registry ||
			!cameraBindingsAvailable ||
			loading ||
			saving ||
			dirty ||
			activating
		)
			return;
		activating = true;
		error = null;
		announcement = null;
		try {
			const observed = activeUpdates;
			const accepted = await controlClient.runtimeProfiles.activateWithHeader(
				profileId,
				activeRevision,
				registry
			);
			if (
				!headerInterrupted &&
				(observed === activeUpdates || BigInt(accepted.revision) > BigInt(activeRevision))
			)
				acceptActive(accepted);
			announcement = reapply
				? 'Active policy reapplied.'
				: profileId === null
					? 'Base policy selected.'
					: `Activated ${registry?.profiles[profileId]?.name ?? profileId}.`;
		} catch (cause) {
			await load();
			if (!error) setError(cause);
		} finally {
			activating = false;
		}
	}

	function deleteSelectedProfile(): void {
		if (!headerAvailable || !draft || !selectedProfile || selectedProfile.id === activeProfileId)
			return;
		const profiles = { ...draft.profiles };
		delete profiles[selectedProfile.id];
		draft = { ...draft, profiles };
		selectedProfileId = Object.keys(profiles)[0] ?? '';
		dirty = true;
	}
</script>

<section
	id="runtime-profiles"
	class="overflow-hidden rounded-md border border-hairline bg-surface"
	aria-labelledby="runtime-profiles-heading"
>
	<header class="border-b border-hairline px-5 py-5">
		<p class="font-mono text-2xs tracking-caps text-primary-soft">CAMERA POLICY</p>
		<h2 id="runtime-profiles-heading" class="mt-1 text-[28px] leading-[34px] font-semibold">
			Runtime profiles
		</h2>
		<p class="mt-1 max-w-3xl text-sm leading-[22px] text-text-muted">
			Choose Base or one named profile. Sparse settings inherit Base; configured privacy and
			disabled recording remain in force.
		</p>
	</header>

	<div class="min-h-[120px] space-y-5 p-5">
		{#if loading}
			<p role="status" aria-busy="true" class="text-sm text-text-muted">
				Loading runtime profiles…
			</p>
		{:else}
			<div class="flex flex-wrap items-center gap-3" aria-label="Active runtime profile">
				<p class="text-sm">
					Active policy: <strong
						>{!headerAvailable
							? 'Pending'
							: activeProfileId
								? (registry?.profiles[activeProfileId]?.name ?? activeProfileId)
								: 'Base'}</strong
					>
					{#if headerAvailable}<span class="text-text-muted">
							· revision {activeRevision}</span
						>{/if}
				</p>
				{#if administrator}
					<button
						type="button"
						class="min-h-11 rounded-sm border border-hairline-strong bg-raised px-3 text-sm focus-visible:outline-2 focus-visible:outline-primary disabled:cursor-not-allowed disabled:text-text-faint"
						disabled={!headerAvailable ||
							activating ||
							activeProfileId === null ||
							dirty ||
							!cameraBindingsAvailable}
						onclick={() => void activate(null)}
					>
						Select Base
					</button>
					{#if activePolicyNeedsReapply}
						<button
							type="button"
							class="min-h-11 rounded-sm border border-hairline-strong bg-raised px-3 text-sm focus-visible:outline-2 focus-visible:outline-primary disabled:opacity-50"
							disabled={activating || saving || dirty || !registry || !cameraBindingsAvailable}
							onclick={() => void activate(activeProfileId, true)}
						>
							Reapply active policy
						</button>
					{/if}
				{/if}
			</div>

			{#if currentStatus}
				<div role="region" class="space-y-2" aria-label="Runtime profile convergence">
					<p class="text-sm font-medium">
						Camera application status for revision {currentStatus.revision}
					</p>
					<ul class="divide-y divide-hairline rounded-sm border border-hairline">
						{#each Object.values(currentStatus.cameras).sort( (left, right) => left.camera_id.localeCompare(right.camera_id) ) as cameraStatus (cameraStatus.camera_id)}
							<li
								class="flex flex-wrap items-center justify-between gap-2 p-3 text-sm md:grid md:grid-cols-[minmax(0,17rem)_auto_minmax(0,1fr)] md:items-center md:gap-4"
							>
								<span class="min-w-0 truncate font-mono"
									>{cameraStatusLabel(cameraStatus.camera_id)}</span
								>
								<span
									class="justify-self-start rounded-sm border border-hairline px-2 py-1 capitalize"
									aria-label="{cameraStatus.state} policy application">{cameraStatus.state}</span
								>
								<span class="text-text-muted"
									>{cameraStatus.policy.available ? 'Available' : 'Unavailable'} ({cameraStatus
										.policy.available_source}) · recording {cameraStatus.policy.recording_mode} ({cameraStatus
										.policy.recording_mode_source}) · privacy {cameraStatus.policy.privacy_enforced
										? 'enforced'
										: 'off'} ({cameraStatus.policy.privacy_source}) · notifications {cameraStatus
										.policy.notifications_enabled
										? 'enabled'
										: 'suppressed'} ({cameraStatus.policy.notifications_source})</span
								>
								{#if cameraStatus.reason}<span class="w-full text-live-text md:col-span-3"
										>{cameraStatus.reason}</span
									>{/if}
							</li>
						{/each}
					</ul>
				</div>
			{:else}
				{#if headerError || observationError}
					<p role="status" class="text-sm text-text-muted"
						>Camera application status unavailable. {headerError ?? observationError}</p
					>
					<button
						type="button"
						class="min-h-11 rounded-sm border border-hairline-strong bg-raised px-3 text-sm"
						onclick={() => retryObservation()}>Retry camera status</button
					>
				{:else}
					<p role="status" class="text-sm text-text-muted">Camera application status pending.</p>
				{/if}
			{/if}

			{#if administrator && (!cameraBindingsAvailable || !registry)}
				<p class="text-sm text-live-text">
					Profile state or camera identities are unavailable. Reload profiles before making changes.
				</p>
				<button
					type="button"
					class="min-h-11 rounded-sm border border-hairline-strong bg-raised px-3 text-sm"
					disabled={loading || activating || saving || dirty}
					onclick={() => void load()}>Reload profiles</button
				>
			{/if}
			{#if administrator && draft}
				<fieldset
					disabled={!cameraBindingsAvailable || !registry || saving || activating}
					class="space-y-5"
					aria-label="Runtime profile definitions"
				>
					<div class="flex flex-col gap-3 sm:flex-row sm:items-end">
						<label class="grid min-w-0 flex-1 gap-1 text-sm" for="runtime-profile-new-name">
							<span>Create a profile</span>
							<input
								id="runtime-profile-new-name"
								class="min-h-11 rounded-sm border border-hairline-strong bg-background px-3"
								bind:value={newProfileName}
								maxlength="80"
								placeholder="Away"
							/>
						</label>
						<button
							type="button"
							class="min-h-11 rounded-sm border border-transparent bg-primary px-4 text-sm font-medium text-primary-foreground disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
							disabled={Object.keys(draft.profiles).length >= maxRuntimeProfiles ||
								newProfileName.trim().length === 0}
							onclick={createProfile}
						>
							Create profile
						</button>
					</div>

					{#if Object.keys(draft.profiles).length > 0}
						<div class="grid gap-5 lg:grid-cols-[minmax(12rem,0.3fr)_minmax(0,1fr)]">
							<div class="space-y-3">
								<label class="grid gap-1 text-sm" for="runtime-profile-selected">
									<span>Edit profile</span>
									<select
										id="runtime-profile-selected"
										class="min-h-11 rounded-sm border border-hairline-strong bg-background px-3"
										bind:value={selectedProfileId}
									>
										{#each Object.values(draft.profiles) as profile (profile.id)}
											<option value={profile.id}>{profile.name}</option>
										{/each}
									</select>
								</label>
								{#if selectedProfile}
									<label class="grid gap-1 text-sm" for="runtime-profile-name">
										<span>Display name</span>
										<input
											id="runtime-profile-name"
											class="min-h-11 rounded-sm border border-hairline-strong bg-background px-3"
											value={selectedProfile.name}
											maxlength="80"
											oninput={(event) => updateProfileName(event.currentTarget.value)}
										/>
									</label>
									<p class="text-xs text-text-muted">Stable profile ID: {selectedProfile.id}</p>
									<div class="flex flex-wrap gap-2">
										<button
											type="button"
											class="min-h-11 rounded-sm border border-transparent bg-primary px-4 text-sm font-medium text-primary-foreground disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
											disabled={activating ||
												!headerAvailable ||
												selectedProfile.id === activeProfileId ||
												dirty ||
												saving}
											onclick={() => void activate(selectedProfile.id)}
										>
											Activate
										</button>
										<button
											type="button"
											class="min-h-11 rounded-sm border border-live/50 px-3 text-sm text-live-text disabled:opacity-50"
											disabled={!headerAvailable ||
												selectedProfile.id === activeProfileId ||
												saving}
											onclick={deleteSelectedProfile}
										>
											Delete
										</button>
									</div>
								{/if}
							</div>

							{#if selectedProfile}
								<div class="space-y-3">
									<h3 class="text-sm font-semibold">Camera overrides</h3>
									{#if missingProfileTargets.length > 0}
										<div
											role="region"
											aria-label="Unavailable profile targets"
											class="border-warning space-y-2 rounded-sm border px-3 py-3"
										>
											<p class="text-sm text-text-muted">
												These targets no longer match a configured camera. Their stored overrides
												are not applied. Remove them from this profile to clear the stale settings.
											</p>
											<ul class="divide-y divide-hairline rounded-sm border border-hairline">
												{#each missingProfileTargets as cameraId (cameraId)}
													<li class="flex min-w-0 flex-wrap items-center justify-between gap-2 p-2">
														<span class="min-w-0 truncate font-mono text-sm">{cameraId}</span>
														<button
															type="button"
															class="min-h-11 rounded-sm border border-live/50 px-3 text-sm text-live-text focus-visible:outline-2 focus-visible:outline-primary"
															aria-label="Remove unavailable target {cameraId}"
															onclick={() => removeMissingTarget(cameraId)}
														>
															Remove
														</button>
													</li>
												{/each}
											</ul>
										</div>
									{/if}
									{#if orderedCameras.length === 0}
										<p class="text-sm text-text-muted">
											Add a camera before assigning profile overrides.
										</p>
									{:else}
										<ul class="divide-y divide-hairline rounded-sm border border-hairline">
											{#each orderedCameras as camera (camera.id)}
												{const targetId = $derived(targetsBySource.get(camera.id) ?? null)}
												{const override = $derived(
													targetId ? (selectedProfile.cameras[targetId] ?? {}) : {}
												)}
												<li
													class="grid gap-3 p-3 md:grid-cols-[minmax(9rem,1fr)_repeat(4,minmax(8rem,1fr))]"
												>
													<div class="min-w-0 self-center">
														<p class="truncate text-sm font-medium">
															{camera.display_name || camera.id}
														</p>
														<p class="truncate font-mono text-2xs text-text-muted">{camera.id}</p>
														{#if !targetId}
															<p class="text-xs text-live-text">
																Camera identity is unavailable or ambiguous.
															</p>
														{/if}
													</div>
													<label
														class="grid gap-1 text-xs"
														for="availability-{selectedProfile.id}-{camera.id}"
													>
														<span>Availability</span>
														<select
															id="availability-{selectedProfile.id}-{camera.id}"
															disabled={!targetId}
															class="min-h-11 rounded-sm border border-hairline bg-background px-2 md:min-h-10"
															value={override.availability === undefined
																? ''
																: String(override.availability)}
															onchange={(event) =>
																updateOverride(targetId, 'availability', event.currentTarget.value)}
														>
															<option value="">Base</option><option value="true">Available</option
															><option value="false">Unavailable</option>
														</select>
													</label>
													<label
														class="grid gap-1 text-xs"
														for="recording-{selectedProfile.id}-{camera.id}"
													>
														<span>Recording</span>
														<select
															id="recording-{selectedProfile.id}-{camera.id}"
															disabled={!targetId}
															class="min-h-11 rounded-sm border border-hairline bg-background px-2 md:min-h-10"
															value={override.recording_mode ?? ''}
															onchange={(event) =>
																updateOverride(
																	targetId,
																	'recording_mode',
																	event.currentTarget.value
																)}
														>
															<option value="">Base</option
															>{#each profileRecordingModes as mode}<option value={mode}
																	>{mode}</option
																>{/each}
														</select>
													</label>
													<label
														class="grid gap-1 text-xs"
														for="privacy-{selectedProfile.id}-{camera.id}"
													>
														<span>Privacy</span>
														<select
															id="privacy-{selectedProfile.id}-{camera.id}"
															disabled={!targetId}
															class="min-h-11 rounded-sm border border-hairline bg-background px-2 md:min-h-10"
															value={override.privacy_enforced === undefined
																? ''
																: String(override.privacy_enforced)}
															onchange={(event) =>
																updateOverride(
																	targetId,
																	'privacy_enforced',
																	event.currentTarget.value
																)}
														>
															<option value="">Base</option><option value="true">Enforce</option
															><option value="false">Allow when Base allows</option>
														</select>
													</label>
													<label
														class="grid gap-1 text-xs"
														for="notifications-{selectedProfile.id}-{camera.id}"
													>
														<span>Notifications</span>
														<select
															id="notifications-{selectedProfile.id}-{camera.id}"
															disabled={!targetId}
															class="min-h-11 rounded-sm border border-hairline bg-background px-2 md:min-h-10"
															value={override.notifications_suppressed === undefined
																? ''
																: String(override.notifications_suppressed)}
															onchange={(event) =>
																updateOverride(
																	targetId,
																	'notifications_suppressed',
																	event.currentTarget.value === ''
																		? ''
																		: String(event.currentTarget.value === 'true')
																)}
														>
															<option value="">Base</option><option value="true">Suppress</option
															><option value="false">Allow when Base allows</option>
														</select>
													</label>
												</li>
											{/each}
										</ul>
									{/if}
								</div>
							{/if}
						</div>
					{/if}

					<div class="flex flex-wrap items-center gap-3 border-t border-hairline pt-4">
						<button
							type="button"
							class="min-h-11 rounded-sm border border-transparent bg-primary px-4 text-sm font-medium text-primary-foreground disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100"
							disabled={!dirty || saving}
							onclick={() => void saveProfiles()}
						>
							{saving ? 'Saving…' : 'Save profile changes'}
						</button>
						{#if dirty}<span class="text-sm text-text-muted">Unsaved changes</span>{/if}
					</div>
				</fieldset>
			{/if}
		{/if}

		{#if error || registryWatchError}
			<p role="alert" class="text-sm text-live-text">{error ?? registryWatchError}</p>
			{#if administrator && dirty}
				<button
					type="button"
					class="min-h-11 rounded-sm border border-hairline-strong bg-raised px-3 text-sm focus-visible:outline-2 focus-visible:outline-primary"
					disabled={loading || saving || activating}
					onclick={() => void discardAndReload()}>Discard changes and reload</button
				>
			{/if}
		{/if}
		{#if announcement}<p role="status" aria-live="polite" class="text-sm text-text-muted">
				{announcement}
			</p>{/if}
	</div>
</section>
