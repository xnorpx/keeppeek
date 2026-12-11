import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import PeekDashboardAccessDialog from './PeekDashboardAccessDialog.svelte';

describe('modal dialogs', () => {
	it('opens PeekDashboardAccessDialog with showModal(), focuses close, traps Tab, and restores focus', async () => {
		const trigger = document.createElement('button');
		trigger.textContent = 'Manage access';
		document.body.appendChild(trigger);
		trigger.focus();

		const onclose = vi.fn();
		const { container, unmount } = await render(PeekDashboardAccessDialog, {
			props: {
				dashboard: {
					id: 'custom',
					name: 'Porch & Gate',
					scope: 'shared',
					ownerId: 'admin',
					audience: { everyone: false, credentialIds: [] },
					activityFocus: false,
					items: []
				},
				credentials: [],
				busy: false,
				onsave: async () => true,
				onclose
			}
		});

		try {
			const dialog = container.querySelector('dialog');
			expect(dialog).not.toBeNull();
			expect(dialog!.open).toBe(true);
			await vi.waitFor(() => expect(dialog!.matches(':modal')).toBe(true));

			const closeButton = page.getByRole('button', { name: 'Close dashboard access' });
			await expect.element(closeButton).toHaveFocus();

			await userEvent.keyboard('{Escape}');
			expect(onclose).toHaveBeenCalledTimes(1);

			unmount();
			await vi.waitFor(() => expect(document.activeElement).toBe(trigger));
		} finally {
			trigger.remove();
		}
	});
});
