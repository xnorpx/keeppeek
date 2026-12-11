import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { page, userEvent } from 'vitest/browser';
import type { EventBrowserRecord } from '$lib/event-browser';

const clientMock = vi.hoisted(() => ({
	openStoredMedia: vi.fn(),
	supports: () => false
}));

vi.mock('$lib/control-context', () => ({
	useControlClient: () => clientMock
}));

vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => ({
		supports: () => false,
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
			expect(container.querySelector('[data-event-preview-image]')).not.toBeNull();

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
});
