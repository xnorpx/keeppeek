import type { ServerHealthResponse, SupervisorUpdateStatus } from '$lib/types';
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
		description: 'Graphite dark, warm paper light, rust accent',
		swatches: {
			dark: { ground: '#0c0d0f', surface: '#141619', primary: '#b7410e', text: '#e8e9ea' },
			light: { ground: '#efe8da', surface: '#f8f4ec', primary: '#b7410e', text: '#1c1a16' }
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
