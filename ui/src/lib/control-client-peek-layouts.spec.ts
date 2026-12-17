import { create } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import { PeekLayoutControlClient } from './control-client-peek-layouts';
import { duplicatePeekLayout } from './peek-layout';
import { defaultPeekWallPreferences } from './peek-wall-preferences';
import {
	PeekLayoutAudienceSchema,
	PeekLayoutRegistrySchema,
	PeekLayoutResultSchema,
	PeekLayoutSchema,
	PeekLayoutScope,
	PeekLayoutTileSchema,
	PeekWallDisplaySchema,
	PeekWallMediaFit,
	PeekWallStreamingMode,
	PeekWallTileShape,
	type Ok,
	type Request
} from './proto/webrtc_pb';

function makeProtoRegistry() {
	return create(PeekLayoutRegistrySchema, {
		schemaVersion: 1,
		activeLayoutId: 'default',
		layouts: [
			create(PeekLayoutSchema, {
				id: 'default',
				name: 'All cameras',
				scope: PeekLayoutScope.SHARED,
				ownerId: 'server',
				activityFocus: true,
				tiles: [
					create(PeekLayoutTileSchema, {
						cameraId: 'front-door',
						column: 1,
						row: 1,
						columnSpan: 12,
						rowSpan: 12,
						pinned: true
					})
				]
			}),
			create(PeekLayoutSchema, {
				id: 'front-entry',
				name: 'Front entry',
				scope: PeekLayoutScope.SHARED,
				ownerId: 'server',
				audience: create(PeekLayoutAudienceSchema, {
					everyone: false,
					credentialIds: ['11111111-1111-4111-8111-111111111111']
				}),
				activityFocus: false,
				tiles: []
			})
		]
	});
}

function layoutResult(revision: bigint, registry = makeProtoRegistry()): NonNullable<Ok['result']> {
	return {
		case: 'peekLayoutResult',
		value: create(PeekLayoutResultSchema, {
			revision,
			registry,
			ownerId: 'alice'
		})
	};
}

describe('Peek layout control client', () => {
	it('loads, duplicates, and saves display settings with their dashboard identity', async () => {
		const preferences = { ...defaultPeekWallPreferences(), gapPx: 2, cornerRadiusPx: 0 };
		const proto = makeProtoRegistry();
		proto.layouts[0].display = create(PeekWallDisplaySchema, {
			version: 1,
			tileShape: PeekWallTileShape.WIDESCREEN,
			mediaFit: PeekWallMediaFit.CONTAIN,
			streamingMode: PeekWallStreamingMode.SMART,
			streamLimit: preferences.streamLimit ?? 0,
			keepAwake: preferences.keepAwake,
			gapPx: preferences.gapPx,
			cornerRadiusPx: preferences.cornerRadiusPx
		});
		const sent: Request['command'][] = [];
		const client = new PeekLayoutControlClient(async (command) => {
			sent.push(command);
			return layoutResult(7n, proto);
		});
		const registry = await client.get();
		expect(registry.layouts[0].display).toEqual(preferences);
		const duplicate = duplicatePeekLayout(registry, 'default', {
			id: 'phone',
			name: 'Phone',
			ownerId: 'server'
		});
		expect(duplicate.layouts.at(-1)?.display).toEqual(preferences);
		await client.save(duplicate);
		const command = sent.at(-1);
		if (command?.case !== 'peekLayoutCommand' || command.value.action.case !== 'save') {
			throw new Error('Expected a dashboard save');
		}
		const layouts = command.value.action.value.registry?.layouts ?? [];
		expect(layouts[0].display).toMatchObject({ gapPx: 2, cornerRadiusPx: 0, streamLimit: 0 });
		expect(layouts.at(-1)?.display).toMatchObject({
			gapPx: 2,
			cornerRadiusPx: 0,
			streamLimit: 0
		});
	});

	it('rejects out-of-range stream limits from protobuf display settings', async () => {
		const proto = makeProtoRegistry();
		proto.layouts[0].display = create(PeekWallDisplaySchema, {
			version: 1,
			tileShape: PeekWallTileShape.WIDESCREEN,
			mediaFit: PeekWallMediaFit.CONTAIN,
			streamingMode: PeekWallStreamingMode.SMART,
			streamLimit: 65,
			keepAwake: false,
			gapPx: 10,
			cornerRadiusPx: 10
		});
		const client = new PeekLayoutControlClient(async () => layoutResult(7n, proto));
		await expect(client.get()).rejects.toThrow('Dashboard display settings are invalid.');
	});

	it('gets and saves a revisioned principal registry through PeekLayoutCommand', async () => {
		const responses = [layoutResult(7n), layoutResult(8n)];
		const sent: Request['command'][] = [];
		const client = new PeekLayoutControlClient(async (command) => {
			sent.push(command);
			return responses.shift()!;
		});

		const registry = await client.get();
		expect(registry).toEqual({
			schemaVersion: 1,
			revision: '7',
			activeLayoutId: 'default',
			layouts: [
				{
					id: 'default',
					name: 'All cameras',
					scope: 'shared',
					ownerId: 'server',
					audience: { everyone: true, credentialIds: [] },
					activityFocus: true,
					items: [
						{
							cameraId: 'front-door',
							column: 1,
							row: 1,
							columnSpan: 12,
							rowSpan: 12,
							pinned: true
						}
					]
				},
				{
					id: 'front-entry',
					name: 'Front entry',
					scope: 'shared',
					ownerId: 'server',
					audience: {
						everyone: false,
						credentialIds: ['11111111-1111-4111-8111-111111111111']
					},
					activityFocus: false,
					items: []
				}
			]
		});
		const saved = await client.save({ ...registry, activeLayoutId: 'default' });
		expect(saved.revision).toBe('8');

		expect(sent.map((command) => command.case)).toEqual(['peekLayoutCommand', 'peekLayoutCommand']);
		const saveCommand = sent[1];
		if (saveCommand.case !== 'peekLayoutCommand' || saveCommand.value.action.case !== 'save') {
			throw new Error('expected PeekLayout save command');
		}
		expect(saveCommand.value.action.value.expectedRevision).toBe(7n);
		expect(saveCommand.value.action.value.registry?.layouts[0].audience).toMatchObject({
			everyone: true,
			credentialIds: []
		});
	});
});
