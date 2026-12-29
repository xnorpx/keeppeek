import { describe, expect, it } from 'vitest';
import { defaultFeatures, isStubOrIncompleteConfig, parseCardConfig } from './config';

const validConfig = {
	type: 'custom:keeppeek-card',
	endpoint: 'https://keeppeek.example.net/',
	token: 'test-only-credential',
	sources: [{ source_id: 'front-door', title: 'Front door' }]
};

describe('Home Assistant card configuration', () => {
	it('normalizes the endpoint and supplies bounded live-grid defaults', () => {
		expect(parseCardConfig(validConfig)).toEqual({
			...validConfig,
			endpoint: 'https://keeppeek.example.net',
			sources: [{ source_id: 'front-door', title: 'Front door', quality: 'auto' }],
			layout: 'grid',
			columns: 2,
			aspect_ratio: '16:9',
			fit: 'contain',
			hide_header: false,
			controls_mode: 'auto',
			show_name: true,
			show_status: true,
			show_stats: false,
			cycle_seconds: 0,
			keeppeek_link: false,
			features: defaultFeatures,
			view: 'live'
		});
	});

	it('accepts hero layout, kiosk options, adaptive quality, and HA integrations', () => {
		const parsed = parseCardConfig({
			...validConfig,
			layout: 'hero',
			aspect_ratio: 'auto',
			fit: 'cover',
			hide_header: true,
			controls_mode: 'always',
			show_stats: true,
			focus_quality: 'high',
			cycle_seconds: 15,
			keeppeek_link: true,
			features: { ptz: false, talkback: false },
			sources: [
				{
					source_id: 'front-door',
					quality: 'low',
					focus_quality: 'high',
					trigger_entity: 'binary_sensor.door_ding',
					privacy_entity: 'input_boolean.privacy',
					badges: [{ entity: 'lock.front_door', label: 'Lock' }],
					actions: [
						{
							label: 'Unlock',
							icon: 'lock-open',
							action: 'call-service',
							service: 'lock.unlock',
							entity_id: 'lock.front_door'
						},
						{ label: 'Details', action: 'more-info', entity_id: 'lock.front_door' },
						{ label: 'Cameras', action: 'navigate', navigation_path: '/lovelace/cameras' }
					]
				}
			]
		});
		expect(parsed.layout).toBe('hero');
		expect(parsed.fit).toBe('cover');
		expect(parsed.hide_header).toBe(true);
		expect(parsed.cycle_seconds).toBe(15);
		expect(parsed.features.ptz).toBe(false);
		expect(parsed.features.audio).toBe(true);
		expect(parsed.features.events).toBe(true);
		expect(parsed.features.timeline).toBe(true);
		expect(parseCardConfig({ ...validConfig, view: 'timeline' }).view).toBe('timeline');
		expect(parseCardConfig({ ...validConfig, view: 'events' }).view).toBe('events');
		expect(parsed.sources[0]!.trigger_state).toBe('on');
		expect(parsed.sources[0]!.untrigger_seconds).toBe(30);
		expect(parsed.sources[0]!.privacy_state).toBe('on');
		expect(parsed.sources[0]!.actions).toHaveLength(3);
	});

	it('identifies only empty stub configs as incomplete', () => {
		expect(isStubOrIncompleteConfig({ endpoint: '', token: '', sources: [] })).toBe(true);
		expect(isStubOrIncompleteConfig({ ...validConfig, token: '' })).toBe(false);
		expect(isStubOrIncompleteConfig(null)).toBe(false);
	});

	it.each([
		'not-a-url',
		'http://keeppeek.example.net',
		'https://user:test-only-credential@keeppeek.example.net',
		'https://keeppeek.example.net?token=test-only-credential',
		'https://keeppeek.example.net/#test-only-credential',
		'javascript:test-only-credential'
	])('rejects an unsafe endpoint without echoing its contents', (endpoint) => {
		expect(() => parseCardConfig({ ...validConfig, endpoint })).toThrow(/endpoint/i);
		try {
			parseCardConfig({ ...validConfig, endpoint });
		} catch (error) {
			expect(String(error)).not.toContain(validConfig.token);
		}
	});

	it.each(['http://localhost:3000', 'http://127.0.0.1:3000', 'http://[::1]:3000'])(
		'allows loopback HTTP for local development',
		(endpoint) => {
			expect(parseCardConfig({ ...validConfig, endpoint }).endpoint).toBe(endpoint);
		}
	);

	it.each([
		{ token: '' },
		{ token: 'credential\r\nheader' },
		{ sources: [] },
		{ sources: [{ source_id: '' }] },
		{ sources: [{ source_id: 'duplicate' }, { source_id: 'duplicate' }] },
		{ sources: Array.from({ length: 17 }, (_, index) => ({ source_id: `source-${index}` })) },
		{ columns: 0 },
		{ columns: 5 },
		{ columns: 1.5 },
		{ layout: 'unknown' },
		{ view: 'invalid' },
		{ aspect_ratio: 'unbounded' },
		{ fit: 'stretch' },
		{ controls_mode: 'hover' },
		{ cycle_seconds: 2 },
		{ cycle_seconds: 301 },
		{ show_name: 'yes' },
		{ features: { audio: 'yes' } },
		{ sources: [{ source_id: 'cam', trigger_entity: 'invalid' }] },
		{ sources: [{ source_id: 'cam', trigger_entity: 'binary_sensor.a', untrigger_seconds: 4 }] },
		{ sources: [{ source_id: 'cam', privacy_entity: 'bad entity' }] },
		{
			sources: [
				{
					source_id: 'cam',
					actions: [{ label: 'Go', action: 'navigate', navigation_path: '//evil.com' }]
				}
			]
		},
		{
			sources: [
				{
					source_id: 'cam',
					actions: [{ label: 'Bad', action: 'call-service', service: 'not-a-service' }]
				}
			]
		},
		{
			sources: [
				{
					source_id: 'cam',
					badges: Array.from({ length: 5 }, (_, i) => ({ entity: `sensor.s${i}` }))
				}
			]
		}
	])('rejects invalid options before connecting: %j', (options) => {
		expect(() => parseCardConfig({ ...validConfig, ...options })).toThrow();
	});
});
