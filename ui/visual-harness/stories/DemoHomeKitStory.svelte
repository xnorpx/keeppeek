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
				camera_id: '192.168.1.41',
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
				camera_id: '192.168.1.42',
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
				camera_id: '192.168.1.43',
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
	let exportedCameraCount = $state(0);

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
						paired: false
					};
				},
				async resetPairings(profileIdentity: string): Promise<HomeKitIntegration> {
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
			class="flex h-14 shrink-0 items-center justify-between border-b border-hairline bg-surface px-6"
		>
			<div class="flex items-center gap-3">
				<span
					class="grid size-8 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
					aria-hidden="true"
				>
					<HomeIcon class="size-4" />
				</span>
				<div>
					<h1 class="text-sm font-semibold">Settings · Apple HomeKit</h1>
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
				{#if setupRevealed}
					<span
						data-demo-homekit-complete="true"
						class="inline-flex items-center gap-1.5 rounded-sm border border-primary/40 bg-primary/10 px-2.5 py-1 font-mono text-2xs text-primary-soft"
					>
						SETUP QR READY
					</span>
				{/if}
			</div>
		</header>

		<div class="min-h-0 flex-1 overflow-y-auto p-5">
			<div class="overflow-hidden rounded-md border border-hairline bg-surface">
				<HomeKitIntegrationPanel administrator={true} />
			</div>
		</div>
	</section>
</main>
