import type { ServerHealthResponse, SupervisorUpdateStatus, UpdateCheckResult } from '$lib/types';
export {
	DISPLAY_TIMEZONE_OPTIONS,
	DISPLAY_TIMEZONE_STORAGE_KEY,
	normalizeDisplayTimeZonePreference,
	resolveDisplayTimeZone,
	type DisplayTimeZoneOption,
	type DisplayTimeZonePreference,
	type ResolvedDisplayTimeZone
} from '$lib/display-timezone';

export type ThemePreference = 'dark' | 'light' | 'system';
export type EffectiveTheme = 'dark' | 'light';
export type ColorScheme = 'paper' | 'neutral' | 'slate' | 'forest' | 'high-contrast';

export const COLOR_SCHEME_STORAGE_KEY = 'keeppeek-color-scheme';

export type ColorSchemeSwatch = {
	ground: string;
	surface: string;
	primary: string;
	text: string;
};

export type ColorSchemeOption = {
	id: ColorScheme;
	label: string;
	description: string;
	swatches: Record<EffectiveTheme, ColorSchemeSwatch>;
};

export const COLOR_SCHEME_OPTIONS: readonly ColorSchemeOption[] = [
	{
		id: 'paper',
		label: 'KeepPeek Paper',
		description: 'Matte anodized dark, cool titanium light, copper accent',
		swatches: {
			dark: { ground: '#060709', surface: '#101216', primary: '#be4b12', text: '#eceef2' },
			light: { ground: '#ecedf0', surface: '#f6f7f9', primary: '#be4b12', text: '#0e1116' }
		}
	},
	{
		id: 'neutral',
		label: 'Dark & White',
		description: 'Neutral charcoal dark, crisp white light',
		swatches: {
			dark: { ground: '#09090b', surface: '#121215', primary: '#e4e4e7', text: '#f4f4f5' },
			light: { ground: '#f5f6f8', surface: '#ffffff', primary: '#18181b', text: '#111317' }
		}
	},
	{
		id: 'slate',
		label: 'Cool Slate',
		description: 'Cool slate surfaces with cobalt accent',
		swatches: {
			dark: { ground: '#0b1017', surface: '#121923', primary: '#2563eb', text: '#e6edf5' },
			light: { ground: '#eef2f7', surface: '#f8fafc', primary: '#1d4ed8', text: '#0f172a' }
		}
	},
	{
		id: 'forest',
		label: 'Forest',
		description: 'Charcoal pine dark, clean white light, green accent',
		swatches: {
			dark: { ground: '#0b110e', surface: '#121a16', primary: '#15803d', text: '#e7f0eb' },
			light: { ground: '#eff5f1', surface: '#f8fbf9', primary: '#166534', text: '#102018' }
		}
	},
	{
		id: 'high-contrast',
		label: 'High Contrast',
		description: 'Pure black and white with AAA text contrast',
		swatches: {
			dark: { ground: '#000000', surface: '#0a0a0a', primary: '#ffffff', text: '#ffffff' },
			light: { ground: '#ffffff', surface: '#ffffff', primary: '#000000', text: '#000000' }
		}
	}
];

export function normalizeThemePreference(value: string | null): ThemePreference {
	return value === 'light' || value === 'system' ? value : 'dark';
}

export function normalizeColorScheme(value: string | null): ColorScheme {
	return value === 'neutral' || value === 'slate' || value === 'forest' || value === 'high-contrast'
		? value
		: 'paper';
}

export function resolveEffectiveTheme(
	preference: ThemePreference,
	prefersDark: boolean
): EffectiveTheme {
	return preference === 'system' ? (prefersDark ? 'dark' : 'light') : preference;
}

export function formatUtcOffset(offsetSeconds: number): string {
	if (offsetSeconds === 0) return 'UTC';
	const sign = offsetSeconds > 0 ? '+' : '-';
	const absMinutes = Math.floor(Math.abs(offsetSeconds) / 60);
	const hours = Math.floor(absMinutes / 60)
		.toString()
		.padStart(2, '0');
	const minutes = (absMinutes % 60).toString().padStart(2, '0');
	return `UTC${sign}${hours}:${minutes}`;
}

export function formatServerTimeZone(
	name: string | null | undefined,
	offsetSeconds: number | null | undefined
): string | null {
	const trimmed = name?.trim() || null;
	const offsetLabel =
		typeof offsetSeconds === 'number' && Number.isFinite(offsetSeconds)
			? formatUtcOffset(offsetSeconds)
			: null;
	if (trimmed && offsetLabel) {
		return trimmed === offsetLabel ? trimmed : `${trimmed} (${offsetLabel})`;
	}
	return trimmed ?? offsetLabel;
}

export type AppearanceSystemEvidence = {
	timeZone: string | null;
	timeZoneName: string | null;
	timeZoneOffsetSeconds: number | null;
	language: 'English';
	system: {
		version: string | null;
		hostName: string | null;
		operatingSystem: string | null;
		uptimeSeconds: number | null;
		processName: string | null;
		executable: string | null;
		workingDirectory: string | null;
	};
	updateChannel: SupervisorUpdateStatus['active_channel'];
	supervisor: SupervisorUpdateStatus | null;
	configFilePath: string | null;
	logsRoute: '/settings/logs';
	restartRuntime: 'implemented';
};

export function appearanceSystemEvidence(
	health: ServerHealthResponse | null
): AppearanceSystemEvidence {
	const timeZoneName = health?.system?.timezone_name ?? null;
	const timeZoneOffsetSeconds = health?.system?.timezone_offset_seconds ?? null;
	const supervisor = health?.system?.supervisor ?? null;
	return {
		timeZone: formatServerTimeZone(timeZoneName, timeZoneOffsetSeconds),
		timeZoneName,
		timeZoneOffsetSeconds,
		language: 'English',
		system: {
			version: health?.version ?? null,
			hostName: health?.system?.host_name ?? null,
			operatingSystem: health?.system
				? (health.system.os_version ?? health.system.os_name ?? null)
				: null,
			uptimeSeconds: health?.uptime_seconds ?? null,
			processName: health?.system?.process?.name ?? null,
			executable: health?.system?.process?.executable ?? null,
			workingDirectory: health?.system?.process?.working_directory ?? null
		},
		updateChannel: supervisor?.active_channel ?? null,
		supervisor,
		configFilePath: health?.system?.config_file_path ?? null,
		logsRoute: '/settings/logs',
		restartRuntime: 'implemented'
	};
}

export type UpdatePolicyChoice = 'main' | 'release' | 'manual';

export type UpdatePolicyOption = {
	id: UpdatePolicyChoice;
	label: string;
	description: string;
};

export const UPDATE_POLICY_OPTIONS: readonly UpdatePolicyOption[] = [
	{
		id: 'main',
		label: 'Master builds',
		description: 'Automatically check and install signed master builds during runtime.'
	},
	{
		id: 'release',
		label: 'Releases',
		description: 'Automatically check and install signed releases during runtime.'
	},
	{
		id: 'manual',
		label: 'Manual',
		description: 'Disable background auto-updates; manual check and update stay available.'
	}
];

const TRUSTED_INSTALLER_URL_PREFIX = 'https://github.com/xnorpx/keeppeek/';

export function resolveRemoteUpdateChannel(
	supervisor: SupervisorUpdateStatus | null | undefined
): 'release' | 'main' {
	if (supervisor?.configured_channel === 'main' || supervisor?.configured_channel === 'release') {
		return supervisor.configured_channel;
	}
	return supervisor?.active_channel === 'main' ? 'main' : 'release';
}

export function resolveUpdatePolicyChoice(
	supervisor: SupervisorUpdateStatus | null | undefined
): UpdatePolicyChoice | null {
	if (!supervisor) return null;
	if (supervisor.update_mode === 'manual') return 'manual';
	if (supervisor.update_mode === 'auto') return resolveRemoteUpdateChannel(supervisor);
	return null;
}

export function updateSettingsForPolicy(policy: UpdatePolicyChoice): {
	channel: 'release' | 'main' | undefined;
	mode: 'auto' | 'manual';
} {
	if (policy === 'main') return { channel: 'main', mode: 'auto' };
	if (policy === 'release') return { channel: 'release', mode: 'auto' };
	return { channel: undefined, mode: 'manual' };
}

export function formatSupervisorChannelSummary(
	supervisor: SupervisorUpdateStatus | null | undefined
): { label: string; muted: boolean } {
	if (!supervisor) return { label: 'Unavailable', muted: true };
	if (!supervisor.supervised) {
		return {
			label: supervisor.configured_channel
				? `Standalone (configured: ${supervisor.configured_channel})`
				: 'Standalone (unsupervised)',
			muted: false
		};
	}
	const active = supervisor.active_channel ?? 'release';
	const suffix =
		supervisor.configured_channel && supervisor.configured_channel !== active
			? ` · configured: ${supervisor.configured_channel}`
			: '';
	return { label: `${active} (${supervisor.update_mode})${suffix}`, muted: false };
}

export function safeInstallerUrl(url: string | null | undefined): string | null {
	if (!url) return null;
	const trimmed = url.trim();
	if (!trimmed.startsWith(TRUSTED_INSTALLER_URL_PREFIX)) return null;
	try {
		const parsed = new URL(trimmed);
		if (parsed.protocol !== 'https:' || parsed.hostname !== 'github.com') return null;
		if (!parsed.pathname.startsWith('/xnorpx/keeppeek/')) return null;
		if (parsed.username || parsed.password || parsed.pathname.includes('..')) return null;
		return parsed.toString();
	} catch {
		return null;
	}
}

export function formatBuildChannelLabel(channel: string | null | undefined): string | null {
	const trimmed = channel?.trim();
	if (!trimmed) return null;
	const normalized = trimmed.toLowerCase();
	if (normalized === 'main' || normalized === 'master') return 'Master';
	if (normalized === 'release') return 'Release';
	if (normalized === 'local' || normalized === 'dev' || normalized === 'development') {
		return 'Development';
	}
	return trimmed;
}

export function formatShortCommitSha(sha: string | null | undefined): string | null {
	const trimmed = sha?.trim();
	if (!trimmed) return null;
	return trimmed.slice(0, 8);
}

export type AboutUpdateBadgeKind =
	| 'up-to-date'
	| 'update-available'
	| 'installer-required'
	| 'checking'
	| 'downloading'
	| 'staged'
	| 'applying'
	| 'error'
	| 'not-checked';

export type AboutUpdateBadgeTone = 'healthy' | 'accent' | 'warning' | 'danger' | 'neutral';

export type AboutUpdateBadge = {
	kind: AboutUpdateBadgeKind;
	label: string;
	tone: AboutUpdateBadgeTone;
	detail: string | null;
};

export type AboutSystemStatus = {
	runningVersion: string | null;
	buildChannelLabel: string | null;
	commitSha: string | null;
	shortCommitSha: string | null;
	buildSeq: number | null;
	supervisorVersion: string | null;
	runningSlot: string | null;
	runnerProtocolVersion: number | null;
	targetSummary: string | null;
	requiresFreshInstall: boolean;
	breakingReason: string | null;
	installerUrl: string | null;
	updateAvailable: boolean;
	isStaged: boolean;
	isTransitioning: boolean;
	lastError: string | null;
	badge: AboutUpdateBadge;
};

function positiveInteger(value: number | null | undefined): number | null {
	return typeof value === 'number' && Number.isSafeInteger(value) && value > 0 ? value : null;
}

function formatTargetSummary(
	tagOrVersion: string | null | undefined,
	buildSeq: number | null,
	commitSha: string | null | undefined
): string | null {
	const base = tagOrVersion?.trim() || null;
	const shortSha = formatShortCommitSha(commitSha);
	const extras = [buildSeq !== null ? `#${buildSeq}` : null, shortSha].filter(
		(part): part is string => part !== null
	);
	if (base && extras.length > 0) return `${base} (${extras.join(' · ')})`;
	if (base) return base;
	return extras.length > 0 ? extras.join(' · ') : null;
}

type AboutBadgeInput = {
	supervised: boolean;
	checking: boolean;
	updateState: NonNullable<SupervisorUpdateStatus['update_state']>;
	requiresFreshInstall: boolean;
	breakingReason: string | null;
	isStaged: boolean;
	lastError: string | null;
	hasFreshCheck: boolean;
	updateAvailable: boolean;
	upToDate: boolean;
	targetSummary: string | null;
};

function badge(
	kind: AboutUpdateBadgeKind,
	label: string,
	tone: AboutUpdateBadgeTone,
	detail: string | null
): AboutUpdateBadge {
	return { kind, label, tone, detail };
}

function deriveAboutBadge(input: AboutBadgeInput): AboutUpdateBadge {
	if (input.checking || input.updateState === 'checking') {
		return badge('checking', 'Checking', 'neutral', 'Checking GitHub Releases for signed updates.');
	}
	if (input.updateState === 'downloading') {
		return badge(
			'downloading',
			'Downloading',
			'accent',
			input.targetSummary
				? `Downloading ${input.targetSummary}.`
				: 'Downloading signed update binary.'
		);
	}
	if (input.updateState === 'applying') {
		return badge('applying', 'Applying', 'accent', 'Staging slot and restarting KeepPeek.');
	}
	if (input.requiresFreshInstall) {
		return badge(
			'installer-required',
			'Installer required',
			'warning',
			input.breakingReason ?? 'This update requires running the Windows installer.'
		);
	}
	if (input.isStaged) {
		return badge(
			'staged',
			'Staged',
			'accent',
			input.targetSummary
				? `${input.targetSummary} is staged and ready to install.`
				: 'Signed update is staged and ready to install.'
		);
	}
	if (input.updateState === 'error' || (input.lastError !== null && !input.hasFreshCheck)) {
		return badge('error', 'Error', 'danger', input.lastError ?? 'The last update attempt failed.');
	}
	if (input.updateAvailable) {
		return badge(
			'update-available',
			'Update available',
			'accent',
			input.targetSummary ? `Available: ${input.targetSummary}.` : 'A signed update is available.'
		);
	}
	if (input.upToDate) {
		return badge('up-to-date', 'Up to date', 'healthy', 'Running the latest signed build.');
	}
	return badge(
		'not-checked',
		'Not checked yet',
		'neutral',
		input.supervised ? 'Run Check for updates to query GitHub Releases.' : null
	);
}

export function isCheckResultCurrent(
	checkResult: UpdateCheckResult | null,
	supervisor: SupervisorUpdateStatus | null
): checkResult is UpdateCheckResult {
	if (checkResult === null) return false;
	if (!supervisor) return true;
	if (
		supervisor.last_checked_unix_ms != null &&
		checkResult.checked_at_unix_ms < supervisor.last_checked_unix_ms
	) {
		return false;
	}
	const runningVersion = supervisor.running_version?.trim();
	const checkedVersion = checkResult.current_version.trim();
	if (runningVersion && checkedVersion && checkedVersion !== runningVersion) {
		return false;
	}
	const runningCommit = supervisor.build_commit_sha?.trim();
	const checkedCommit = checkResult.current_commit_sha?.trim();
	if (runningCommit && checkedCommit && checkedCommit !== runningCommit) {
		return false;
	}
	const runningSeq = positiveInteger(supervisor.build_seq);
	const checkedSeq = positiveInteger(checkResult.current_build_seq);
	if (runningSeq !== null && checkedSeq !== null && checkedSeq !== runningSeq) {
		return false;
	}
	return true;
}

function aboutBuildIdentity(
	health: ServerHealthResponse | null | undefined,
	supervisor: SupervisorUpdateStatus | null,
	activeCheck: UpdateCheckResult | null
) {
	const commitSha =
		supervisor?.build_commit_sha?.trim() || activeCheck?.current_commit_sha?.trim() || null;
	return {
		runningVersion: supervisor?.running_version?.trim() || health?.version?.trim() || null,
		buildChannelLabel: formatBuildChannelLabel(
			supervisor?.build_channel ?? (supervisor?.supervised ? supervisor.active_channel : null)
		),
		commitSha,
		shortCommitSha: formatShortCommitSha(commitSha),
		buildSeq: positiveInteger(supervisor?.build_seq ?? activeCheck?.current_build_seq),
		supervisorVersion: supervisor?.supervised
			? supervisor.supervisor_version?.trim() || null
			: null,
		runningSlot: supervisor?.supervised ? supervisor.running_slot?.trim() || null : null,
		runnerProtocolVersion: positiveInteger(supervisor?.runner_protocol_version)
	};
}

export function deriveAboutSystemStatus(
	health: ServerHealthResponse | null | undefined,
	checkResult: UpdateCheckResult | null = null,
	checking = false
): AboutSystemStatus {
	const supervisor = health?.system?.supervisor ?? null;
	const activeCheck = isCheckResultCurrent(checkResult, supervisor) ? checkResult : null;
	const requiresFreshInstall = Boolean(
		activeCheck ? activeCheck.requires_fresh_install : supervisor?.requires_fresh_install
	);
	const breakingReason =
		activeCheck?.breaking_runner_reason?.trim() ||
		supervisor?.breaking_runner_reason?.trim() ||
		(activeCheck?.newer_major_version
			? `Major version ${activeCheck.newer_major_version} requires a fresh Windows installer.`
			: null);
	const updateState = supervisor?.update_state ?? 'idle';
	const updateAvailable =
		!requiresFreshInstall &&
		Boolean(activeCheck ? activeCheck.update_available : supervisor?.update_available);
	const isStaged =
		!requiresFreshInstall && (updateState === 'staged' || Boolean(supervisor?.pending_version));
	const upToDate =
		!requiresFreshInstall &&
		!updateAvailable &&
		Boolean(
			activeCheck
				? (activeCheck.up_to_date ?? !activeCheck.update_available)
				: supervisor?.up_to_date
		);
	const lastError = supervisor?.last_update_error?.trim() || null;
	const targetSummary = formatTargetSummary(
		activeCheck?.compatible_tag ??
			activeCheck?.compatible_version ??
			supervisor?.pending_version ??
			supervisor?.remote_tag ??
			supervisor?.remote_version,
		positiveInteger(activeCheck?.compatible_build_seq ?? supervisor?.remote_build_seq),
		activeCheck?.compatible_commit_sha ?? supervisor?.remote_commit_sha
	);
	return {
		...aboutBuildIdentity(health, supervisor, activeCheck),
		targetSummary,
		requiresFreshInstall,
		breakingReason,
		installerUrl: safeInstallerUrl(activeCheck?.installer_url ?? supervisor?.installer_url),
		updateAvailable,
		isStaged,
		isTransitioning:
			checking ||
			updateState === 'checking' ||
			updateState === 'downloading' ||
			updateState === 'applying',
		lastError,
		badge: deriveAboutBadge({
			supervised: Boolean(supervisor?.supervised),
			checking,
			updateState,
			requiresFreshInstall,
			breakingReason,
			isStaged,
			lastError,
			hasFreshCheck: activeCheck !== null,
			updateAvailable,
			upToDate,
			targetSummary
		})
	};
}
