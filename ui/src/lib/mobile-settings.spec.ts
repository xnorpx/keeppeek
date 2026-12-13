import { describe, expect, it } from 'vitest';
import {
	filterMobileSettingsSections,
	mobileSettingsFocus,
	mobileSettingsSections
} from '$lib/mobile-settings';

describe('mobile settings navigation', () => {
	it('lists the thirteen server-wide administration sections', () => {
		expect(mobileSettingsSections.map((section) => section.label)).toEqual([
			'Dashboards',
			'Runtime profiles',
			'Storage & retention',
			'Backup & restore',
			'Event sources',
			'Groups',
			'Notifications',
			'Access',
			'Integrations',
			'Appearance & time',
			'System & updates',
			'Server',
			'Logs & diagnostics'
		]);
	});

	it('searches labels and domain keywords case-insensitively', () => {
		expect(filterMobileSettingsSections('MQTT').map((section) => section.id)).toEqual([
			'integrations'
		]);
		expect(filterMobileSettingsSections('mcp').map((section) => section.id)).toEqual([
			'integrations'
		]);
		expect(filterMobileSettingsSections('bind').map((section) => section.id)).toEqual([
			'server-settings'
		]);
		expect(filterMobileSettingsSections('port').map((section) => section.id)).toContain(
			'server-settings'
		);
		expect(filterMobileSettingsSections('server').map((section) => section.id)).toEqual([
			'server-settings',
			'logs'
		]);
		expect(filterMobileSettingsSections('recordings').map((section) => section.id)).toEqual([
			'storage'
		]);
		expect(filterMobileSettingsSections('rollback').map((section) => section.id)).toEqual([
			'backups'
		]);
		expect(filterMobileSettingsSections('  ')).toHaveLength(13);
	});

	it('hides backup navigation when the Administrator capability is unavailable', () => {
		expect(filterMobileSettingsSections('', false)).toHaveLength(12);
		expect(filterMobileSettingsSections('rollback', false)).toEqual([]);
		expect(mobileSettingsFocus('#backups', false)).toBeNull();
	});

	it('excludes pruned event-sources and groups stubs when includeUnbuiltStubs is false and drops webhooks keyword', () => {
		const liveIds = filterMobileSettingsSections('', true, false).map((section) => section.id);
		expect(liveIds).toHaveLength(11);
		expect(liveIds).not.toContain('event-sources');
		expect(liveIds).not.toContain('groups');
		expect(filterMobileSettingsSections('webhooks')).toEqual([]);
		expect(mobileSettingsFocus('#event-sources', true, false)).toBeNull();
		expect(mobileSettingsFocus('#groups', true, false)).toBeNull();
	});

	it('maps system and server settings to focused render targets and keeps logs on its route', () => {
		expect(mobileSettingsFocus('#system')).toMatchObject({
			label: 'System & updates',
			renderTarget: 'appearance'
		});
		expect(mobileSettingsFocus('#usage-reporting')).toMatchObject({
			id: 'system',
			renderTarget: 'appearance'
		});
		expect(mobileSettingsFocus('#server-settings')).toMatchObject({
			id: 'server-settings',
			renderTarget: 'server-settings'
		});
		expect(mobileSettingsFocus('#camera-defaults')).toBeNull();
		expect(mobileSettingsFocus('#logs')).toBeNull();
		expect(mobileSettingsFocus('')).toBeNull();
	});
});
