import { describe, expect, it, vi } from 'vitest';
import type { CardSource } from './config';
import {
	executeCardAction,
	extractWatchedStates,
	findNewlyTriggeredSource,
	isSourcePrivate,
	resolveBadgeText,
	watchedEntityIds,
	watchedStatesEqual
} from './ha-bridge';

const sources: CardSource[] = [
	{
		source_id: 'front',
		quality: 'auto',
		trigger_entity: 'binary_sensor.door_ding',
		trigger_state: 'on',
		untrigger_seconds: 20,
		privacy_entity: 'input_boolean.privacy',
		privacy_state: 'on',
		badges: [{ entity: 'lock.front_door', label: 'Lock' }]
	}
];

describe('Home Assistant hass bridge', () => {
	it('ignores unrelated Home Assistant entity churn', () => {
		const ids = watchedEntityIds(sources);
		const first = extractWatchedStates(
			{
				states: {
					'lock.front_door': { state: 'locked' },
					'sensor.uptime': { state: '1' }
				}
			},
			ids
		);
		const second = extractWatchedStates(
			{
				states: {
					'lock.front_door': { state: 'locked' },
					'sensor.uptime': { state: '2' }
				}
			},
			ids
		);
		expect(watchedStatesEqual(first, second)).toBe(true);
	});

	it('detects edge-triggered cameras and respects privacy hiding', () => {
		const ids = watchedEntityIds(sources);
		const idle = extractWatchedStates(
			{
				states: {
					'binary_sensor.door_ding': { state: 'off' },
					'input_boolean.privacy': { state: 'off' }
				}
			},
			ids
		);
		const active = extractWatchedStates(
			{
				states: {
					'binary_sensor.door_ding': { state: 'on' },
					'input_boolean.privacy': { state: 'off' }
				}
			},
			ids
		);
		const hidden = extractWatchedStates(
			{
				states: {
					'binary_sensor.door_ding': { state: 'on' },
					'input_boolean.privacy': { state: 'on' }
				}
			},
			ids
		);
		expect(findNewlyTriggeredSource(sources, idle, active)?.source_id).toBe('front');
		expect(findNewlyTriggeredSource(sources, active, active)).toBeNull();
		expect(isSourcePrivate(sources[0]!, hidden)).toBe(true);
		expect(findNewlyTriggeredSource(sources, idle, hidden)).toBeNull();
	});

	it('formats badge state with units and active flag', () => {
		const states = extractWatchedStates(
			{
				states: {
					'lock.front_door': { state: 'unlocked' },
					'sensor.temp': { state: '21', attributes: { unit_of_measurement: '°C' } }
				}
			},
			['lock.front_door', 'sensor.temp']
		);
		expect(resolveBadgeText({ entity: 'lock.front_door', label: 'Door' }, states)).toEqual({
			label: 'Door',
			value: 'unlocked',
			active: true
		});
		expect(resolveBadgeText({ entity: 'sensor.temp' }, states)?.value).toBe('21 °C');
	});

	it('executes explicit user-initiated actions safely', async () => {
		const callService = vi.fn(async () => undefined);
		const host = { dispatchEvent: vi.fn() } as unknown as HTMLElement;
		await executeCardAction(
			host,
			{ callService },
			{
				label: 'Unlock',
				action: 'call-service',
				service: 'lock.unlock',
				entity_id: 'lock.front_door'
			}
		);
		expect(callService).toHaveBeenCalledWith(
			'lock',
			'unlock',
			{},
			{ entity_id: 'lock.front_door' }
		);

		await executeCardAction(host, undefined, {
			label: 'Info',
			action: 'more-info',
			entity_id: 'lock.front_door'
		});
		expect(host.dispatchEvent).toHaveBeenCalledTimes(1);
	});
});
