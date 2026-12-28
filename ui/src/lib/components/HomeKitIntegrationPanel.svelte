<script lang="ts">
	import { useCapabilityState } from '$lib/capability-context';
	import { useControlClient } from '$lib/control-context';
	import {
		HOMEKIT_MAX_CAMERA_NAME_CHARS,
		HOMEKIT_MAX_PORT,
		HOMEKIT_MAX_PORT_SPAN,
		HOMEKIT_MIN_PORT,
		homeKitQrDataUri,
		homekitCapability,
		isHomeKitRevisionConflict,
		type HomeKitCameraConfiguration,
		type HomeKitCameraStatus,
		type HomeKitConfigurationUpdate,
		type HomeKitIntegration,
		type HomeKitProfile,
		type HomeKitSetupReveal,
		type HomeKitStreamPreference
	} from '$lib/control-client-homekit';
	import { Button } from '$lib/components/ui/button/index.js';
	import { Input } from '$lib/components/ui/input/index.js';
	import CheckIcon from '@lucide/svelte/icons/check';
	import CircleAlertIcon from '@lucide/svelte/icons/circle-alert';
	import CopyIcon from '@lucide/svelte/icons/copy';
	import EyeOffIcon from '@lucide/svelte/icons/eye-off';
	import LoaderCircleIcon from '@lucide/svelte/icons/loader-circle';
	import LockIcon from '@lucide/svelte/icons/lock';
	import QrCodeIcon from '@lucide/svelte/icons/qr-code';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import SaveIcon from '@lucide/svelte/icons/save';
	import ShieldAlertIcon from '@lucide/svelte/icons/shield-alert';

	type Props = {
		administrator?: boolean;
	};

	type CameraDraft = {
		enabled: boolean;
		name: string;
		port: string;
		streamPreference: HomeKitStreamPreference;
		audioEnabled: boolean;
		motionEnabled: boolean;
	};

	type Draft = {
		enabled: boolean;
		bind: string;
		portStart: string;
		portEnd: string;
		profile: HomeKitProfile;
		cameras: Record<string, CameraDraft>;
	};

	type RevealedSetupState = {
		reveal: HomeKitSetupReveal;
		expiresAtMs: number;
		remainingSeconds: number;
		qrDataUri: string | null;
	};

	const revealAutoHideSeconds = 60;

	let { administrator = false }: Props = $props();

	const controlClient = useControlClient();
	const capabilities = useCapabilityState();
	let homekitAvailable = $derived(capabilities.supports(homekitCapability));

	let runtimeStarted = $state(false);
	let integration = $state.raw<HomeKitIntegration | null>(null);
	let draft = $state<Draft | null>(null);
	let loading = $state(true);
	let loadInFlight = false;
	let saving = $state(false);
	let editing = $state(false);
	let editingRevision = $state<string | null>(null);
	let revisionConflict = $state(false);
	let error = $state<string | null>(null);
	let result = $state<string | null>(null);

	let revealingIdentity = $state<string | null>(null);
	let revealedSetup = $state<RevealedSetupState | null>(null);
	let copiedIdentity = $state<string | null>(null);
	let confirmingResetIdentity = $state<string | null>(null);
	let resettingIdentity = $state<string | null>(null);

	let exportedCount = $derived(
		integration ? integration.status.cameras.filter((camera) => camera.enabled).length : 0
	);
	let pairedCount = $derived(
		integration ? integration.status.cameras.filter((camera) => camera.paired).length : 0
	);
	let hasCameraError = $derived(
		integration ? integration.status.cameras.some((camera) => camera.state === 'error') : false
	);
	let summaryStatusTone = $derived.by(() => {
		if (!integration || !integration.configuration.enabled) return 'faint';
		if (!integration.status.mdns_healthy || hasCameraError) return 'destructive';
		if (exportedCount === 0) return 'activity';
		return 'healthy';
	});
	let summaryStatusLabel = $derived.by(() => {
		if (!integration) return 'DISABLED';
		if (!integration.configuration.enabled) {
			return `DISABLED · ${integration.status.cameras.length} CAMERAS`;
		}
		const mdnsLabel = integration.status.mdns_healthy ? 'MDNS HEALTHY' : 'MDNS DEGRADED';
		return `ENABLED · ${exportedCount} EXPORTED · ${pairedCount} PAIRED · ${mdnsLabel}`;
	});
	let cameraIdentitiesInOrder = $derived.by(() => {
		if (!integration) return [] as string[];
		const ordered = integration.status.cameras.map((camera) => camera.profile_identity);
		const seen = new Set(ordered);
		for (const identity of Object.keys(integration.configuration.cameras)) {
			if (!seen.has(identity)) ordered.push(identity);
		}
		return ordered;
	});

	$effect(() => {
		if (!homekitAvailable || !administrator) {
			loading = false;
			integration = null;
			draft = null;
			editing = false;
			editingRevision = null;
			revisionConflict = false;
			revealedSetup = null;
			confirmingResetIdentity = null;
			runtimeStarted = false;
			return;
		}
		if (!runtimeStarted) {
			runtimeStarted = true;
			loading = true;
			void load(true);
		}
		const interval = window.setInterval(() => {
			if (document.visibilityState === 'visible') void load(false);
		}, 5_000);
		return () => window.clearInterval(interval);
	});

	$effect(() => {
		const active = revealedSetup;
		if (!active) return;
		const tick = window.setInterval(() => {
			const remainingMs = active.expiresAtMs - Date.now();
			if (remainingMs <= 0) {
				revealedSetup = null;
				copiedIdentity = null;
				return;
			}
			const nextSeconds = Math.ceil(remainingMs / 1_000);
			if (revealedSetup && revealedSetup.remainingSeconds !== nextSeconds) {
				revealedSetup = { ...revealedSetup, remainingSeconds: nextSeconds };
			}
		}, 500);
		return () => window.clearInterval(tick);
	});

	function defaultCameraDraft(): CameraDraft {
		return {
			enabled: false,
			name: '',
			port: '',
			streamPreference: 'auto',
			audioEnabled: true,
			motionEnabled: true
		};
	}

	function draftFrom(next: HomeKitIntegration): Draft {
		const config = next.configuration;
		const cameras: Record<string, CameraDraft> = {};
		const identities = new Set<string>([
			...next.status.cameras.map((camera) => camera.profile_identity),
			...Object.keys(config.cameras)
		]);
		for (const identity of identities) {
			const stored = config.cameras[identity];
			cameras[identity] = stored
				? {
						enabled: stored.enabled,
						name: stored.name ?? '',
						port: stored.port === null ? '' : stored.port.toString(),
						streamPreference: stored.stream_preference,
						audioEnabled: stored.audio_enabled,
						motionEnabled: stored.motion_enabled
					}
				: defaultCameraDraft();
		}
		return {
			enabled: config.enabled,
			bind: config.bind,
			portStart: config.port_start.toString(),
			portEnd: config.port_end.toString(),
			profile: config.profile,
			cameras
		};
	}

	async function load(initializeDraft: boolean): Promise<void> {
		if (loadInFlight && !initializeDraft) return;
		loadInFlight = true;
		try {
			const next = await controlClient.homekit.get();
			integration = next;
			if (initializeDraft || draft === null) {
				draft = draftFrom(next);
			}
			if (!editing) {
				error = null;
				revisionConflict = false;
			}
		} catch (cause) {
			if (initializeDraft) {
				error =
					cause instanceof Error ? cause.message : 'Apple HomeKit integration is unavailable.';
			}
		} finally {
			loadInFlight = false;
			if (initializeDraft) loading = false;
		}
	}

	function wholeNumber(value: string, label: string, minimum: number, maximum: number): number {
		const trimmed = value.trim();
		if (!/^\d+$/.test(trimmed)) throw new Error(`${label} must be a whole number.`);
		const parsed = Number(trimmed);
		if (!Number.isSafeInteger(parsed) || parsed < minimum || parsed > maximum) {
			throw new Error(`${label} must be between ${minimum} and ${maximum}.`);
		}
		return parsed;
	}

	function updateFromDraft(): HomeKitConfigurationUpdate {
		if (!draft || !integration || editingRevision === null) {
			throw new Error('HomeKit settings are unavailable.');
		}
		const bind = draft.bind.trim();
		if (!bind || /\s/.test(bind)) {
			throw new Error('Bind IP must be a valid IPv4 or IPv6 address.');
		}
		const portStart = wholeNumber(
			draft.portStart,
			'Port range start',
			HOMEKIT_MIN_PORT,
			HOMEKIT_MAX_PORT
		);
		const portEnd = wholeNumber(
			draft.portEnd,
			'Port range end',
			HOMEKIT_MIN_PORT,
			HOMEKIT_MAX_PORT
		);
		if (portEnd < portStart) {
			throw new Error('Port range end must be greater than or equal to port range start.');
		}
		if (portEnd - portStart + 1 > HOMEKIT_MAX_PORT_SPAN) {
			throw new Error(`Port range cannot exceed ${HOMEKIT_MAX_PORT_SPAN} ports.`);
		}

		const cameras: Record<string, HomeKitCameraConfiguration> = {};
		const explicitPorts = new Set<number>();
		for (const [identity, cameraDraft] of Object.entries(draft.cameras)) {
			const trimmedName = cameraDraft.name.trim();
			if (trimmedName.length > HOMEKIT_MAX_CAMERA_NAME_CHARS) {
				throw new Error(
					`Custom Apple Home name cannot exceed ${HOMEKIT_MAX_CAMERA_NAME_CHARS} characters.`
				);
			}
			let port: number | null = null;
			if (cameraDraft.port.trim() !== '') {
				port = wholeNumber(
					cameraDraft.port,
					`Explicit port for ${cameraLabel(identity)}`,
					HOMEKIT_MIN_PORT,
					HOMEKIT_MAX_PORT
				);
				if (explicitPorts.has(port)) {
					throw new Error(`Explicit port ${port} is assigned to more than one camera.`);
				}
				explicitPorts.add(port);
			}

			const existing = integration.configuration.cameras[identity];
			const isNonDefault =
				cameraDraft.enabled ||
				trimmedName !== '' ||
				port !== null ||
				cameraDraft.streamPreference !== 'auto' ||
				!cameraDraft.audioEnabled ||
				!cameraDraft.motionEnabled;
			if (existing || isNonDefault) {
				cameras[identity] = {
					enabled: cameraDraft.enabled,
					name: trimmedName || null,
					port,
					stream_preference: cameraDraft.streamPreference,
					audio_enabled: cameraDraft.audioEnabled,
					motion_enabled: cameraDraft.motionEnabled
				};
			}
		}

		return {
			enabled: draft.enabled,
			bind,
			port_start: portStart,
			port_end: portEnd,
			profile: draft.profile,
			cameras,
			expected_configuration_revision: editingRevision
		};
	}

	function cameraLabel(profileIdentity: string): string {
		const status = integration?.status.cameras.find(
			(camera) => camera.profile_identity === profileIdentity
		);
		return status?.display_name || status?.camera_name || profileIdentity;
	}

	function cameraStatusFor(profileIdentity: string): HomeKitCameraStatus | undefined {
		return integration?.status.cameras.find(
			(camera) => camera.profile_identity === profileIdentity
		);
	}

	async function save(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (saving || resettingIdentity !== null) return;
		saving = true;
		error = null;
		result = null;
		revisionConflict = false;
		try {
			const updated = await controlClient.homekit.update(updateFromDraft());
			integration = updated;
			draft = draftFrom(updated);
			editing = false;
			editingRevision = null;
			revealedSetup = null;
			confirmingResetIdentity = null;
			const activeExports = updated.status.cameras.filter((camera) => camera.enabled).length;
			result = updated.configuration.enabled
				? `Apple HomeKit settings saved (${activeExports} ${activeExports === 1 ? 'camera' : 'cameras'} exported).`
				: 'Apple HomeKit export disabled. Existing pairings remain stored until reset.';
		} catch (cause) {
			revisionConflict = isHomeKitRevisionConflict(cause);
			error = revisionConflict
				? 'HomeKit settings changed in another session (revision conflict). Reload the latest settings before saving again.'
				: cause instanceof Error
					? cause.message
					: 'HomeKit settings were not saved.';
		} finally {
			saving = false;
		}
	}

	async function reloadAfterConflict(): Promise<void> {
		error = null;
		result = null;
		revisionConflict = false;
		await load(true);
		if (integration) {
			draft = draftFrom(integration);
			editingRevision = integration.configuration_revision;
		}
	}

	function beginEditing(): void {
		if (!integration) return;
		draft = draftFrom(integration);
		editingRevision = integration.configuration_revision;
		revisionConflict = false;
		error = null;
		result = null;
		editing = true;
	}

	function cancelEditing(): void {
		if (integration) draft = draftFrom(integration);
		editingRevision = null;
		revisionConflict = false;
		error = null;
		editing = false;
	}

	async function revealSetupCode(profileIdentity: string): Promise<void> {
		if (!administrator || revealingIdentity !== null) return;
		if (revealedSetup?.reveal.profile_identity === profileIdentity) {
			hideSetupCode();
			return;
		}
		revealingIdentity = profileIdentity;
		error = null;
		copiedIdentity = null;
		try {
			const reveal = await controlClient.homekit.revealSetup(profileIdentity);
			revealedSetup = {
				reveal,
				expiresAtMs: Date.now() + revealAutoHideSeconds * 1_000,
				remainingSeconds: revealAutoHideSeconds,
				qrDataUri: homeKitQrDataUri(reveal.qr_svg)
			};
		} catch (cause) {
			error =
				cause instanceof Error ? cause.message : 'Unable to reveal HomeKit setup code right now.';
		} finally {
			revealingIdentity = null;
		}
	}

	function hideSetupCode(): void {
		revealedSetup = null;
		copiedIdentity = null;
	}

	async function copySetupCode(code: string, profileIdentity: string): Promise<void> {
		try {
			await navigator.clipboard.writeText(code);
			copiedIdentity = profileIdentity;
		} catch {
			error = 'Unable to copy setup code to clipboard. Enter the code manually in Apple Home.';
		}
	}

	async function confirmResetPairings(profileIdentity: string): Promise<void> {
		if (!administrator || resettingIdentity !== null) return;
		resettingIdentity = profileIdentity;
		error = null;
		result = null;
		try {
			const updated = await controlClient.homekit.resetPairings(profileIdentity);
			integration = updated;
			if (!editing) {
				draft = draftFrom(updated);
			}
			confirmingResetIdentity = null;
			if (revealedSetup?.reveal.profile_identity === profileIdentity) {
				revealedSetup = null;
			}
			result = `Pairings reset for ${cameraLabel(profileIdentity)}. Re-pair this camera in Apple Home to resume access.`;
		} catch (cause) {
			error = cause instanceof Error ? cause.message : 'Unable to reset HomeKit pairings.';
		} finally {
			resettingIdentity = null;
		}
	}

	function profileDisplayName(profile: HomeKitProfile): string {
		return profile === 'experimental_2026'
			? 'Experimental 2026 Preview'
			: 'Legacy H.264/Opus RTP (Recommended)';
	}

	function streamPreferenceLabel(preference: HomeKitStreamPreference): string {
		if (preference === 'main') return 'Main';
		if (preference === 'sub') return 'Sub';
		return 'Auto';
	}
</script>

<article
	class="overflow-hidden"
	aria-labelledby="homekit-integration-heading"
	data-homekit-integration
>
	{#if !homekitAvailable}
		<div class="flex min-h-[236px] flex-col lg:flex-row">
			<div
				class="flex flex-col gap-2.5 border-b border-hairline p-5 lg:w-[400px] lg:shrink-0 lg:border-r lg:border-b-0"
			>
				<div class="flex items-center gap-2.5">
					<span class="size-2 shrink-0 rounded-full bg-text-faint"></span>
					<h3 id="homekit-integration-heading" class="text-lg leading-[22px] font-semibold">
						Apple HomeKit
					</h3>
				</div>
				<p class="font-mono text-2xs tracking-caps text-text-faint">RUNTIME UNAVAILABLE</p>
				<p class="text-[13px] leading-[21px] text-text-muted">
					This server does not advertise the Apple HomeKit HAP camera export contract. No accessory
					state is inferred from generated types.
				</p>
				<Button type="button" variant="outline" size="sm" disabled>Configuration unavailable</Button
				>
			</div>
			<div class="flex min-w-0 flex-1 items-center p-5">
				<div
					class="w-full rounded-sm border border-activity/45 bg-activity/5 px-3 py-3"
					title="Requires server capability keeppeek.homekit.v1"
				>
					<div class="flex items-center gap-2 font-mono text-2xs tracking-caps text-activity">
						Unavailable on this server version
					</div>
					<p class="mt-2 text-xs text-text-muted">
						Apple HomeKit camera export is not enabled on this server build.
					</p>
					<details class="mt-2 text-xs text-text-faint">
						<summary class="cursor-pointer hover:text-text-muted">Diagnostics</summary>
						<p class="mt-1 font-mono">{homekitCapability}</p>
					</details>
				</div>
			</div>
		</div>
	{:else if !administrator}
		<div class="flex min-h-[200px] flex-col lg:flex-row">
			<div
				class="flex flex-col gap-2.5 border-b border-hairline p-5 lg:w-[400px] lg:shrink-0 lg:border-r lg:border-b-0"
			>
				<div class="flex items-center gap-2.5">
					<span class="size-2 shrink-0 rounded-full bg-text-faint"></span>
					<h3 id="homekit-integration-heading" class="text-lg leading-[22px] font-semibold">
						Apple HomeKit
					</h3>
				</div>
				<p class="font-mono text-2xs tracking-caps text-text-faint">ADMINISTRATOR REQUIRED</p>
				<p class="text-[13px] leading-[21px] text-text-muted">
					Export selected cameras directly to Apple Home over local LAN HAP without a cloud relay.
				</p>
			</div>
			<div class="flex min-w-0 flex-1 items-center p-5">
				<div class="w-full rounded-sm border border-hairline bg-raised/50 px-3.5 py-3">
					<div class="flex items-center gap-2 font-mono text-2xs tracking-caps text-text-muted">
						<LockIcon class="size-3.5" /> RESTRICTED TO ADMINISTRATORS
					</div>
					<p class="mt-2 text-xs leading-5 text-text-muted">
						Sign in with an Administrator session to configure HomeKit export, reveal pairing setup
						codes, or reset paired Apple Home controllers.
					</p>
				</div>
			</div>
		</div>
	{:else if loading}
		<div class="flex h-40 items-center justify-center text-sm text-text-muted">
			<LoaderCircleIcon class="mr-2 size-4 animate-spin" /> Loading Apple HomeKit settings
		</div>
	{:else if draft && integration}
		<div class="flex min-h-[236px] flex-col lg:flex-row">
			<div
				class="flex flex-col gap-2.5 border-b border-hairline p-5 lg:w-[400px] lg:shrink-0 lg:border-r lg:border-b-0"
			>
				<div class="flex items-center gap-2.5">
					<span
						class={[
							'size-2 shrink-0 rounded-full bg-text-faint',
							{
								'!bg-healthy': summaryStatusTone === 'healthy',
								'!bg-activity': summaryStatusTone === 'activity',
								'!bg-destructive': summaryStatusTone === 'destructive'
							}
						]}
					></span>
					<h3 id="homekit-integration-heading" class="text-lg leading-[22px] font-semibold">
						Apple HomeKit
					</h3>
				</div>
				<p class="font-mono text-2xs tracking-caps text-text-faint uppercase">
					{summaryStatusLabel}
				</p>
				<p class="text-[13px] leading-[21px] text-text-muted">
					Exports explicitly opted-in cameras to Apple Home over local HAP IP and Bonjour mDNS.
					Enabling HomeKit globally never exposes cameras that remain opted out.
				</p>
				<p class="text-xs leading-5 text-text-faint">
					Changing the bind IP, accessory port, or host network identity may require restarting
					KeepPeek or re-pairing affected cameras in Apple Home.
				</p>
				{#if integration.status.mdns_error}
					<p role="alert" class="text-xs leading-5 text-live-text">
						mDNS error: {integration.status.mdns_error}
					</p>
				{/if}
				<div class="flex flex-wrap gap-2 pt-1">
					<Button
						type="button"
						variant="outline"
						size="sm"
						class="max-md:min-h-11"
						onclick={beginEditing}
					>
						Edit HomeKit settings
					</Button>
					<Button
						type="button"
						variant="ghost"
						size="sm"
						class="max-md:min-h-11"
						onclick={() => void load(false)}
						disabled={saving}
					>
						<RefreshCwIcon class="size-3.5" /> Refresh HomeKit
					</Button>
				</div>
			</div>

			<div class="flex min-w-0 flex-1 flex-col gap-4 p-5">
				<div class="grid gap-3 md:grid-cols-3">
					<div class="min-w-0 space-y-1.5">
						<p class="font-mono text-2xs tracking-caps text-text-faint">BIND &amp; PORT POOL</p>
						<div
							class="flex h-[34px] items-center overflow-hidden rounded-sm border border-hairline-strong bg-raised px-2.5 font-mono text-[13px]"
						>
							<span class="truncate">
								{integration.configuration.bind} · {integration.configuration
									.port_start}–{integration.configuration.port_end}
							</span>
						</div>
					</div>
					<div class="min-w-0 space-y-1.5">
						<p class="font-mono text-2xs tracking-caps text-text-faint">TRANSPORT PROFILE</p>
						<div
							class="flex h-[34px] items-center overflow-hidden rounded-sm border border-hairline-strong bg-raised px-2.5 text-xs"
						>
							<span class="truncate">{profileDisplayName(integration.configuration.profile)}</span>
						</div>
					</div>
					<div class="min-w-0 space-y-1.5">
						<p class="font-mono text-2xs tracking-caps text-text-faint">MDNS ADVERTISEMENT</p>
						<div
							class="flex h-[34px] items-center gap-2 rounded-sm border border-hairline-strong bg-raised px-2.5 text-xs"
						>
							<span
								class="size-2 shrink-0 rounded-full {!integration.configuration.enabled
									? 'bg-text-faint'
									: integration.status.mdns_healthy
										? 'bg-healthy'
										: 'bg-destructive'}"
							></span>
							<span>
								{#if !integration.configuration.enabled}
									Standby
								{:else if integration.status.mdns_healthy}
									Healthy (_hap._tcp.local)
								{:else}
									Degraded
								{/if}
							</span>
						</div>
					</div>
				</div>

				<div class="space-y-2">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<p class="font-mono text-2xs tracking-caps text-text-faint">
							CAMERA ACCESSORIES ({integration.status.cameras.length})
						</p>
						<p class="text-xs text-text-faint">
							Setup codes are never loaded automatically and auto-hide after 60 seconds.
						</p>
					</div>

					{#if integration.status.cameras.length === 0}
						<div
							class="rounded-sm border border-hairline bg-raised/40 px-3.5 py-3 text-xs text-text-muted"
						>
							No cameras are configured in KeepPeek yet. Add a camera first, then opt it in here.
						</div>
					{:else}
						<div class="space-y-2.5">
							{#each integration.status.cameras as camera (camera.profile_identity)}
								{const camConfig = $derived(
									integration.configuration.cameras[camera.profile_identity]
								)}
								{const isRevealed = $derived(
									revealedSetup?.reveal.profile_identity === camera.profile_identity
								)}
								{const isConfirmingReset = $derived(
									confirmingResetIdentity === camera.profile_identity
								)}
								<div
									class="rounded-sm border border-hairline bg-raised/35 p-3.5"
									data-homekit-camera={camera.profile_identity}
								>
									<div class="flex flex-col gap-3 sm:flex-row sm:items-start sm:justify-between">
										<div class="min-w-0 space-y-1">
											<div class="flex flex-wrap items-center gap-2">
												<span
													class="size-2 shrink-0 rounded-full {camera.state === 'running'
														? 'bg-healthy'
														: camera.state === 'error'
															? 'bg-destructive'
															: 'bg-text-faint'}"
												></span>
												<h4 class="truncate text-sm font-semibold">{camera.display_name}</h4>
												{#if camera.display_name !== camera.camera_name}
													<span class="text-xs text-text-faint">({camera.camera_name})</span>
												{/if}
												<span
													class="rounded-sm border border-hairline bg-surface px-1.5 py-0.5 font-mono text-2xs text-text-muted uppercase"
												>
													{camera.state}
												</span>
												<span
													class="rounded-sm border px-1.5 py-0.5 font-mono text-2xs {camera.paired
														? 'border-healthy/40 bg-healthy/10 text-healthy'
														: 'border-hairline bg-surface text-text-muted'}"
												>
													{#if camera.paired}
														Paired ({camera.pairing_count}
														{camera.pairing_count === 1 ? 'controller' : 'controllers'})
													{:else}
														Unpaired
													{/if}
												</span>
											</div>

											<div class="flex flex-wrap gap-x-3 gap-y-1 font-mono text-xs text-text-muted">
												<span>
													{camera.port !== null
														? `${camera.bind_address}:${camera.port}`
														: 'No port assigned'}
												</span>
												<span
													>Stream: {streamPreferenceLabel(
														camConfig?.stream_preference ?? 'auto'
													)}</span
												>
												<span>Audio: {(camConfig?.audio_enabled ?? true) ? 'On' : 'Off'}</span>
												<span>Motion: {(camConfig?.motion_enabled ?? true) ? 'On' : 'Off'}</span>
											</div>

											{#if camera.enabled && integration.configuration.enabled}
												<div class="flex flex-wrap gap-x-3 gap-y-1 text-xs text-text-faint">
													<span>
														Sessions: {camera.active_connections} HAP · {camera.active_streams} live view
													</span>
													<span>Profile: {camera.negotiated_profile}</span>
													{#if camera.negotiated_codec || camera.negotiated_resolution}
														<span>
															Video: {camera.negotiated_codec ??
																'—'}{#if camera.negotiated_resolution}
																· {camera.negotiated_resolution}{/if}
														</span>
													{/if}
													{#if camera.active_streams > 0}
														<span
															class="font-medium {camera.transcoding
																? 'text-activity'
																: 'text-healthy'}"
														>
															{camera.transcoding ? 'Transcoding to H.264' : 'H.264 passthrough'}
														</span>
													{/if}
													{#if camera.audio_active}
														<span class="text-healthy">Audio active</span>
													{/if}
												</div>
											{/if}

											{#if camera.last_error}
												<p role="alert" class="text-xs text-live-text">
													Error: {camera.last_error}
												</p>
											{/if}
										</div>

										{#if (camera.enabled && integration.configuration.enabled) || camera.paired}
											<div class="flex flex-wrap items-center gap-2 sm:shrink-0">
												{#if camera.enabled && integration.configuration.enabled}
													<Button
														type="button"
														variant="outline"
														size="sm"
														class="max-md:min-h-11"
														onclick={() => void revealSetupCode(camera.profile_identity)}
														disabled={revealingIdentity !== null || resettingIdentity !== null}
													>
														{#if revealingIdentity === camera.profile_identity}
															<LoaderCircleIcon class="size-3.5 animate-spin" />
														{:else if isRevealed}
															<EyeOffIcon class="size-3.5" />
														{:else}
															<QrCodeIcon class="size-3.5" />
														{/if}
														{isRevealed ? 'Hide Setup Code' : 'Reveal Setup Code & QR'}
													</Button>
												{/if}

												<Button
													type="button"
													variant="ghost"
													size="sm"
													class="text-text-muted hover:text-live-text max-md:min-h-11"
													onclick={() => {
														confirmingResetIdentity = isConfirmingReset
															? null
															: camera.profile_identity;
													}}
													disabled={resettingIdentity !== null}
												>
													<RotateCcwIcon class="size-3.5" /> Reset Pairings
												</Button>
											</div>
										{/if}
									</div>

									{#if isRevealed && revealedSetup}
										<div
											class="mt-3 rounded-sm border border-hairline-strong bg-surface p-3.5"
											data-homekit-setup-reveal={camera.profile_identity}
										>
											<div class="flex flex-col gap-4 sm:flex-row sm:items-start">
												{#if revealedSetup.qrDataUri}
													<img
														src={revealedSetup.qrDataUri}
														alt="HomeKit setup QR code for {revealedSetup.reveal.display_name}"
														class="size-40 shrink-0 rounded-sm border border-hairline bg-white p-2"
													/>
												{:else}
													<div
														class="flex size-40 shrink-0 items-center justify-center rounded-sm border border-hairline bg-raised p-3 text-center text-xs text-text-muted"
													>
														QR code unavailable; use manual code.
													</div>
												{/if}
												<div class="min-w-0 flex-1 space-y-2">
													<div class="flex flex-wrap items-center justify-between gap-2">
														<p class="font-mono text-2xs tracking-caps text-text-faint">
															HOMEKIT SETUP CODE · HIDING IN {revealedSetup.remainingSeconds}S
														</p>
														<Button type="button" variant="ghost" size="sm" onclick={hideSetupCode}>
															<EyeOffIcon class="size-3.5" /> Hide
														</Button>
													</div>
													<div class="flex flex-wrap items-center gap-2">
														<code
															class="rounded-sm border border-hairline-strong bg-raised px-3 py-1.5 font-mono text-xl font-semibold tracking-widest"
														>
															{revealedSetup.reveal.setup_code}
														</code>
														<Button
															type="button"
															variant="outline"
															size="sm"
															onclick={() =>
																void copySetupCode(
																	revealedSetup!.reveal.setup_code,
																	camera.profile_identity
																)}
														>
															{#if copiedIdentity === camera.profile_identity}
																<CheckIcon class="size-3.5" /> Copied
															{:else}
																<CopyIcon class="size-3.5" /> Copy code
															{/if}
														</Button>
													</div>
													<p class="text-xs leading-5 text-text-muted">
														Scan in Apple Home (<strong class="font-medium text-foreground">
															Add Accessory
														</strong>) or choose
														<strong class="font-medium text-foreground"> More options </strong> to enter
														the 8-digit code manually. Setup codes remain hidden by default once paired.
													</p>
													{#if revealedSetup.reveal.paired}
														<p class="text-xs leading-5 text-activity">
															This camera is already paired. Apple Home will only accept a new
															pairing after you reset pairings for this camera.
														</p>
													{/if}
												</div>
											</div>
										</div>
									{/if}

									{#if isConfirmingReset}
										<div
											class="mt-3 rounded-sm border border-destructive/45 bg-destructive/5 p-3.5"
											role="region"
											aria-label="Confirm HomeKit pairing reset for {camera.display_name}"
											data-homekit-reset-confirm={camera.profile_identity}
										>
											<div class="flex items-start gap-2.5">
												<ShieldAlertIcon class="mt-0.5 size-4 shrink-0 text-live-text" />
												<div class="min-w-0 flex-1 space-y-2">
													<p class="text-xs font-semibold text-foreground">
														Reset all Apple Home pairings for {camera.display_name}?
													</p>
													<p class="text-xs leading-5 text-text-muted">
														Resetting disconnects every paired Apple Home controller and rotates
														this camera's pairing state. You will need to remove the old accessory
														in Apple Home and re-pair it with the setup code.
													</p>
													<div class="flex flex-wrap gap-2 pt-1">
														<Button
															type="button"
															variant="destructive"
															size="sm"
															class="max-md:min-h-11"
															onclick={() => void confirmResetPairings(camera.profile_identity)}
															disabled={resettingIdentity !== null}
														>
															{#if resettingIdentity === camera.profile_identity}
																<LoaderCircleIcon class="size-3.5 animate-spin" />
															{:else}
																<RotateCcwIcon class="size-3.5" />
															{/if}
															Confirm reset pairings
														</Button>
														<Button
															type="button"
															variant="ghost"
															size="sm"
															class="max-md:min-h-11"
															onclick={() => (confirmingResetIdentity = null)}
															disabled={resettingIdentity !== null}
														>
															Cancel
														</Button>
													</div>
												</div>
											</div>
										</div>
									{/if}
								</div>
							{/each}
						</div>
					{/if}
				</div>
			</div>
		</div>

		{#if error && !editing}
			<p role="alert" class="border-t border-hairline px-5 py-3 text-sm text-live-text">
				{error}
			</p>
		{/if}
		{#if result && !editing}
			<p
				role="status"
				class="flex items-center gap-2 border-t border-hairline px-5 py-3 text-sm text-healthy"
			>
				<CheckIcon class="size-4" />
				{result}
			</p>
		{/if}

		{#if editing}
			<form
				class="space-y-5 border-t border-hairline bg-raised/20 p-5"
				onsubmit={save}
				data-homekit-editor
			>
				<div class="space-y-1">
					<h4 class="text-sm font-semibold">Global HomeKit Settings</h4>
					<p class="text-xs text-text-muted">
						Enabling Apple HomeKit starts the local HAP/mDNS runtime, but only cameras explicitly
						opted in below are exported.
					</p>
				</div>

				<div class="grid gap-4 lg:grid-cols-4 sm:grid-cols-2">
					<label class="flex h-9 items-center gap-2 self-end text-xs font-medium">
						<input type="checkbox" bind:checked={draft.enabled} /> Enable Apple HomeKit export
					</label>
					<label class="space-y-1.5 text-xs font-medium" for="homekit-bind-ip">
						Bind IP
						<Input id="homekit-bind-ip" bind:value={draft.bind} placeholder="0.0.0.0" />
					</label>
					<label class="space-y-1.5 text-xs font-medium" for="homekit-port-start">
						Port pool start
						<Input
							id="homekit-port-start"
							type="number"
							min={HOMEKIT_MIN_PORT}
							max={HOMEKIT_MAX_PORT}
							bind:value={draft.portStart}
						/>
					</label>
					<label class="space-y-1.5 text-xs font-medium" for="homekit-port-end">
						Port pool end
						<Input
							id="homekit-port-end"
							type="number"
							min={HOMEKIT_MIN_PORT}
							max={HOMEKIT_MAX_PORT}
							bind:value={draft.portEnd}
						/>
					</label>
				</div>

				<div class="grid gap-4 lg:grid-cols-2">
					<label class="space-y-1.5 text-xs font-medium" for="homekit-profile">
						Transport profile
						<select
							id="homekit-profile"
							bind:value={draft.profile}
							class="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
						>
							<option value="legacy">Legacy H.264/Opus RTP (Recommended)</option>
							<option value="experimental_2026">Experimental 2026 Preview</option>
						</select>
					</label>
					<div
						class="rounded-sm border border-hairline bg-raised/50 px-3 py-2.5 text-xs leading-5 text-text-muted"
					>
						Port pools allow up to {HOMEKIT_MAX_PORT_SPAN} unprivileged TCP ports ({HOMEKIT_MIN_PORT}–{HOMEKIT_MAX_PORT}).
						Leave per-camera ports blank to allocate automatically from this pool.
					</div>
				</div>

				{#if draft.profile === 'experimental_2026'}
					<div
						class="flex items-start gap-2.5 rounded-sm border border-activity/45 bg-activity/5 px-3.5 py-3 text-xs leading-5 text-text-muted"
						role="note"
					>
						<CircleAlertIcon class="mt-0.5 size-4 shrink-0 text-activity" />
						<div>
							<p class="font-semibold text-foreground">Experimental 2026 Preview warning</p>
							<p class="mt-0.5">
								This profile enables an opt-in preview gate for experimental camera transport
								negotiation. Compatibility across iOS, iPadOS, macOS, and tvOS versions is not
								guaranteed, and it does not enable HomeKit Secure Video (HKSV) iCloud recording. Use
								<strong class="font-medium text-foreground">Legacy H.264/Opus RTP</strong> for production
								live viewing.
							</p>
						</div>
					</div>
				{/if}

				<div class="space-y-2.5">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<h4 class="text-sm font-semibold">Per-Camera Opt-In</h4>
						<p class="text-xs text-text-muted">
							Select which cameras to export and customize their Apple Home presentation.
						</p>
					</div>

					{#if cameraIdentitiesInOrder.length === 0}
						<p
							class="rounded-sm border border-hairline bg-raised/40 px-3 py-2.5 text-xs text-text-muted"
						>
							No cameras available to configure.
						</p>
					{:else}
						<div class="space-y-3">
							{#each cameraIdentitiesInOrder as identity (identity)}
								{const camStatus = $derived(cameraStatusFor(identity))}
								{const camDraft = $derived(draft.cameras[identity])}
								{#if camDraft}
									<div class="rounded-sm border border-hairline bg-surface p-3.5">
										<div class="mb-3 flex flex-wrap items-center justify-between gap-2">
											<label class="flex items-center gap-2 text-sm font-medium">
												<input type="checkbox" bind:checked={camDraft.enabled} />
												<span>{camStatus?.camera_name ?? identity}</span>
											</label>
											<span class="font-mono text-2xs text-text-faint">{identity}</span>
										</div>

										<div class="grid gap-3 lg:grid-cols-5 sm:grid-cols-2">
											<label
												class="space-y-1 text-xs font-medium lg:col-span-2"
												for="homekit-cam-name-{identity}"
											>
												Apple Home name (optional)
												<Input
													id="homekit-cam-name-{identity}"
													maxlength={HOMEKIT_MAX_CAMERA_NAME_CHARS}
													placeholder={camStatus?.camera_name ?? 'Camera display name'}
													bind:value={camDraft.name}
												/>
											</label>
											<label
												class="space-y-1 text-xs font-medium"
												for="homekit-cam-stream-{identity}"
											>
												Stream preference
												<select
													id="homekit-cam-stream-{identity}"
													bind:value={camDraft.streamPreference}
													class="h-9 w-full rounded-md border border-input bg-background px-3 text-sm"
												>
													<option value="auto">Auto (prefer H.264)</option>
													<option value="main">Main stream</option>
													<option value="sub">Sub stream</option>
												</select>
											</label>
											<label
												class="space-y-1 text-xs font-medium"
												for="homekit-cam-port-{identity}"
											>
												Pinned TCP port (optional)
												<Input
													id="homekit-cam-port-{identity}"
													type="number"
													min={HOMEKIT_MIN_PORT}
													max={HOMEKIT_MAX_PORT}
													placeholder="Auto"
													bind:value={camDraft.port}
												/>
											</label>
											<div class="flex flex-wrap items-center gap-4 self-end pb-1.5">
												<label class="flex items-center gap-2 text-xs font-medium">
													<input type="checkbox" bind:checked={camDraft.audioEnabled} /> Audio
												</label>
												<label class="flex items-center gap-2 text-xs font-medium">
													<input type="checkbox" bind:checked={camDraft.motionEnabled} /> Motion sensor
												</label>
											</div>
										</div>
									</div>
								{/if}
							{/each}
						</div>
					{/if}
				</div>

				{#if error}
					<div
						role="alert"
						class="flex flex-wrap items-center justify-between gap-3 rounded-sm border border-destructive/45 bg-destructive/5 px-3.5 py-2.5 text-sm text-live-text"
					>
						<span>{error}</span>
						{#if revisionConflict}
							<Button
								type="button"
								variant="outline"
								size="sm"
								onclick={() => void reloadAfterConflict()}
							>
								<RefreshCwIcon class="size-3.5" /> Reload latest settings
							</Button>
						{/if}
					</div>
				{/if}

				{#if result}
					<p role="status" class="flex items-center gap-2 text-sm text-healthy">
						<CheckIcon class="size-4" />
						{result}
					</p>
				{/if}

				<div class="flex flex-wrap gap-2">
					<Button type="submit" class="max-md:min-h-11" disabled={saving}>
						{#if saving}<LoaderCircleIcon class="animate-spin" />{:else}<SaveIcon />{/if}
						Save HomeKit settings
					</Button>
					<Button
						type="button"
						variant="ghost"
						class="max-md:min-h-11"
						onclick={() => void load(false)}
						disabled={saving}
					>
						<RefreshCwIcon /> Refresh status
					</Button>
					<Button
						type="button"
						variant="ghost"
						class="max-md:min-h-11"
						onclick={cancelEditing}
						disabled={saving}
					>
						Cancel
					</Button>
				</div>
			</form>
		{/if}
	{:else}
		<p role="alert" class="p-5 text-sm text-live-text">
			{error ?? 'Apple HomeKit integration is unavailable.'}
		</p>
	{/if}
</article>
