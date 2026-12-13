import { describe, expect, it } from 'vitest';
import {
	appearanceSystemEvidence,
	formatServerTimeZone,
	formatUtcOffset,
	normalizeThemePreference,
	resolveEffectiveTheme
} from '$lib/appearance-system';
import type { ServerHealthResponse } from '$lib/types';

describe('appearance and system evidence', () => {
	it('normalizes persisted theme choices and resolves the system preference', () => {
		expect(normalizeThemePreference('light')).toBe('light');
		expect(normalizeThemePreference('system')).toBe('system');
		expect(normalizeThemePreference('unexpected')).toBe('dark');
		expect(resolveEffectiveTheme('system', true)).toBe('dark');
		expect(resolveEffectiveTheme('system', false)).toBe('light');
		expect(resolveEffectiveTheme('dark', false)).toBe('dark');
	});

	it('formats UTC offsets and server time zone names deterministically', () => {
		expect(formatUtcOffset(0)).toBe('UTC');
		expect(formatUtcOffset(7_200)).toBe('UTC+02:00');
		expect(formatUtcOffset(-18_000)).toBe('UTC-05:00');
		expect(formatUtcOffset(19_800)).toBe('UTC+05:30');
		expect(formatServerTimeZone('America/New_York', -18_000)).toBe('America/New_York (UTC-05:00)');
		expect(formatServerTimeZone('UTC', 0)).toBe('UTC');
		expect(formatServerTimeZone(null, 7_200)).toBe('UTC+02:00');
		expect(formatServerTimeZone(null, null)).toBeNull();
	});

	it('reports server system, timezone, config path, and supervised channel evidence', () => {
		const health = {
			version: '0.4.1-test',
			uptime_seconds: 183_840,
			system: {
				host_name: 'keeppeek.local',
				os_name: 'macOS',
				os_version: 'macOS 15.4',
				timezone_name: 'America/Los_Angeles',
				timezone_offset_seconds: -25_200,
				config_file_path: '/etc/keeppeek/config.toml',
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'notify',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'release-0.4.1-0123456789abcdef',
					running_version: '0.4.1',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_000_000,
					allow_local: false,
					status_detail: null
				},
				process: {
					name: 'keeppeek',
					executable: '/opt/keeppeek/bin/keeppeek',
					working_directory: '/opt/keeppeek'
				}
			}
		} as ServerHealthResponse;

		const evidence = appearanceSystemEvidence(health);
		expect(evidence.system).toEqual({
			version: '0.4.1-test',
			hostName: 'keeppeek.local',
			operatingSystem: 'macOS 15.4',
			uptimeSeconds: 183_840,
			processName: 'keeppeek',
			executable: '/opt/keeppeek/bin/keeppeek',
			workingDirectory: '/opt/keeppeek'
		});
		expect(evidence.timeZone).toBe('America/Los_Angeles (UTC-07:00)');
		expect(evidence.configFilePath).toBe('/etc/keeppeek/config.toml');
		expect(evidence.updateChannel).toBe('release');
		expect(evidence.supervisor?.update_check_supported).toBe(true);
	});

	it('preserves standalone supervisor reason without inventing unavailable values', () => {
		const health = {
			version: '0.1.0',
			uptime_seconds: 60,
			system: {
				timezone_name: 'UTC',
				timezone_offset_seconds: 0,
				config_file_path: null,
				supervisor: {
					supervised: false,
					active_channel: null,
					configured_channel: null,
					update_mode: 'notify',
					update_check_supported: false,
					update_check_unavailable_reason:
						'Running as a standalone binary; supervisor update management is not active.',
					running_slot: null,
					running_version: null,
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: null,
					allow_local: false,
					status_detail:
						'Running as a standalone binary; supervisor update management is not active.'
				},
				process: {
					name: 'keeppeek',
					executable: null,
					working_directory: null
				}
			}
		} as unknown as ServerHealthResponse;

		const evidence = appearanceSystemEvidence(health);
		expect(evidence.timeZone).toBe('UTC');
		expect(evidence.updateChannel).toBeNull();
		expect(evidence.supervisor?.supervised).toBe(false);
		expect(evidence.supervisor?.update_check_supported).toBe(false);
		expect(evidence.supervisor?.update_check_unavailable_reason).toContain('standalone');
	});

	it('fails closed when health is null or omits process identity', () => {
		expect(appearanceSystemEvidence(null)).toMatchObject({
			timeZone: null,
			language: 'English',
			updateChannel: null,
			supervisor: null,
			configFilePath: null,
			logsRoute: '/settings/logs',
			restartRuntime: 'implemented'
		});

		const evidence = appearanceSystemEvidence({
			system: { disks: [] },
			storage: { catalog: null }
		} as unknown as ServerHealthResponse);

		expect(evidence.system).toMatchObject({
			version: null,
			hostName: null,
			operatingSystem: null,
			processName: null,
			executable: null,
			workingDirectory: null
		});
		expect(evidence.timeZone).toBeNull();
		expect(evidence.configFilePath).toBeNull();
		expect(evidence.supervisor).toBeNull();
	});
});
