import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import { cameraDiagnosisEvidence } from '$lib/health-presentation';
import { diagnosisHealth, diagnosisVisualHealth } from '../../../e2e/fixtures/diagnosis';
import DesktopCameraDiagnosisFixture from './DesktopCameraDiagnosis.fixture.svelte';

describe('DesktopCameraDiagnosis', () => {
	it('enables Test TCP when keeppeek.runtime-config.v1 is supported and gates when unsupported', async () => {
		await page.viewport(1440, 900);
		const evidence = cameraDiagnosisEvidence(diagnosisVisualHealth, 'porch');
		expect(evidence).not.toBeNull();
		const onswitchtotcp = vi.fn();

		const { unmount } = await render(DesktopCameraDiagnosisFixture, {
			props: {
				advertisedCapabilities: ['keeppeek.runtime-config.v1'],
				evidence: evidence!,
				runtimeConfigSupported: true,
				onswitchtotcp
			}
		});

		const tcpButton = page.getByRole('button', { name: 'Test TCP' });
		await expect.element(tcpButton).toBeEnabled();
		await userEvent.click(tcpButton);
		expect(onswitchtotcp).toHaveBeenCalledTimes(1);
		unmount();

		await render(DesktopCameraDiagnosisFixture, {
			props: {
				advertisedCapabilities: [],
				evidence: evidence!,
				runtimeConfigSupported: false,
				onswitchtotcp
			}
		});
		await expect.element(page.getByRole('button', { name: 'Test TCP' })).not.toBeInTheDocument();
		await expect
			.element(page.getByText('Unavailable on this server version', { exact: false }))
			.toBeVisible();
	});

	it('wires Test login for administrators and displays sanitized pass and fail banners', async () => {
		await page.viewport(1440, 900);
		const evidence = cameraDiagnosisEvidence(diagnosisHealth, 'back-yard');
		expect(evidence).not.toBeNull();
		const ontestlogin = vi.fn();

		const { rerender } = await render(DesktopCameraDiagnosisFixture, {
			props: {
				evidence: evidence!,
				loginProbeAllowed: true,
				ontestlogin
			}
		});

		const loginButton = page.getByRole('button', { name: 'Test login' });
		await expect.element(loginButton).toBeEnabled();
		await userEvent.click(loginButton);
		expect(ontestlogin).toHaveBeenCalledTimes(1);

		await rerender({
			evidence: evidence!,
			loginProbeAllowed: true,
			loginProbeResult: {
				source_id: 'back-yard',
				ok: true,
				method: 'reolink',
				failure_kind: null,
				summary: 'Saved Reolink credentials authenticated successfully.',
				elapsed_ms: 19
			},
			ontestlogin
		});
		await expect
			.element(page.getByRole('status'))
			.toHaveTextContent('reolink OK · Saved Reolink credentials authenticated successfully.');

		await rerender({
			evidence: evidence!,
			loginProbeAllowed: true,
			loginProbeResult: {
				source_id: 'back-yard',
				ok: false,
				method: 'onvif',
				failure_kind: 'auth_failed',
				summary: 'Saved credentials were rejected by the ONVIF service.',
				elapsed_ms: 23
			},
			ontestlogin
		});
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('auth_failed · Saved credentials were rejected by the ONVIF service.');

		await rerender({
			evidence: evidence!,
			loginProbeAllowed: false,
			ontestlogin
		});
		await expect.element(page.getByRole('button', { name: 'Admin required' })).toBeDisabled();
	});
});
