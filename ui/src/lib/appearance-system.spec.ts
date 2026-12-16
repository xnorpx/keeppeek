import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import {
	appearanceSystemEvidence,
	COLOR_SCHEME_OPTIONS,
	deriveAboutSystemStatus,
	DISPLAY_TIMEZONE_OPTIONS,
	DISPLAY_TIMEZONE_STORAGE_KEY,
	formatBuildChannelLabel,
	formatServerTimeZone,
	formatShortCommitSha,
	formatSupervisorChannelSummary,
	formatUtcOffset,
	isCheckResultCurrent,
	normalizeColorScheme,
	normalizeDisplayTimeZonePreference,
	normalizeThemePreference,
	resolveDisplayTimeZone,
	resolveEffectiveTheme,
	resolveRemoteUpdateChannel,
	resolveUpdatePolicyChoice,
	safeInstallerUrl,
	UPDATE_POLICY_OPTIONS,
	updateSettingsForPolicy,
	type ColorScheme,
	type EffectiveTheme
} from '$lib/appearance-system';
import type { ServerHealthResponse, SupervisorUpdateStatus, UpdateCheckResult } from '$lib/types';

const paperThemeCss =
	readFileSync(fileURLToPath(new URL('../styles/paper-theme.css', import.meta.url)), 'utf8') +
	'\n' +
	readFileSync(fileURLToPath(new URL('../styles/color-schemes.css', import.meta.url)), 'utf8');

function extractCssBlock(css: string, selector: string): Record<string, string> {
	const escaped = selector.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
	const match = css.match(new RegExp(`${escaped}\\s*\\{([\\s\\S]*?)\\}`));
	if (!match?.[1]) throw new Error(`Missing CSS block for selector: ${selector}`);
	const tokens: Record<string, string> = {};
	for (const line of match[1].split('\n')) {
		const tokenMatch = line.match(/(--[a-z0-9-]+)\s*:\s*([^;]+);/i);
		if (tokenMatch?.[1] && tokenMatch[2]) {
			tokens[tokenMatch[1]] = tokenMatch[2].trim();
		}
	}
	return tokens;
}

function resolveSchemeTokens(scheme: ColorScheme, mode: EffectiveTheme): Record<string, string> {
	const baseDark = extractCssBlock(paperThemeCss, '@theme');
	const baseLight = extractCssBlock(paperThemeCss, ':root');

	if (mode === 'dark') {
		const darkOverrides =
			scheme === 'paper'
				? {}
				: extractCssBlock(paperThemeCss, `:root.dark[data-color-scheme='${scheme}']`);
		const merged = { ...baseDark, ...darkOverrides };
		return {
			...merged,
			'--color-activity-text': merged['--color-activity-text'] ?? merged['--color-activity'],
			'--color-healthy-text': merged['--color-healthy-text'] ?? merged['--color-healthy']
		};
	}

	const lightVars =
		scheme === 'paper'
			? baseLight
			: { ...baseLight, ...extractCssBlock(paperThemeCss, `:root[data-color-scheme='${scheme}']`) };
	const lightColorOverrides =
		scheme === 'paper'
			? {}
			: extractCssBlock(paperThemeCss, `:root:not(.dark)[data-color-scheme='${scheme}']`);
	return {
		...baseDark,
		...lightColorOverrides,
		'--color-ground': lightVars['--light-ground'],
		'--color-surface': lightVars['--light-surface'],
		'--color-raised': lightVars['--light-raised'],
		'--color-hairline': lightVars['--light-hairline'],
		'--color-hairline-strong': lightVars['--light-hairline-strong'],
		'--color-text': lightVars['--light-text'],
		'--color-text-muted': lightVars['--light-text-muted'],
		'--color-text-faint': lightVars['--light-text-faint'],
		'--color-primary-soft': lightVars['--light-primary-text'],
		'--color-live-text': lightVars['--light-live-text'],
		'--color-activity': lightVars['--light-activity'],
		'--color-activity-text': lightVars['--light-activity-text'],
		'--color-healthy': lightVars['--light-healthy'],
		'--color-healthy-text': lightVars['--light-healthy-text'],
		'--color-availability': lightVars['--light-availability']
	};
}

function relativeLuminance(hex: string): number {
	const clean = hex.replace('#', '');
	const r = parseInt(clean.slice(0, 2), 16) / 255;
	const g = parseInt(clean.slice(2, 4), 16) / 255;
	const b = parseInt(clean.slice(4, 6), 16) / 255;
	const toLinear = (c: number) => (c <= 0.03928 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4);
	return 0.2126 * toLinear(r) + 0.7152 * toLinear(g) + 0.0722 * toLinear(b);
}

function contrastRatio(hexA: string, hexB: string): number {
	const l1 = relativeLuminance(hexA);
	const l2 = relativeLuminance(hexB);
	const lighter = Math.max(l1, l2);
	const darker = Math.min(l1, l2);
	return (lighter + 0.05) / (darker + 0.05);
}

describe('appearance and system evidence', () => {
	it('normalizes persisted theme choices and resolves the system preference', () => {
		expect(normalizeThemePreference('light')).toBe('light');
		expect(normalizeThemePreference('system')).toBe('system');
		expect(normalizeThemePreference('unexpected')).toBe('dark');
		expect(resolveEffectiveTheme('system', true)).toBe('dark');
		expect(resolveEffectiveTheme('system', false)).toBe('light');
		expect(resolveEffectiveTheme('dark', false)).toBe('dark');
	});

	it('normalizes persisted color schemes and defaults unknown or null values to paper', () => {
		expect(normalizeColorScheme('paper')).toBe('paper');
		expect(normalizeColorScheme('neutral')).toBe('neutral');
		expect(normalizeColorScheme('slate')).toBe('slate');
		expect(normalizeColorScheme('forest')).toBe('forest');
		expect(normalizeColorScheme('high-contrast')).toBe('high-contrast');
		expect(normalizeColorScheme('unknown')).toBe('paper');
		expect(normalizeColorScheme(null)).toBe('paper');
		expect(COLOR_SCHEME_OPTIONS.map((option) => option.id)).toEqual([
			'paper',
			'neutral',
			'slate',
			'forest',
			'high-contrast'
		]);
	});

	it.each(
		COLOR_SCHEME_OPTIONS.flatMap((option) => [
			[option.id, 'dark' as EffectiveTheme],
			[option.id, 'light' as EffectiveTheme]
		])
	)('meets WCAG contrast thresholds and keeps --color-video dark for %s (%s)', (scheme, mode) => {
		const tokens = resolveSchemeTokens(scheme, mode);
		const textMin = scheme === 'high-contrast' ? 7 : 4.5;
		const surfaces = ['--color-ground', '--color-surface', '--color-raised'] as const;

		for (const surface of surfaces) {
			expect(
				contrastRatio(tokens['--color-text'], tokens[surface]),
				`${scheme}/${mode} text on ${surface}`
			).toBeGreaterThanOrEqual(textMin);
			expect(
				contrastRatio(tokens['--color-text-muted'], tokens[surface]),
				`${scheme}/${mode} muted on ${surface}`
			).toBeGreaterThanOrEqual(textMin);
			expect(
				contrastRatio(tokens['--color-text-faint'], tokens[surface]),
				`${scheme}/${mode} faint on ${surface}`
			).toBeGreaterThanOrEqual(textMin);
		}

		expect(
			contrastRatio(tokens['--color-on-primary'], tokens['--color-primary']),
			`${scheme}/${mode} on-primary on primary`
		).toBeGreaterThanOrEqual(textMin);

		for (const statusToken of [
			'--color-live-text',
			'--color-activity-text',
			'--color-healthy-text'
		] as const) {
			expect(
				contrastRatio(tokens[statusToken], tokens['--color-ground']),
				`${scheme}/${mode} ${statusToken} on ground`
			).toBeGreaterThanOrEqual(textMin);
			expect(
				contrastRatio(tokens[statusToken], tokens['--color-surface']),
				`${scheme}/${mode} ${statusToken} on surface`
			).toBeGreaterThanOrEqual(textMin);
		}

		expect(
			contrastRatio(tokens['--color-primary'], tokens['--color-ground']),
			`${scheme}/${mode} primary focus on ground`
		).toBeGreaterThanOrEqual(3);
		expect(
			contrastRatio(tokens['--color-primary'], tokens['--color-surface']),
			`${scheme}/${mode} primary focus on surface`
		).toBeGreaterThanOrEqual(3);

		expect(tokens['--color-video']).toBe('#0a0b0c');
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

	it('normalizes display time zone preferences and fails safe to UTC when site or browser zones are unavailable', () => {
		expect(DISPLAY_TIMEZONE_STORAGE_KEY).toBe('keeppeek-display-timezone');
		expect(DISPLAY_TIMEZONE_OPTIONS.map((option) => option.id)).toEqual(['utc', 'site', 'browser']);
		expect(normalizeDisplayTimeZonePreference('utc')).toBe('utc');
		expect(normalizeDisplayTimeZonePreference('site')).toBe('site');
		expect(normalizeDisplayTimeZonePreference('browser')).toBe('browser');
		expect(normalizeDisplayTimeZonePreference('unexpected')).toBe('utc');
		expect(normalizeDisplayTimeZonePreference(null)).toBe('utc');

		const refMs = Date.parse('2026-08-18T12:00:00Z');
		expect(resolveDisplayTimeZone('utc', 'America/Los_Angeles', 'Asia/Tokyo', refMs)).toMatchObject(
			{
				mode: 'utc',
				timeZone: 'UTC',
				shortLabel: 'UTC',
				fallbackReason: null
			}
		);
		expect(
			resolveDisplayTimeZone('site', 'America/Los_Angeles', 'Asia/Tokyo', refMs)
		).toMatchObject({
			mode: 'site',
			timeZone: 'America/Los_Angeles',
			fallbackReason: null
		});
		expect(resolveDisplayTimeZone('site', null, 'Asia/Tokyo', refMs)).toMatchObject({
			mode: 'site',
			timeZone: 'UTC',
			shortLabel: 'UTC'
		});
		expect(resolveDisplayTimeZone('site', null, 'Asia/Tokyo', refMs).fallbackReason).toBeTruthy();
		expect(resolveDisplayTimeZone('site', 'Mars/Olympus_Mons', 'Asia/Tokyo', refMs)).toMatchObject({
			mode: 'site',
			timeZone: 'UTC',
			shortLabel: 'UTC'
		});
		expect(
			resolveDisplayTimeZone('browser', 'America/Los_Angeles', 'Asia/Tokyo', refMs)
		).toMatchObject({
			mode: 'browser',
			timeZone: 'Asia/Tokyo',
			fallbackReason: null
		});
		expect(
			resolveDisplayTimeZone('browser', 'America/Los_Angeles', 'Invalid/Zone', refMs)
		).toMatchObject({
			mode: 'browser',
			timeZone: 'UTC',
			shortLabel: 'UTC'
		});
	});

	it('maps the 3-choice update policy without misrepresenting notify mode or using Stable', () => {
		expect(UPDATE_POLICY_OPTIONS.map((option) => option.label)).toEqual([
			'Master builds',
			'Releases',
			'Manual'
		]);
		expect(UPDATE_POLICY_OPTIONS.some((option) => option.label === 'Stable')).toBe(false);

		const baseSupervisor: SupervisorUpdateStatus = {
			supervised: true,
			active_channel: 'release',
			configured_channel: 'release',
			update_mode: 'auto',
			update_check_supported: true,
			update_check_unavailable_reason: null,
			running_slot: 'slot-a',
			running_version: '0.4.1',
			pending_slot: null,
			pending_version: null,
			last_checked_unix_ms: null,
			allow_local: false,
			status_detail: null
		};

		expect(resolveUpdatePolicyChoice(null)).toBeNull();
		expect(resolveUpdatePolicyChoice(baseSupervisor)).toBe('release');
		expect(
			resolveUpdatePolicyChoice({
				...baseSupervisor,
				active_channel: 'main',
				configured_channel: 'main',
				update_mode: 'auto'
			})
		).toBe('main');
		expect(resolveUpdatePolicyChoice({ ...baseSupervisor, update_mode: 'manual' })).toBe('manual');
		expect(resolveUpdatePolicyChoice({ ...baseSupervisor, update_mode: 'notify' })).toBeNull();

		expect(updateSettingsForPolicy('main')).toEqual({ channel: 'main', mode: 'auto' });
		expect(updateSettingsForPolicy('release')).toEqual({
			channel: 'release',
			mode: 'auto'
		});
		expect(updateSettingsForPolicy('manual')).toEqual({ channel: undefined, mode: 'manual' });

		expect(
			resolveRemoteUpdateChannel({
				...baseSupervisor,
				configured_channel: null,
				active_channel: 'main'
			})
		).toBe('main');
		expect(formatSupervisorChannelSummary(null)).toEqual({ label: 'Unavailable', muted: true });
		expect(
			formatSupervisorChannelSummary({
				...baseSupervisor,
				supervised: false,
				active_channel: null,
				configured_channel: 'release'
			})
		).toEqual({ label: 'Standalone (configured: release)', muted: false });
		expect(formatSupervisorChannelSummary(baseSupervisor)).toEqual({
			label: 'release (auto)',
			muted: false
		});
		expect(
			formatSupervisorChannelSummary({
				...baseSupervisor,
				active_channel: 'main',
				configured_channel: 'main',
				update_mode: 'manual'
			})
		).toEqual({ label: 'main (manual)', muted: false });
	});

	it('validates installer URLs strictly against https://github.com/xnorpx/keeppeek/', () => {
		expect(
			safeInstallerUrl(
				'https://github.com/xnorpx/keeppeek/releases/download/v2.0.0/keeppeek-2.0.0-windows-x86_64-installer.exe'
			)
		).toBe(
			'https://github.com/xnorpx/keeppeek/releases/download/v2.0.0/keeppeek-2.0.0-windows-x86_64-installer.exe'
		);
		expect(safeInstallerUrl('https://github.com/xnorpx/keeppeek/releases/latest')).toBe(
			'https://github.com/xnorpx/keeppeek/releases/latest'
		);
		expect(safeInstallerUrl('http://github.com/xnorpx/keeppeek/releases')).toBeNull();
		expect(safeInstallerUrl('https://evil.example/xnorpx/keeppeek/installer.exe')).toBeNull();
		expect(safeInstallerUrl('https://github.com/other/keeppeek/releases')).toBeNull();
		expect(
			safeInstallerUrl('https://github.com/xnorpx/keeppeek/../other/releases/installer.exe')
		).toBeNull();
		expect(safeInstallerUrl('javascript:alert(1)')).toBeNull();
		expect(safeInstallerUrl(null)).toBeNull();
	});

	it('derives About build identity and status badges safely across all lifecycle states', () => {
		expect(formatBuildChannelLabel('main')).toBe('Master');
		expect(formatBuildChannelLabel('release')).toBe('Release');
		expect(formatBuildChannelLabel('local')).toBe('Development');
		expect(formatBuildChannelLabel(null)).toBeNull();
		expect(formatShortCommitSha('8b742a161c06b1650f1d')).toBe('8b742a16');
		expect(formatShortCommitSha('   ')).toBeNull();

		// Safe when supervisor is undefined (e.g. DemoLogsDiagnosticsStory)
		const minimal = deriveAboutSystemStatus({
			version: '0.4.1-dev',
			system: {}
		} as unknown as ServerHealthResponse);
		expect(minimal.runningVersion).toBe('0.4.1-dev');
		expect(minimal.buildChannelLabel).toBeNull();
		expect(minimal.shortCommitSha).toBeNull();
		expect(minimal.badge.kind).toBe('not-checked');

		const makeHealthWithSupervisor = (
			overrides: Partial<SupervisorUpdateStatus>
		): ServerHealthResponse =>
			({
				version: '0.4.1',
				system: {
					supervisor: {
						supervised: true,
						active_channel: 'main',
						configured_channel: 'main',
						update_mode: 'auto',
						update_check_supported: true,
						update_check_unavailable_reason: null,
						running_slot: 'main-1234',
						running_version: '0.4.1-main.1234',
						pending_slot: null,
						pending_version: null,
						last_checked_unix_ms: 1_750_000_000_000,
						allow_local: false,
						status_detail: null,
						build_commit_sha: '8b742a161c06b165',
						build_seq: 1234,
						build_channel: 'main',
						supervisor_version: '0.4.1',
						runner_protocol_version: 2,
						...overrides
					}
				}
			}) as unknown as ServerHealthResponse;

		const upToDate = deriveAboutSystemStatus(
			makeHealthWithSupervisor({ up_to_date: true, update_available: false })
		);
		expect(upToDate).toMatchObject({
			runningVersion: '0.4.1-main.1234',
			buildChannelLabel: 'Master',
			shortCommitSha: '8b742a16',
			buildSeq: 1234,
			supervisorVersion: '0.4.1',
			runningSlot: 'main-1234',
			runnerProtocolVersion: 2,
			badge: { kind: 'up-to-date', label: 'Up to date', tone: 'healthy' }
		});

		const available = deriveAboutSystemStatus(
			makeHealthWithSupervisor({
				up_to_date: false,
				update_available: true,
				remote_tag: 'main-1235',
				remote_build_seq: 1235,
				remote_commit_sha: 'abcdef0123456789'
			})
		);
		expect(available.badge).toMatchObject({
			kind: 'update-available',
			label: 'Update available',
			tone: 'accent'
		});
		expect(available.targetSummary).toBe('main-1235 (#1235 · abcdef01)');

		const installerRequired = deriveAboutSystemStatus(
			makeHealthWithSupervisor({
				update_available: true,
				requires_fresh_install: true,
				breaking_runner_reason: 'Runner protocol v3 requires the Windows installer.',
				installer_url: 'https://github.com/xnorpx/keeppeek/releases/tag/v1.0.0'
			})
		);
		expect(installerRequired.badge).toMatchObject({
			kind: 'installer-required',
			label: 'Installer required',
			tone: 'warning'
		});
		expect(installerRequired.updateAvailable).toBe(false);
		expect(installerRequired.installerUrl).toBe(
			'https://github.com/xnorpx/keeppeek/releases/tag/v1.0.0'
		);

		const untrustedInstaller = deriveAboutSystemStatus(
			makeHealthWithSupervisor({
				requires_fresh_install: true,
				installer_url: 'https://malicious.invalid/installer.exe'
			})
		);
		expect(untrustedInstaller.installerUrl).toBeNull();

		expect(
			deriveAboutSystemStatus(makeHealthWithSupervisor({ update_state: 'downloading' })).badge.kind
		).toBe('downloading');
		expect(
			deriveAboutSystemStatus(makeHealthWithSupervisor({ update_state: 'staged' })).badge.kind
		).toBe('staged');
		expect(
			deriveAboutSystemStatus(makeHealthWithSupervisor({ update_state: 'applying' })).badge.kind
		).toBe('applying');
		expect(
			deriveAboutSystemStatus(
				makeHealthWithSupervisor({
					update_state: 'error',
					last_update_error: 'Manifest signature verification failed.'
				})
			).badge
		).toMatchObject({
			kind: 'error',
			label: 'Error',
			detail: 'Manifest signature verification failed.'
		});

		const freshCheck: UpdateCheckResult = {
			channel: 'main',
			current_version: '0.4.1-main.1234',
			current_commit_sha: '8b742a161c06b165',
			current_build_seq: 1234,
			not_modified: false,
			compatible_tag: 'main-1240',
			compatible_version: '0.4.1-main.1240',
			signed_manifest_available: true,
			standalone_binary_available: true,
			newer_major_version: null,
			requires_fresh_install: false,
			checked_at_unix_ms: 1_750_000_050_000,
			update_available: true,
			supervisor: null,
			compatible_build_seq: 1240,
			compatible_commit_sha: '1122334455667788',
			up_to_date: false
		};
		const fromCheck = deriveAboutSystemStatus(
			makeHealthWithSupervisor({ up_to_date: true }),
			freshCheck
		);
		expect(fromCheck.badge.kind).toBe('update-available');
		expect(fromCheck.targetSummary).toBe('main-1240 (#1240 · 11223344)');

		// Stale local checks are ignored once running version, commit SHA, or build seq changes.
		const swappedVersionHealth = makeHealthWithSupervisor({
			running_version: '0.4.1-main.1240',
			build_commit_sha: '1122334455667788',
			build_seq: 1240,
			up_to_date: true,
			update_available: false
		});
		expect(isCheckResultCurrent(freshCheck, swappedVersionHealth.system.supervisor!)).toBe(false);
		const afterVersionSwap = deriveAboutSystemStatus(swappedVersionHealth, freshCheck);
		expect(afterVersionSwap.badge.kind).toBe('up-to-date');
		expect(afterVersionSwap.shortCommitSha).toBe('11223344');
		expect(afterVersionSwap.buildSeq).toBe(1240);

		const swappedCommitHealth = makeHealthWithSupervisor({
			running_version: '0.4.1-main.1234',
			build_commit_sha: '9988776655443322',
			build_seq: 1234,
			up_to_date: true,
			update_available: false
		});
		expect(isCheckResultCurrent(freshCheck, swappedCommitHealth.system.supervisor!)).toBe(false);
		expect(deriveAboutSystemStatus(swappedCommitHealth, freshCheck).shortCommitSha).toBe(
			'99887766'
		);

		const swappedSeqHealth = makeHealthWithSupervisor({
			running_version: '0.4.1-main.1234',
			build_commit_sha: '8b742a161c06b165',
			build_seq: 1235,
			up_to_date: true,
			update_available: false
		});
		expect(isCheckResultCurrent(freshCheck, swappedSeqHealth.system.supervisor!)).toBe(false);
		expect(deriveAboutSystemStatus(swappedSeqHealth, freshCheck).buildSeq).toBe(1235);
	});
});
