<script lang="ts">
	import { beforeNavigate, goto } from '$app/navigation';
	import { version as uiBuildVersion } from '$app/env';
	import { onDestroy, onMount } from 'svelte';
	import type { Snippet } from 'svelte';
	import * as Tooltip from '$lib/components/ui/tooltip/index.js';
	import EyeIcon from '@lucide/svelte/icons/eye';
	import ArchiveIcon from '@lucide/svelte/icons/archive';
	import SettingsIcon from '@lucide/svelte/icons/settings';
	import ActivityIcon from '@lucide/svelte/icons/activity';
	import CameraIcon from '@lucide/svelte/icons/camera';
	import ScanLineIcon from '@lucide/svelte/icons/scan-line';
	import MoonIcon from '@lucide/svelte/icons/moon';
	import LogOutIcon from '@lucide/svelte/icons/log-out';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import SunIcon from '@lucide/svelte/icons/sun';
	import ShieldAlertIcon from '@lucide/svelte/icons/shield-alert';
	import BellOffIcon from '@lucide/svelte/icons/bell-off';
	import { resolve } from '$app/paths';
	import { mcpAccessCapability } from '$lib/control-client-mcp-access';
	import { page } from '$app/state';
	import { setLivePeer } from '$lib/stream-peer-context';
	import { setCapabilityState } from '$lib/capability-context';
	import { setControlClient } from '$lib/control-context';
	import { setAppearanceState } from '$lib/appearance-context';
	import { setPeekViewState } from '$lib/peek-view-context.svelte';
	import { browserLogStore, initializeBrowserLogging } from '$lib/browser-logs';
	import { createReportSession } from '$lib/report-session.svelte';
	import { createRemoteReportTransport } from '$lib/report-transport';
	import { provideReportContext } from '$lib/report-context';
	import { isAdministratorVerificationWindow } from '$lib/external-authentication.svelte';
	import BrandMark from '$lib/components/BrandMark.svelte';
	import MobileNavigation from '$lib/components/MobileNavigation.svelte';
	import MobileSettingsHeader from '$lib/components/MobileSettingsHeader.svelte';
	import PeekPage from '../../routes/+page.svelte';
	import {
		isKeyboardTypingTarget,
		keyboardDestinations,
		resolveGlobalKeyboardAction,
		type KeyboardOverlayMode
	} from '$lib/keyboard-shortcuts';
	import { workspaceAccessChanged, type AccessConnectionState } from '$lib/access';
	import { isBatterySleeping } from '$lib/peek-camera';
	import type { ReportingAuditPayload, ReportingStatus, ServerHealthResponse } from '$lib/types';
	import { setShellHealthPublisher } from '$lib/shell-health-context';
	import {
		createUiUpdateMonitor,
		type UiUpdateMonitor,
		type UiUpdatePending
	} from '$lib/ui-version';

	const verificationWindow =
		typeof window !== 'undefined' &&
		isAdministratorVerificationWindow(new URL(window.location.href));
	const closeBrowserLogging = verificationWindow ? () => {} : initializeBrowserLogging();
	onDestroy(closeBrowserLogging);
	const shellHealthRefreshIntervalMs = 5_000;
	const localReconnectDelaysMs = [150, 600, 1_500, 3_000, 5_000] as const;

	let { children }: { children: Snippet } = $props();
	const controlClient = setControlClient();
	const livePeer = setLivePeer({
		create: (offer, previous) => controlClient.createWebRtcSession(offer, previous),
		delete: (sessionId, options) => controlClient.deleteWebRtcSession(sessionId, options)
	});
	const peekViewState = setPeekViewState();
	const appearance = setAppearanceState();
	const capabilities = setCapabilityState();
	let accessState = $state.raw<AccessConnectionState>({
		status: 'checking',
		session: null,
		message: null,
		generation: 0
	});
	let workspaceRevision = $state(0);
	let hadLocalSession = $state(false);
	let recovering = $derived(accessState.status === 'checking' && accessState.session !== null);
	let initialChecking = $derived(accessState.status === 'checking' && accessState.session === null);
	let localSessionInterrupted = $derived.by(() => {
		if (accessState.status !== 'error') return false;
		const status = controlClient.externalAuthentication?.errorStatus ?? null;
		if (status === 401 || status === 403 || status === 426 || status === 429) return false;
		return hadLocalSession || controlClient.externalAuthentication?.session?.local === true;
	});
	let localReconnectAttempt = 0;
	let localReconnectInFlight = false;
	let hadAuthenticatedSession = false;
	let uiUpdatePending = $state.raw<UiUpdatePending | null>(null);
	let uiUpdateMonitor: UiUpdateMonitor | null = null;
	function sendReportAudit(payload: ReportingAuditPayload): void {
		if (accessState.status !== 'authenticated' || accessState.session?.role !== 'administrator') {
			return;
		}
		void controlClient.recordReportingAudit(payload).catch(() => undefined);
	}
	const reportSession = createReportSession(controlClient, browserLogStore, sendReportAudit);
	let reportOpen = $state(false);
	let reportingStatus = $state.raw<ReportingStatus | null>(null);
	let reportingConfig = $derived.by(() => {
		if (
			!reportingStatus?.configured ||
			!reportingStatus.origin ||
			!reportingStatus.retention_days
		) {
			return undefined;
		}
		try {
			return {
				transport: createRemoteReportTransport(
					reportingStatus.origin,
					(manifest, idempotencyKey, signal) =>
						controlClient.createReportingGrant(idempotencyKey, manifest, signal)
				),
				retentionDays: reportingStatus.retention_days
			};
		} catch {
			return undefined;
		}
	});
	$effect(() => {
		if (
			!reportOpen ||
			accessState.status !== 'authenticated' ||
			accessState.session?.role !== 'administrator'
		) {
			return;
		}
		const controller = new AbortController();
		void controlClient
			.getReportingStatus(controller.signal)
			.then((status) => {
				if (!controller.signal.aborted) reportingStatus = status;
			})
			.catch(() => {
				if (!controller.signal.aborted) reportingStatus = null;
			});
		return () => controller.abort();
	});
	provideReportContext({
		session: reportSession,
		show: () => {
			reportOpen = true;
		},
		authorized: () =>
			accessState.status === 'authenticated' && accessState.session?.role === 'administrator'
	});

	let keyboardOverlay = $state<KeyboardOverlayMode>(null);
	let KeyboardOverlayComponent = $state.raw<
		typeof import('$lib/components/KeyboardOverlay.svelte').default | null
	>(null);
	let keyboardOverlayLoadStarted = false;
	let ReportBugWorkflowComponent = $state.raw<
		typeof import('$lib/components/ReportBugWorkflow.svelte').default | null
	>(null);
	let reportWorkflowLoadStarted = false;
	let keyboardReady = $state(false);
	let navigationChordPending = $state(false);
	let railFocusIndex = $state(0);
	let railPathname = '';
	let navigationChordTimer: ReturnType<typeof setTimeout> | null = null;
	let shellHealth = $state.raw<ServerHealthResponse | null>(null);
	let shellProfileId = $state<string | null>();
	const shellProfileLabel = $derived(
		shellProfileId === undefined ? 'Pending' : (shellProfileId ?? 'Base')
	);
	let shellDegradedCameras = $state<number | null>(null);
	let shellHealthRequestVersion = 0;
	setShellHealthPublisher((health) => (shellHealth = health));
	$effect(() => {
		if (accessState.status !== 'authenticated') {
			appearance.syncServerTimeZone(null);
			return;
		}
		if (shellHealth?.system) {
			appearance.syncServerTimeZone(shellHealth.system.timezone_name ?? null);
			uiUpdateMonitor?.observeSupervisor(shellHealth.system.supervisor);
		}
	});
	let shellStatusIndicators = $derived.by(() => {
		if (shellHealth === null) {
			return [
				{ id: 'server', value: '—/1', label: 'Server health unavailable', tone: 'bg-text-faint' },
				{ id: 'cameras', value: '—/—', label: 'Camera health unavailable', tone: 'bg-text-faint' },
				{
					id: 'recording',
					value: '—/—',
					label: 'Recording health unavailable',
					tone: 'bg-text-faint'
				},
				{ id: 'clients', value: '—/—', label: 'Client health unavailable', tone: 'bg-text-faint' }
			];
		}
		const totals = shellHealth.totals;
		const sleepingCameras = shellHealth.cameras.filter(
			(camera) =>
				isBatterySleeping(camera) &&
				camera.state === 'stopped' &&
				camera.dimensions?.transport_connected !== true
		).length;
		const readyCameras = Math.min(
			totals.configured_cameras,
			totals.connected_cameras + sleepingCameras
		);
		const camerasLabel =
			sleepingCameras > 0
				? `Cameras connected: ${totals.connected_cameras} of ${totals.configured_cameras} (${sleepingCameras} sleeping)`
				: `Cameras connected: ${totals.connected_cameras} of ${totals.configured_cameras}`;
		const activeSessions = shellHealth.webrtc.active_sessions;
		const clientSessions = shellHealth.webrtc.browser_sessions;
		return [
			{
				id: 'server',
				value: '1/1',
				label: `Server ${shellHealth.status}`,
				tone:
					shellHealth.status === 'healthy'
						? 'bg-healthy'
						: shellHealth.status === 'degraded'
							? 'bg-activity'
							: 'bg-live'
			},
			{
				id: 'cameras',
				value: `${totals.connected_cameras}/${totals.configured_cameras}`,
				label: camerasLabel,
				tone: ratioTone(readyCameras, totals.configured_cameras)
			},
			{
				id: 'recording',
				value: `${totals.recording_cameras}/${totals.recording_requested_cameras}`,
				label: `Cameras recording: ${totals.recording_cameras} of ${totals.recording_requested_cameras} requested`,
				tone: ratioTone(totals.recording_cameras, totals.recording_requested_cameras)
			},
			{
				id: 'clients',
				value: `${clientSessions}/${activeSessions}`,
				label: `Client sessions: ${clientSessions} of ${activeSessions} active WebRTC sessions`,
				tone: ratioTone(clientSessions, activeSessions)
			}
		];
	});

	function ratioTone(value: number, total: number): string {
		if (total === 0 || value >= total) return 'bg-healthy';
		if (value === 0) return 'bg-live';
		return 'bg-activity';
	}

	$effect(() => {
		if (keyboardOverlay === null || keyboardOverlayLoadStarted) return;
		keyboardOverlayLoadStarted = true;
		void import('$lib/components/KeyboardOverlay.svelte').then(
			({ default: component }) => {
				KeyboardOverlayComponent = component;
			},
			() => {
				keyboardOverlayLoadStarted = false;
			}
		);
	});

	$effect(() => {
		if (
			!administrator ||
			(!reportOpen && reportSession.phase === 'idle') ||
			reportWorkflowLoadStarted
		)
			return;
		reportWorkflowLoadStarted = true;
		void import('$lib/components/ReportBugWorkflow.svelte').then(
			({ default: component }) => {
				ReportBugWorkflowComponent = component;
			},
			() => {
				reportWorkflowLoadStarted = false;
			}
		);
	});

	$effect(() => {
		if (accessState.status !== 'authenticated') {
			shellHealth = null;
			return;
		}
		if (
			page.url.pathname === '/' ||
			page.url.pathname === '/viewer' ||
			page.url.pathname === '/system-health'
		)
			return;
		const controller = new AbortController();
		const requestVersion = ++shellHealthRequestVersion;
		let inFlight = false;
		const refresh = async () => {
			if (inFlight) return;
			inFlight = true;
			try {
				const health = await controlClient.getHealth(controller.signal);
				if (!controller.signal.aborted && requestVersion === shellHealthRequestVersion) {
					shellHealth = health;
				}
			} catch {
				if (!controller.signal.aborted && requestVersion === shellHealthRequestVersion) {
					shellHealth = null;
				}
			} finally {
				inFlight = false;
			}
		};
		const onVisibility = () => {
			if (document.visibilityState === 'visible') void refresh();
		};
		document.addEventListener('visibilitychange', onVisibility);
		void refresh();
		const timer = window.setInterval(() => {
			if (document.visibilityState === 'visible') void refresh();
		}, shellHealthRefreshIntervalMs);
		return () => {
			document.removeEventListener('visibilitychange', onVisibility);
			controller.abort();
			window.clearInterval(timer);
		};
	});

	function reconnectLocalSession(resetAttempts = false): void {
		if (resetAttempts) localReconnectAttempt = 0;
		if (localReconnectInFlight) return;
		localReconnectInFlight = true;
		void controlClient
			.checkAccess()
			.catch(() => undefined)
			.finally(() => {
				localReconnectInFlight = false;
			});
	}

	function handleAccessStateChange(state: AccessConnectionState): void {
		const wasAuthenticated = accessState.status === 'authenticated';
		const previousPrincipalId = accessState.session?.principalId ?? null;
		const previous = accessState;
		const authorityChanged = workspaceAccessChanged(previous, state.session, state.cameraSourceIds);
		if (authorityChanged) workspaceRevision += 1;
		if (
			state.session?.local === true ||
			controlClient.externalAuthentication?.session?.local === true
		) {
			hadLocalSession = true;
		} else if (
			state.session?.local === false ||
			controlClient.externalAuthentication?.session?.local === false
		) {
			hadLocalSession = false;
		}
		if (state.status === 'authenticated') localReconnectAttempt = 0;
		accessState = state;
		if (!state.session || authorityChanged) {
			if (previous.session) void livePeer.close().catch(() => undefined);
			peekViewState.reset();
		} else if (
			state.status === 'authenticated' &&
			previous.session &&
			(state.cameraSourceIds?.length ?? 0) > (previous.cameraSourceIds?.length ?? 0)
		) {
			void peekViewState.refreshCameraInventory(controlClient);
		}
		if (
			state.status !== 'authenticated' ||
			!previous.session ||
			authorityChanged ||
			state.session?.role !== 'administrator'
		) {
			reportSession.cancel();
			reportOpen = false;
			reportingStatus = null;
		}
		const authenticated = state.status === 'authenticated';
		if (authenticated) {
			if (hadAuthenticatedSession && !wasAuthenticated) {
				void uiUpdateMonitor?.check({ force: true });
			}
			hadAuthenticatedSession = true;
		}
		if (authenticated && (!wasAuthenticated || previousPrincipalId !== state.session?.principalId))
			livePeer.resumeRecovery();
		if (
			wasAuthenticated !== authenticated ||
			previousPrincipalId !== (state.session?.principalId ?? null)
		) {
			void connectRuntimeProfileStatus(authenticated);
		}
	}

	function canAutoReloadForUpdate(): boolean {
		if (isKeyboardTypingTarget(document.activeElement)) return false;
		return !document.querySelector('dialog[open]:not([data-workspace-recovery-dialog])');
	}

	beforeNavigate((navigation) => {
		if (!uiUpdatePending || !navigation.to || navigation.willUnload) return;
		if (uiUpdateMonitor?.navigateForUpdate(navigation.to.url.href)) {
			navigation.cancel();
		}
	});

	function attachUiUpdateMonitor(): () => void {
		let reloadStorage: Storage | null = null;
		try {
			reloadStorage = window.sessionStorage;
		} catch {
			reloadStorage = null;
		}
		uiUpdateMonitor = createUiUpdateMonitor({
			currentVersion: uiBuildVersion,
			storage: reloadStorage,
			reload: () => window.location.reload(),
			navigate: (href) => window.location.assign(href),
			canAutoReload: canAutoReloadForUpdate,
			onPendingChange: (pending) => {
				uiUpdatePending = pending;
			}
		});
		const onDocumentVisible = () => {
			if (document.visibilityState === 'visible') void uiUpdateMonitor?.check();
		};
		const onPreloadError = (event: Event) => {
			event.preventDefault();
			void uiUpdateMonitor?.handlePreloadError();
		};
		document.addEventListener('visibilitychange', onDocumentVisible);
		window.addEventListener('vite:preloadError', onPreloadError);
		return () => {
			document.removeEventListener('visibilitychange', onDocumentVisible);
			window.removeEventListener('vite:preloadError', onPreloadError);
			uiUpdateMonitor?.dispose();
			uiUpdateMonitor = null;
		};
	}

	onMount(() => {
		if (verificationWindow) return;
		const closeUiUpdateMonitor = attachUiUpdateMonitor();
		const closeAppearance = appearance.initialize();
		const closeCapabilities = controlClient.onCapabilities((capabilityIds) => {
			capabilities.updateAdvertised(capabilityIds);
		});
		const closeMcpAccessState =
			controlClient.mcpAccess?.onStateChange((next) => {
				if (!next.enabled || next.longEnabledWarningSilenced) {
					clearMcpIssueFromShellHealth();
				} else {
					void refreshShellHealthAfterMcpAction();
				}
				mcpBannerError = null;
			}) ?? (() => {});
		const closeAccessState = controlClient.onAccessState(handleAccessStateChange);
		void controlClient.checkAccess().catch(() => undefined);
		const close = () => {
			reportSession.cancel();
			reportOpen = false;
			livePeer.closeOnPageHide();
			controlClient.closeOnPageHide();
		};
		keyboardReady = true;
		window.addEventListener('keydown', handleGlobalKeyboard, { capture: true });
		window.addEventListener('pagehide', close);
		return () => {
			clearNavigationChord();
			closeUiUpdateMonitor();
			closeAppearance();
			closeCapabilities();
			closeMcpAccessState();
			closeAccessState();
			profileWatchGeneration++;
			if (closeProfileActiveWatch) void closeProfileActiveWatch().catch(() => undefined);
			window.removeEventListener('keydown', handleGlobalKeyboard, { capture: true });
			window.removeEventListener('pagehide', close);
			close();
		};
	});

	$effect(() => {
		if (!localSessionInterrupted) return;
		const currentAccessState = accessState;
		void currentAccessState;
		let cancelled = false;
		let timer: ReturnType<typeof setTimeout> | null = null;
		const clearPendingTimer = () => {
			if (timer === null) return;
			clearTimeout(timer);
			timer = null;
		};
		const attemptReconnect = (resetAttempts: boolean) => {
			if (cancelled || document.visibilityState === 'hidden') return;
			clearPendingTimer();
			reconnectLocalSession(resetAttempts);
		};
		const onResumeSignal = () => {
			attemptReconnect(true);
		};
		document.addEventListener('visibilitychange', onResumeSignal);
		window.addEventListener('online', onResumeSignal);
		if (
			document.visibilityState !== 'hidden' &&
			localReconnectAttempt < localReconnectDelaysMs.length
		) {
			const delayMs = localReconnectDelaysMs[localReconnectAttempt++]!;
			timer = setTimeout(() => attemptReconnect(false), delayMs);
		}
		return () => {
			cancelled = true;
			clearPendingTimer();
			document.removeEventListener('visibilitychange', onResumeSignal);
			window.removeEventListener('online', onResumeSignal);
		};
	});

	$effect(() => {
		if (initialChecking || localSessionInterrupted) {
			document.title = 'KeepPeek';
		}
	});

	let closeProfileActiveWatch: (() => Promise<void>) | undefined;
	let profileWatchGeneration = 0;

	async function connectRuntimeProfileStatus(connected: boolean): Promise<void> {
		const generation = ++profileWatchGeneration;
		if (closeProfileActiveWatch) void closeProfileActiveWatch().catch(() => undefined);
		closeProfileActiveWatch = undefined;
		shellProfileId = undefined;
		shellDegradedCameras = null;
		if (!connected) return;
		try {
			const watch = await controlClient.runtimeProfiles.watchShellProfile((id, degraded) => {
				if (generation !== profileWatchGeneration) return;
				shellProfileId = id;
				shellDegradedCameras = degraded;
			});
			if (generation !== profileWatchGeneration) await watch.close();
			else closeProfileActiveWatch = () => watch.close();
		} catch {
			if (generation === profileWatchGeneration) {
				shellProfileId = undefined;
				shellDegradedCameras = null;
			}
		}
	}

	function toggleTheme() {
		appearance.toggleEffectiveTheme();
	}

	function clearNavigationChord(): void {
		navigationChordPending = false;
		if (navigationChordTimer !== null) clearTimeout(navigationChordTimer);
		navigationChordTimer = null;
	}

	function beginNavigationChord(): void {
		clearNavigationChord();
		navigationChordPending = true;
		navigationChordTimer = setTimeout(clearNavigationChord, 1_500);
	}

	function visibleSearchInput(): HTMLInputElement | null {
		return (
			[
				...document.querySelectorAll<HTMLInputElement>(
					'input[type="search"], input[placeholder^="Search"]'
				)
			]
				.filter((input) => !input.disabled)
				.find((input) => {
					const bounds = input.getBoundingClientRect();
					return bounds.width > 0 && bounds.height > 0;
				}) ?? null
		);
	}

	function lockWorkspace(dialog: HTMLDialogElement) {
		// A native modal also locks portaled controls and dialogs already in the top layer.
		const previous = document.activeElement;
		dialog.showModal();
		return () => {
			dialog.close();
			queueMicrotask(() => {
				if (previous instanceof HTMLElement && previous.isConnected) {
					previous.focus({ preventScroll: true });
				}
			});
		};
	}

	function handleGlobalKeyboard(event: KeyboardEvent): void {
		if (recovering) {
			if (event.key === 'Escape') event.preventDefault();
			event.stopImmediatePropagation();
			return;
		}
		if (accessState.status !== 'authenticated') return;
		const action = resolveGlobalKeyboardAction(event, {
			overlay: keyboardOverlay,
			navigationPending: navigationChordPending,
			typing: isKeyboardTypingTarget(event.target)
		});
		if (!action) return;
		if (action.type === 'focus-search') {
			const input = visibleSearchInput();
			if (!input) return;
			event.preventDefault();
			event.stopImmediatePropagation();
			input.focus();
			input.select();
			return;
		}
		event.preventDefault();
		event.stopImmediatePropagation();
		if (action.type === 'start-navigation') {
			beginNavigationChord();
			return;
		}
		clearNavigationChord();
		if (action.type === 'cancel-navigation') return;
		if (action.type === 'open-help') {
			keyboardOverlay = 'help';
			return;
		}
		if (action.type === 'open-commands') {
			keyboardOverlay = 'commands';
			return;
		}
		if (action.type === 'close-overlay') {
			keyboardOverlay = null;
			return;
		}
		keyboardOverlay = null;
		void goto(action.href);
	}

	function navigateFromKeyboard(href: string): void {
		keyboardOverlay = null;
		clearNavigationChord();
		void goto(href);
	}

	function moveRailFocus(event: KeyboardEvent, currentIndex: number): void {
		if (event.key !== 'ArrowDown' && event.key !== 'ArrowUp') return;
		event.preventDefault();
		const count = 1 + navigation.length + (administrator ? 1 : 0);
		railFocusIndex =
			event.key === 'ArrowDown' ? (currentIndex + 1) % count : (currentIndex - 1 + count) % count;
		document.querySelector<HTMLElement>(`[data-shell-rail-link="${railFocusIndex}"]`)?.focus();
	}

	const allNavigation = [
		{ href: '/viewer', label: 'Peek', icon: EyeIcon, paths: ['/viewer'], administrator: false },
		{
			href: '/keep',
			label: 'Keep',
			icon: ArchiveIcon,
			paths: ['/keep', '/recordings'],
			administrator: false
		},
		{
			href: '/events',
			label: 'Events',
			icon: ScanLineIcon,
			paths: ['/events', '/activity'],
			administrator: false
		},
		{
			href: '/cameras',
			label: 'Cameras',
			icon: CameraIcon,
			paths: ['/cameras', '/camera'],
			administrator: true
		},
		{
			href: '/system-health',
			label: 'Health',
			icon: ActivityIcon,
			paths: ['/system-health'],
			administrator: true
		}
	] as const;
	let administrator = $derived(accessState.session?.role === 'administrator');
	let navigation = $derived(allNavigation.filter((item) => administrator || !item.administrator));
	let mcpLongEnabledIssue = $derived(
		administrator
			? (shellHealth?.issues.find(
					(issue) => issue.scope === 'mcp' && issue.severity === 'warning'
				) ?? null)
			: null
	);
	let mcpAccessSupported = $derived(capabilities.supports(mcpAccessCapability));
	let mcpBannerHumanControlAllowed = $derived(
		accessState.session?.local === true ||
			accessState.session?.authentication?.method === 'trusted-local' ||
			accessState.session?.authentication?.method === 'oidc' ||
			accessState.session?.authentication?.method === 'proxy'
	);
	let mcpBannerBusy = $state<'disable' | 'silence' | null>(null);
	let mcpBannerError = $state<string | null>(null);

	function clearMcpIssueFromShellHealth(): void {
		if (!shellHealth) return;
		shellHealth = {
			...shellHealth,
			issues: shellHealth.issues.filter((issue) => issue.scope !== 'mcp')
		};
	}

	async function refreshShellHealthAfterMcpAction(): Promise<void> {
		try {
			shellHealth = await controlClient.getHealth();
		} catch {
			clearMcpIssueFromShellHealth();
		}
	}

	async function handleMcpBannerAction(action: 'disable' | 'silence'): Promise<void> {
		if (!administrator || !mcpAccessSupported || mcpBannerBusy !== null) return;
		mcpBannerBusy = action;
		mcpBannerError = null;
		try {
			const current = await controlClient.mcpAccess.getState();
			if (action === 'disable') {
				await controlClient.mcpAccess.setEnabled(false, false, current.configurationRevision);
			} else {
				await controlClient.mcpAccess.silenceLongEnabledWarning(current.configurationRevision);
			}
			clearMcpIssueFromShellHealth();
			void refreshShellHealthAfterMcpAction();
		} catch (cause) {
			mcpBannerError =
				cause instanceof Error
					? cause.message
					: action === 'disable'
						? 'Unable to disable MCP access.'
						: 'Unable to silence the MCP warning.';
		} finally {
			mcpBannerBusy = null;
		}
	}

	function matchesRoute(paths: readonly string[], pathname: string): boolean {
		return paths.some((path) =>
			path === '/' ? pathname === path : pathname === path || pathname.startsWith(`${path}/`)
		);
	}

	const primaryRoutes = new Set([
		'/',
		'/viewer',
		'/keep',
		'/recordings',
		'/events',
		'/cameras',
		'/system-health'
	]);
	let settingsActive = $derived(page.url.pathname.startsWith('/settings'));
	let settingsPageActive = $derived(page.url.pathname === '/settings');
	let settingsIndexActive = $derived(settingsPageActive && page.url.hash.length === 0);
	let dashboardActive = $derived(page.url.pathname === '/');
	let viewerActive = $derived(page.url.pathname === '/viewer');
	let liveViewActive = $derived(dashboardActive || viewerActive);
	$effect(() => {
		if (verificationWindow || accessState.status !== 'authenticated' || !liveViewActive) return;
		return livePeer.hold();
	});
	let primaryViewActive = $derived(primaryRoutes.has(page.url.pathname));
	let setupActive = $derived(page.url.pathname === '/setup');
	let mobileCameraWizardActive = $derived(page.url.pathname === '/cameras/new');
	let mobileCameraDetailActive = $derived(page.url.pathname === '/camera');
	let healthOverviewActive = $derived(page.url.pathname === '/system-health');
	let cameraDiagnosisActive = $derived(page.url.pathname.startsWith('/system-health/camera/'));
	let mobileSettingsActionActive = $derived(settingsActive && page.url.hash === '#access');
	let mobileFocusedActionActive = $derived(
		mobileSettingsActionActive || cameraDiagnosisActive || mobileCameraWizardActive
	);
	let mobileRouteOwnsBottom = $derived(mobileFocusedActionActive || mobileCameraDetailActive);
	let currentRoute = $derived(
		setupActive
			? { label: 'First run' }
			: dashboardActive
				? { label: 'Dashboard' }
				: settingsActive
					? { label: 'Settings' }
					: page.url.pathname === '/camera'
						? { label: 'Camera' }
						: page.url.pathname === '/activity'
							? { label: 'Activity' }
							: (navigation.find((item) => matchesRoute(item.paths, page.url.pathname)) ??
								navigation[0])
	);
	const healthNavigation = allNavigation[4];
	let healthActive = $derived(matchesRoute(healthNavigation.paths, page.url.pathname));

	$effect(() => {
		if (accessState.status !== 'authenticated' || administrator) return;
		if (
			['/settings', '/cameras', '/system-health', '/setup', '/recordings/maintenance'].some(
				(pathname) => page.url.pathname === pathname || page.url.pathname.startsWith(`${pathname}/`)
			)
		) {
			void goto(resolve('/'));
		}
	});

	$effect(() => {
		const pathname = page.url.pathname;
		if (pathname === railPathname) return;
		railPathname = pathname;
		railFocusIndex = dashboardActive
			? 0
			: settingsActive && administrator
				? navigation.length + 1
				: Math.max(1, navigation.findIndex((item) => matchesRoute(item.paths, pathname)) + 1);
	});

	$effect.pre(() => {
		if (
			verificationWindow ||
			accessState.status !== 'authenticated' ||
			page.url.pathname !== '/system-health'
		)
			return;
		return livePeer.hold();
	});

	function returnToDashboard(event: MouseEvent): void {
		if (!viewerActive || event.defaultPrevented || event.button !== 0) return;
		if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
		const anchor = event.currentTarget;
		if (!(anchor instanceof HTMLAnchorElement)) return;
		if (anchor.hasAttribute('download') || (anchor.target && anchor.target !== '_self')) return;
		if (anchor.hasAttribute('data-sveltekit-reload')) return;
		const destination = new URL(anchor.href);
		if (destination.origin !== page.url.origin || destination.pathname !== resolve('/')) return;
		if (destination.search || destination.hash) return;
		// The ready wall must not wait for the link router's repaint fallback before navigation starts.
		event.preventDefault();
		void goto(resolve('/'));
	}
</script>

{#if verificationWindow}
	{#await import('$lib/components/AdministratorVerificationWindow.svelte') then { default: AdministratorVerificationWindow }}
		<AdministratorVerificationWindow />
	{/await}
{:else if accessState.status === 'authenticated' || recovering}
	{#if recovering}
		<dialog
			data-workspace-recovery-dialog
			{@attach lockWorkspace}
			aria-label="Checking access"
			oncancel={(event) => event.preventDefault()}
			class="m-auto rounded-md border border-hairline bg-background p-4 text-sm text-foreground shadow-lg backdrop:bg-black/40"
		>
			<p role="status">Reconnecting. Checking access…</p>
		</dialog>
	{/if}
	{#if controlClient.externalAuthentication.error}
		<p
			role="alert"
			class="fixed top-0 right-0 z-50 max-w-sm border border-destructive bg-background p-4 text-sm text-live-text"
		>
			{controlClient.externalAuthentication.error}
		</p>
	{/if}
	{#if administrator && ReportBugWorkflowComponent}
		<ReportBugWorkflowComponent
			session={reportSession}
			bind:open={reportOpen}
			reporting={reportingConfig}
			onaudit={sendReportAudit}
		/>
	{/if}
	<Tooltip.Provider delayDuration={0}>
		<div
			inert={recovering}
			aria-busy={recovering}
			data-keyboard-ready={keyboardReady}
			class="min-h-svh bg-background text-foreground md:grid md:grid-cols-[64px_minmax(0,1fr)]"
		>
			<aside
				data-shell-rail
				class="hidden min-h-svh w-16 flex-col items-center gap-2.5 border-r border-sidebar-border bg-ground py-4 text-sidebar-foreground md:flex"
				aria-label="Desktop navigation"
			>
				<a
					href={resolve('/')}
					data-shell-rail-link="0"
					tabindex={railFocusIndex === 0 ? 0 : -1}
					class="grid size-[30px] shrink-0 place-items-center rounded-[7px] focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
					aria-label="Dashboard"
					onclick={returnToDashboard}
					aria-current={dashboardActive ? 'page' : undefined}
					onfocus={() => (railFocusIndex = 0)}
					onkeydown={(event) => moveRailFocus(event, 0)}
				>
					<BrandMark class="size-[30px]" />
				</a>

				<div class="h-[18px] shrink-0"></div>

				<nav class="flex w-full flex-col items-center gap-2.5" aria-label="Primary navigation">
					{#each navigation as item, index (item.href)}
						{const active = $derived(matchesRoute(item.paths, page.url.pathname))}
						{const railIndex = $derived(index + 1)}
						<Tooltip.Root>
							<Tooltip.Trigger>
								{#snippet child({ props })}
									<a
										href={item.href}
										data-sveltekit-preload-code="hover"
										{...props}
										data-shell-rail-link={railIndex}
										tabindex={railFocusIndex === railIndex ? 0 : -1}
										aria-label={item.label}
										aria-current={active ? 'page' : undefined}
										class="relative grid size-11 place-items-center text-sidebar-foreground/60 transition-colors hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none focus-visible:ring-inset {active
											? 'bg-primary/12 text-primary-soft dark:bg-sidebar-accent dark:text-sidebar-accent-foreground'
											: ''}"
										onfocus={() => (railFocusIndex = railIndex)}
										onkeydown={(event) => moveRailFocus(event, railIndex)}
									>
										{#if active}
											<span class="absolute inset-y-2 left-0 w-0.5 bg-primary"></span>
										{/if}
										<item.icon class="size-[18px]" strokeWidth={1.75} />
									</a>
								{/snippet}
							</Tooltip.Trigger>
							<Tooltip.Content side="right" align="center">{item.label}</Tooltip.Content>
						</Tooltip.Root>
					{/each}
					{#if administrator}<Tooltip.Root>
							<Tooltip.Trigger>
								{#snippet child({ props })}
									<a
										href={resolve('/settings')}
										{...props}
										data-shell-rail-link={navigation.length + 1}
										tabindex={railFocusIndex === navigation.length + 1 ? 0 : -1}
										aria-label="Settings"
										aria-current={settingsActive ? 'page' : undefined}
										class="relative grid size-11 place-items-center text-sidebar-foreground/60 hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none focus-visible:ring-inset {settingsActive
											? 'bg-primary/12 text-primary-soft dark:bg-sidebar-accent dark:text-sidebar-accent-foreground'
											: ''}"
										onfocus={() => (railFocusIndex = navigation.length + 1)}
										onkeydown={(event) => moveRailFocus(event, navigation.length + 1)}
									>
										{#if settingsActive}
											<span class="absolute inset-y-2 left-0 w-0.5 bg-primary"></span>
										{/if}
										<SettingsIcon class="size-[18px]" strokeWidth={1.75} />
									</a>
								{/snippet}
							</Tooltip.Trigger>
							<Tooltip.Content side="right" align="center">Settings</Tooltip.Content>
						</Tooltip.Root>{/if}
				</nav>

				<div data-shell-rail-actions class="mt-auto flex flex-col items-center gap-2">
					<div data-shell-status-indicators class="flex flex-col items-center gap-0.5">
						{#each shellStatusIndicators as indicator (indicator.id)}
							<Tooltip.Root>
								<Tooltip.Trigger>
									{#snippet child({ props })}
										<span
											{...props}
											data-shell-status-indicator={indicator.id}
											aria-label={indicator.label}
											class="flex h-5 min-w-11 items-center justify-center gap-1 font-mono text-2xs leading-none text-sidebar-foreground/75 tabular-nums"
										>
											<span class="size-1.5 shrink-0 rounded-full {indicator.tone}"></span>
											<span>{indicator.value}</span>
										</span>
									{/snippet}
								</Tooltip.Trigger>
								<Tooltip.Content side="right" align="center">{indicator.label}</Tooltip.Content>
							</Tooltip.Root>
						{/each}
					</div>
					{#if accessState.session?.local === false}
						<button
							type="button"
							class="grid size-9 place-items-center rounded-sm text-sidebar-foreground/55 hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
							aria-label="Sign out"
							title="Sign out"
							onclick={() => void controlClient.signOut()}
						>
							<LogOutIcon class="size-4" strokeWidth={1.75} />
						</button>
					{/if}
					<button
						type="button"
						class="grid size-9 place-items-center rounded-sm text-sidebar-foreground/55 hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 focus-visible:ring-sidebar-ring focus-visible:outline-none"
						aria-label={appearance.effectiveTheme === 'dark'
							? 'Switch to light theme'
							: 'Switch to dark theme'}
						title={appearance.effectiveTheme === 'dark'
							? 'Switch to light theme'
							: 'Switch to dark theme'}
						onclick={toggleTheme}
					>
						{#if appearance.effectiveTheme === 'dark'}
							<SunIcon class="size-4" strokeWidth={1.75} />
						{:else}
							<MoonIcon class="size-4" strokeWidth={1.75} />
						{/if}
					</button>
				</div>
			</aside>

			<div
				class="flex min-h-svh min-w-0 flex-col {mobileCameraDetailActive
					? 'pb-0'
					: mobileFocusedActionActive
						? 'pb-[68px]'
						: 'pb-[78px]'} md:h-svh md:min-h-0 md:pb-0"
			>
				{#if !cameraDiagnosisActive}
					{#if settingsIndexActive}
						<MobileSettingsHeader title="More" />
					{/if}
					<header
						data-shell-context
						class="h-[50px] shrink-0 items-center gap-1.5 border-b border-border bg-background px-3 md:h-[52px] md:gap-3 sm:gap-2 sm:px-4 {settingsPageActive ||
						healthOverviewActive ||
						mobileCameraWizardActive ||
						mobileCameraDetailActive
							? 'hidden'
							: 'flex'} {primaryViewActive ? 'md:hidden' : 'md:flex'}"
					>
						<a
							href={resolve('/')}
							class="inline-flex min-h-11 shrink-0 items-center font-semibold md:hidden"
							aria-label="KeepPeek home"
						>
							KeepPeek
						</a>
						<span class="hidden text-sm font-semibold md:inline">{currentRoute.label}</span>
						<a
							href={resolve('/settings#runtime-profiles')}
							class="ml-auto inline-flex min-h-11 min-w-11 shrink-0 items-center justify-center gap-1 rounded-sm border border-border px-2.5 py-1 text-center text-xs focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:min-h-0 md:min-w-16 md:px-2"
							aria-label="Active camera profile {shellProfileLabel}; {shellDegradedCameras === null
								? 'application status pending'
								: `${shellDegradedCameras} cameras degraded`}"
						>
							<span>{shellProfileLabel}</span>
							{#if shellDegradedCameras !== null && shellDegradedCameras > 0}
								<span class="text-live-text">· degraded</span>
							{/if}
						</a>
						<span
							class="flex min-w-0 items-center gap-1.5 font-mono text-xs text-muted-foreground sm:gap-2"
						>
							<span class="size-1.5 shrink-0 rounded-full bg-healthy"></span>
							<span class="truncate">
								{accessState.session?.local ? 'Local' : 'Remote'} · {accessState.session?.role ===
								'administrator'
									? 'Administrator'
									: 'User'}
							</span>
						</span>
						{#if accessState.session?.local === false}
							<button
								type="button"
								class="grid size-11 shrink-0 place-items-center rounded-sm text-muted-foreground hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:hidden"
								aria-label="Sign out"
								title="Sign out"
								onclick={() => void controlClient.signOut()}
							>
								<LogOutIcon class="size-4" strokeWidth={1.75} />
							</button>
						{/if}
						<button
							type="button"
							class="grid size-11 shrink-0 place-items-center rounded-sm text-muted-foreground hover:bg-accent hover:text-accent-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:hidden"
							aria-label={appearance.effectiveTheme === 'dark'
								? 'Switch to light theme'
								: 'Switch to dark theme'}
							title={appearance.effectiveTheme === 'dark'
								? 'Switch to light theme'
								: 'Switch to dark theme'}
							onclick={toggleTheme}
						>
							{#if appearance.effectiveTheme === 'dark'}
								<SunIcon class="size-4" strokeWidth={1.75} />
							{:else}
								<MoonIcon class="size-4" strokeWidth={1.75} />
							{/if}
						</button>
					</header>
				{/if}

				{#if uiUpdatePending}
					<div
						role="status"
						data-testid="ui-update-banner"
						class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-primary/40 bg-primary/10 px-4 py-2 text-xs text-foreground"
					>
						<div class="flex min-w-0 items-center gap-2">
							<RefreshCwIcon class="size-4 shrink-0 text-primary-soft" />
							<span class="leading-5">
								{uiUpdatePending.blockedByGuard
									? 'A newer KeepPeek interface is available. Hard-refresh this page if reloading does not load it.'
									: 'KeepPeek updated to a newer version. Reload to load the latest interface.'}
							</span>
						</div>
						<button
							type="button"
							onclick={() => uiUpdateMonitor?.reloadNow()}
							class="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-primary/50 bg-primary px-2.5 text-xs font-medium text-on-primary hover:bg-primary/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-7 md:min-h-7"
						>
							<RefreshCwIcon class="size-3.5" />
							Reload now
						</button>
					</div>
				{/if}

				{#if mcpLongEnabledIssue}
					<div
						role="region"
						aria-label="MCP access warning"
						data-testid="mcp-long-enabled-banner"
						class="flex shrink-0 flex-wrap items-center justify-between gap-2 border-b border-amber-500/40 bg-amber-500/10 px-4 py-2 text-xs text-foreground"
					>
						<div class="flex min-w-0 items-center gap-2">
							<ShieldAlertIcon class="size-4 shrink-0 text-activity" />
							<span class="leading-5">{mcpLongEnabledIssue.message}</span>
						</div>
						<div class="flex flex-wrap items-center gap-2">
							{#if mcpAccessSupported}
								<button
									type="button"
									disabled={mcpBannerBusy !== null}
									onclick={() => void handleMcpBannerAction('disable')}
									class="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-destructive/50 bg-destructive px-2.5 text-xs font-medium text-on-destructive hover:bg-destructive/90 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:cursor-not-allowed disabled:border-hairline-strong disabled:bg-raised disabled:text-text-faint disabled:opacity-100 md:h-7 md:min-h-7"
								>
									{mcpBannerBusy === 'disable' ? 'Disabling…' : 'Disable MCP'}
								</button>
								<button
									type="button"
									disabled={mcpBannerBusy !== null || !mcpBannerHumanControlAllowed}
									title={mcpBannerHumanControlAllowed
										? 'Silence MCP warning until MCP is disabled'
										: 'Silencing requires trusted local network access or an interactive OIDC/identity-proxy browser session, not a Bearer access key'}
									onclick={() => void handleMcpBannerAction('silence')}
									class="inline-flex min-h-11 items-center gap-1.5 rounded-sm border border-border bg-background px-2.5 text-xs font-medium hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50 md:h-7 md:min-h-7"
								>
									<BellOffIcon class="size-3.5" />
									{mcpBannerBusy === 'silence' ? 'Silencing…' : 'Silence warning'}
								</button>
							{/if}
							<a
								href={resolve('/settings#integrations')}
								class="inline-flex min-h-11 items-center rounded-sm border border-border bg-background px-2.5 text-xs font-medium hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none md:h-7 md:min-h-7"
							>
								Manage MCP
							</a>
						</div>
						{#if mcpBannerError}
							<p class="w-full text-xs text-live-text" role="alert">{mcpBannerError}</p>
						{/if}
					</div>
				{/if}

				<main
					data-shell-main
					class="[container-type:size] min-h-0 flex-1 [container-name:view-shell] {dashboardActive ||
					page.url.pathname === '/viewer'
						? 'relative'
						: ''} {primaryViewActive ? 'overflow-hidden' : 'overflow-auto'} {page.url.pathname ===
					'/'
						? 'live-surface'
						: 'workspace-surface'}"
				>
					{#key workspaceRevision}
						{#if liveViewActive}
							<PeekPage view={viewerActive ? 'viewer' : 'dashboard'} />
						{:else}
							{@render children()}
						{/if}
					{/key}
				</main>
			</div>

			{#if !mobileRouteOwnsBottom}
				<MobileNavigation
					pathname={page.url.pathname}
					{administrator}
					ondashboard={returnToDashboard}
				/>
			{/if}
		</div>
	</Tooltip.Provider>

	{#if KeyboardOverlayComponent}
		<KeyboardOverlayComponent
			mode={recovering ? null : keyboardOverlay}
			pathname={page.url.pathname}
			onclose={() => (keyboardOverlay = null)}
			onnavigate={navigateFromKeyboard}
		/>
	{/if}

	{#if navigationChordPending}
		<div
			data-keyboard-navigation-chord
			class="fixed bottom-12 left-1/2 z-[70] flex -translate-x-1/2 items-center gap-2 rounded-md border border-hairline-strong bg-raised px-3 py-2 shadow-lg"
			role="status"
			aria-live="polite"
		>
			<kbd
				class="rounded-sm border border-primary bg-primary px-1.5 py-1 font-mono text-2xs text-on-primary"
				>G</kbd
			>
			<span class="text-xs text-text-muted">Go to</span>
			{#each keyboardDestinations as destination (destination.key)}
				<span class="flex items-center gap-1">
					<kbd
						class="rounded-sm border border-hairline-strong bg-surface px-1.5 py-1 font-mono text-2xs uppercase"
						>{destination.key}</kbd
					>
					<span class="hidden text-2xs text-text-faint md:inline">{destination.label}</span>
				</span>
			{/each}
		</div>
	{/if}
{:else if initialChecking}
	<div
		data-shell-connecting
		class="min-h-svh bg-ground"
		role="status"
		aria-label="Connecting to KeepPeek"
	></div>
{:else if localSessionInterrupted}
	<div class="grid min-h-svh place-items-center bg-ground px-5 py-10 text-foreground">
		<main class="w-full max-w-sm space-y-4" aria-labelledby="local-reconnect-heading">
			<p class="text-sm font-semibold">KeepPeek</p>
			<h1 id="local-reconnect-heading" class="text-xl font-semibold">Reconnecting to KeepPeek</h1>
			<p class="text-sm text-text-muted" role="status">
				{accessState.message ?? 'Connecting to your local recorder…'}
			</p>
			<button
				type="button"
				class="inline-flex min-h-11 items-center rounded-sm border border-hairline-strong bg-surface px-4 text-sm font-medium text-foreground focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				onclick={() => reconnectLocalSession(true)}
			>
				Reconnect
			</button>
		</main>
	</div>
{:else}
	{#await import('$lib/components/ExternalSignIn.svelte') then { default: ExternalSignIn }}
		<ExternalSignIn
			authentication={controlClient.externalAuthentication}
			state={accessState}
			onsignin={(accessKey) => controlClient.signIn(accessKey)}
			onretry={() => controlClient.checkAccess()}
		/>
	{/await}
{/if}
