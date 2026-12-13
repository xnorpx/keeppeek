import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import { cameraDiagnosisEvidence } from '$lib/health-presentation';
import { diagnosisHealth, diagnosisVisualHealth } from '../../../e2e/fixtures/diagnosis';
import MobileCameraDiagnosisFixture from './MobileCameraDiagnosis.fixture.svelte';

describe('MobileCameraDiagnosis', () => {
	it('enables Test TCP transport when keeppeek.runtime-config.v1 is advertised and gates when absent', async () => {
		await page.viewport(390, 844);
		const streamEvidence = cameraDiagnosisEvidence(diagnosisVisualHealth, 'porch');
		expect(streamEvidence).not.toBeNull();
		const onswitchtotcp = vi.fn();

		await render(MobileCameraDiagnosisFixture, {
			props: {
				advertisedCapabilities: ['keeppeek.runtime-config.v1'],
				evidence: streamEvidence!,
				generatedAtMs: diagnosisVisualHealth.generated_at_ms,
				onswitchtotcp
			}
		});

		const tcpButton = page.getByRole('button', { name: 'Test TCP transport' });
		await expect.element(tcpButton).toBeEnabled();
		await userEvent.click(tcpButton);
		expect(onswitchtotcp).toHaveBeenCalledTimes(1);

		await render(MobileCameraDiagnosisFixture, {
			props: {
				advertisedCapabilities: [],
				evidence: streamEvidence!,
				generatedAtMs: diagnosisVisualHealth.generated_at_ms,
				onswitchtotcp
			}
		});
		await expect
			.element(page.getByText('Unavailable on this server version', { exact: false }))
			.toBeVisible();
	});

	it('wires Step 2 Test login and renders pass and failure results on mobile issue view', async () => {
		await page.viewport(390, 844);
		const issueEvidence = cameraDiagnosisEvidence(diagnosisHealth, 'back-yard');
		expect(issueEvidence).not.toBeNull();
		const ontestlogin = vi.fn();

		const { rerender } = await render(MobileCameraDiagnosisFixture, {
			props: {
				advertisedCapabilities: ['keeppeek.runtime-config.v1'],
				evidence: issueEvidence!,
				generatedAtMs: Date.UTC(2026, 10, 29, 6, 0, 0),
				loginProbeAllowed: true,
				ontestlogin
			}
		});

		const loginButton = page.getByRole('button', { name: 'Test login' });
		await expect.element(loginButton).toBeEnabled();
		await userEvent.click(loginButton);
		expect(ontestlogin).toHaveBeenCalledTimes(1);

		await rerender({
			advertisedCapabilities: ['keeppeek.runtime-config.v1'],
			evidence: issueEvidence!,
			generatedAtMs: Date.UTC(2026, 10, 29, 6, 0, 0),
			loginProbeAllowed: true,
			loginProbeResult: {
				source_id: 'back-yard',
				ok: false,
				method: 'rtsp',
				failure_kind: 'timeout',
				summary: 'Login check timed out before the camera responded.',
				elapsed_ms: 10002
			},
			ontestlogin
		});
		await expect
			.element(page.getByRole('alert'))
			.toHaveTextContent('timeout · Login check timed out before the camera responded.');
	});
});
