import { page } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import { CapabilityState } from '$lib/capability-state.svelte';
import type { ControlClient } from '$lib/control-client';
import '../../app.css';

const capabilityState = new CapabilityState(['keeppeek.identity.v1']);

vi.mock('$lib/capability-context', () => ({
	useCapabilityState: () => capabilityState
}));

import AccessSection from './AccessSection.svelte';

function makeController(): ControlClient {
	return {
		getExternalAuthentication: vi.fn(async () => ({
			configurationRevision: '1',
			settings: undefined
		})),
		listExternalIdentities: vi.fn(async () => ({ identities: [], nextPageToken: '' })),
		listBrowserSessions: vi.fn(async () => ({ sessions: [], nextPageToken: '' })),
		listAccessCredentials: vi.fn(async () => []),
		listAccessSessions: vi.fn(async () => []),
		listAccessAudit: vi.fn(async () => []),
		onCapabilities: vi.fn((listener: (ids: string[]) => void) => {
			listener(['keeppeek.identity.v1']);
			return () => {};
		}),
		onAccessState: vi.fn(() => () => {})
	} as unknown as ControlClient;
}

describe('AccessSection', () => {
	it('omits the target role matrix and empty capability gates when AccessRuntime is active', async () => {
		await page.viewport(1280, 900);
		const view = await render(AccessSection, {
			props: { controller: makeController() }
		});
		const section = view.container.querySelector<HTMLElement>('#access')!;

		await expect
			.element(page.getByText('Server-authoritative access policy', { exact: true }))
			.toBeVisible();
		await expect.element(page.getByText('Access credentials', { exact: true })).toBeVisible();
		expect(section.textContent).not.toContain('Target role matrix');
		expect(section.textContent).not.toContain('TARGET · IDENTITY.V1');
		expect(section.querySelectorAll('[data-capability-gate]')).toHaveLength(0);
		await view.unmount();
	});
});
