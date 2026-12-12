import { describe, expect, it, vi } from 'vitest';
import { page, userEvent } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import PrivacyStatus from './PrivacyStatus.svelte';
import PrivacyScheduleEditor from './PrivacyScheduleEditor.svelte';
import { Button, buttonVariants } from './ui/button/index.js';
import { Skeleton } from './ui/skeleton/index.js';
import type { PrivacyStatus as PrivacyStatusData } from '$lib/types';

function makePrivacyStatus(active: boolean): PrivacyStatusData {
	return {
		configured: true,
		active,
		enabled: true,
		timezone: 'UTC',
		next_transition_at_ms: null,
		configured_source: 'camera',
		effective_source: 'camera',
		override_expires_at_ms: null,
		override_actor: null,
		override_reason: null,
		blocked_capabilities: [],
		error: null,
		revision: 1
	};
}

describe('token and contrast compliance', () => {
	it('uses theme-aware activity and healthy tokens in PrivacyStatus', async () => {
		const view = await render(PrivacyStatus, { status: makePrivacyStatus(true) });
		expect(view.container.querySelector('svg.text-activity')).not.toBeNull();
		expect(view.container.querySelector('svg.text-amber-700')).toBeNull();

		await view.rerender({ status: makePrivacyStatus(false) });
		expect(view.container.querySelector('svg.text-healthy')).not.toBeNull();
		expect(view.container.querySelector('svg.text-emerald-700')).toBeNull();
		await view.unmount();
	});

	it('uses high-contrast primary-soft on selected weekdays in PrivacyScheduleEditor', async () => {
		const view = await render(PrivacyScheduleEditor, {
			schedule: null,
			onsave: vi.fn()
		});
		await userEvent.click(page.getByRole('button', { name: 'Add window' }));
		const mondayButton = page.getByRole('button', { name: 'M day 1' }).element();
		expect(mondayButton.className).toContain('text-primary-soft');
		expect(mondayButton.className).not.toMatch(/\btext-primary\b(?!-)/);
		await view.unmount();
	});

	it('uses light-contrast hairline fill in Skeleton and primary-soft in link Button', async () => {
		const skeletonView = await render(Skeleton, { class: 'h-4 w-24' });
		const skeletonEl = skeletonView.container.querySelector('[data-slot="skeleton"]');
		expect(skeletonEl?.className).toContain('bg-hairline/75');
		expect(skeletonEl?.className).toContain('dark:bg-accent');
		await skeletonView.unmount();

		expect(buttonVariants({ variant: 'link' })).toContain('text-primary-soft');
		const buttonView = await render(Button, { variant: 'link', href: '/events' });
		const linkEl = buttonView.container.querySelector('a');
		expect(linkEl?.className).toContain('text-primary-soft');
		expect(linkEl?.className).not.toMatch(/\btext-primary\b(?!-)/);
		await buttonView.unmount();
	});

	it('renders disabled default and destructive Buttons on a crisp muted hairline surface', async () => {
		const defaultView = await render(Button, { variant: 'default', disabled: true });
		const defaultBtn = defaultView.container.querySelector('button')!;
		expect(defaultBtn.className).toContain('disabled:bg-raised');
		expect(defaultBtn.className).toContain('disabled:text-text-faint');
		expect(defaultBtn.className).toContain('disabled:border-hairline-strong');
		expect(defaultBtn.className).toContain('disabled:opacity-100');
		expect(getComputedStyle(defaultBtn).opacity).toBe('1');
		await defaultView.unmount();

		const destructiveView = await render(Button, { variant: 'destructive', disabled: true });
		const destructiveBtn = destructiveView.container.querySelector('button')!;
		expect(destructiveBtn.className).toContain('disabled:bg-raised');
		expect(destructiveBtn.className).toContain('disabled:text-text-faint');
		expect(destructiveBtn.className).toContain('disabled:opacity-100');
		expect(getComputedStyle(destructiveBtn).opacity).toBe('1');
		await destructiveView.unmount();
	});
});
