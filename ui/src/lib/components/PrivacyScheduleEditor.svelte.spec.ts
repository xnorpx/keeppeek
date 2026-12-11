import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import type { PrivacySchedule } from '$lib/types';
import '../../app.css';
import PrivacyScheduleEditor from './PrivacyScheduleEditor.svelte';

function makeSchedule(overrides: Partial<PrivacySchedule> = {}): PrivacySchedule {
	return {
		enabled: true,
		timezone: 'America/Los_Angeles',
		windows: [
			{
				weekdays: [1, 3, 5],
				start: '09:00',
				end: '17:00'
			}
		],
		temporary_override: {
			reason: 'Maintenance',
			actor: 'admin',
			accepted_at_ms: 1_700_000_000_000,
			expires_at_ms: 1_700_003_600_000
		},
		keep_camera_connected: true,
		...overrides
	};
}

describe('PrivacyScheduleEditor', () => {
	it('syncs a plain non-null schedule without proxy equality loops and preserves edits', async () => {
		const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
		const errorSpy = vi.spyOn(console, 'error').mockImplementation(() => {});
		try {
			const rendered = await render(PrivacyScheduleEditor, {
				schedule: makeSchedule(),
				onsave: vi.fn()
			});

			const timezoneInput = page.getByLabelText('IANA timezone');
			await expect.element(timezoneInput).toHaveValue('America/Los_Angeles');
			await expect.element(page.getByLabelText('Reason')).toHaveValue('Maintenance');
			await expect.element(page.getByLabelText('Duration (minutes)')).toHaveValue(60);

			await timezoneInput.fill('America/New_York');
			await expect.element(timezoneInput).toHaveValue('America/New_York');

			await rendered.rerender({
				schedule: makeSchedule({ timezone: 'Europe/Berlin', temporary_override: null }),
				onsave: vi.fn()
			});
			await expect.element(timezoneInput).toHaveValue('Europe/Berlin');
			await expect.element(page.getByLabelText('Reason')).not.toBeInTheDocument();

			await rendered.rerender({
				schedule: null,
				onsave: vi.fn()
			});
			await expect
				.element(
					page.getByText(
						'No recurring windows. The policy is configured but never active until a window is added.'
					)
				)
				.toBeVisible();

			expect(warnSpy).not.toHaveBeenCalled();
			expect(errorSpy).not.toHaveBeenCalled();
		} finally {
			warnSpy.mockRestore();
			errorSpy.mockRestore();
		}
	});
});
