import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { AppearanceState } from '$lib/appearance-state.svelte';
import type { ServerHealthResponse, UpdateCheckResult } from '$lib/types';
import '../../app.css';

vi.mock('$lib/appearance-context', () => ({
	useAppearanceState: () => new AppearanceState()
}));

import AppearanceSystemSection from './AppearanceSystemSection.svelte';

function makeHealth(overrides: Partial<ServerHealthResponse['system']> = {}): ServerHealthResponse {
	return {
		status: 'healthy',
		health_contract_version: 1,
		generated_at_ms: 1_750_000_000_000,
		uptime_seconds: 7_200,
		version: '0.1.0',
		totals: {
			configured_cameras: 0,
			connected_cameras: 0,
			fresh_cameras: 0,
			decodable_cameras: 0,
			recording_requested_cameras: 0,
			recording_cameras: 0,
			unknown_cameras: 0,
			configured_video_streams: 0,
			connected_video_streams: 0,
			fresh_video_streams: 0,
			decodable_video_streams: 0,
			recording_requested_video_streams: 0,
			recording_video_streams: 0,
			ingress_fps: 0,
			ingress_bitrate_bps: 0,
			frames: 0,
			keyframes: 0,
			drops: 0,
			errors: 0,
			reconnects: 0
		},
		system: {
			host_name: 'nvr.local',
			os_name: 'Linux',
			os_version: 'Ubuntu 24.04',
			kernel_version: '6.8',
			architecture: 'x86_64',
			system_uptime_seconds: 1000,
			boot_time_seconds: 100,
			logical_cores: 4,
			physical_cores: 4,
			cpu_brand: 'Test CPU',
			system_cpu_percent: 10,
			process: {
				pid: 123,
				name: 'keeppeek',
				executable: '/opt/keeppeek/keeppeek',
				working_directory: '/opt/keeppeek',
				cpu_percent: 1,
				cpu_capacity_percent: 1,
				cpu_core_equivalents: 0.1,
				resident_memory_bytes: 1024,
				memory_capacity_percent: 1,
				virtual_memory_bytes: 2048,
				started_at_seconds: 100,
				uptime_seconds: 7200,
				tasks: 4,
				read_bytes_per_second: 0,
				write_bytes_per_second: 0,
				total_read_bytes: 0,
				total_written_bytes: 0
			},
			memory: {
				total_bytes: 1024,
				used_bytes: 512,
				available_bytes: 512,
				total_swap_bytes: 0,
				used_swap_bytes: 0
			},
			load: { one_minute: 0, five_minutes: 0, fifteen_minutes: 0 },
			cpus: [],
			network_egress_bps: 0,
			networks: [],
			disks: [],
			temperatures: [],
			timezone_name: 'America/New_York',
			timezone_offset_seconds: -18_000,
			config_file_path: '/etc/keeppeek/config.toml',
			supervisor: {
				supervised: true,
				active_channel: 'release',
				configured_channel: 'release',
				update_mode: 'notify',
				update_check_supported: true,
				update_check_unavailable_reason: null,
				running_slot: 'release-0.1.0-0123456789abcdef',
				running_version: '0.1.0',
				pending_slot: null,
				pending_version: null,
				last_checked_unix_ms: null,
				allow_local: false,
				status_detail: null
			},
			...overrides
		},
		storage: {
			medium_term_path: '/var/lib/keeppeek',
			long_term_path: '/var/lib/keeppeek',
			paths_are_same: true,
			short_term_seconds: 60,
			medium_term_seconds: 300,
			flush_interval_seconds: 5,
			write_buffer_bytes: 1024,
			long_term_max_bytes: 10_000_000,
			minimum_free_bytes: 1024,
			maximum_used_percent: null,
			warning_free_bytes: 1024,
			critical_free_bytes: 512,
			cleanup_hysteresis_gb: undefined,
			cleanup_hysteresis_bytes: 0,
			catalog_bytes: null,
			catalog: null,
			safety: null,
			demand: { active_streams: 0, total_viewers: 0, leased_streams: 0, streams: [] }
		} as unknown as ServerHealthResponse['storage'],
		webrtc: {
			active_sessions: 0,
			adaptive_sessions: 0,
			browser_sessions: 0,
			browser_tracks: 0,
			fixed_sessions: 0,
			active_main: 0,
			active_sub: 0,
			requested_auto: 0,
			requested_high: 0,
			requested_low: 0,
			estimated_bitrate_min_bps: null,
			estimated_bitrate_avg_bps: null,
			estimated_bitrate_max_bps: null,
			source_bitrate_bps: 0,
			published_frames: 0,
			published_bytes: 0,
			delivered_frames: 0,
			written_frames: 0,
			queue_capacity: 0,
			queued_frames: 0,
			queue_depth_max: 0,
			queue_high_water: 0,
			queue_drops: 0,
			queue_discarded_frames: 0,
			queue_recovery_drops: 0,
			session_queues: [],
			sources: []
		},
		cameras: [],
		issues: []
	};
}

describe('AppearanceSystemSection', () => {
	it('renders server timezone, config path, active supervised channel, maintenance link, and triggers update checks', async () => {
		const checkResult: UpdateCheckResult = {
			channel: 'release',
			current_version: '0.1.0',
			not_modified: false,
			compatible_tag: '0.1.2',
			compatible_version: '0.1.2',
			signed_manifest_available: true,
			standalone_binary_available: true,
			newer_major_version: null,
			requires_fresh_install: false,
			checked_at_unix_ms: 1_750_000_123_000,
			update_available: true,
			supervisor: null
		};
		const oncheckupdates = vi.fn(async () => checkResult);

		const { container } = await render(AppearanceSystemSection, {
			health: makeHealth(),
			recordingMaintenanceSupported: true,
			timeZoneOverride: 'America/New_York',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates
		});

		await expect.element(page.getByText('America/New_York (UTC-05:00)')).toBeVisible();
		await expect.element(page.getByText('/etc/keeppeek/config.toml')).toBeVisible();
		await expect.element(page.getByText('release (notify)')).toBeVisible();
		await expect
			.element(page.getByRole('link', { name: 'Open maintenance' }))
			.toHaveAttribute('href', '/recordings/maintenance');

		expect(container.textContent).not.toContain('Clock preference');
		expect(container.textContent).not.toContain('Week starts');
		expect(container.textContent).not.toContain('Erase unavailable');
		expect(container.textContent).not.toContain('Path unavailable');

		const button = page.getByRole('button', { name: 'Check for updates' });
		await expect.element(button).toBeEnabled();
		await button.click();
		expect(oncheckupdates).toHaveBeenCalledTimes(1);
		await expect.element(page.getByText(/Update available on release:\s+0\.1\.2/)).toBeVisible();
	});

	it('renders standalone deployments honestly without stub disabled buttons', async () => {
		const { container } = await render(AppearanceSystemSection, {
			health: makeHealth({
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
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn()
		});

		await expect.element(page.getByText('Standalone (unsupervised)')).toBeVisible();
		await expect.element(page.getByText('Manual upgrades only')).toBeVisible();
		expect(container.textContent).not.toContain('Update check unavailable');
		expect(container.textContent).not.toContain('Erase unavailable');
	});

	it('selects color schemes independently of theme mode and persists to localStorage and html dataset', async () => {
		localStorage.clear();
		delete document.documentElement.dataset.colorScheme;
		delete document.documentElement.dataset.theme;
		delete document.documentElement.dataset.themePreference;

		await render(AppearanceSystemSection, {
			health: makeHealth(),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn()
		});

		const radiogroup = page.getByRole('radiogroup', { name: 'Color scheme' });
		await expect.element(radiogroup).toBeVisible();

		const paperRadio = page.getByRole('radio', { name: /KeepPeek Paper/i });
		const neutralRadio = page.getByRole('radio', { name: /Dark & White/i });
		const slateRadio = page.getByRole('radio', { name: /Cool Slate/i });
		const forestRadio = page.getByRole('radio', { name: /Forest/i });
		const highContrastRadio = page.getByRole('radio', { name: /High Contrast/i });

		await expect.element(paperRadio).toHaveAttribute('aria-checked', 'true');

		await neutralRadio.click();
		await expect.element(neutralRadio).toHaveAttribute('aria-checked', 'true');
		await expect.element(paperRadio).toHaveAttribute('aria-checked', 'false');
		expect(document.documentElement.dataset.colorScheme).toBe('neutral');
		expect(localStorage.getItem('keeppeek-color-scheme')).toBe('neutral');

		await page.getByRole('button', { name: 'Light' }).click();
		expect(document.documentElement.dataset.theme).toBe('light');
		expect(document.documentElement.dataset.colorScheme).toBe('neutral');
		await expect.element(neutralRadio).toHaveAttribute('aria-checked', 'true');

		await slateRadio.click();
		expect(document.documentElement.dataset.colorScheme).toBe('slate');
		expect(document.documentElement.dataset.theme).toBe('light');

		await forestRadio.click();
		expect(document.documentElement.dataset.colorScheme).toBe('forest');

		await highContrastRadio.click();
		expect(document.documentElement.dataset.colorScheme).toBe('high-contrast');
		expect(localStorage.getItem('keeppeek-color-scheme')).toBe('high-contrast');
	});

	it('switches Display time zone between UTC, Site, and Browser, persists to localStorage, and fails safe when server timezone is absent', async () => {
		localStorage.clear();
		const view = await render(AppearanceSystemSection, {
			health: makeHealth({
				timezone_name: 'America/Los_Angeles',
				timezone_offset_seconds: -25_200
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'Asia/Tokyo',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn()
		});

		const group = page.getByRole('group', { name: 'Display time zone' });
		await expect.element(group).toBeVisible();
		const optionLabels = [...group.element().querySelectorAll('button')].map((button) =>
			button.textContent?.trim()
		);
		expect(optionLabels).toEqual(['UTC', 'Site', 'Browser']);
		const utcButton = group.getByRole('button', { name: 'UTC', exact: true });
		const siteButton = group.getByRole('button', { name: 'Site', exact: true });
		const browserButton = group.getByRole('button', { name: 'Browser', exact: true });

		await expect.element(utcButton).toHaveAttribute('aria-pressed', 'true');
		await siteButton.click();
		await expect.element(siteButton).toHaveAttribute('aria-pressed', 'true');
		expect(localStorage.getItem('keeppeek-display-timezone')).toBe('site');
		expect(view.container.querySelector('[data-display-timezone-summary]')?.textContent).toContain(
			'America/Los_Angeles'
		);

		await browserButton.click();
		await expect.element(browserButton).toHaveAttribute('aria-pressed', 'true');
		expect(localStorage.getItem('keeppeek-display-timezone')).toBe('browser');
		expect(view.container.querySelector('[data-display-timezone-summary]')?.textContent).toContain(
			'Asia/Tokyo'
		);

		await view.unmount();

		// When server timezone is missing, Site falls back safely to UTC with an explicit notice.
		localStorage.setItem('keeppeek-display-timezone', 'site');
		const fallbackView = await render(AppearanceSystemSection, {
			health: makeHealth({
				timezone_name: null,
				timezone_offset_seconds: null
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'Asia/Tokyo',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn()
		});
		const summary = fallbackView.container.querySelector('[data-display-timezone-summary]');
		expect(summary?.textContent).toContain('UTC (site unavailable)');
		expect(summary?.textContent).toContain('Server time zone is unavailable. Displaying UTC.');
		await fallbackView.unmount();
		localStorage.clear();
	});

	it('does not loop or mutate shared appearance state when rendered with divergent health timezone props', async () => {
		localStorage.setItem('keeppeek-display-timezone', 'site');
		try {
			const view = await render(AppearanceSystemSection, {
				health: makeHealth({ timezone_name: 'America/New_York' }),
				recordingMaintenanceSupported: false,
				timeZoneOverride: 'UTC',
				reducedMotionOverride: false,
				onrestart: vi.fn(),
				oncheckupdates: vi.fn()
			});
			await view.rerender({
				health: makeHealth({ timezone_name: 'America/Los_Angeles' }),
				recordingMaintenanceSupported: false,
				timeZoneOverride: 'UTC',
				reducedMotionOverride: false,
				onrestart: vi.fn(),
				oncheckupdates: vi.fn()
			});
			expect(
				view.container.querySelector('[data-display-timezone-summary]')?.textContent
			).toContain('America/Los_Angeles');
			await view.unmount();
		} finally {
			localStorage.clear();
		}
	});

	it('renders About build metadata, Up to date badge, and switches Master builds, Releases, and Manual policies', async () => {
		const onSetUpdatePolicy = vi.fn();
		const view = await render(AppearanceSystemSection, {
			health: makeHealth({
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'release-0.4.2-slot-a',
					running_version: '0.4.2',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_000_000,
					allow_local: false,
					status_detail: null,
					build_commit_sha: '8b742a161c06b1650f1d',
					build_seq: 1234,
					build_channel: 'release',
					supervisor_version: '0.4.2',
					runner_protocol_version: 2,
					up_to_date: true,
					update_available: false,
					update_state: 'idle'
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn(),
			onSetUpdatePolicy
		});

		const about = view.container.querySelector('[data-about-keeppeek]');
		expect(about?.textContent).toContain('0.4.2');
		expect(about?.textContent).toContain('Release');
		expect(about?.textContent).toContain('8b742a16');
		expect(about?.textContent).toContain('#1234');
		expect(about?.textContent).toContain('release-0.4.2-slot-a');
		expect(about?.textContent).toContain('v2');
		await expect.element(page.getByText('Up to date', { exact: true })).toBeVisible();

		const policyGroup = page.getByRole('group', { name: 'Update policy' });
		const masterButton = policyGroup.getByRole('button', { name: 'Master builds', exact: true });
		const releasesButton = policyGroup.getByRole('button', { name: 'Releases', exact: true });
		const manualButton = policyGroup.getByRole('button', { name: 'Manual', exact: true });

		await expect.element(releasesButton).toHaveAttribute('aria-pressed', 'true');
		await expect.element(masterButton).toHaveAttribute('aria-pressed', 'false');
		await expect.element(manualButton).toHaveAttribute('aria-pressed', 'false');

		// Re-clicking the already-selected policy must not send a redundant save.
		await releasesButton.click();
		expect(onSetUpdatePolicy).toHaveBeenCalledTimes(0);

		await masterButton.click();
		expect(onSetUpdatePolicy).toHaveBeenNthCalledWith(1, 'main', 'auto');

		await manualButton.click();
		expect(onSetUpdatePolicy).toHaveBeenNthCalledWith(2, undefined, 'manual');

		await view.rerender({
			health: makeHealth({
				supervisor: {
					supervised: true,
					active_channel: 'main',
					configured_channel: 'main',
					update_mode: 'auto',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'main-1234',
					running_version: '0.4.2',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_000_000,
					allow_local: false,
					status_detail: null,
					up_to_date: true,
					update_available: false,
					update_state: 'idle'
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn(),
			onSetUpdatePolicy
		});
		await releasesButton.click();
		expect(onSetUpdatePolicy).toHaveBeenNthCalledWith(3, 'release', 'auto');
		expect(view.container.textContent).not.toContain('Stable');
		await view.unmount();
	});

	it('triggers Update now when a compatible update is available and shows Installer required safely on breaking runner updates', async () => {
		const onApplyUpdate = vi.fn();
		const view = await render(AppearanceSystemSection, {
			health: makeHealth({
				supervisor: {
					supervised: true,
					active_channel: 'main',
					configured_channel: 'main',
					update_mode: 'manual',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'main-1234',
					running_version: '0.4.2-main.1234',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_000_000,
					allow_local: false,
					status_detail: null,
					build_channel: 'main',
					update_available: true,
					up_to_date: false,
					remote_tag: 'main-1235',
					remote_build_seq: 1235,
					remote_commit_sha: 'abcdef0123456789',
					requires_fresh_install: false,
					update_state: 'idle'
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn(),
			onApplyUpdate
		});

		await expect.element(page.getByText('Update available', { exact: true })).toBeVisible();
		const updateNow = page.getByRole('button', { name: 'Update now', exact: true });
		await expect.element(updateNow).toBeEnabled();
		await updateNow.click();
		expect(onApplyUpdate).toHaveBeenCalledWith('main');

		await view.rerender({
			health: makeHealth({
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'release-0.4.2',
					running_version: '0.4.2',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_100_000,
					allow_local: false,
					status_detail: null,
					update_available: true,
					requires_fresh_install: true,
					breaking_runner_reason: 'Runner protocol bumped from v1 to v2.',
					installer_url:
						'https://github.com/xnorpx/keeppeek/releases/download/v1.0.0/keeppeek-1.0.0-windows-x86_64-installer.exe',
					update_state: 'idle'
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn(),
			onApplyUpdate
		});

		await expect.element(page.getByText('Installer required', { exact: true })).toBeVisible();
		await expect.element(page.getByText('Runner protocol bumped from v1 to v2.')).toBeVisible();
		const installerLink = page.getByRole('link', { name: 'Download Windows installer' });
		await expect
			.element(installerLink)
			.toHaveAttribute(
				'href',
				'https://github.com/xnorpx/keeppeek/releases/download/v1.0.0/keeppeek-1.0.0-windows-x86_64-installer.exe'
			);
		await expect.element(installerLink).toHaveAttribute('target', '_blank');
		await expect.element(installerLink).toHaveAttribute('rel', 'noopener noreferrer');
		expect(
			[...view.container.querySelectorAll('button')].some((btn) =>
				btn.textContent?.includes('Update now')
			)
		).toBe(false);

		// Untrusted installer URLs must never render as clickable links.
		await view.rerender({
			health: makeHealth({
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					update_check_unavailable_reason: null,
					running_slot: 'release-0.4.2',
					running_version: '0.4.2',
					pending_slot: null,
					pending_version: null,
					last_checked_unix_ms: 1_750_000_200_000,
					allow_local: false,
					status_detail: null,
					requires_fresh_install: true,
					breaking_runner_reason: 'Runner update required.',
					installer_url: 'https://untrusted.example/keeppeek-installer.exe',
					update_state: 'idle'
				}
			}),
			recordingMaintenanceSupported: false,
			timeZoneOverride: 'UTC',
			reducedMotionOverride: false,
			onrestart: vi.fn(),
			oncheckupdates: vi.fn(),
			onApplyUpdate
		});
		expect(view.container.querySelector('[data-installer-required-notice] a')).toBeNull();
		await view.unmount();
	});

	it('clears stale check results on build swap or successful apply, disables Update now during policy saves, and unlocks controls on poll timeout', async () => {
		const checkResult: UpdateCheckResult = {
			channel: 'main',
			current_version: '0.4.2',
			current_commit_sha: '8b742a161c06b165',
			current_build_seq: 1234,
			not_modified: false,
			compatible_tag: 'main-1240',
			compatible_version: '0.4.3',
			compatible_build_seq: 1240,
			compatible_commit_sha: 'fedcba9876543210',
			signed_manifest_available: true,
			standalone_binary_available: true,
			newer_major_version: null,
			requires_fresh_install: false,
			checked_at_unix_ms: 1_750_000_050_000,
			update_available: true,
			up_to_date: false,
			supervisor: null
		};
		const oncheckupdates = vi.fn(async () => checkResult);
		const onApplyUpdate = vi.fn(async () => true);

		const baseSupervisor = {
			supervised: true,
			active_channel: 'main' as const,
			configured_channel: 'main' as const,
			update_mode: 'manual' as const,
			update_check_supported: true,
			update_check_unavailable_reason: null,
			running_slot: 'main-1234',
			running_version: '0.4.2',
			pending_slot: null,
			pending_version: null,
			last_checked_unix_ms: 1_750_000_000_000,
			allow_local: false,
			status_detail: null,
			build_commit_sha: '8b742a161c06b165',
			build_seq: 1234,
			build_channel: 'main',
			up_to_date: false,
			update_available: false,
			update_state: 'idle' as const
		};

		const view = await render(AppearanceSystemSection, {
			health: makeHealth({ supervisor: baseSupervisor }),
			updatePolicyBusy: true,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});

		// Run check while not busy, then verify updatePolicyBusy locks Update now.
		await view.rerender({
			health: makeHealth({ supervisor: baseSupervisor }),
			updatePolicyBusy: false,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});
		await page.getByRole('button', { name: 'Check for updates' }).click();
		await expect.element(page.getByText('Update available', { exact: true })).toBeVisible();
		await expect.element(page.getByText(/Update available on main:\s+main-1240/)).toBeVisible();

		await view.rerender({
			health: makeHealth({ supervisor: baseSupervisor }),
			updatePolicyBusy: true,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});
		await expect
			.element(page.getByRole('button', { name: 'Update now', exact: true }))
			.toBeDisabled();

		// Rerendering with a swapped build invalidates the stale local check result.
		await view.rerender({
			health: makeHealth({
				supervisor: {
					...baseSupervisor,
					running_version: '0.4.3',
					build_commit_sha: 'fedcba9876543210',
					build_seq: 1240,
					up_to_date: true,
					update_available: false
				}
			}),
			updatePolicyBusy: false,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});
		await expect.element(page.getByText('Up to date', { exact: true })).toBeVisible();
		expect(view.container.textContent).not.toContain('Update available on main');
		expect(view.container.querySelector('[data-about-keeppeek]')?.textContent).toContain(
			'fedcba98'
		);

		// When poll budget expires while still applying, controls unlock cleanly.
		await view.rerender({
			health: makeHealth({
				supervisor: {
					...baseSupervisor,
					update_available: true,
					update_state: 'applying'
				}
			}),
			updatePolicyBusy: false,
			updatePollTimedOut: true,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});
		await expect.element(page.getByRole('button', { name: 'Check for updates' })).toBeEnabled();
		await expect
			.element(page.getByRole('button', { name: 'Update now', exact: true }))
			.toBeEnabled();

		// Triggering Update now clears local check results on success.
		await view.rerender({
			health: makeHealth({ supervisor: baseSupervisor }),
			updatePolicyBusy: false,
			updatePollTimedOut: false,
			onrestart: vi.fn(),
			oncheckupdates,
			onSetUpdatePolicy: vi.fn(),
			onApplyUpdate
		});
		await page.getByRole('button', { name: 'Check for updates' }).click();
		await expect.element(page.getByText(/Update available on main:\s+main-1240/)).toBeVisible();
		await page.getByRole('button', { name: 'Update now', exact: true }).click();
		expect(onApplyUpdate).toHaveBeenCalledTimes(1);
		expect(view.container.textContent).not.toContain('Update available on main');
		await view.unmount();
	});

	it('renders cleanly without update callbacks or supervisor health evidence', async () => {
		const view = await render(AppearanceSystemSection, {
			health: makeHealth({ supervisor: undefined }),
			onrestart: vi.fn()
		});
		await expect.element(page.getByText('Not checked yet', { exact: true })).toBeVisible();
		expect(view.container.querySelector('[data-update-policy]')).toBeNull();
		await view.unmount();
	});
});
