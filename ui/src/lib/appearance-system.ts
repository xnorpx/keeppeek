import type { ServerHealthResponse, SupervisorUpdateStatus } from '$lib/types';

export type ThemePreference = 'dark' | 'light' | 'system';
export type EffectiveTheme = 'dark' | 'light';

export function normalizeThemePreference(value: string | null): ThemePreference {
	return value === 'light' || value === 'system' ? value : 'dark';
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
