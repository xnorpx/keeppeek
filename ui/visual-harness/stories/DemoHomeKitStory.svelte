<script lang="ts">
	import { setCapabilityState } from '$lib/capability-context';
	import DesktopPaperRail from '$lib/components/DesktopPaperRail.svelte';
	import HomeKitIntegrationPanel from '$lib/components/HomeKitIntegrationPanel.svelte';
	import type { ControlClient } from '$lib/control-client';
	import {
		homekitCapability,
		type HomeKitCameraStatus,
		type HomeKitConfiguration,
		type HomeKitConfigurationUpdate,
		type HomeKitIntegration,
		type HomeKitSetupReveal
	} from '$lib/control-client-homekit';
	import { setControlClient } from '$lib/control-context';
	import CheckIcon from '@lucide/svelte/icons/check';
	import HomeIcon from '@lucide/svelte/icons/home';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';
	import SmartphoneIcon from '@lucide/svelte/icons/smartphone';
	import { DEMO_MEDIA_FRAMES } from '../demo-media';

	const qrGridRows = [
		'11111110101100101101011111111',
		'10000010011010010011010000001',
		'10111010110101101100010111101',
		'10111010001110010110010111101',
		'10111010100101101001010111101',
		'10000010011010011100010000001',
		'11111110101010101010111111111',
		'00000000110011010011000000000',
		'10110111001101101101101011010',
		'01001000110100010010010100101',
		'11011110101011011011101101100',
		'00100001010100100100010010011',
		'10111011101110101110110111010',
		'01000100010001010001001000101',
		'11101110111011101101110111011',
		'00010001000100010010001000100',
		'10111010110101110101101011011',
		'01000101001010001010010100100',
		'11011011101101101101101101110',
		'00100100010010010010010010001',
		'10111010111010111011101110101',
		'00000000100101000100100010010',
		'11111110111010111011010111011',
		'10000010001101000100101000100',
		'10111010110010111011010111011',
		'10111010011101000100111000101',
		'10111010100110111010000111010',
		'10000010011001000101111000101',
		'11111110101110111010101110111'
	] as const;

	function buildDeterministicQrSvg(): string {
		const cells: string[] = [];
		for (let row = 0; row < qrGridRows.length; row += 1) {
			const line = qrGridRows[row]!;
			for (let col = 0; col < line.length; col += 1) {
				if (line[col] === '1') {
					cells.push(`<rect x="${col + 2}" y="${row + 2}" width="1" height="1"/>`);
				}
			}
		}
		return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 33 33" shape-rendering="crispEdges"><rect width="33" height="33" fill="#ffffff"/><g fill="#0b0f17">${cells.join('')}</g></svg>`;
	}

	const setupQrSvg = buildDeterministicQrSvg();

	function createInitialCameras(): HomeKitCameraStatus[] {
		return [
			{
				profile_identity: 'front-door-main',
				camera_id: '192.0.2.20',
				camera_name: 'Front Door',
				display_name: 'Front Door',
				enabled: false,
				state: 'disabled',
				bind_address: '0.0.0.0',
				port: null,
				paired: false,
				pairing_count: 0,
				active_connections: 0,
				active_streams: 0,
				negotiated_profile: 'Legacy H.264/Opus RTP',
				negotiated_codec: 'H.264',
				negotiated_resolution: '1920x1080',
				audio_active: false,
				transcoding: false,
				last_error: null
			},
			{
				profile_identity: 'driveway-main',
				camera_id: '192.0.2.21',
				camera_name: 'Driveway',
				display_name: 'Driveway',
				enabled: false,
				state: 'disabled',
				bind_address: '0.0.0.0',
				port: null,
				paired: false,
				pairing_count: 0,
				active_connections: 0,
				active_streams: 0,
				negotiated_profile: 'Legacy H.264/Opus RTP',
				negotiated_codec: 'H.264',
				negotiated_resolution: '1920x1080',
				audio_active: false,
				transcoding: false,
				last_error: null
			},
			{
				profile_identity: 'back-yard-main',
				camera_id: '192.0.2.22',
				camera_name: 'Back Yard',
				display_name: 'Back Yard',
				enabled: false,
				state: 'disabled',
				bind_address: '0.0.0.0',
				port: null,
				paired: false,
				pairing_count: 0,
				active_connections: 0,
				active_streams: 0,
				negotiated_profile: 'Legacy H.264/Opus RTP',
				negotiated_codec: 'H.264',
				negotiated_resolution: '1920x1080',
				audio_active: false,
				transcoding: false,
				last_error: null
			}
		];
	}

	let revision = 1;
	let setupRevealed = $state(false);
	let appleHomePaired = $state(false);
	let exportedCameraCount = $state(0);

	const step1Done = $derived(exportedCameraCount > 0);
	const step2Done = $derived(setupRevealed);
	const step3Done = $derived(appleHomePaired);

	let homeKitState: HomeKitIntegration = {
		configuration_revision: String(revision),
		configuration: {
			enabled: false,
			bind: '0.0.0.0',
			port_start: 32_000,
			port_end: 32_063,
			profile: 'legacy',
			cameras: {}
		},
		status: {
			enabled: false,
			mdns_healthy: true,
			mdns_error: null,
			cameras: createInitialCameras()
		}
	};

	function applyConfigurationUpdate(update: HomeKitConfigurationUpdate): HomeKitIntegration {
		revision += 1;
		const nextConfig: HomeKitConfiguration = {
			enabled: update.enabled,
			bind: update.bind,
			port_start: update.port_start,
			port_end: update.port_end,
			profile: update.profile,
			cameras: structuredClone(update.cameras)
		};

		let nextPort = update.port_start;
		const nextCameras = homeKitState.status.cameras.map((camera) => {
			const configured = nextConfig.cameras[camera.profile_identity];
			const cameraEnabled = Boolean(configured?.enabled);
			const active = nextConfig.enabled && cameraEnabled;
			const assignedPort = active ? (configured?.port ?? nextPort++) : null;
			return {
				...camera,
				display_name: configured?.name?.trim() || camera.camera_name,
				enabled: cameraEnabled,
				state: active ? ('running' as const) : ('disabled' as const),
				bind_address: nextConfig.bind,
				port: assignedPort,
				active_connections: active ? 1 : 0,
				active_streams: active ? 1 : 0,
				audio_active: active && (configured?.audio_enabled ?? true),
				transcoding: false
			};
		});

		exportedCameraCount = nextCameras.filter((camera) => camera.enabled).length;
		homeKitState = {
			configuration_revision: String(revision),
			configuration: nextConfig,
			status: {
				enabled: nextConfig.enabled,
				mdns_healthy: true,
				mdns_error: null,
				cameras: nextCameras
			}
		};
		return structuredClone(homeKitState);
	}

	function simulateAppleHomeScan(): void {
		appleHomePaired = true;
		homeKitState = {
			...homeKitState,
			status: {
				...homeKitState.status,
				cameras: homeKitState.status.cameras.map((camera) =>
					camera.profile_identity === 'front-door-main'
						? {
								...camera,
								paired: true,
								pairing_count: 1,
								active_connections: 1,
								active_streams: 1
							}
						: camera
				)
			}
		};
	}

	// ponytail: in-memory ControlClient double implements only HomeKit endpoints for this walkthrough.
	function createDemoControlClient(): ControlClient {
		return {
			homekit: {
				async get(): Promise<HomeKitIntegration> {
					return structuredClone(homeKitState);
				},
				async update(update: HomeKitConfigurationUpdate): Promise<HomeKitIntegration> {
					return applyConfigurationUpdate(update);
				},
				async revealSetup(profileIdentity: string): Promise<HomeKitSetupReveal> {
					const camera = homeKitState.status.cameras.find(
						(candidate) => candidate.profile_identity === profileIdentity
					);
					setupRevealed = true;
					return {
						profile_identity: profileIdentity,
						display_name: camera?.display_name ?? 'Front Door',
						setup_code: '482-71-904',
						setup_uri: 'X-HM://0023ISYWYKEEP',
						qr_svg: setupQrSvg,
						paired: appleHomePaired
					};
				},
				async resetPairings(profileIdentity: string): Promise<HomeKitIntegration> {
					appleHomePaired = false;
					homeKitState = {
						...homeKitState,
						status: {
							...homeKitState.status,
							cameras: homeKitState.status.cameras.map((camera) =>
								camera.profile_identity === profileIdentity
									? { ...camera, paired: false, pairing_count: 0 }
									: camera
							)
						}
					};
					return structuredClone(homeKitState);
				}
			}
		} as unknown as ControlClient;
	}

	setCapabilityState([homekitCapability]);
	setControlClient(createDemoControlClient());
</script>

<main
	data-paper-scenario="settings.desktop.integrations"
	data-demo-homekit
	class="flex h-[720px] w-[1280px] overflow-hidden bg-ground text-foreground [font-synthesis:none]"
>
	<DesktopPaperRail active="settings" />

	<section class="flex min-h-0 min-w-0 flex-1 flex-col">
		<header
			class="flex h-14 shrink-0 items-center justify-between border-b border-hairline bg-surface px-5"
		>
			<div class="flex items-center gap-3">
				<span
					class="grid size-8 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
					aria-hidden="true"
				>
					<HomeIcon class="size-4" />
				</span>
				<div>
					<h1 class="text-sm font-semibold">Settings · Apple HomeKit (HAP)</h1>
					<p class="font-mono text-2xs tracking-caps text-text-faint">
						LOCAL HAP OVER IP · PURE RUST · ZERO FFMPEG
					</p>
				</div>
			</div>

			<div class="flex items-center gap-2">
				<span
					class="inline-flex items-center gap-1.5 rounded-sm border border-hairline bg-raised px-2.5 py-1 font-mono text-2xs text-text-muted"
				>
					<ShieldCheckIcon class="size-3 text-primary-soft" />
					LINUX · MACOS · WINDOWS
				</span>
				{#if exportedCameraCount > 0}
					<span
						class="inline-flex items-center gap-1.5 rounded-sm border border-healthy/40 bg-healthy/10 px-2.5 py-1 font-mono text-2xs text-healthy"
					>
						<CheckIcon class="size-3" />
						{exportedCameraCount} EXPORTED
					</span>
				{/if}
				{#if step3Done}
					<span
						data-demo-homekit-complete="true"
						class="inline-flex items-center gap-1.5 rounded-sm border border-healthy/50 bg-healthy/15 px-2.5 py-1 font-mono text-2xs text-healthy"
					>
						<CheckIcon class="size-3" />
						APPLE HOME LIVE
					</span>
				{/if}
			</div>
		</header>

		<ol
			data-homekit-steps
			aria-label="Apple HomeKit setup steps"
			class="grid shrink-0 grid-cols-3 gap-2 border-b border-hairline bg-surface/60 px-4 py-2"
		>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-3 py-1.5 font-mono text-2xs',
					step1Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: 'border-primary/40 bg-primary/10 text-primary-soft'
				]}
			>
				<span class="font-semibold">1.</span>
				<span>Enable HAP &amp; opt in cameras</span>
				{#if step1Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-3 py-1.5 font-mono text-2xs',
					step2Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: step1Done
							? 'border-primary/40 bg-primary/10 text-primary-soft'
							: 'border-hairline bg-raised text-text-faint'
				]}
			>
				<span class="font-semibold">2.</span>
				<span>Reveal setup QR &amp; 8-digit PIN</span>
				{#if step2Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
			<li
				class={[
					'flex items-center gap-2 rounded-sm border px-3 py-1.5 font-mono text-2xs',
					step3Done
						? 'border-healthy/40 bg-healthy/10 text-healthy'
						: step2Done
							? 'border-primary/40 bg-primary/10 text-primary-soft'
							: 'border-hairline bg-raised text-text-faint'
				]}
			>
				<span class="font-semibold">3.</span>
				<span>Scan in Apple Home → Live SRTP</span>
				{#if step3Done}
					<CheckIcon class="ml-auto size-3.5" />
				{/if}
			</li>
		</ol>

		<div class="grid min-h-0 flex-1 grid-cols-[minmax(0,1fr)_276px] gap-3 overflow-hidden p-3">
			<div class="min-h-0 overflow-y-auto rounded-md border border-hairline bg-surface">
				<HomeKitIntegrationPanel administrator={true} />
			</div>

			<aside
				data-homekit-apple-preview
				aria-label="Apple Home pairing preview"
				class="flex min-h-0 flex-col justify-between rounded-md border border-hairline bg-surface p-3"
			>
				<div class="space-y-3">
					<div class="flex items-center justify-between border-b border-hairline pb-2.5">
						<div class="flex items-center gap-2">
							<SmartphoneIcon class="size-4 text-primary-soft" />
							<div>
								<h2 class="text-xs font-semibold">Apple Home (LAN)</h2>
								<p class="font-mono text-2xs text-text-faint">STEP 3 · ADD ACCESSORY</p>
							</div>
						</div>
						<span
							class={[
								'rounded-sm px-1.5 py-0.5 font-mono text-2xs',
								step3Done
									? 'border border-healthy/40 bg-healthy/10 text-healthy'
									: 'border border-hairline bg-raised text-text-faint'
							]}
						>
							{step3Done ? 'PAIRED' : step2Done ? 'QR READY' : 'WAITING'}
						</span>
					</div>

					{#if step3Done}
						<div
							data-homekit-live-card
							class="overflow-hidden rounded-md border border-healthy/40 bg-ground"
						>
							<div class="relative aspect-video w-full overflow-hidden bg-black">
								<img
									src={DEMO_MEDIA_FRAMES.frontDoorPerson}
									alt="Front Door camera streaming live in Apple Home"
									class="h-full w-full object-cover"
								/>
								<span
									class="absolute top-2 left-2 inline-flex items-center gap-1.5 rounded-sm bg-black/75 px-2 py-0.5 font-mono text-2xs text-healthy"
								>
									<span class="size-1.5 rounded-full bg-healthy"></span>
									LIVE · LOCAL SRTP
								</span>
							</div>
							<div class="space-y-1.5 p-3">
								<div class="flex items-center justify-between">
									<span class="text-xs font-semibold">Front Door</span>
									<span class="font-mono text-2xs text-healthy">1080p · 0% transcode</span>
								</div>
								<p class="font-mono text-2xs text-text-muted">
									H.264 NAL passthrough · Opus 48 kHz · Direct LAN
								</p>
							</div>
						</div>
					{:else}
						<div class="rounded-md border border-hairline bg-raised/70 p-3 text-xs text-text-muted">
							<p class="font-medium text-foreground">
								{step2Done
									? 'Code revealed: 482-71-904'
									: step1Done
										? 'Accessories advertised over mDNS'
										: 'Enable HAP export first'}
							</p>
							<ol class="mt-2 list-decimal space-y-1 pl-4 text-2xs leading-relaxed">
								<li>Open the Apple <strong>Home</strong> app on iPhone, iPad, or Mac.</li>
								<li>Tap <strong>+ → Add Accessory</strong> and point at the QR code.</li>
								<li>Select <strong>Add Anyway</strong> for local uncertified HAP.</li>
							</ol>
						</div>
					{/if}

					<button
						type="button"
						data-demo-action="simulate-apple-home-scan"
						disabled={!step2Done || step3Done}
						onclick={simulateAppleHomeScan}
						class={[
							'w-full rounded-sm border px-3 py-2 font-mono text-2xs font-medium transition',
							step3Done
								? 'border-healthy/40 bg-healthy/10 text-healthy'
								: step2Done
									? 'cursor-pointer border-primary bg-primary text-primary-foreground'
									: 'cursor-not-allowed border-hairline bg-raised text-text-faint opacity-60'
						]}
					>
						{step3Done ? 'Paired in Apple Home ✓' : 'Scan QR in Apple Home'}
					</button>
				</div>

				<dl class="grid grid-cols-2 gap-2 border-t border-hairline pt-3 font-mono text-2xs">
					<div class="rounded-sm border border-hairline bg-raised px-2 py-1.5">
						<dt class="text-text-faint">VIDEO</dt>
						<dd class="mt-0.5 text-foreground">H.264 direct</dd>
					</div>
					<div class="rounded-sm border border-hairline bg-raised px-2 py-1.5">
						<dt class="text-text-faint">AUDIO</dt>
						<dd class="mt-0.5 text-foreground">Pure-Rust Opus</dd>
					</div>
					<div class="rounded-sm border border-hairline bg-raised px-2 py-1.5">
						<dt class="text-text-faint">FFMPEG</dt>
						<dd class="mt-0.5 text-healthy">Not required</dd>
					</div>
					<div class="rounded-sm border border-hairline bg-raised px-2 py-1.5">
						<dt class="text-text-faint">CLOUD RELAY</dt>
						<dd class="mt-0.5 text-healthy">None (LAN)</dd>
					</div>
				</dl>
			</aside>
		</div>
	</section>
</main>
