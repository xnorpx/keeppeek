import { describe, expect, it } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import { EventWorkflowRequestError } from '../control-client-event-workflow';
import { EventWorkflow } from '../event-workflow.svelte';
import type { EventWorkflowState } from '../event-workflow';
import EventWorkflowControls from './EventWorkflowControls.svelte';

const initial: EventWorkflowState = {
	sourceId: 'camera-1',
	eventId: 'event-1',
	reviewed: false,
	dismissed: false,
	reviewRevision: '0',
	reviewedAtMs: null,
	dismissedAtMs: null,
	updatedAtMs: null,
	bookmark: null,
	eventPresent: true,
	mediaAvailable: true,
	sourceAvailable: true
};

describe('event workflow controls', () => {
	it('exposes accessible pressed state and preserves a failed bookmark note draft', async () => {
		const value = {
			...initial,
			bookmark: {
				active: true,
				note: 'Original note',
				revision: '1',
				createdBy: 'alice',
				createdAtMs: 1000,
				updatedBy: 'alice',
				updatedAtMs: 1000,
				eventStartMs: 1000,
				eventKind: 'motion',
				audit: []
			}
		};
		const workflow = new EventWorkflow({
			reviewEvents: async () => ({
				states: [{ ...value, reviewed: true, reviewRevision: '1' }],
				actorId: 'alice',
				localWorkspace: false,
				bookmarksIncluded: true
			}),
			bookmarkEvent: async () => {
				throw new Error('Bookmark revision conflict');
			},
			getEventWorkflow: async () => ({
				states: [value],
				actorId: 'alice',
				localWorkspace: false,
				bookmarksIncluded: true
			})
		});
		workflow.setActor('alice');
		workflow.hydrate([value]);
		render(EventWorkflowControls, {
			value,
			workflow,
			identity: { actorId: 'alice', localWorkspaceId: '', administrator: false },
			detail: true
		});
		await page.getByRole('button', { name: 'Mark event reviewed', exact: true }).click();
		await expect
			.element(page.getByRole('button', { name: 'Mark event unreviewed', exact: true }))
			.toHaveAttribute('aria-pressed', 'true');
		await page.getByRole('button', { name: 'Edit bookmark note', exact: true }).click();
		await page.getByRole('textbox', { name: 'Bookmark note' }).fill('Keep this draft');
		await page.getByRole('button', { name: 'Save bookmark note', exact: true }).click();
		await expect
			.element(page.getByRole('textbox', { name: 'Bookmark note' }))
			.toHaveValue('Keep this draft');
		expect(workflow.stateFor(value)?.bookmark?.note).toBe('Original note');
		expect(workflow.error).toMatch(/revision conflict/);
	});

	it('updates noteRevision after a 409 conflict restore so retrying Save in the open form succeeds', async () => {
		const initialBookmark = {
			active: true,
			note: 'Original note',
			revision: '1',
			createdBy: 'alice',
			createdAtMs: 1000,
			updatedBy: 'alice',
			updatedAtMs: 1000,
			eventStartMs: 1000,
			eventKind: 'motion',
			audit: []
		};
		const value = { ...initial, bookmark: initialBookmark };
		const serverConflict = {
			...value,
			bookmark: { ...initialBookmark, note: 'Concurrent note', revision: '2' }
		};
		const savedRevisions: string[] = [];
		const workflow = new EventWorkflow({
			reviewEvents: async () => ({
				states: [value],
				actorId: 'alice',
				localWorkspace: false,
				bookmarksIncluded: true
			}),
			bookmarkEvent: async (change) => {
				savedRevisions.push(change.expectedRevision);
				if (savedRevisions.length === 1) {
					throw new EventWorkflowRequestError('Bookmark revision conflict', true, serverConflict);
				}
				return {
					states: [
						{
							...serverConflict,
							bookmark: {
								...serverConflict.bookmark,
								note: change.note,
								revision: '3'
							}
						}
					],
					actorId: 'alice',
					localWorkspace: false,
					bookmarksIncluded: true
				};
			},
			getEventWorkflow: async () => ({
				states: [serverConflict],
				actorId: 'alice',
				localWorkspace: false,
				bookmarksIncluded: true
			})
		});
		workflow.setActor('alice');
		workflow.hydrate([value]);
		render(EventWorkflowControls, {
			value,
			workflow,
			identity: { actorId: 'alice', localWorkspaceId: '', administrator: false },
			detail: true
		});

		await page.getByRole('button', { name: 'Edit bookmark note', exact: true }).click();
		await page.getByRole('textbox', { name: 'Bookmark note' }).fill('Retried draft');
		await page.getByRole('button', { name: 'Save bookmark note', exact: true }).click();
		await expect
			.element(page.getByRole('textbox', { name: 'Bookmark note' }))
			.toHaveValue('Retried draft');
		expect(savedRevisions).toEqual(['1']);

		await page.getByRole('button', { name: 'Save bookmark note', exact: true }).click();
		await expect
			.element(page.getByRole('textbox', { name: 'Bookmark note' }))
			.not.toBeInTheDocument();
		expect(savedRevisions).toEqual(['1', '2']);
		expect(workflow.stateFor(value)?.bookmark?.note).toBe('Retried draft');
		expect(workflow.stateFor(value)?.bookmark?.revision).toBe('3');
	});
});
