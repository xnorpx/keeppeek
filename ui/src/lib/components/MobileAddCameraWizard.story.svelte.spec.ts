import { page } from 'vitest/browser';
import { describe, expect, it } from 'vitest';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import MobileAddCameraWizard, {
	type MobileCameraWizardStage
} from './MobileAddCameraWizard.svelte';
import Board25MobileAddCameraStory from '../../../visual-harness/stories/Board25MobileAddCameraStory.svelte';

async function renderStage(stage: MobileCameraWizardStage) {
	await page.viewport(390, 900);
	const { container } = await render(Board25MobileAddCameraStory, { props: { stage } });
	const frame = container.querySelector<HTMLElement>('[data-paper-scenario]');
	expect(frame).not.toBeNull();
	expect([
		Math.round(frame!.getBoundingClientRect().width),
		Math.round(frame!.getBoundingClientRect().height)
	]).toEqual([390, 844]);
	const wizard = frame!.querySelector<HTMLElement>('[data-mobile-camera-wizard]');
	expect(wizard).not.toBeNull();
	expect(
		[...wizard!.children].map((child) => Math.round(child.getBoundingClientRect().height))
	).toEqual([52, 660, 68]);
	return frame!;
}

describe('Board 25 mobile Add Camera stories', () => {
	it('renders find, discovery, credentials, and manual entry without writing', async () => {
		const frame = await renderStage('find-connect');
		await expect.element(page.getByText('192.168.1.71', { exact: true })).toBeVisible();
		await expect.element(page.getByLabelText('Username')).toHaveValue('admin');
		await expect.element(page.getByRole('button', { name: 'Connect' })).toBeVisible();
		expect(frame.textContent).toContain('WRITE-ONLY DRAFT');
	});

	it('renders stream declarations without claiming decoded evidence', async () => {
		const frame = await renderStage('streams');
		await expect
			.element(
				page.getByText(
					'ONVIF reported candidate RTSP endpoints. You can edit either URL before saving.',
					{ exact: true }
				)
			)
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Review' })).toBeVisible();
		expect(frame.textContent).not.toContain('DECODING');
		expect(frame.textContent).not.toContain('TESTED');
	});

	it('renders final review as the only save stage without retention claims', async () => {
		const frame = await renderStage('review');
		await expect
			.element(page.getByLabelText('CAMERA NAME', { exact: false }))
			.toHaveValue('Side Gate');
		await expect
			.element(page.getByText('Retention impact unavailable', { exact: true }))
			.toBeVisible();
		await expect.element(page.getByRole('button', { name: 'Save camera' })).toBeVisible();
		expect(frame.textContent).toContain('Saving is the first configuration write.');
		expect(frame.textContent).not.toContain('Connection and both streams passed.');
	});

	it('sizes interactive mobile sign-in inputs to at least 44px height', async () => {
		await page.viewport(390, 844);
		const view = await render(MobileAddCameraWizard, {
			props: {
				stage: 'find-connect',
				draft: {
					ip: '192.168.1.71',
					displayName: 'Side Gate',
					username: 'admin',
					password: '',
					defaultUsernameConfigured: false,
					defaultPasswordConfigured: false,
					onvifPort: '8000',
					httpPort: '80',
					mainRtspUrl: '',
					subRtspUrl: '',
					backend: 'reo-proto',
					transport: 'tcp',
					recordGenericMotionEvents: false,
					recordingMode: 'event-boost',
					eventRecordingDurationSeconds: '60',
					eventPreRecordingDurationSeconds: '0',
					eventRecordingStream: 'main',
					discoveryEvidence: null
				},
				discovered: [],
				selectedCatalogCamera: null,
				catalogInfo: null,
				subnetPrefixes: '192.168.1',
				manualAddress: '',
				discovering: false,
				discoveryElapsedMs: 0,
				discoveryAttempted: false,
				error: null,
				saving: false,
				streamResolution: 'unresolved',
				catalogStreamsApplied: false
			}
		});
		const usernameInput = page.getByLabelText('Username').element() as HTMLElement;
		const passwordInput = page.getByLabelText('Password').element() as HTMLElement;
		expect(usernameInput.getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
		expect(passwordInput.getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
		await view.unmount();
	});

	it('formats attached configured-cameras subnet concisely without truncating on 390px mobile', async () => {
		await page.viewport(390, 844);
		const view = await render(MobileAddCameraWizard, {
			props: {
				stage: 'find-connect',
				draft: {
					ip: '',
					displayName: '',
					username: '',
					password: '',
					defaultUsernameConfigured: false,
					defaultPasswordConfigured: false,
					onvifPort: '8000',
					httpPort: '80',
					mainRtspUrl: '',
					subRtspUrl: '',
					backend: 'auto',
					transport: 'tcp',
					recordGenericMotionEvents: false,
					recordingMode: 'event-boost',
					eventRecordingDurationSeconds: '60',
					eventPreRecordingDurationSeconds: '0',
					eventRecordingStream: 'main',
					discoveryEvidence: null
				},
				discovered: [],
				discoveryNetworks: [
					{ cidr: '192.168.137.0/24', interface_name: 'configured cameras', preferred: true }
				],
				subnetPrefixes: '192.168.137',
				manualAddress: '',
				discovering: false,
				discoveryElapsedMs: 0,
				discoveryAttempted: false,
				error: null,
				saving: false
			}
		});
		const select = page
			.getByRole('combobox', { name: 'Discovery network' })
			.element() as HTMLSelectElement;
		expect(select.selectedOptions[0]?.textContent?.trim()).toBe(
			'192.168.137.0/24 · configured · active'
		);
		await view.unmount();
	});
});
