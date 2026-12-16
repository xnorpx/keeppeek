import { expect, test } from '@playwright/test';
import { mockControlPeer } from './fixtures/control-peer';
import { mixedCameras, mixedHealth } from './fixtures/peek';

const storage = {
	medium_term_path: '/recordings/medium',
	long_term_path: '/recordings/long',
	recording_catalog_path: '/recordings/long/recordings.db',
	event_thumbnail_path: '/recordings/long/.event-thumbnails',
	event_thumbnail_max_mb: 1024,
	short_term_secs: 120,
	medium_term_secs: 1800,
	flush_interval_secs: 60,
	write_buffer_bytes: 8192,
	long_term_max_gb: 0,
	minimum_free_gb: 10,
	maximum_used_percent: null,
	warning_free_gb: 20,
	critical_free_gb: 10,
	cleanup_hysteresis_gb: 5
};

const recordingEstimate = {
	estimated_bitrate_bps: 8_576_000,
	bytes_per_day: 92_620_800_000,
	known_streams: 2,
	unknown_streams: 0,
	estimated_retention_days: 2
};

test('redirects the retired Camera defaults bookmark to the Cameras fleet', async ({ page }) => {
	await mockControlPeer(page, { cameras: [], health: { cameras: [] } });

	await page.goto('/settings#camera-defaults');

	await expect(page).toHaveURL(/\/cameras$/);
	await expect(page.getByRole('heading', { name: 'Cameras', exact: true })).toBeVisible();
	await expect(page.getByText('No cameras configured.')).toBeVisible();
});

test('uses a searchable eleven-section mobile administration index with focused owners', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	const writes: string[] = [];
	page.on('request', (request) => {
		const pathname = new URL(request.url()).pathname;
		if (request.method() !== 'GET' && pathname !== '/create' && pathname !== '/delete') {
			writes.push(`${request.method()} ${request.url()}`);
		}
	});
	await mockControlPeer(page, {
		capabilityIds: ['keeppeek.backup.v1', 'keeppeek.identity.v1'],
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 2,
			storage: { ...storage, long_term_max_gb: 2048 },
			recording_estimate: { ...recordingEstimate, estimated_retention_days: 25.4 }
		},
		health: {
			version: '0.4.1-test',
			system: { disks: [] },
			storage: { long_term_max_bytes: 2_199_023_255_552, catalog: null }
		}
	});

	await page.goto('/settings');

	const index = page.locator('[data-mobile-settings-index]');
	const navigation = page.getByRole('navigation', { name: 'Settings sections' });
	await expect(index).toBeInViewport();
	await expect(
		page.locator('[data-mobile-settings-header]').getByRole('heading', { name: 'More' })
	).toBeVisible();
	await expect(navigation.getByRole('link')).toHaveCount(11);
	for (const label of [
		'Dashboards',
		'Runtime profiles',
		'Storage & retention',
		'Backup & restore',
		'Notifications',
		'Access',
		'Integrations',
		'Appearance & time',
		'Server',
		'System & updates',
		'Logs & diagnostics'
	]) {
		await expect(navigation.getByRole('link', { name: new RegExp(label) })).toBeVisible();
	}
	await expect(navigation.getByRole('link', { name: /Event sources/ })).toHaveCount(0);
	await expect(navigation.getByRole('link', { name: /Groups/ })).toHaveCount(0);
	await expect(index).toContainText('25 days');
	await expect(index).toContainText(':3000');
	await expect(index.getByText('—')).toHaveCount(0);
	await expect(page.getByRole('region', { name: 'Storage & retention' })).toBeHidden();

	await page.getByLabel('Search settings').fill('mcp');
	await expect(navigation.getByRole('link')).toHaveCount(1);
	await expect(navigation.getByRole('link', { name: /Integrations/ })).toBeVisible();
	await page.getByLabel('Search settings').fill('MQTT');
	await expect(navigation.getByRole('link')).toHaveCount(1);
	await expect(navigation.getByRole('link', { name: /Integrations/ })).toBeVisible();
	await page.getByLabel('Search settings').fill('');

	await navigation.getByRole('link', { name: /Access/ }).click();
	await expect(page).toHaveURL(/\/settings#access$/);
	await expect(page.locator('[data-mobile-settings-index]')).toHaveCount(0);
	await expect(page.locator('[data-mobile-settings-focus]')).toContainText('Access');
	await expect(page.locator('[data-mobile-settings-focus]')).toBeInViewport();
	const mobileAccess = page.locator('[data-mobile-access]');
	await expect(mobileAccess).toBeVisible();
	await expect(mobileAccess).toContainText('Access policy active');
	await expect(mobileAccess).toContainText('Access credentials');
	await expect(mobileAccess).toContainText('Active sessions');
	await expect(mobileAccess.getByRole('button', { name: 'Retrieve initial key' })).toBeEnabled();
	await expect(page.locator('[data-shell-mobile-nav]')).toHaveCount(0);
	await expect(
		page.locator('[data-mobile-settings-action-bar]').getByRole('button', { name: 'New token' })
	).toBeEnabled();
	const actionBarBox = await page.locator('[data-mobile-settings-action-bar]').boundingBox();
	const accessBox = await page.locator('#access').boundingBox();
	expect(actionBarBox).not.toBeNull();
	expect(accessBox).not.toBeNull();
	await page.evaluate(() => window.scrollTo(0, document.body.scrollHeight));
	const lastSessionButton = mobileAccess.locator('button, a').last();
	await expect(lastSessionButton).toBeVisible();
	const lastControlBox = await lastSessionButton.boundingBox();
	const updatedActionBarBox = await page.locator('[data-mobile-settings-action-bar]').boundingBox();
	expect(lastControlBox!.y + lastControlBox!.height).toBeLessThanOrEqual(
		updatedActionBarBox!.y + 1
	);
	await expect(page.getByRole('region', { name: 'Storage & retention' })).toBeHidden();

	await page.getByRole('link', { name: 'Back to settings sections' }).click();
	await expect(page).toHaveURL(/\/settings$/);
	await expect(page.locator('[data-mobile-settings-index]')).toBeVisible();
	await page
		.getByRole('navigation', { name: 'Settings sections' })
		.getByRole('link', { name: /Storage & retention/ })
		.click();
	await page.getByRole('button', { name: 'Change storage' }).click();
	await expect(page.getByLabel('Folder path')).toBeVisible();
	await expect(page.getByLabel('Folder path')).toBeFocused();
	await expect(page.getByLabel('Folder path')).toBeInViewport();
	expect(writes).toEqual([]);
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('retrieves the initial key once and rotates it through credential management', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const controls = await mockControlPeer(page, {
		accessKey: '550e8400-e29b-41d4-a716-446655440000',
		rotatedAccessKey: '3d813cbb-47fb-4a95-953d-1339b8ff7f54',
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		}
	});

	await page.goto('/settings#access');
	const access = page.locator('#access');
	await expect(access).toBeVisible();
	await expect(
		access.getByText('550e8400-e29b-41d4-a716-446655440000', { exact: true })
	).toHaveCount(0);
	await expect(
		access.getByText('3d813cbb-47fb-4a95-953d-1339b8ff7f54', { exact: true })
	).toHaveCount(0);

	await access.getByRole('button', { name: 'Retrieve initial key' }).click();
	await expect(
		access.getByText('550e8400-e29b-41d4-a716-446655440000', { exact: true })
	).toBeVisible();
	expect(controls.accessKeyReveals).toBe(1);

	await access.getByRole('button', { name: 'Rotate credential' }).click();
	await expect(
		access.getByText('3d813cbb-47fb-4a95-953d-1339b8ff7f54', { exact: true })
	).toBeVisible();
	expect(controls.accessCredentialRotations).toBe(1);
	await expect(access).toContainText('Security audit');
});

test('manages dashboard grids and named viewer access only from Settings', async ({ page }) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const controls = await mockControlPeer(page, {
		capabilityIds: ['keeppeek.identity.v1', 'keeppeek.peek-layouts.v1'],
		cameras: mixedCameras,
		health: mixedHealth,
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: mixedCameras.length,
			storage,
			recording_estimate: recordingEstimate
		},
		peekLayoutRegistry: {
			schema_version: 1,
			active_layout_id: 'default',
			layouts: [
				{
					id: 'default',
					name: 'All cameras',
					scope: 'shared',
					owner_id: 'server',
					audience: { everyone: true, credential_ids: [] },
					activity_focus: true,
					tiles: mixedCameras.map((camera, index) => ({
						camera_id: camera.id,
						column: (index % 2) * 6 + 1,
						row: Math.floor(index / 2) * 6 + 1,
						column_span: 6,
						row_span: 6,
						pinned: index === 0
					}))
				},
				{
					id: 'front-entry',
					name: 'Front entry',
					scope: 'shared',
					owner_id: 'server',
					audience: { everyone: false, credential_ids: [] },
					activity_focus: false,
					tiles: []
				}
			]
		}
	});

	await page.goto('/settings#access');
	const access = page.locator('#access');
	await access.getByRole('button', { name: 'New credential' }).click();
	await access.getByRole('textbox', { name: 'Name' }).fill('Front desk');
	await access.getByRole('button', { name: 'Create', exact: true }).click();

	await page.goto('/settings#dashboards');
	const dashboards = page.getByRole('region', { name: 'Dashboards' });
	await expect(dashboards).toBeVisible();
	await expect(dashboards.getByLabel('Dashboard to manage')).toHaveValue('default');
	await expect(dashboards.getByRole('button', { name: 'Edit grid' })).toBeDisabled();

	await dashboards.getByLabel('Dashboard to manage').selectOption('front-entry');
	await dashboards.getByRole('button', { name: 'Manage access' }).click();
	const accessDialog = page.getByRole('dialog', { name: 'Dashboard access' });
	await expect(accessDialog).toContainText('Administrators always have access.');
	await accessDialog.getByRole('checkbox', { name: /Front desk/ }).check();
	await accessDialog.getByRole('button', { name: 'Save access' }).click();
	await expect.poll(() => controls.peekLayoutUpdates.length).toBe(2);
	const accessUpdate = controls.peekLayoutUpdates.at(-1)!;
	const restricted = (accessUpdate.layouts as Array<Record<string, unknown>>).find(
		(layout) => layout.id === 'front-entry'
	);
	expect(restricted?.audience).toEqual({
		everyone: false,
		credential_ids: ['550e8400-e29b-41d4-a716-446655440002']
	});

	await dashboards.getByRole('button', { name: 'Edit grid' }).click();
	await expect(page.locator('[data-peek-layout-editor]')).toBeVisible();
	await page.getByRole('button', { name: '2x2', exact: true }).click();
	await page.getByRole('button', { name: 'Done', exact: true }).click();
	await expect(page.locator('[data-peek-layout-editor]')).toHaveCount(0);
	await expect.poll(() => controls.peekLayoutUpdates.length).toBe(3);

	await page.setViewportSize({ width: 390, height: 844 });
	await page.goto('/settings#dashboards');
	const mobileDashboards = page.getByRole('region', { name: 'Dashboards' });
	const importButton = mobileDashboards.getByRole('button', {
		name: 'Import dashboards',
		exact: true
	});
	const selectBox = await mobileDashboards.getByLabel('Dashboard to manage').boundingBox();
	const importBox = await importButton.boundingBox();
	expect(selectBox).not.toBeNull();
	expect(importBox).not.toBeNull();
	expect(importBox!.width).toBeGreaterThanOrEqual(44);
	expect(importBox!.height).toBeGreaterThanOrEqual(44);
	expect(importBox!.x + importBox!.width).toBeLessThanOrEqual(390);
	expect(selectBox!.width).toBeGreaterThanOrEqual(200);
	expect(await page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth)).toBe(
		true
	);
});

test('Board 20 uses real theme, runtime, restart, and log evidence without inventing system controls', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await page.emulateMedia({ colorScheme: 'light', reducedMotion: 'reduce' });
	const controls = await mockControlPeer(page, {
		capabilityIds: ['keeppeek.recording-maintenance.v1'],
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		health: {
			version: '0.4.1-test',
			uptime_seconds: 183_840,
			system: {
				host_name: 'keeppeek.local',
				os_name: 'macOS',
				os_version: 'macOS 15.4',
				timezone_name: 'Europe/Berlin',
				timezone_offset_seconds: 3600,
				config_file_path: '/etc/keeppeek/config.toml',
				supervisor: {
					supervised: false,
					active_channel: null,
					configured_channel: 'release',
					update_mode: 'notify',
					update_check_supported: false,
					update_check_unavailable_reason:
						'Running as a standalone binary without keeppeek-supervisor.',
					allow_local: false
				},
				disks: [],
				process: {
					name: 'keeppeek',
					executable: '/opt/keeppeek/bin/keeppeek',
					working_directory: '/opt/keeppeek'
				}
			},
			storage: { long_term_max_bytes: 0, catalog: null }
		},
		cameraCatalog: {
			version: '2.1.0-test',
			tag: 'v2.1.0-test',
			generated_at: '2026-08-22T06:13:00Z',
			camera_count: 3433,
			website_url: 'https://www.cctv-database.com/'
		}
	});
	await page.route('**/metrics', async (route) => {
		await route.fulfill({ contentType: 'text/plain', body: '# EOF\n' });
	});

	await page.goto('/settings#appearance');

	const section = page.getByRole('region', { name: 'Appearance, system, and diagnostics' });
	await expect(section).toBeInViewport();
	expect(
		await section.evaluate((element) => element.getBoundingClientRect().width)
	).toBeGreaterThan(1200);
	await expect(section).toContainText('PRE-1.0 · 0.4.1-test');
	await expect(section).toContainText('keeppeek.local');
	await expect(section).toContainText('macOS 15.4');
	await expect(section).toContainText('Europe/Berlin (UTC+01:00)');
	await expect(section).toContainText('2d 3h 4m');
	await expect(section).toContainText('/opt/keeppeek/bin/keeppeek');
	await expect(section).toContainText('/opt/keeppeek');
	await expect(section).toContainText('/etc/keeppeek/config.toml');
	await expect(section).toContainText('Standalone (configured: release)');
	await expect(section).toContainText('Manual upgrades only');
	await expect(section).toContainText(
		'Running as a standalone binary without keeppeek-supervisor.'
	);
	await expect(section).toContainText('2.1.0-test');
	await expect(section).toContainText('3,433');
	await expect(section).toContainText('2026-08-22T06:13:00Z');
	await expect(section.getByRole('link', { name: 'CCTV Database' })).toHaveAttribute(
		'href',
		'https://www.cctv-database.com/'
	);
	await expect(
		section.getByText('Browser reduced motion', { exact: true }).locator('..')
	).toContainText('Reduce');

	await section.getByRole('button', { name: 'Match system' }).click();
	await expect(page.locator('html')).toHaveAttribute('data-theme-preference', 'system');
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'light');
	await expect
		.poll(() => page.evaluate(() => localStorage.getItem('keeppeek-theme')))
		.toBe('system');
	await page.emulateMedia({ colorScheme: 'dark', reducedMotion: 'reduce' });
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect(page.locator('html')).toHaveClass(/dark/);

	for (const removed of ['Update check unavailable', 'Erase unavailable', 'Check for updates']) {
		await expect(section.getByRole('button', { name: removed })).toHaveCount(0);
	}
	await expect(section.getByText('Clock preference', { exact: true })).toHaveCount(0);
	await expect(section.getByText('Week starts', { exact: true })).toHaveCount(0);
	await expect(section.getByRole('link', { name: 'Open maintenance' })).toHaveAttribute(
		'href',
		'/recordings/maintenance'
	);
	await expect(section.getByRole('button', { name: 'Download diagnostics' })).toBeEnabled();
	await expect(section.getByRole('link', { name: 'Open logs' })).toHaveAttribute(
		'href',
		'/settings/logs'
	);
	await expect(section.getByRole('link', { name: 'Open health' })).toHaveAttribute(
		'href',
		'/system-health'
	);
	await expect(section).toContainText('SCRUBBED DIAGNOSTICS PACKAGE');
	await expect(section.getByText('Europe/Stockholm', { exact: true })).toHaveCount(0);
	await expect(section.getByText('Stable', { exact: true })).toHaveCount(0);
	await expect(section.getByText('~/.config/keeppeek.toml', { exact: true })).toHaveCount(0);

	await section.getByRole('button', { name: 'Restart', exact: true }).click();
	await expect.poll(() => controls.restarts).toBe(1);
	await expect(page).toHaveURL(/\/settings#appearance$/);
	await expect(page.locator('html')).toHaveAttribute('data-theme-preference', 'system');
	await expect(page.locator('html')).toHaveAttribute('data-theme', 'dark');
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('Board 20 triggers bounded supervisor update checks and hides maintenance link when unsupported', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const controls = await mockControlPeer(page, {
		capabilityIds: [],
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		health: {
			version: '0.4.1-test',
			uptime_seconds: 600,
			system: {
				host_name: 'keeppeek-sup.local',
				os_name: 'Linux',
				os_version: 'Ubuntu 24.04',
				timezone_name: 'America/New_York',
				timezone_offset_seconds: -18_000,
				config_file_path: '/var/lib/keeppeek/config.toml',
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					running_slot: 'slot-a',
					running_version: '0.4.1-test',
					allow_local: false
				},
				disks: []
			},
			storage: { long_term_max_bytes: 0, catalog: null }
		},
		updateCheckResult: {
			channel: 'release',
			current_version: '0.4.1-test',
			compatible_tag: 'v0.5.0',
			compatible_version: '0.5.0',
			update_available: true,
			checked_at_unix_ms: 1_750_000_000_000
		}
	});
	await page.route('**/metrics', async (route) => {
		await route.fulfill({ contentType: 'text/plain', body: '# EOF\n' });
	});

	await page.goto('/settings#system');

	const section = page.getByRole('region', { name: 'Appearance, system, and diagnostics' });
	await expect(section).toContainText('America/New_York (UTC-05:00)');
	await expect(section).toContainText('/var/lib/keeppeek/config.toml');
	await expect(section).toContainText('release (auto)');
	await expect(section.getByRole('link', { name: 'Open maintenance' })).toHaveCount(0);

	await section.getByRole('button', { name: 'Check for updates' }).click();
	await expect.poll(() => controls.updateChecks.length).toBe(1);
	await expect(section).toContainText('Update available on release: v0.5.0 (current 0.4.1-test).');
});

test('About panel shows build provenance, switches Master builds, Releases, and Manual policy, and triggers Update now', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		health: {
			version: '0.4.2',
			uptime_seconds: 900,
			system: {
				host_name: 'win-nvr.local',
				os_name: 'Windows',
				os_version: 'Windows 11',
				timezone_name: 'UTC',
				timezone_offset_seconds: 0,
				config_file_path: 'C:\\ProgramData\\KeepPeek\\config.toml',
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					running_slot: 'release-0.4.2-a',
					running_version: '0.4.2',
					allow_local: false,
					build_commit_sha: '8b742a161c06b165',
					build_seq: 1234,
					build_channel: 'release',
					supervisor_version: '0.4.2',
					runner_protocol_version: 2,
					up_to_date: true,
					update_available: false,
					update_state: 'idle'
				},
				disks: []
			},
			storage: { long_term_max_bytes: 0, catalog: null }
		},
		updateCheckResult: {
			channel: 'main',
			current_version: '0.4.2',
			compatible_tag: 'main-1240',
			compatible_version: '0.4.2-main.1240',
			compatible_build_seq: 1240,
			compatible_commit_sha: 'abcdef0123456789',
			update_available: true,
			up_to_date: false,
			checked_at_unix_ms: 1_750_000_050_000
		},
		applyUpdateResult: {
			channel: 'main',
			queued: true,
			detail: 'Signed update queued for live slot swap.',
			supervisor: {
				supervised: true,
				active_channel: 'main',
				configured_channel: 'main',
				update_mode: 'manual',
				update_check_supported: true,
				running_slot: 'release-0.4.2-a',
				running_version: '0.4.2',
				update_state: 'staged',
				pending_version: '0.4.2-main.1240',
				up_to_date: false,
				update_available: true
			}
		}
	});

	await page.goto('/settings#system');

	const section = page.getByRole('region', { name: 'Appearance, system, and diagnostics' });
	const about = section.locator('[data-about-keeppeek]');
	await expect(about).toBeVisible();
	await expect(about).toContainText('0.4.2');
	await expect(about).toContainText('Release');
	await expect(about).toContainText('8b742a16');
	await expect(about).toContainText('#1234');
	await expect(about).toContainText('release-0.4.2-a');
	await expect(about).toContainText('v2');
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Up to date');
	await expect(section.getByText('Stable', { exact: true })).toHaveCount(0);

	const policyGroup = section.getByRole('group', { name: 'Update policy' });
	await expect(policyGroup.getByRole('button', { name: 'Releases', exact: true })).toHaveAttribute(
		'aria-pressed',
		'true'
	);

	await policyGroup.getByRole('button', { name: 'Master builds', exact: true }).click();
	await expect.poll(() => controls.updateSettings.length).toBe(1);
	expect(controls.updateSettings[0]).toEqual({ channel: 'main', mode: 'auto' });
	await expect(section).toContainText('main (auto)');

	await policyGroup.getByRole('button', { name: 'Manual', exact: true }).click();
	await expect.poll(() => controls.updateSettings.length).toBe(2);
	expect(controls.updateSettings[1]).toEqual({ channel: null, mode: 'manual' });
	await expect(section).toContainText('main (manual)');

	await section.getByRole('button', { name: 'Check for updates' }).click();
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Update available');
	const updateNow = section.getByRole('button', { name: 'Update now', exact: true });
	await expect(updateNow).toBeEnabled();
	await updateNow.click();
	await expect.poll(() => controls.applyUpdates.length).toBe(1);
	expect(controls.applyUpdates[0]).toBe('main');
	await expect(section).toContainText('Signed update queued for live slot swap.');
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Staged');

	await page.setViewportSize({ width: 390, height: 844 });
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('Update now polls health after an idle queued response, blocks double-submit, and clears stale checks once the new build runs', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const baseSystem = {
		host_name: 'win-nvr.local',
		os_name: 'Windows',
		os_version: 'Windows 11',
		timezone_name: 'UTC',
		timezone_offset_seconds: 0,
		config_file_path: 'C:\\ProgramData\\KeepPeek\\config.toml',
		disks: []
	};
	const preSwapSupervisor = {
		supervised: true,
		active_channel: 'main' as const,
		configured_channel: 'main' as const,
		update_mode: 'manual' as const,
		update_check_supported: true,
		running_slot: 'main-1234',
		running_version: '0.4.2',
		allow_local: false,
		build_commit_sha: '8b742a161c06b165',
		build_seq: 1234,
		build_channel: 'main',
		supervisor_version: '0.4.2',
		runner_protocol_version: 1,
		up_to_date: false,
		update_available: false,
		update_state: 'idle' as const
	};
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		health: {
			version: '0.4.2',
			uptime_seconds: 900,
			system: {
				...baseSystem,
				supervisor: preSwapSupervisor
			},
			storage: { long_term_max_bytes: 0, catalog: null }
		},
		updateCheckResult: {
			channel: 'main',
			current_version: '0.4.2',
			current_commit_sha: '8b742a161c06b165',
			current_build_seq: 1234,
			compatible_tag: 'main-1240',
			compatible_version: '0.4.3',
			compatible_build_seq: 1240,
			compatible_commit_sha: 'fedcba9876543210',
			update_available: true,
			up_to_date: false,
			checked_at_unix_ms: 1_750_000_050_000
		},
		// Mirror real server apply_update: returns queued:true while update_state is still idle.
		applyUpdateResult: {
			channel: 'main',
			queued: true,
			detail: 'Update queued for supervisor.',
			supervisor: {
				...preSwapSupervisor,
				update_available: true,
				update_state: 'idle'
			}
		},
		healthAfterApply: [
			{
				version: '0.4.2',
				uptime_seconds: 902,
				system: {
					...baseSystem,
					supervisor: {
						...preSwapSupervisor,
						update_available: true,
						update_state: 'downloading',
						remote_tag: 'main-1240'
					}
				},
				storage: { long_term_max_bytes: 0, catalog: null }
			},
			{
				version: '0.4.3',
				uptime_seconds: 8,
				system: {
					...baseSystem,
					supervisor: {
						...preSwapSupervisor,
						running_slot: 'main-1240',
						running_version: '0.4.3',
						build_commit_sha: 'fedcba9876543210',
						build_seq: 1240,
						up_to_date: true,
						update_available: false,
						update_state: 'idle',
						last_checked_unix_ms: 1_750_000_050_000
					}
				},
				storage: { long_term_max_bytes: 0, catalog: null }
			}
		]
	});

	await page.goto('/settings#system');

	const section = page.getByRole('region', { name: 'Appearance, system, and diagnostics' });
	const about = section.locator('[data-about-keeppeek]');
	await section.getByRole('button', { name: 'Check for updates' }).click();
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Update available');
	await expect(section).toContainText('Update available on main: main-1240 (current 0.4.2).');

	await section.getByRole('button', { name: 'Update now', exact: true }).click();
	await expect.poll(() => controls.applyUpdates.length).toBe(1);
	// Even with an idle apply response, Update now stays disabled until polling resolves.
	await expect(
		section.getByRole('button', { name: 'Applying update', exact: true })
	).toBeDisabled();

	await expect.poll(() => controls.healthAfterApplyPolls).toBeGreaterThanOrEqual(2);
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Up to date');
	await expect(about).toContainText('0.4.3');
	await expect(about).toContainText('fedcba98');
	await expect(about).toContainText('#1240');
	await expect(section).not.toContainText('Update available on main');
	await expect(section.getByRole('button', { name: 'Update now' })).toHaveCount(0);
	await expect(section.getByRole('button', { name: 'Check for updates' })).toBeEnabled();
	expect(controls.applyUpdates).toHaveLength(1);
});

test('About panel shows Installer required notice with verified GitHub link and hides Update now on breaking runner updates', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		health: {
			version: '0.4.2',
			uptime_seconds: 600,
			system: {
				host_name: 'win-nvr.local',
				os_name: 'Windows',
				os_version: 'Windows 11',
				timezone_name: 'UTC',
				timezone_offset_seconds: 0,
				supervisor: {
					supervised: true,
					active_channel: 'release',
					configured_channel: 'release',
					update_mode: 'auto',
					update_check_supported: true,
					running_slot: 'release-0.4.2',
					running_version: '0.4.2',
					allow_local: false,
					update_available: true,
					requires_fresh_install: true,
					breaking_runner_reason: 'Supervisor protocol v2 requires the Windows installer.',
					installer_url:
						'https://github.com/xnorpx/keeppeek/releases/download/v1.0.0/keeppeek-1.0.0-windows-x86_64-installer.exe',
					update_state: 'idle'
				},
				disks: []
			},
			storage: { long_term_max_bytes: 0, catalog: null }
		}
	});

	await page.goto('/settings#system');

	const section = page.getByRole('region', { name: 'Appearance, system, and diagnostics' });
	const about = section.locator('[data-about-keeppeek]');
	await expect(about.locator('[data-update-status-badge]')).toHaveText('Installer required');
	await expect(about).toContainText('Supervisor protocol v2 requires the Windows installer.');
	const link = about.getByRole('link', { name: 'Download Windows installer' });
	await expect(link).toHaveAttribute(
		'href',
		'https://github.com/xnorpx/keeppeek/releases/download/v1.0.0/keeppeek-1.0.0-windows-x86_64-installer.exe'
	);
	await expect(link).toHaveAttribute('target', '_blank');
	await expect(link).toHaveAttribute('rel', 'noopener noreferrer');
	await expect(section.getByRole('button', { name: 'Update now' })).toHaveCount(0);
});

test('Board 13 shows measured storage evidence without presenting projected retention as history', async ({
	page
}) => {
	await page.setViewportSize({ width: 1440, height: 900 });
	const writes: string[] = [];
	page.on('request', (request) => {
		const pathname = new URL(request.url()).pathname;
		if (request.method() !== 'GET' && pathname !== '/create' && pathname !== '/delete') {
			writes.push(`${request.method()} ${request.url()}`);
		}
	});
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 2,
			storage: {
				...storage,
				medium_term_path: '/recordings/active',
				long_term_path: '/recordings/archive',
				short_term_secs: 90,
				medium_term_secs: 1800,
				long_term_max_gb: 2048
			},
			recording_estimate: {
				...recordingEstimate,
				estimated_retention_days: 25.4
			}
		},
		health: {
			system: {
				disks: [
					{
						name: 'recordings',
						kind: 'ssd',
						file_system: 'apfs',
						mount_point: '/recordings',
						total_bytes: 4_000_000_000_000,
						available_bytes: 1_500_000_000_000,
						used_bytes: 2_500_000_000_000,
						removable: false,
						stores_recordings: true
					}
				]
			},
			storage: {
				long_term_max_bytes: 2_199_023_255_552,
				catalog_bytes: 8_388_608,
				catalog: {
					fragment_bytes: 1_800_000_000_000,
					event_thumbnails: 350,
					oldest_recording_at_ms: Date.UTC(2026, 7, 1),
					newest_recording_at_ms: Date.UTC(2026, 7, 24, 12)
				}
			}
		}
	});

	await page.goto('/settings#storage');

	const section = page.getByRole('region', { name: 'Storage & retention' });
	await expect(section).toBeInViewport();
	expect(
		await section.evaluate((element) => element.getBoundingClientRect().width)
	).toBeGreaterThan(1200);
	await expect(section).toContainText('25.4 days');
	await expect(section).toContainText('PROJECTED AT CONFIGURED CAP');
	await expect(section).toContainText('2.5 TB USED · 1.5 TB FREE · 4 TB TOTAL');
	await expect(section).toContainText('Indexed fragments 1.8 TB');
	await expect(section).toContainText('Catalog 8.39 MB');
	await expect(section).toContainText('Thumbnails 350');
	await expect(section).toContainText('Short-term buffer');
	await expect(section).toContainText('90 seconds');
	await expect(section).toContainText('Rolling MP4 segment');
	await expect(section).toContainText('30 minutes');
	await expect(section).toContainText('This duration sizes active files; it is not retention age.');
	await expect(section).toContainText('Prune the oldest eligible recordings');
	await expect(section).toContainText('Only catalog-owned finalized MP4 files are eligible.');
	await expect(section).toContainText('Actual oldest footage');
	await expect(section.locator('time')).toHaveAttribute('datetime', '2026-08-01T00:00:00.000Z');
	await expect(section).toContainText('23.5 days of indexed footage observed');
	await expect(section).not.toContainText('Add offsite archive');
	await expect(section).not.toContainText('Unavailable on this server version');
	await expect(section.getByText('11 days', { exact: true })).toHaveCount(0);
	await expect(section.getByText('OLDEST FOOTAGE ON DISK', { exact: true })).toHaveCount(0);

	await section.getByRole('button', { name: 'Change storage' }).click();
	await expect(page.getByLabel('Folder path')).toBeInViewport();
	await expect(page.getByLabel('Folder path')).toHaveValue('/recordings/archive');
	await expect(page.getByLabel('Host')).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Edit storage' })).toHaveCount(0);
	expect(writes).toEqual([]);
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('keeps camera discovery and configuration out of Settings', async ({ page }) => {
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 1,
			storage,
			recording_estimate: recordingEstimate
		},
		cameraSettings: [
			{
				id: '192.0.2.10',
				ip: '192.0.2.10',
				display_name: 'North Garden',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: 80,
				http_port: null,
				main_rtsp_url: null,
				sub_rtsp_url: null,
				uid_configured: false,
				backend: 'retina',
				transport: 'tcp',
				record_generic_motion_events: false,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				health: 'healthy',
				model: 'Test Camera'
			}
		],
		discoveredCameras: [
			{
				ip: '192.0.2.10',
				brand: 'onvif',
				name: 'North Garden',
				model: 'Test Camera',
				onvif_port: 80,
				sources: ['onvif'],
				configured: true,
				health: 'healthy'
			},
			{
				ip: '192.0.2.77',
				brand: 'reolink',
				name: 'Front Gate',
				model: 'RLC-Test',
				onvif_port: null,
				sources: ['onvif', 'baichuan'],
				configured: false,
				health: null
			}
		],
		cameraUpdateResult: {
			camera: {
				id: '192.0.2.77',
				ip: '192.0.2.77',
				display_name: 'Front Gate',
				manufacturer_override: null,
				username_configured: true,
				password_configured: true,
				onvif_port: 80,
				http_port: null,
				main_rtsp_url: 'rtsp://192.0.2.77:8554/live/main',
				sub_rtsp_url: 'rtsp://192.0.2.77:8554/live/sub',
				uid_configured: false,
				backend: 'reo-proto',
				transport: 'tcp',
				record_generic_motion_events: true,
				recording_mode: 'event-boost',
				event_recording_duration_secs: 60,
				health: null,
				model: null
			},
			restart_required: true
		}
	});
	await page.goto('/settings');

	await expect(page.getByRole('heading', { name: 'Settings', exact: true })).toBeVisible();
	await expect(page.getByRole('heading', { name: 'Camera setup' })).toHaveCount(0);
	await expect(page.getByLabel('Subnet prefixes')).toHaveCount(0);
	await expect(page.getByRole('heading', { name: 'Edit camera' })).toHaveCount(0);
	expect(controls.discoveryNetworks).toEqual([]);
	expect(controls.cameraUpdates).toEqual([]);
});

test('keeps per-camera recording policy out of Settings', async ({ page }) => {
	const camera = {
		id: '192.0.2.10',
		ip: '192.0.2.10',
		display_name: 'North Garden',
		manufacturer_override: null,
		username_configured: true,
		password_configured: true,
		onvif_port: 80,
		http_port: null,
		main_rtsp_url: null,
		sub_rtsp_url: null,
		uid_configured: false,
		backend: 'retina' as const,
		transport: 'tcp' as const,
		record_generic_motion_events: false,
		recording_mode: 'event-boost' as const,
		event_recording_duration_secs: 60,
		health: 'healthy' as const,
		model: 'Test Camera'
	};
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 1,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		},
		cameraSettings: [camera],
		cameraUpdateResult: {
			camera: { ...camera, recording_mode: 'off' },
			restart_required: true
		}
	});
	await page.goto('/settings');

	await expect(page.locator('#camera-recording-mode')).toHaveCount(0);
	await expect(page.getByLabel('Main recording after an event (seconds)')).toHaveCount(0);
	expect(controls.cameraUpdates).toEqual([]);
});

test('reviews and stages safe storage changes before a restart', async ({ page }) => {
	const updatedStorage = {
		medium_term_path: '/archive/medium',
		long_term_path: '/archive/long',
		recording_catalog_path: '/archive/metadata/recordings.db',
		event_thumbnail_path: '/archive/events',
		event_thumbnail_max_mb: 512,
		short_term_secs: 30,
		medium_term_secs: 120,
		flush_interval_secs: 15,
		write_buffer_bytes: 16_384,
		long_term_max_gb: 24,
		minimum_free_gb: 8,
		maximum_used_percent: 85,
		warning_free_gb: 12,
		critical_free_gb: 8,
		cleanup_hysteresis_gb: 2
	};
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		runtimeUpdateResult: {
			config: {
				host: '0.0.0.0',
				port: 3000,
				camera_count: 0,
				storage: updatedStorage,
				recording_estimate: recordingEstimate
			},
			restart_required: true
		},
		health: {
			system: {
				disks: [
					{
						name: 'Current recordings',
						kind: 'SSD',
						file_system: 'apfs',
						mount_point: '/recordings',
						total_bytes: 4_000_000_000_000,
						available_bytes: 1_000_000_000_000,
						used_bytes: 3_000_000_000_000,
						removable: false,
						stores_recordings: true
					},
					{
						name: 'Archive',
						kind: 'SSD',
						file_system: 'apfs',
						mount_point: '/archive',
						total_bytes: 2_000_000_000_000,
						available_bytes: 1_500_000_000_000,
						used_bytes: 500_000_000_000,
						removable: true,
						stores_recordings: false
					}
				]
			},
			storage: {
				long_term_max_bytes: 0,
				catalog: { fragment_bytes: 900_000_000_000 }
			}
		}
	});

	await page.goto('/settings');
	await page.getByRole('button', { name: 'Change storage' }).click();
	await expect(page.getByRole('heading', { name: 'Change recording storage' })).toBeVisible();
	await expect(page.getByLabel('Folder path')).toBeFocused();
	await expect(page.getByLabel('Host')).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeDisabled();

	await page.getByLabel('Maximum recording storage (GiB)').fill('-1');
	await expect(page.getByText('Maximum recording storage must be a whole number.')).toBeVisible();
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeDisabled();
	await page.getByLabel('Maximum recording storage (GiB)').fill('24');
	await expect(page.getByText('7 hours', { exact: true })).toBeVisible();
	await page.getByLabel('Warning free space (GiB)').fill('7');
	await expect(
		page.getByText('Warning free space must be greater than or equal to critical free space.')
	).toBeVisible();
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeDisabled();
	await page.getByLabel('Minimum free space (GiB)').fill('8');
	await page.getByLabel('Maximum filesystem used (%)').fill('85');
	await page.getByLabel('Warning free space (GiB)').fill('12');
	await page.getByLabel('Critical free space (GiB)').fill('8');
	await page.getByLabel('Cleanup hysteresis (GiB)').fill('2');
	await expect(page.getByText(/effective limit/i).first()).toBeVisible();
	await page.getByLabel('Folder path').fill('/archive/long');
	await expect(page.getByText('Existing files', { exact: true })).toBeVisible();
	await page.getByLabel('Move existing storage during restart').check();

	await page.getByText('Advanced storage paths and writer controls').click();
	const activeRecordingPath = page.getByLabel('Active recording path');
	await activeRecordingPath.fill('');
	await expect(page.getByText('Active recording path is required.')).toBeVisible();
	await expect(activeRecordingPath).toHaveAttribute('aria-describedby', 'medium-term-path-error');
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeDisabled();
	await page.getByText('Advanced storage paths and writer controls').click();
	await expect(page.getByText('1 advanced setting needs attention.')).toBeVisible();
	await page.getByText('Advanced storage paths and writer controls').click();
	await activeRecordingPath.fill('/archive/medium');
	await page.getByLabel('Recording catalog path').fill('/archive/metadata/recordings.db');
	await page.getByLabel('Event thumbnail path').fill('/archive/events');
	await page.getByLabel('Thumbnail storage limit (MiB)').fill('512');
	await page.getByLabel('Memory buffer (seconds)').fill('30');
	await page.getByLabel('Recording file duration (seconds)').fill('120');
	await page.getByLabel('Flush interval (seconds)').fill('15');
	await page.getByLabel('Write buffer (bytes)').fill('16384');
	await page.getByRole('button', { name: 'Continue to review' }).click();

	await expect(page.getByRole('heading', { name: 'Review storage changes' })).toBeFocused();
	await expect(page.getByText('Effective limit', { exact: true })).toBeVisible();
	await expect(page.getByText('Warning boundary', { exact: true })).toBeVisible();
	await expect(page.getByText('Recovery target', { exact: true })).toBeVisible();
	await expect(page.getByText('Move during restart', { exact: true })).toBeVisible();
	await expect(page.getByText('RESTART REQUIRED', { exact: true })).toBeVisible();
	await expect(page.getByText(/may remove about 814 GiB of indexed footage/)).toBeVisible();
	await expect(page.getByText('/archive/metadata/recordings.db', { exact: true })).toBeVisible();
	await page.getByRole('button', { name: 'Stage storage changes' }).click();

	await expect(
		page.getByText(
			'Storage settings staged. Restart will move existing storage before recording resumes.',
			{ exact: true }
		)
	).toBeVisible();
	await expect(page.getByRole('button', { name: 'Restart and move storage' })).toBeVisible();
	expect(controls.runtimeUpdates).toEqual([
		{
			host: '0.0.0.0',
			port: 3000,
			storage: updatedStorage,
			move_existing_recordings: true
		}
	]);
	expect(controls.restarts).toBe(0);
});

test('preserves a storage draft after a runtime conflict', async ({ page }) => {
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			configuration_revision: 'revision-a',
			camera_count: 0,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		},
		runtimeUpdateError:
			'Runtime configuration changed after this editor was opened; reload before applying the draft.'
	});
	await page.goto('/settings#storage');
	await page.getByRole('button', { name: 'Change storage' }).click();
	await page.getByLabel('Minimum free space (GiB)').fill('11');
	await page.getByRole('button', { name: 'Continue to review' }).click();
	await page.getByRole('button', { name: 'Stage storage changes' }).click();

	await expect(page.getByRole('alert')).toContainText(
		'Runtime configuration changed after this editor was opened'
	);
	await expect(page.getByRole('heading', { name: 'Review storage changes' })).toBeVisible();
	await page.getByRole('button', { name: 'Back', exact: true }).click();
	await expect(page.getByLabel('Minimum free space (GiB)')).toHaveValue('11');
	expect(controls.runtimeUpdates).toHaveLength(1);
	expect(controls.runtimeUpdates[0]).toMatchObject({
		expected_configuration_revision: 'revision-a',
		storage: { minimum_free_gb: 11 }
	});
});

test('protects an unsaved storage draft from cancel and navigation', async ({ page }) => {
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		}
	});
	await page.goto('/settings#storage');
	await page.getByRole('button', { name: 'Change storage' }).click();
	await page.getByLabel('Maximum recording storage (GiB)').fill('512');
	await expect(page.getByText('1 unsaved change', { exact: true })).toBeVisible();

	let dialogPromise = page.waitForEvent('dialog');
	let actionPromise = page.getByRole('button', { name: 'Cancel', exact: true }).click();
	let dialog = await dialogPromise;
	expect(dialog.message()).toBe('Discard your unsaved storage changes?');
	await dialog.dismiss();
	await actionPromise;
	await expect(page.getByRole('heading', { name: 'Change recording storage' })).toBeVisible();

	dialogPromise = page.waitForEvent('dialog');
	actionPromise = page.getByRole('link', { name: 'View logs' }).click();
	dialog = await dialogPromise;
	expect(dialog.message()).toBe('Discard your unsaved storage changes?');
	await dialog.dismiss();
	await actionPromise;
	await expect(page).toHaveURL(/\/settings#storage$/);
	await expect(page.getByLabel('Maximum recording storage (GiB)')).toHaveValue('512');

	dialogPromise = page.waitForEvent('dialog');
	actionPromise = page.getByRole('button', { name: 'Cancel', exact: true }).click();
	dialog = await dialogPromise;
	await dialog.accept();
	await actionPromise;
	await expect(page.getByRole('heading', { name: 'Change recording storage' })).toHaveCount(0);
});

test('surfaces an actionable paused recording state and cleanup evidence', async ({ page }) => {
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		},
		health: {
			system: {
				disks: [
					{
						name: 'Recordings',
						kind: 'SSD',
						file_system: 'apfs',
						mount_point: '/recordings',
						total_bytes: 2_000_000_000_000,
						available_bytes: 8_000_000_000,
						used_bytes: 1_992_000_000_000,
						removable: false,
						stores_recordings: true
					}
				]
			},
			storage: {
				long_term_max_bytes: 1_099_511_627_776,
				minimum_free_bytes: 10_737_418_240,
				warning_free_bytes: 21_474_836_480,
				critical_free_bytes: 10_737_418_240,
				cleanup_hysteresis_bytes: 5_368_709_120,
				catalog: {
					recording_bytes: 1_050_000_000_000,
					fragment_bytes: 1_040_000_000_000,
					protected_files: 4
				},
				safety: {
					pressure: 'critical',
					recording_state: 'paused',
					total_bytes: 2_000_000_000_000,
					available_bytes: 8_000_000_000,
					keeppeek_bytes: 1_050_000_000_000,
					effective_limit_bytes: 1_036_000_000_000,
					cleanup_target_bytes: 1_030_000_000_000,
					warning_free_bytes: 21_474_836_480,
					critical_free_bytes: 10_737_418_240,
					recovery_free_bytes: 26_843_545_600,
					cleanup_running: false,
					last_cleanup_files_removed: 2,
					last_cleanup_bytes_removed: 8_000_000_000,
					last_cleanup_reason: 'combined',
					last_cleanup_ended_at_ms: Date.UTC(2026, 7, 25, 12),
					last_failure: 'No eligible finalized recording remains to restore headroom.'
				}
			}
		}
	});

	await page.goto('/settings#storage');
	const section = page.getByRole('region', { name: 'Storage & retention' });
	await expect(section).toContainText('Recording paused');
	await expect(section.getByRole('alert')).toContainText('No eligible finalized recording remains');
	await expect(section).toContainText('KeepPeek-owned 1.05 TB');
	await expect(section).toContainText('Protected recordings4');
	await expect(section).toContainText('2 files · 8 GB · combined limits');
});

test('blocks a storage move that cannot fit on the reported destination', async ({ page }) => {
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		},
		health: {
			system: {
				disks: [
					{
						name: 'Current recordings',
						kind: 'SSD',
						file_system: 'apfs',
						mount_point: '/recordings',
						total_bytes: 2_000_000_000_000,
						available_bytes: 1_000_000_000_000,
						used_bytes: 1_000_000_000_000,
						removable: false,
						stores_recordings: true
					},
					{
						name: 'Small archive',
						kind: 'SSD',
						file_system: 'apfs',
						mount_point: '/archive',
						total_bytes: 500_000_000_000,
						available_bytes: 100_000_000_000,
						used_bytes: 400_000_000_000,
						removable: true,
						stores_recordings: false
					}
				]
			},
			storage: {
				long_term_max_bytes: 1_099_511_627_776,
				catalog: { fragment_bytes: 900_000_000_000 }
			}
		}
	});
	await page.goto('/settings#storage');
	await page.getByRole('button', { name: 'Change storage' }).click();
	await page.getByLabel('Folder path').fill('/archive/recordings');
	await page.getByLabel('Move existing storage during restart').check();

	await expect(page.getByText(/destination has 93 GiB free, less than the 838 GiB/)).toBeVisible();
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeDisabled();
	await page.getByLabel('Use the new location from restart').check();
	await expect(page.getByText(/destination has 93 GiB free/)).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Continue to review' })).toBeEnabled();
});

test('keeps storage setup and review inside the mobile administration viewport', async ({
	page
}) => {
	await page.setViewportSize({ width: 390, height: 844 });
	await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage: { ...storage, long_term_max_gb: 1024 },
			recording_estimate: recordingEstimate
		}
	});
	await page.goto('/settings?edit=storage#storage');

	await expect(page.getByRole('heading', { name: 'Change recording storage' })).toBeVisible();
	await expect(page.getByLabel('Folder path')).toBeFocused();
	await expect(page.getByLabel('Folder path')).toBeInViewport();
	await page.getByLabel('Maximum recording storage (GiB)').fill('512');
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
	await page.getByRole('button', { name: 'Continue to review' }).click();
	await expect(page.getByRole('heading', { name: 'Review storage changes' })).toBeFocused();
	await expect
		.poll(() => page.evaluate(() => document.documentElement.scrollWidth <= window.innerWidth))
		.toBe(true);
});

test('uses the browser hostname after a wildcard host changes port', async ({ page }) => {
	const targetOrigin = 'http://127.0.0.1:3201';
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: {
			host: '0.0.0.0',
			port: 3000,
			camera_count: 0,
			storage,
			recording_estimate: recordingEstimate
		},
		runtimeUpdateResult: {
			config: {
				host: '0.0.0.0',
				port: 3201,
				camera_count: 0,
				storage,
				recording_estimate: recordingEstimate
			},
			restart_required: true
		}
	});
	await page.route(`${targetOrigin}/metrics`, async (route) => {
		await route.fulfill({
			contentType: 'text/plain',
			body: '# EOF\n'
		});
	});
	await page.route(`${targetOrigin}/settings`, async (route) => {
		await route.fulfill({ contentType: 'text/html', body: '<main>Wildcard restart</main>' });
	});

	await page.goto('/settings');
	await page.getByRole('button', { name: 'Edit server' }).click();
	await page.getByLabel('Port', { exact: true }).fill('3201');
	await page.getByRole('button', { name: 'Save server settings' }).click();
	await page.getByRole('button', { name: 'Apply changes' }).click();

	await expect(page).toHaveURL(`${targetOrigin}/settings`);
	await expect(page.getByText('Wildcard restart', { exact: true })).toBeVisible();
	expect(controls.runtimeUpdates).toEqual([
		{
			host: '0.0.0.0',
			port: 3201,
			storage,
			move_existing_recordings: false
		}
	]);
	expect(controls.restarts).toBe(1);
});

test('keeps confirmed settings visible and locked while a WebRTC update is applying', async ({
	page
}) => {
	let releaseUpdate!: () => void;
	const runtimeUpdateGate = new Promise<void>((resolve) => {
		releaseUpdate = resolve;
	});
	const updatedConfig = {
		host: '0.0.0.0',
		port: 3201,
		camera_count: 0,
		storage,
		recording_estimate: recordingEstimate
	};
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: { ...updatedConfig, port: 3000 },
		runtimeUpdateGate,
		runtimeUpdateResult: { config: updatedConfig, restart_required: false }
	});
	await page.goto('/settings');
	await page.getByRole('button', { name: 'Edit server' }).click();
	const port = page.getByLabel('Port', { exact: true });
	await port.fill('3201');
	await page.getByRole('button', { name: 'Save server settings' }).click();

	const applying = page.locator('[data-settings-applying]');
	await expect(applying).toContainText('Applying server settings');
	await expect(applying).toContainText('Confirmed values remain visible');
	await expect(port).toHaveValue('3000');
	await expect(port).toBeDisabled();
	await expect(page.getByRole('button', { name: 'Cancel' }).last()).toBeDisabled();
	expect(controls.runtimeUpdates).toHaveLength(1);

	releaseUpdate();
	await expect(applying).toHaveCount(0);
	await expect(page.getByText('Server settings saved.', { exact: true })).toBeVisible();
	await expect(page.getByText('3201', { exact: true })).toBeVisible();
});

test('creates, saves, and activates a runtime profile in settings', async ({ page }) => {
	await mockControlPeer(page, {
		cameras: [],
		health: { cameras: [] },
		runtimeConfiguration: metadataRuntimeConfiguration()
	});
	await page.goto('/settings');
	const profiles = page.locator('#runtime-profiles');
	await expect(profiles.getByRole('heading', { name: 'Runtime profiles' })).toBeVisible();
	await profiles.getByLabel('Create a profile').fill('Away');
	await profiles.getByRole('button', { name: 'Create profile' }).click();
	await expect(profiles.getByText('Stable profile ID: away', { exact: true })).toBeVisible();
	await profiles.getByRole('button', { name: 'Save profile changes' }).click();
	await expect(
		profiles.getByRole('status').filter({ hasText: 'Runtime profile changes saved.' })
	).toBeVisible();
	await profiles.getByRole('button', { name: 'Activate' }).click();
	await expect(profiles.getByRole('status').filter({ hasText: 'Activated Away.' })).toBeVisible();
});

function metadataRuntimeConfiguration() {
	return {
		host: '0.0.0.0',
		port: 3000,
		camera_count: 0,
		storage,
		recording_estimate: recordingEstimate
	};
}

test('restores metadata restart action on mount and removes it after cancellation', async ({
	page
}) => {
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: metadataRuntimeConfiguration(),
		metadataPendingVolumeId: '{secret:METADATA_VOLUME}'
	});
	await page.goto('/settings');
	await expect(page.getByText(/Metadata move pending:/)).toBeVisible();
	await expect(
		page.getByRole('button', { name: 'Restart and move storage', exact: true })
	).toBeVisible();
	await page.getByRole('button', { name: 'Cancel pending metadata move' }).click();
	await expect(page.getByText(/Metadata move pending:/)).toHaveCount(0);
	await expect(
		page.getByRole('button', { name: 'Restart and move storage', exact: true })
	).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Apply changes', exact: true })).toHaveCount(0);
	expect(controls.restarts).toBe(0);
});

test('metadata cancellation preserves a separately staged server restart', async ({ page }) => {
	const initial = metadataRuntimeConfiguration();
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: initial,
		metadataPendingVolumeId: 'metadata-destination',
		runtimeUpdateResult: { config: { ...initial, port: 3201 }, restart_required: true }
	});
	await page.goto('/settings');
	await expect(
		page.getByRole('button', { name: 'Restart and move storage', exact: true })
	).toBeVisible();
	await page.getByRole('button', { name: 'Edit server' }).click();
	await page.getByLabel('Port', { exact: true }).fill('3201');
	await page.getByRole('button', { name: 'Save server settings' }).click();
	await expect.poll(() => controls.runtimeUpdates.length).toBe(1);
	await page.getByRole('button', { name: 'Cancel pending metadata move' }).click();
	await expect(page.getByText(/Metadata move pending:/)).toHaveCount(0);
	await expect(
		page.getByRole('button', { name: 'Restart and move storage', exact: true })
	).toHaveCount(0);
	await expect(page.getByRole('button', { name: 'Apply changes', exact: true })).toBeVisible();
	expect(controls.restarts).toBe(0);
});

test('the metadata restart action calls the existing server restart command', async ({ page }) => {
	const controls = await mockControlPeer(page, {
		runtimeConfiguration: metadataRuntimeConfiguration(),
		metadataPendingVolumeId: 'metadata-destination'
	});
	// Keep this test focused on command dispatch rather than restart polling/navigation.
	await page.route('**/metrics', (route) => route.fulfill({ status: 503, body: 'Restarting' }));
	await page.goto('/settings');
	await page.getByRole('button', { name: 'Restart and move storage', exact: true }).click();
	await expect.poll(() => controls.restarts).toBe(1);
});
