import { create } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import { RetentionBookmarkControlClient } from './control-client-retention-bookmarks';
import {
	RetentionBookmarkDeleteResultSchema,
	RetentionBookmarkListSchema,
	RetentionBookmarkResultSchema,
	RetentionBookmarkSchema,
	type Ok,
	type Request
} from './proto/webrtc_pb';

describe('Retention bookmark control client', () => {
	it('creates, lists, and deletes retention-protected bookmarks via protobuf commands', async () => {
		const seen: Request['command'][] = [];
		const client = new RetentionBookmarkControlClient(async (command): Promise<Ok['result']> => {
			seen.push(command);
			if (command?.case !== 'retentionBookmarkCommand') {
				throw new Error('unexpected command');
			}
			const action = command.value.action;
			if (action.case === 'create') {
				return {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: {
							case: 'bookmark',
							value: create(RetentionBookmarkSchema, {
								id: 'pin-1',
								sourceId: action.value.sourceId,
								startMs: action.value.startMs,
								endMs: action.value.endMs,
								eventId: action.value.eventId,
								label: action.value.label,
								note: action.value.note,
								createdBy: 'local-administrator',
								createdAtMs: 1_700_000_000_000n,
								protectedFiles: 2n
							})
						}
					})
				};
			}
			if (action.case === 'list') {
				return {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: {
							case: 'list',
							value: create(RetentionBookmarkListSchema, {
								bookmarks: [
									create(RetentionBookmarkSchema, {
										id: 'pin-1',
										sourceId: 'front-door',
										startMs: 1_000n,
										endMs: 5_000n,
										eventId: 'evt-1',
										label: 'Person',
										note: '',
										createdBy: 'local-administrator',
										createdAtMs: 1_700_000_000_000n,
										protectedFiles: 2n
									})
								],
								total: 1n,
								nextPageToken: '',
								catalogProtectedFiles: 2n
							})
						}
					})
				};
			}
			if (action.case === 'delete') {
				return {
					case: 'retentionBookmarkResult',
					value: create(RetentionBookmarkResultSchema, {
						result: {
							case: 'deleteResult',
							value: create(RetentionBookmarkDeleteResultSchema, {
								bookmarkId: action.value.bookmarkId,
								deleted: true,
								catalogProtectedFiles: 0n
							})
						}
					})
				};
			}
			throw new Error('unexpected action');
		});

		const created = await client.create({
			sourceId: 'front-door',
			startMs: 1_000,
			endMs: 5_000,
			eventId: 'evt-1',
			label: 'Person'
		});
		expect(created).toMatchObject({
			id: 'pin-1',
			sourceId: 'front-door',
			startMs: 1_000,
			endMs: 5_000,
			eventId: 'evt-1',
			protectedFiles: 2
		});

		const page = await client.list({
			sourceIds: ['front-door'],
			startMs: 1_000,
			endMs: 5_000
		});
		expect(page.total).toBe(1);
		expect(page.catalogProtectedFiles).toBe(2);
		expect(page.bookmarks[0]?.id).toBe('pin-1');

		const deleted = await client.delete('pin-1');
		expect(deleted).toEqual({
			bookmarkId: 'pin-1',
			deleted: true,
			catalogProtectedFiles: 0
		});
		expect(seen).toHaveLength(3);
	});

	it('rejects invalid spans and empty identifiers before sending', async () => {
		let sent = false;
		const client = new RetentionBookmarkControlClient(async () => {
			sent = true;
			throw new Error('unexpected request');
		});

		await expect(
			client.create({ sourceId: 'front-door', startMs: 500, endMs: 100 })
		).rejects.toThrow();
		await expect(client.create({ sourceId: '', startMs: 100, endMs: 200 })).rejects.toThrow();
		await expect(client.list({ pageSize: 65 })).rejects.toThrow();
		await expect(client.delete('')).rejects.toThrow();
		expect(sent).toBe(false);
	});
});
