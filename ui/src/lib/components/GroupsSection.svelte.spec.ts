import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { CapabilityState } from '$lib/capability-state.svelte';
import '../../app.css';

vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => new CapabilityState()
}));

import GroupsSection from './GroupsSection.svelte';

describe('GroupsSection mobile layout', () => {
	it('keeps COUNT UNAVAILABLE, cards, and CapabilityGate within 390px without right-edge overflow', async () => {
		await page.viewport(390, 844);
		const view = await render(GroupsSection);
		const section = view.container.querySelector<HTMLElement>('#groups')!;
		expect(section.getBoundingClientRect().right).toBeLessThanOrEqual(390);
		expect(document.documentElement.scrollWidth).toBeLessThanOrEqual(390);

		const countBadge = page.getByText('COUNT UNAVAILABLE', { exact: true }).element();
		expect(countBadge.getBoundingClientRect().right).toBeLessThanOrEqual(390);

		for (const gate of view.container.querySelectorAll<HTMLElement>('[data-capability-gate]')) {
			expect(gate.getBoundingClientRect().right).toBeLessThanOrEqual(390);
		}
		await view.unmount();
	});
});
