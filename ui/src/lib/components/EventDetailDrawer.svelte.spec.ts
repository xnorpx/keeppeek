import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { page, userEvent } from 'vitest/browser';
import type { EventBrowserRecord } from '$lib/event-browser';

const clientMock = vi.hoisted(() => ({
	openStoredMedia: vi.fn(),
	listRetentionBookmarks: vi.fn(),
	createRetentionBookmark: vi.fn(),
	deleteRetentionBookmark: vi.fn(),
	supports: () => false
}));

const capabilityMock = vi.hoisted(() => ({
	bookmarksSupported: false
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => clientMock
}));

vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => ({
		supports: (capability: string) =>
			capability === 'keeppeek.bookmarks.v1' && capabilityMock.bookmarksSupported,
		label: () => 'Unavailable'
	})
}));

import EventDetailDrawer from './EventDetailDrawer.svelte';

function sampleRecord(eventId = 'ftp-event-1'): EventBrowserRecord {
	const startMs = Date.UTC(2026, 11, 5, 16, 0, 0);
	return {
		camera: {
			id: '192.0.2.142',
			name: 'Argus Solar',
			ip: '192.0.2.142',
			manufacturer: 'Reolink',
			model: 'Argus Series',
			firmware_version: null,
			is_reolink: true,
			capabilities: {
				ptz: false,
				audio: true,
				events: true,
				recording: true,
				analytics: true,
				imaging: true,
				two_way_audio: false
			},
			profiles: []
		},
		event: {
			id: eventId,
			revision: 1,
			source_id: '192.0.2.142',
			source: 'camera',
			kind: 'person',
			start_time_ms: startMs,
			end_time_ms: startMs + 14_000,
			confidence: null,
			bbox: null,
			bbox_attachment_id: null,
			zone: null,
			text: 'FTP upload: person.mp4',
			thumbnail_url: 'data:image/jpeg;base64,/9j/4AAQ',
			attachments: [
				{
					id: 'ingest-0',
					type: 'snapshot',
					content_type: 'image/jpeg',
					byte_length: 128,
					ordinal: 0,
					timestamp_ms: startMs
				}
			],
			canonical_attachment_id: 'ingest-0',
			icon_key: 'person',
			rejected_icon_key: null,
			image_availability: 'available'
		}
	};
}

describe('EventDetailDrawer', () => {
	afterEach(() => {
		clientMock.openStoredMedia.mockReset();
		clientMock.listRetentionBookmarks.mockReset();
		clientMock.createRetentionBookmark.mockReset();
		clientMock.deleteRetentionBookmark.mockReset();
		capabilityMock.bookmarksSupported = false;
	});

	it('renders EventPreview by default when playClip is enabled and switches to EventClipPlayer when Clip is clicked', async () => {
		const url = URL.createObjectURL(new MediaSource());
		clientMock.openStoredMedia.mockResolvedValue({
			id: 'drawer-clip',
			sourceId: '192.0.2.142',
			streamId: 'main',
			url,
			anchorTimeMs: Date.UTC(2026, 11, 5, 16, 0, 0),
			initialOffsetSeconds: 0,
			error: null,
			onError: () => () => {},
			observe: vi.fn(),
			close: vi.fn(async () => undefined)
		});
		try {
			const { container, rerender } = await render(EventDetailDrawer, {
				props: {
					record: sampleRecord(),
					playClip: true
				}
			});

			expect(clientMock.openStoredMedia).not.toHaveBeenCalled();
			expect(container.querySelector('[data-event-clip-player]')).toBeNull();
			const preview = container.querySelector<HTMLImageElement>('[data-event-preview-image]');
			expect(preview).not.toBeNull();
			expect(preview?.getAttribute('loading')).toBe('eager');

			await userEvent.click(page.getByRole('button', { name: 'Clip' }));
			await vi.waitFor(() =>
				expect(container.querySelector('[data-event-clip-player]')).not.toBeNull()
			);
			await vi.waitFor(() => expect(container.querySelector('video')).not.toBeNull());

			await rerender({ record: sampleRecord('ftp-event-2'), playClip: true });
			await tick();
			expect(container.querySelector('[data-event-clip-player]')).toBeNull();
			expect(container.querySelector('[data-event-preview-image]')).not.toBeNull();
		} finally {
			URL.revokeObjectURL(url);
		}
	});

	it('falls back to EventPreview if clip playback is unavailable after clicking Clip', async () => {
		clientMock.openStoredMedia.mockRejectedValue(new Error('no stored media'));

		const { container } = await render(EventDetailDrawer, {
			props: {
				record: sampleRecord(),
				playClip: true
			}
		});

		await userEvent.click(page.getByRole('button', { name: 'Clip' }));
		await vi.waitFor(() => expect(clientMock.openStoredMedia).toHaveBeenCalled());
		await vi.waitFor(() => expect(container.querySelector('[data-event-clip-player]')).toBeNull());
		expect(container.querySelector('[data-event-preview-image]')).not.toBeNull();
	});

	it('keeps EventPreview-only behavior when playClip is omitted', async () => {
		const { container } = await render(EventDetailDrawer, {
			props: {
				record: sampleRecord()
			}
		});

		expect(clientMock.openStoredMedia).not.toHaveBeenCalled();
		expect(container.querySelector('[data-event-clip-player]')).toBeNull();
		expect(container.querySelector('[data-event-preview-image]')).not.toBeNull();
	});

	it('moves focus into the dismissible drawer, traps Tab, closes on Escape, and restores focus', async () => {
		const trigger = document.createElement('button');
		trigger.textContent = 'Open event';
		document.body.appendChild(trigger);
		trigger.focus();

		const onclose = vi.fn();
		const { container, unmount } = await render(EventDetailDrawer, {
			props: {
				record: sampleRecord(),
				onclose
			}
		});

		try {
			const closeButton = container.querySelector<HTMLButtonElement>(
				'button[aria-label="Close event detail"]'
			);
			expect(closeButton).not.toBeNull();
			await vi.waitFor(() => expect(document.activeElement).toBe(closeButton));

			await userEvent.keyboard('{Shift>}{Tab}{/Shift}');
			expect(container.contains(document.activeElement)).toBe(true);
			expect(document.activeElement).not.toBe(trigger);

			await userEvent.keyboard('{Escape}');
			expect(onclose).toHaveBeenCalledTimes(1);

			unmount();
			await vi.waitFor(() => expect(document.activeElement).toBe(trigger));
		} finally {
			trigger.remove();
		}
	});

	it('pins, displays persisted protection state, unpins, and surfaces errors without false protection', async () => {
		capabilityMock.bookmarksSupported = true;
		const record = sampleRecord();
		const pin = {
			id: 'pin-99',
			sourceId: record.camera.id,
			streamId: null,
			startMs: record.event.start_time_ms,
			endMs: record.event.end_time_ms!,
			eventId: record.event.id,
			label: 'Person',
			note: '',
			createdBy: 'local-administrator',
			createdAtMs: record.event.start_time_ms,
			protectedFiles: 2
		};
		clientMock.listRetentionBookmarks
			.mockResolvedValueOnce({
				bookmarks: [],
				total: 0,
				nextPageToken: '',
				catalogProtectedFiles: 0
			})
			.mockResolvedValueOnce({
				bookmarks: [],
				total: 0,
				nextPageToken: '',
				catalogProtectedFiles: 0
			});
		clientMock.createRetentionBookmark
			.mockRejectedValueOnce(new Error('overlapping recording is already claimed for cleanup'))
			.mockResolvedValueOnce(pin);
		clientMock.deleteRetentionBookmark.mockResolvedValueOnce({
			bookmarkId: pin.id,
			deleted: true,
			catalogProtectedFiles: 0
		});

		const { container } = await render(EventDetailDrawer, {
			props: { record }
		});

		await vi.waitFor(() => expect(clientMock.listRetentionBookmarks).toHaveBeenCalledTimes(1));
		expect(container.querySelector('[data-retention-pin-status="protected"]')).toBeNull();

		// Failed pin must surface the error and never falsely report protected state.
		await userEvent.click(page.getByRole('button', { name: 'Protect recording from retention' }));
		await vi.waitFor(() =>
			expect(container.querySelector('[data-retention-pin-error]')?.textContent).toContain(
				'already claimed for cleanup'
			)
		);
		expect(container.querySelector('[data-retention-pin-status="protected"]')).toBeNull();

		// Successful pin shows persisted protection status and file count.
		await userEvent.click(page.getByRole('button', { name: 'Protect recording from retention' }));
		await vi.waitFor(() =>
			expect(
				container.querySelector('[data-retention-pin-status="protected"]')?.textContent
			).toContain('Protected from retention · 2 files')
		);

		// Unpinning calls delete, clears protected status, and re-enables Pin recording.
		clientMock.createRetentionBookmark.mockResolvedValueOnce(pin);
		await userEvent.click(page.getByRole('button', { name: 'Remove retention protection' }));
		await vi.waitFor(() =>
			expect(clientMock.deleteRetentionBookmark).toHaveBeenCalledWith('pin-99')
		);
		await vi.waitFor(() =>
			expect(container.querySelector('[data-retention-pin-status="protected"]')).toBeNull()
		);
		const rePinButton = page.getByRole('button', { name: 'Protect recording from retention' });
		await expect.element(rePinButton).toBeEnabled();
		await expect.element(rePinButton).toHaveTextContent('Pin recording');
		await userEvent.click(rePinButton);
		await vi.waitFor(() =>
			expect(
				container.querySelector('[data-retention-pin-status="protected"]')?.textContent
			).toContain('Protected from retention · 2 files')
		);
	});

	it('does not treat a partial-overlap bookmark for another event as protecting this event', async () => {
		capabilityMock.bookmarksSupported = true;
		const record = sampleRecord('event-b');
		const partialOtherPin = {
			id: 'pin-other-a',
			sourceId: record.camera.id,
			streamId: null,
			startMs: record.event.start_time_ms - 1_000,
			endMs: record.event.start_time_ms + 1_000,
			eventId: 'event-a',
			label: 'Other event pin',
			note: '',
			createdBy: 'local-administrator',
			createdAtMs: record.event.start_time_ms,
			protectedFiles: 1
		};
		clientMock.listRetentionBookmarks.mockResolvedValueOnce({
			bookmarks: [partialOtherPin],
			total: 1,
			nextPageToken: '',
			catalogProtectedFiles: 1
		});

		const { container } = await render(EventDetailDrawer, {
			props: { record }
		});

		await vi.waitFor(() => expect(clientMock.listRetentionBookmarks).toHaveBeenCalledTimes(1));
		expect(container.querySelector('[data-retention-pin-status="protected"]')).toBeNull();
		expect(container.querySelector('button[data-retention-pin-toggle="pin"]')).not.toBeNull();
		expect(container.querySelector('button[data-retention-pin-toggle="unpin"]')).toBeNull();
	});

	it('renders recognized person identity, carrier package details, scene summary, and visual answers', async () => {
		const record = sampleRecord('event-rich');
		record.event = {
			...record.event,
			object: {
				class_name: 'person',
				label: 'Alice',
				confidence: 0.94,
				bbox: [0.1, 0.2, 0.3, 0.5],
				person: {
					identity_status: 'known',
					person_id: 'alice-1',
					name: 'Alice',
					match_confidence: 0.88,
					face_bbox: [0.18, 0.22, 0.1, 0.12]
				}
			},
			carrier: 'ups',
			carrying_package: true,
			scene: {
				summary: 'Alice holding a brown cardboard box at the front door.',
				detail: 'Wearing a dark jacket in daylight.',
				tags: ['person', 'ups', 'package'],
				model_id: 'smolvlm2-500m',
				generated_at_ms: record.event.start_time_ms
			},
			visual_questions: [
				{
					id: 'kp_carrying_package',
					question: 'Is a person holding, carrying, or leaving a parcel or package?',
					answer: 'yes',
					confidence: 0.91,
					matched: true
				}
			]
		};

		const { container } = await render(EventDetailDrawer, {
			props: { record }
		});

		const objectSection = container.querySelector('[data-event-object-section]');
		expect(objectSection?.textContent).toContain('Alice');
		expect(objectSection?.textContent).toContain('88%');
		expect(objectSection?.textContent).toContain('UPS');
		expect(objectSection?.textContent).toContain('Package');

		const sceneSection = container.querySelector('[data-event-scene-section]');
		expect(sceneSection?.textContent).toContain(
			'Alice holding a brown cardboard box at the front door.'
		);
		expect(sceneSection?.textContent).toContain('Wearing a dark jacket in daylight.');
		expect(sceneSection?.textContent).toContain('#ups');
		expect(sceneSection?.textContent).toContain(
			'Is a person holding, carrying, or leaving a parcel or package?'
		);
		expect(sceneSection?.textContent).toContain('yes');
		expect(sceneSection?.textContent).toContain('91%');
	});

	it('renders unknown person, person_id fallback, vehicle plate, package state, and hides rich sections in paperFrame', async () => {
		const record = sampleRecord('event-rich-2');
		record.event = {
			...record.event,
			object: {
				class_name: 'person',
				label: null,
				confidence: 0.9,
				bbox: [0.1, 0.1, 0.2, 0.4],
				person: {
					identity_status: 'unknown',
					person_id: null,
					name: null,
					match_confidence: null,
					face_bbox: null
				},
				vehicle: { license_plate: 'ABC123', color: null, make: null, model: null },
				package: { carrier: 'fedex', state: 'carried' }
			},
			scene: {
				summary: 'Visitor leaving a FedEx parcel.',
				detail: null,
				tags: ['fedex'],
				model_id: null,
				generated_at_ms: null
			}
		};

		const { container, unmount } = await render(EventDetailDrawer, { props: { record } });
		const objText = container.querySelector('[data-event-object-section]')?.textContent ?? '';
		expect(objText).toContain('Unknown person');
		expect(objText).toContain('FEDEX');
		expect(objText).toContain('carried');
		expect(objText).toContain('ABC123');
		unmount();

		const { container: paperContainer } = await render(EventDetailDrawer, {
			props: { record, paperFrame: true }
		});
		expect(paperContainer.querySelector('[data-event-object-section]')).toBeNull();
		expect(paperContainer.querySelector('[data-event-scene-section]')).toBeNull();
	});
});
