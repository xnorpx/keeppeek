<script lang="ts">
	import { resolve } from '$app/paths';
	import { page } from '$app/state';
	import { onMount, tick } from 'svelte';
	import { probeServerOrigin } from '$lib/api';
	import { browserLogStore } from '$lib/browser-logs';
	import { downloadDiagnosticsBundle } from '$lib/diagnostics-bundle';
	import type {
		CameraCatalogInfo,
		ConfigurationSnapshot,
		SanitizedConfig,
		ServerHealthResponse,
		SettingsConfigUpdate,
		SupervisorUpdateMode,
		SupervisorUpdateStatus,
		UpdateCheckResult
	} from '$lib/types';
	import * as Card from '$lib/components/ui/card/index.js';
	import AccessSection from '$lib/components/AccessSection.svelte';
	import GuestSharingSection from '$lib/components/GuestSharingSection.svelte';
	import UsageReportingSettings from '$lib/components/UsageReportingSettings.svelte';
	import { usageReportingCapability } from '$lib/control-client-usage-reporting';
	import { capabilityActions } from '$lib/capability-actions';
	import BackupRestoreSection from '$lib/components/BackupRestoreSection.svelte';
	import MobileSettingsActionBar from '$lib/components/MobileSettingsActionBar.svelte';
	import MobileSettingsHeader from '$lib/components/MobileSettingsHeader.svelte';
	import AppearanceSystemSection from '$lib/components/AppearanceSystemSection.svelte';
	import IntegrationsSection from '$lib/components/IntegrationsSection.svelte';
	import MobileSettingsIndex from '$lib/components/MobileSettingsIndex.svelte';
	import NotificationsSection from '$lib/components/NotificationsSection.svelte';
	import PeekDashboardSettings from '$lib/components/PeekDashboardSettings.svelte';
	import StorageRetentionSection from '$lib/components/StorageRetentionSection.svelte';
	import RuntimeProfilesSection from '$lib/components/RuntimeProfilesSection.svelte';
	import StorageSettingsEditor from '$lib/components/StorageSettingsEditor.svelte';
	import NamedVolumesSection from '$lib/components/storage-volumes/NamedVolumesSection.svelte';
	import ArchiveSection from '$lib/components/storage-volumes/ArchiveSection.svelte';
	import SettingsApplyingState from '$lib/components/SettingsApplyingState.svelte';
	import { Button } from '$lib/components/ui/button/index.js';
	import { Input } from '$lib/components/ui/input/index.js';
	import { Separator } from '$lib/components/ui/separator/index.js';
	import { Skeleton } from '$lib/components/ui/skeleton/index.js';
	import PencilIcon from '@lucide/svelte/icons/pencil';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import RotateCcwIcon from '@lucide/svelte/icons/rotate-ccw';
	import SaveIcon from '@lucide/svelte/icons/save';
	import TerminalIcon from '@lucide/svelte/icons/terminal';
	import { mobileSettingsFocus, type MobileSettingsRenderTarget } from '$lib/mobile-settings';
	import { useCapabilityState } from '$lib/capability-context';
	import { useControlClient } from '$lib/control-context';
	import { useOptionalAppearanceState } from '$lib/appearance-context';

	type RuntimeEditorMode = 'server' | 'storage' | null;

	type RuntimeSettingsForm = {
		host: string;
		port: string;
	};

	type UpdateActionFeedback = {
		tone: 'success' | 'error';
		message: string;
	};

	type AwaitingUpdateBaseline = {
		version: string | null;
		commitSha: string | null;
		buildSeq: number | null;
	};

	const updatePollInitialDelayMs = 500;
	const updatePollIntervalMs = 2_000;
	const updatePollAttemptsMax = 60;

	const controlClient = useControlClient();
	const capabilities = useCapabilityState();
	const appearance = useOptionalAppearanceState();

	let config = $state.raw<SanitizedConfig | null>(null);
	let configurationSnapshot = $state.raw<ConfigurationSnapshot | null>(null);
	let serverHealth = $state.raw<ServerHealthResponse | null>(null);
	let serverHealthError = $state<string | null>(null);
	let catalogInfo = $state.raw<CameraCatalogInfo | null>(null);
	let loading = $state(true);
	let error = $state<string | null>(null);
	let restartError = $state<string | null>(null);
	let statusMessage = $state<string | null>(null);
	let restarting = $state(false);
	let pendingRestart = $state(false);
	let metadataRestart = $state(false);
	let restartRequired = $derived(pendingRestart || metadataRestart);
	let pendingStorageMigration = $state(false);
	let runtimeEditor = $state<RuntimeEditorMode>(null);
	let savingRuntimeSettings = $state(false);
	let downloadingDiagnostics = $state(false);
	let diagnosticsError = $state<string | null>(null);
	let updatePolicyBusy = $state(false);
	let applyUpdateBusy = $state(false);
	let awaitingUpdate = $state<AwaitingUpdateBaseline | null>(null);
	let updatePollTimedOut = $state(false);
	let updatePolicyFeedback = $state<UpdateActionFeedback | null>(null);
	let applyUpdateFeedback = $state<UpdateActionFeedback | null>(null);
	let activeUpdateState = $derived(serverHealth?.system?.supervisor?.update_state);
	let isTransitionalUpdateState = $derived(
		activeUpdateState === 'checking' ||
			activeUpdateState === 'downloading' ||
			activeUpdateState === 'applying'
	);
	let pollingUpdateHealth = $derived(
		!updatePollTimedOut && (isTransitionalUpdateState || awaitingUpdate !== null)
	);
	let effectiveApplyUpdateBusy = $derived(applyUpdateBusy || awaitingUpdate !== null);
	let runtimeSettingsError = $state<string | null>(null);
	let runtimeSettingsForm = $state<RuntimeSettingsForm>(emptyRuntimeSettingsForm());
	let restartTargetOrigin = $state<string | null>(null);
	let administrator = $state(false);
	let backupAvailable = $derived(administrator && capabilities.supports('keeppeek.backup.v1'));
	let mobileFocus = $derived(mobileSettingsFocus(page.url.hash, backupAvailable, false));
	let activeSection = $state('dashboards');
	let settingsAnchorSections = $derived.by(() => {
		const sections: Array<{ id: string; label: string }> = [
			{ id: 'dashboards', label: 'Dashboards' },
			{ id: 'runtime-profiles', label: 'Runtime profiles' },
			{ id: 'storage', label: 'Storage & retention' }
		];
		if (backupAvailable) {
			sections.push({ id: 'backups', label: 'Backup & restore' });
		}
		sections.push(
			{ id: 'access', label: 'Access' },
			{ id: 'integrations', label: 'Integrations' },
			{ id: 'notifications', label: 'Notifications' },
			{ id: 'appearance', label: 'Appearance & time' },
			{ id: 'system', label: 'System & updates' },
			{ id: 'logs', label: 'Logs & diagnostics' },
			{ id: 'server-settings', label: 'Server' }
		);
		return sections;
	});

	$effect(() => {
		if (loading || !config) return;
		const targets = settingsAnchorSections
			.map((section) => document.getElementById(section.id))
			.filter((el): el is HTMLElement => el !== null);
		if (targets.length === 0) return;

		const observer = new IntersectionObserver(
			(entries) => {
				for (const entry of entries) {
					if (entry.isIntersecting) {
						activeSection = entry.target.id;
						break;
					}
				}
			},
			{ rootMargin: '-15% 0px -70% 0px', threshold: 0 }
		);
		for (const el of targets) observer.observe(el);
		return () => observer.disconnect();
	});

	function isTransitionalState(state: SupervisorUpdateStatus['update_state']): boolean {
		return state === 'checking' || state === 'downloading' || state === 'applying';
	}

	function hasBuildIdentityChanged(
		baseline: AwaitingUpdateBaseline,
		supervisor: SupervisorUpdateStatus | null | undefined,
		healthVersion: string | null | undefined
	): boolean {
		const nextVersion = supervisor?.running_version?.trim() || healthVersion?.trim() || null;
		const nextCommit = supervisor?.build_commit_sha?.trim() || null;
		const nextSeq = supervisor?.build_seq ?? null;
		if (baseline.version !== null && nextVersion !== null && nextVersion !== baseline.version) {
			return true;
		}
		if (baseline.commitSha !== null && nextCommit !== null && nextCommit !== baseline.commitSha) {
			return true;
		}
		if (baseline.buildSeq !== null && nextSeq !== null && nextSeq !== baseline.buildSeq) {
			return true;
		}
		return false;
	}

	function reconcilePolledHealth(
		nextHealth: ServerHealthResponse,
		seenTransitional: boolean
	): { done: boolean; transitional: boolean } {
		serverHealth = nextHealth;
		serverHealthError = null;
		const nextSupervisor = nextHealth.system?.supervisor;
		const transitional = isTransitionalState(nextSupervisor?.update_state);
		if (awaitingUpdate !== null) {
			if (hasBuildIdentityChanged(awaitingUpdate, nextSupervisor, nextHealth.version)) {
				const nextVersion = nextSupervisor?.running_version ?? nextHealth.version;
				awaitingUpdate = null;
				updatePollTimedOut = false;
				applyUpdateFeedback = {
					tone: 'success',
					message: `KeepPeek updated to ${nextVersion}.`
				};
				return { done: !transitional, transitional };
			}
			if (
				nextSupervisor?.update_state === 'error' ||
				nextSupervisor?.requires_fresh_install ||
				(seenTransitional && nextSupervisor?.update_state === 'idle' && nextSupervisor?.up_to_date)
			) {
				awaitingUpdate = null;
				updatePollTimedOut = false;
				return { done: true, transitional: false };
			}
			return { done: false, transitional };
		}
		if (!transitional) {
			updatePollTimedOut = false;
			return { done: true, transitional: false };
		}
		return { done: false, transitional };
	}

	$effect(() => {
		if (!pollingUpdateHealth) return;
		let cancelled = false;
		let timer: number | null = null;
		let attempts = 0;
		let seenTransitional = false;
		const controller = new AbortController();

		const scheduleNext = (delayMs: number) => {
			timer = window.setTimeout(() => void pollOnce(), delayMs);
		};

		const pollOnce = async () => {
			if (cancelled || attempts >= updatePollAttemptsMax) return;
			attempts += 1;
			try {
				const nextHealth = await controlClient.getHealth(controller.signal);
				if (cancelled) return;
				const outcome = reconcilePolledHealth(nextHealth, seenTransitional);
				seenTransitional ||= outcome.transitional;
				if (outcome.done) return;
			} catch {
				// Transient disconnect is expected while the supervisor restarts into a new slot.
				if (cancelled) return;
			}
			if (cancelled) return;
			if (attempts >= updatePollAttemptsMax) {
				awaitingUpdate = null;
				updatePollTimedOut = true;
				applyUpdateFeedback = {
					tone: 'error',
					message: 'Update status timed out; reload to refresh.'
				};
				return;
			}
			scheduleNext(updatePollIntervalMs);
		};

		scheduleNext(updatePollInitialDelayMs);
		return () => {
			cancelled = true;
			controller.abort();
			if (timer !== null) window.clearTimeout(timer);
		};
	});

	onMount(() => {
		if (window.location.hash === '#camera-defaults') {
			window.location.replace(resolve('/cameras'));
			return;
		}
		void loadSettings();
		const closeAccessState = controlClient.onAccessState((state) => {
			administrator = state.session?.role === 'administrator';
		});
		const handleHashChange = () => void scrollToHashTarget();
		window.addEventListener('hashchange', handleHashChange);
		return () => {
			closeAccessState();
			window.removeEventListener('hashchange', handleHashChange);
		};
	});

	function emptyRuntimeSettingsForm(): RuntimeSettingsForm {
		return {
			host: '',
			port: ''
		};
	}

	function beginMobileAccessCredential(): void {
		document
			.querySelector<HTMLButtonElement>('[data-mobile-access] [data-new-access-credential]')
			?.click();
	}

	function runtimeSettingsFormFromConfig(config: SanitizedConfig): RuntimeSettingsForm {
		return {
			host: config.host,
			port: config.port.toString()
		};
	}

	function restartOrigin(config: SanitizedConfig): string {
		const host =
			config.host === '0.0.0.0' || config.host === '::' || config.host === '[::]'
				? window.location.hostname
				: config.host;
		const formattedHost = host.includes(':') && !host.startsWith('[') ? `[${host}]` : host;
		return new URL(`${window.location.protocol}//${formattedHost}:${config.port}`).origin;
	}

	async function loadSettings() {
		loading = true;
		error = null;
		try {
			const healthRequest = controlClient.getHealth().then(
				(value) => ({ value, error: null }),
				(cause: unknown) => ({
					value: null,
					error: cause instanceof Error ? cause.message : 'Storage health is unavailable.'
				})
			);
			const catalogRequest = controlClient.getCameraCatalog().catch(() => null);
			const [nextConfig, nextHealth, nextCatalogInfo, nextConfigurationSnapshot] =
				await Promise.all([
					controlClient.getRuntimeConfiguration(),
					healthRequest,
					catalogRequest,
					controlClient.getConfigurationSnapshot().catch(() => null)
				]);
			config = nextConfig;
			configurationSnapshot = nextConfigurationSnapshot;
			serverHealth = nextHealth.value;
			serverHealthError = nextHealth.error;
			if (nextHealth.value?.system) {
				appearance?.syncServerTimeZone(nextHealth.value.system.timezone_name ?? null);
			}
			catalogInfo = nextCatalogInfo;
		} catch (cause) {
			error = cause instanceof Error ? cause.message : 'Failed to load settings.';
		} finally {
			loading = false;
		}
		await scrollToHashTarget();
		if (config && page.url.searchParams.get('edit') === 'storage') {
			await openStorageSettings();
		}
	}

	function applySupervisorSnapshot(supervisor: SupervisorUpdateStatus): void {
		if (!serverHealth) return;
		serverHealth = {
			...serverHealth,
			system: {
				...serverHealth.system,
				supervisor
			}
		};
	}

	async function checkForUpdates(): Promise<UpdateCheckResult> {
		updatePollTimedOut = false;
		const result = await controlClient.checkForUpdates();
		if (result.supervisor) {
			applySupervisorSnapshot(result.supervisor);
		}
		return result;
	}

	async function saveUpdatePolicy(
		channel: 'release' | 'main' | undefined,
		mode: SupervisorUpdateMode
	): Promise<void> {
		if (updatePolicyBusy) return;
		updatePolicyBusy = true;
		updatePollTimedOut = false;
		updatePolicyFeedback = null;
		try {
			const result = await controlClient.setUpdateSettings(channel, mode);
			applySupervisorSnapshot(result.supervisor);
			updatePolicyFeedback = {
				tone: 'success',
				message:
					mode === 'manual'
						? 'Update policy saved: Manual (background auto-updates disabled).'
						: `Update policy saved: ${channel === 'main' ? 'Master builds' : 'Releases'} (automatic).`
			};
		} catch (cause) {
			updatePolicyFeedback = {
				tone: 'error',
				message: cause instanceof Error ? cause.message : 'Unable to save update policy.'
			};
		} finally {
			updatePolicyBusy = false;
		}
	}

	async function applyPendingUpdate(channel?: 'release' | 'main'): Promise<boolean> {
		if (effectiveApplyUpdateBusy) return false;
		const baseline: AwaitingUpdateBaseline = {
			version:
				serverHealth?.system?.supervisor?.running_version?.trim() ||
				serverHealth?.version?.trim() ||
				null,
			commitSha: serverHealth?.system?.supervisor?.build_commit_sha?.trim() || null,
			buildSeq: serverHealth?.system?.supervisor?.build_seq ?? null
		};
		applyUpdateBusy = true;
		updatePollTimedOut = false;
		applyUpdateFeedback = null;
		try {
			const result = await controlClient.applyUpdate(channel);
			applySupervisorSnapshot(result.supervisor);
			if (
				result.queued &&
				!hasBuildIdentityChanged(baseline, result.supervisor, serverHealth?.version) &&
				result.supervisor.update_state !== 'error' &&
				!result.supervisor.requires_fresh_install
			) {
				awaitingUpdate = baseline;
			}
			applyUpdateFeedback = {
				tone: 'success',
				message:
					result.detail.trim() ||
					(result.queued
						? 'Update queued with supervisor. KeepPeek will restart into the new slot once verified.'
						: 'Update request acknowledged.')
			};
			return true;
		} catch (cause) {
			applyUpdateFeedback = {
				tone: 'error',
				message: cause instanceof Error ? cause.message : 'Unable to start the update.'
			};
			return false;
		} finally {
			applyUpdateBusy = false;
		}
	}

	async function exportDiagnostics(): Promise<void> {
		if (downloadingDiagnostics) return;
		downloadingDiagnostics = true;
		diagnosticsError = null;
		try {
			await downloadDiagnosticsBundle(controlClient, browserLogStore.snapshot());
		} catch (cause) {
			diagnosticsError =
				cause instanceof Error ? cause.message : 'Unable to create the diagnostics package.';
		} finally {
			downloadingDiagnostics = false;
		}
	}

	async function scrollToHashTarget(): Promise<void> {
		await tick();
		const targetId = window.location.hash.slice(1);
		if (
			![
				'dashboards',
				'backups',
				'storage',
				'access',
				'integrations',
				'notifications',
				'appearance',
				'usage-reporting',
				'runtime-profiles',
				'system',
				'server-settings'
			].includes(targetId)
		)
			return;
		if (
			window.matchMedia('(max-width: 767px)').matches &&
			mobileSettingsFocus(targetId, backupAvailable, false)
		) {
			document.querySelector('[data-mobile-settings-focus]')?.scrollIntoView({ block: 'start' });
			return;
		}
		document.getElementById(targetId)?.scrollIntoView({ block: 'start' });
	}

	async function openServerSettings() {
		if (!config) return;
		runtimeSettingsForm = runtimeSettingsFormFromConfig(config);
		runtimeSettingsError = null;
		runtimeEditor = 'server';
		await tick();
		const runtimeForm = document.getElementById('runtime-settings-form');
		runtimeForm?.scrollIntoView({
			behavior: 'smooth',
			block: 'start'
		});
		runtimeForm?.querySelector<HTMLInputElement>('#server-host')?.focus({ preventScroll: true });
	}

	async function openStorageSettings() {
		if (!config) return;
		runtimeSettingsError = null;
		runtimeEditor = 'storage';
		await tick();
		const storageEditor = document.getElementById('storage-settings-editor');
		storageEditor?.scrollIntoView({ behavior: 'smooth', block: 'start' });
		storageEditor
			?.querySelector<HTMLInputElement>('#recording-location')
			?.focus({ preventScroll: true });
	}

	function closeRuntimeSettings() {
		runtimeEditor = null;
		runtimeSettingsError = null;
		runtimeSettingsForm = emptyRuntimeSettingsForm();
	}

	function parseWholeNumber(
		value: string,
		label: string,
		minimum: number,
		maximum: number
	): number {
		const trimmed = value.trim();
		if (!/^\d+$/.test(trimmed)) {
			throw new Error(`${label} must be a whole number.`);
		}
		const number = Number(trimmed);
		if (!Number.isSafeInteger(number) || number < minimum || number > maximum) {
			throw new Error(`${label} must be between ${minimum} and ${maximum}.`);
		}
		return number;
	}

	function runtimeSettingsUpdate(): SettingsConfigUpdate {
		if (!config) throw new Error('Runtime configuration is unavailable.');
		const host = runtimeSettingsForm.host.trim();
		if (!host || /\s/.test(host)) {
			throw new Error('Host must be a nonempty address or hostname.');
		}
		return {
			host,
			port: parseWholeNumber(runtimeSettingsForm.port, 'Server port', 1, 65_535),
			expected_configuration_revision: config.configuration_revision,
			move_existing_recordings: false,
			storage: { ...config.storage }
		};
	}

	async function saveRuntimeSettings(event: SubmitEvent) {
		event.preventDefault();
		if (savingRuntimeSettings) return;
		let update: SettingsConfigUpdate;
		try {
			update = runtimeSettingsUpdate();
		} catch (cause) {
			runtimeSettingsError =
				cause instanceof Error ? cause.message : 'Server and storage settings are invalid.';
			return;
		}

		const submittedForm = { ...runtimeSettingsForm };
		savingRuntimeSettings = true;
		runtimeSettingsForm = runtimeSettingsFormFromConfig(config!);
		runtimeSettingsError = null;
		try {
			const result = await controlClient.updateRuntimeConfiguration(update);
			config = result.config;
			restartTargetOrigin = restartOrigin(result.config);
			pendingRestart ||= result.restart_required;
			statusMessage = 'Server settings saved.';
			closeRuntimeSettings();
		} catch (cause) {
			runtimeSettingsForm = submittedForm;
			runtimeSettingsError =
				cause instanceof Error ? cause.message : 'Server and storage settings were not saved.';
		} finally {
			savingRuntimeSettings = false;
		}
	}

	async function saveStorageSettings(update: SettingsConfigUpdate) {
		if (savingRuntimeSettings) return;
		savingRuntimeSettings = true;
		runtimeSettingsError = null;
		try {
			const result = await controlClient.updateRuntimeConfiguration(update);
			config = result.config;
			restartTargetOrigin = restartOrigin(result.config);
			pendingRestart ||= result.restart_required;
			pendingStorageMigration = update.move_existing_recordings;
			statusMessage = update.move_existing_recordings
				? 'Storage settings staged. Restart will move existing storage before recording resumes.'
				: 'Storage settings staged. Restart when you are ready to apply them.';
			closeRuntimeSettings();
		} catch (cause) {
			runtimeSettingsError =
				cause instanceof Error ? cause.message : 'Storage settings were not saved.';
		} finally {
			savingRuntimeSettings = false;
		}
	}

	function delay(milliseconds: number): Promise<void> {
		return new Promise((resolve) => window.setTimeout(resolve, milliseconds));
	}

	async function waitForRestart() {
		const targetOrigin = restartTargetOrigin ?? window.location.origin;
		await delay(500);
		for (let attempt = 0; attempt < 40; attempt += 1) {
			try {
				await probeServerOrigin(targetOrigin);
				if (targetOrigin === window.location.origin) {
					window.location.reload();
				} else {
					window.location.assign(new URL('/settings', targetOrigin).toString());
				}
				return;
			} catch {
				await delay(500);
			}
		}
		throw new Error('The server is taking longer than expected to restart.');
	}

	async function applyChanges() {
		if (!restartRequired || restarting) return;
		restarting = true;
		restartError = null;
		try {
			await controlClient.restartServer();
			await waitForRestart();
		} catch (cause) {
			restartError = cause instanceof Error ? cause.message : 'The server did not restart.';
		} finally {
			restarting = false;
		}
	}

	function handleSaveShortcut(event: KeyboardEvent): void {
		if (!(event.metaKey || event.ctrlKey) || event.altKey || event.key.toLowerCase() !== 's')
			return;
		event.preventDefault();
		if (runtimeEditor === 'server') {
			document.querySelector<HTMLFormElement>('#runtime-settings-form')?.requestSubmit();
		} else if (runtimeEditor === 'storage') {
			document.querySelector<HTMLFormElement>('#storage-settings-editor')?.requestSubmit();
		}
	}

	async function restartRecorder() {
		if (restarting) return;
		restarting = true;
		restartError = null;
		statusMessage = null;
		try {
			await controlClient.restartServer();
			await waitForRestart();
		} catch (cause) {
			restartError = cause instanceof Error ? cause.message : 'The server did not restart.';
		} finally {
			restarting = false;
		}
	}

	function mobileSectionClass(target: MobileSettingsRenderTarget): string {
		if (mobileFocus?.renderTarget !== target) return 'max-md:hidden';
		return target === 'access' ? '' : 'max-md:mx-4';
	}

	function mobileFocusTrailing(target: MobileSettingsRenderTarget): string | undefined {
		if (target === 'access') return 'Enforced · identity v1';
		return undefined;
	}
</script>

<svelte:window onkeydowncapture={handleSaveShortcut} />

<svelte:head>
	<title>Settings - KeepPeek</title>
</svelte:head>

<div class="space-y-6">
	<h1 class="hidden text-2xl font-bold tracking-tight md:block">Settings</h1>

	{#if loading}
		<div
			class="min-h-[75vh] max-w-[1310px] 2xl:grid 2xl:max-w-[1526px] 2xl:grid-cols-[12rem_minmax(0,1fr)] 2xl:items-start 2xl:gap-6"
		>
			<aside class="hidden 2xl:block" aria-hidden="true">
				<div class="space-y-2 border-l border-hairline py-1 pl-3">
					<Skeleton class="h-3 w-20" />
					{#each [0, 1, 2, 3, 4, 5, 6] as item (item)}
						<Skeleton class="h-7 w-32" />
					{/each}
				</div>
			</aside>
			<div class="min-w-0 space-y-6">
				{#each [0, 1, 2] as skeleton (skeleton)}
					<Card.Root>
						<Card.Header>
							<Skeleton class="h-5 w-32" />
						</Card.Header>
						<Card.Content class="space-y-3 pb-6">
							<Skeleton class="h-9 w-full" />
							<Skeleton class="h-14 w-full" />
						</Card.Content>
					</Card.Root>
				{/each}
			</div>
		</div>
	{:else if error}
		<Card.Root class="max-w-2xl border-live/40">
			<Card.Header>
				<Card.Title>Settings unavailable</Card.Title>
			</Card.Header>
			<Card.Content class="flex flex-wrap items-center justify-between gap-3 pb-6">
				<p class="text-sm text-live-text">{error}</p>
				<Button variant="outline" class="max-md:min-h-11" onclick={() => void loadSettings()}>
					<RefreshCwIcon />
					Retry
				</Button>
			</Card.Content>
		</Card.Root>
	{:else if config}
		<div
			class="max-w-[1310px] 2xl:grid 2xl:max-w-[1526px] 2xl:grid-cols-[12rem_minmax(0,1fr)] 2xl:items-start 2xl:gap-6"
		>
			<aside class="hidden 2xl:block">
				<div class="sticky top-4 space-y-2">
					<p class="px-3 font-mono text-2xs tracking-caps text-text-faint">ON THIS PAGE</p>
					<nav aria-label="Settings sections" class="space-y-1 border-l border-hairline py-1">
						{#each settingsAnchorSections as section (section.id)}
							<a
								href={`#${section.id}`}
								aria-current={activeSection === section.id ? 'location' : undefined}
								onclick={() => (activeSection = section.id)}
								class="block border-l-2 px-3 py-1.5 text-xs transition-colors focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none {activeSection ===
								section.id
									? 'border-primary font-medium text-foreground'
									: 'border-transparent text-text-muted hover:border-hairline-strong hover:text-foreground'}"
								>{section.label}</a
							>
						{/each}
					</nav>
				</div>
			</aside>
			<div class="min-w-0 space-y-6">
				<div class="md:hidden">
					{#if mobileFocus}
						<div data-mobile-settings-focus>
							<MobileSettingsHeader
								title={mobileFocus.label}
								backHref={resolve('/settings')}
								trailing={mobileFocusTrailing(mobileFocus.renderTarget!)}
							/>
						</div>
					{:else}
						<div class="max-md:pb-6">
							<MobileSettingsIndex {config} {backupAvailable} includeUnbuiltStubs={false} />
						</div>
					{/if}
				</div>

				{#if restartRequired || statusMessage || restartError}
					<div
						class="flex flex-wrap items-center justify-between gap-3 rounded-md border border-border bg-muted/45 px-3 py-2 text-sm {mobileFocus
							? 'max-md:mx-4'
							: 'max-md:hidden'}"
						role="status"
					>
						<p class={restartError ? 'text-live-text' : 'text-muted-foreground'}>
							{restartError ??
								(restarting && (pendingStorageMigration || metadataRestart)
									? 'Restarting KeepPeek. Existing storage moves before recording resumes.'
									: (statusMessage ?? 'Saved changes are ready to apply.'))}
						</p>
						{#if restartRequired}
							<Button size="sm" onclick={applyChanges} disabled={restarting}>
								<RotateCcwIcon class={restarting ? 'animate-spin' : undefined} />
								{restarting
									? pendingStorageMigration || metadataRestart
										? 'Restarting and moving storage'
										: 'Applying changes'
									: pendingStorageMigration || metadataRestart
										? 'Restart and move storage'
										: 'Apply changes'}
							</Button>
						{/if}
					</div>
				{/if}

				<div class={mobileSectionClass('dashboards')}>
					<PeekDashboardSettings controller={controlClient} health={serverHealth} />
				</div>

				<div class={mobileSectionClass('runtime-profiles')}>
					<RuntimeProfilesSection
						cameras={configurationSnapshot?.cameras.map((camera) => camera.camera) ?? []}
						{administrator}
					/>
				</div>

				<Card.Root class="hidden md:grid">
					<Card.Header>
						<Card.Title>Diagnostics</Card.Title>
						<Card.Description>Inspect live server and browser logs.</Card.Description>
						<Card.Action>
							<Button href={resolve('/settings/logs')} variant="outline" size="sm">
								<TerminalIcon />
								View logs
							</Button>
						</Card.Action>
					</Card.Header>
				</Card.Root>

				<div class={mobileSectionClass('storage')}>
					<StorageRetentionSection
						{config}
						health={serverHealth}
						healthError={serverHealthError}
						onedit={() => void openStorageSettings()}
					/>
					{#if runtimeEditor === 'storage'}
						<div class="mt-4">
							<StorageSettingsEditor
								preRecordingSupported={capabilities.supports('keeppeek.recording.pre-roll.v1')}
								{config}
								health={serverHealth}
								saving={savingRuntimeSettings}
								error={runtimeSettingsError}
								oncancel={closeRuntimeSettings}
								onsave={saveStorageSettings}
							/>
						</div>
					{/if}
					{#if administrator}
						<NamedVolumesSection
							onpendingchange={(pending) => (metadataRestart = pending)}
							{config}
							controller={controlClient}
							disabled={savingRuntimeSettings || runtimeEditor !== null}
							onsaved={(result) => {
								config = result.config;
								pendingRestart ||= result.restart_required;
							}}
						/>
						{#if capabilities.supports('keeppeek.local-archive.v1')}
							<ArchiveSection
								{config}
								retentionAvailable={capabilities.supports('keeppeek.local-archive-retention.v1')}
								controller={controlClient}
								disabled={savingRuntimeSettings || runtimeEditor !== null}
								onsaved={(result) => {
									config = result.config;
									pendingRestart ||= result.restart_required;
								}}
							/>
						{/if}
					{/if}
				</div>

				<div class={mobileSectionClass('backups')}>
					<BackupRestoreSection controller={controlClient} onrestart={restartRecorder} />
				</div>

				<div
					class="{mobileSectionClass('access')} {mobileFocus?.id === 'access'
						? 'max-md:pb-20'
						: ''}"
				>
					<AccessSection
						controller={controlClient}
						onrevealaccesskey={() => controlClient.revealAccessKey()}
						onrotateaccesskey={() => controlClient.rotateAccessKey()}
					/>
					{#if administrator && capabilities.supports(capabilityActions.manageGuestLinks.capability)}
						<GuestSharingSection controller={controlClient} />
					{/if}
				</div>

				{#if mobileFocus?.id === 'access'}
					<MobileSettingsActionBar
						action="New token"
						capability="keeppeek.identity.v1"
						onaction={beginMobileAccessCredential}
					/>
				{/if}

				<div class={mobileSectionClass('integrations')}>
					<IntegrationsSection {administrator} />
				</div>

				<div class={mobileSectionClass('notifications')}>
					<NotificationsSection />
				</div>

				<div class={mobileSectionClass('appearance')}>
					<AppearanceSystemSection
						health={serverHealth}
						healthError={serverHealthError}
						{catalogInfo}
						{restarting}
						{downloadingDiagnostics}
						{diagnosticsError}
						recordingMaintenanceSupported={capabilities.supports(
							'keeppeek.recording-maintenance.v1'
						)}
						canManageAccess={administrator}
						{updatePolicyBusy}
						applyUpdateBusy={effectiveApplyUpdateBusy}
						{updatePollTimedOut}
						{updatePolicyFeedback}
						{applyUpdateFeedback}
						onrestart={() => void restartRecorder()}
						ondownloaddiagnostics={exportDiagnostics}
						oncheckupdates={checkForUpdates}
						onSetUpdatePolicy={saveUpdatePolicy}
						onApplyUpdate={applyPendingUpdate}
					/>
					{#if administrator && capabilities.supports(usageReportingCapability)}
						<div class="mt-6">
							<UsageReportingSettings controller={controlClient.usageReporting} />
						</div>
					{/if}
				</div>

				<form
					id="runtime-settings-form"
					class="scroll-mt-4 space-y-4 {runtimeEditor === 'server'
						? 'block max-md:mx-4 max-md:pb-6'
						: `${mobileSectionClass('server-settings')} max-md:pb-6`}"
					onsubmit={saveRuntimeSettings}
				>
					<fieldset disabled={savingRuntimeSettings} class="contents">
						<div class="max-w-2xl">
							<Card.Root id="server-settings">
								<Card.Header>
									<Card.Title>Server</Card.Title>
									{#if runtimeEditor !== 'server'}
										<Card.Action>
											<Button
												variant="outline"
												size="sm"
												class="max-md:min-h-11"
												onclick={() => void openServerSettings()}
											>
												<PencilIcon />
												Edit server
											</Button>
										</Card.Action>
									{/if}
								</Card.Header>
								<Card.Content class="pb-6">
									{#if runtimeEditor === 'server'}
										<div class="grid gap-4">
											<label class="grid gap-1.5 text-sm font-medium" for="server-host">
												Host
												<Input
													id="server-host"
													bind:value={runtimeSettingsForm.host}
													autocomplete="off"
												/>
											</label>
											<label class="grid gap-1.5 text-sm font-medium" for="server-port">
												Port
												<Input
													id="server-port"
													bind:value={runtimeSettingsForm.port}
													inputmode="numeric"
													autocomplete="off"
												/>
											</label>
										</div>
									{:else}
										<dl class="space-y-3 text-sm">
											<div class="flex justify-between gap-4">
												<dt class="text-muted-foreground">Host</dt>
												<dd class="text-right">{config.host}</dd>
											</div>
											<Separator />
											<div class="flex justify-between gap-4">
												<dt class="text-muted-foreground">Port</dt>
												<dd>{config.port}</dd>
											</div>
											<Separator />
											<div class="flex justify-between gap-4">
												<dt class="text-muted-foreground">Running cameras</dt>
												<dd>{config.camera_count}</dd>
											</div>
										</dl>
									{/if}
								</Card.Content>
							</Card.Root>
						</div>
					</fieldset>
					{#if runtimeEditor === 'server'}
						{#if savingRuntimeSettings}
							<SettingsApplyingState
								fieldLabel="Server port"
								confirmedValue={String(config?.port ?? '')}
								actionLabel="Applying server settings"
								lockLabel="Fields locked until server responds"
								detail="Confirmed values remain visible and fields stay locked until the server responds."
								class="rounded-sm border border-activity/45"
							/>
						{/if}
						{#if runtimeSettingsError}
							<p class="text-sm text-live-text" role="alert">{runtimeSettingsError}</p>
						{/if}
						<div class="flex flex-wrap justify-end gap-2">
							<Button
								variant="outline"
								class="max-md:min-h-11"
								onclick={closeRuntimeSettings}
								disabled={savingRuntimeSettings}>Cancel</Button
							>
							<Button type="submit" class="max-md:min-h-11" disabled={savingRuntimeSettings}>
								{#if !savingRuntimeSettings}<SaveIcon />{:else}<RefreshCwIcon
										class="animate-spin"
									/>{/if}
								{savingRuntimeSettings ? 'Saving' : 'Save server settings'}
							</Button>
						</div>
					{/if}
				</form>
			</div>
		</div>
	{/if}
</div>
