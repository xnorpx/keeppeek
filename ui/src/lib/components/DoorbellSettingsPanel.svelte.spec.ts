import { create } from '@bufbuild/protobuf';
import { describe, expect, it, vi } from 'vitest';
import { page } from 'vitest/browser';
import { render } from 'vitest-browser-svelte';
import '../../app.css';
import {
	ChimeSettingsResultSchema,
	DoorbellAutoReplySchema,
	DoorbellSettingsResultSchema,
	HardwiredChimeType
} from '$lib/proto/webrtc_pb';
import DoorbellSettingsPanel from './DoorbellSettingsPanel.svelte';

const FULL_CAPABILITIES = {
	autoReply: true,
	doorbellVolumes: true,
	buttonSound: true,
	doorbellLed: true,
	chimeSettings: true,
	hardwiredChime: true
};

describe('DoorbellSettingsPanel', () => {
	it('omits hardwiredChimeType on wireless-only save and omits blank disabled autoReply', async () => {
		const ongetdoorbell = vi.fn(async () =>
			create(DoorbellSettingsResultSchema, {
				sourceId: 'front-door',
				talkAndReplyVolume: 70,
				visitorVolume: 80,
				speakerVolume: 75,
				buttonSoundEnabled: true,
				indicatorLedEnabled: true,
				autoReply: create(DoorbellAutoReplySchema, {
					enabled: false,
					fileId: '',
					timeoutSecs: 15
				})
			})
		);
		const onsetdoorbell = vi.fn(async (_sourceId: string, _update: Record<string, unknown>) =>
			create(DoorbellSettingsResultSchema, {
				sourceId: 'front-door',
				talkAndReplyVolume: 65,
				visitorVolume: 80,
				speakerVolume: 75,
				buttonSoundEnabled: true,
				indicatorLedEnabled: true
			})
		);
		const ongetchime = vi.fn(async (_sourceId: string, chimeId?: string) =>
			create(ChimeSettingsResultSchema, {
				sourceId: 'front-door',
				chimeId: chimeId ?? 'c1',
				volume: 3,
				ledEnabled: true,
				silentSecs: 0,
				hardwiredChimeType: HardwiredChimeType.MECHANICAL
			})
		);
		const onsetchime = vi.fn(async (_sourceId: string, _update: Record<string, unknown>) =>
			create(ChimeSettingsResultSchema, {
				sourceId: 'front-door',
				chimeId: 'c1',
				volume: 3,
				ledEnabled: true,
				silentSecs: 0,
				hardwiredChimeType: HardwiredChimeType.MECHANICAL
			})
		);

		const view = await render(DoorbellSettingsPanel, {
			cameraId: 'front-door',
			capabilities: FULL_CAPABILITIES,
			quickReplies: [],
			chimes: [
				{ id: 'c1', label: 'Hall Chime' },
				{ id: 'c2', label: 'Kitchen Chime' }
			],
			canEdit: true,
			ongetdoorbell,
			onsetdoorbell,
			ongetchime,
			onsetchime
		});

		await page.getByRole('button', { name: 'Load settings' }).click();
		await vi.waitFor(() => {
			expect(view.container.textContent).toContain('Save doorbell settings');
		});

		// Save doorbell without changing blank disabled auto-reply clip ID.
		await page.getByRole('button', { name: 'Save doorbell settings' }).click();
		await vi.waitFor(() => expect(onsetdoorbell).toHaveBeenCalledTimes(1));
		expect(onsetdoorbell.mock.calls[0]?.[1]).not.toHaveProperty('autoReply');

		// Switch wireless chime in dropdown triggers reload for the selected chime.
		await page.getByLabelText('Wireless chime').selectOptions('c2');
		await vi.waitFor(() => expect(ongetchime).toHaveBeenCalledWith('front-door', 'c2'));

		// Save chime without changing hardwiredChimeType omits hardwiredChimeType.
		const hardwiredWarning = page.getByText(/Warning: changing hardwired chime type/).element();
		expect(hardwiredWarning.className).toContain('text-activity');
		expect(hardwiredWarning.className).not.toContain('text-amber-500');

		await page.getByRole('button', { name: 'Save chime settings' }).click();
		await vi.waitFor(() => expect(onsetchime).toHaveBeenCalledTimes(1));
		expect(onsetchime.mock.calls[0]?.[1]).not.toHaveProperty('hardwiredChimeType');

		await view.unmount();
	});

	it('renders read-only inputs without save buttons when canEdit is false and drops stale camera loads', async () => {
		let resolveSlow!: (
			value: ReturnType<typeof create<typeof DoorbellSettingsResultSchema>>
		) => void;
		const slowDoorbell = new Promise<
			ReturnType<typeof create<typeof DoorbellSettingsResultSchema>>
		>((resolve) => {
			resolveSlow = resolve;
		});
		const ongetdoorbell = vi.fn(() => slowDoorbell);
		const ongetchime = vi.fn(async () =>
			create(ChimeSettingsResultSchema, {
				sourceId: 'door-2',
				chimeId: 'c1',
				volume: 2,
				ledEnabled: false,
				silentSecs: 0,
				hardwiredChimeType: HardwiredChimeType.NONE
			})
		);

		const view = await render(DoorbellSettingsPanel, {
			cameraId: 'front-door',
			capabilities: FULL_CAPABILITIES,
			quickReplies: [{ id: '1', label: 'Leave package' }],
			chimes: [],
			canEdit: false,
			ongetdoorbell,
			onsetdoorbell: vi.fn(),
			ongetchime,
			onsetchime: vi.fn()
		});

		await page.getByRole('button', { name: 'Load settings' }).click();
		await view.rerender({
			cameraId: 'door-2',
			capabilities: {
				...FULL_CAPABILITIES,
				autoReply: false,
				doorbellVolumes: false,
				buttonSound: false,
				doorbellLed: false
			},
			quickReplies: [],
			chimes: [],
			canEdit: false,
			ongetdoorbell,
			onsetdoorbell: vi.fn(),
			ongetchime,
			onsetchime: vi.fn()
		});

		resolveSlow(
			create(DoorbellSettingsResultSchema, {
				sourceId: 'front-door',
				visitorVolume: 99
			})
		);
		await Promise.resolve();
		await Promise.resolve();
		expect(view.container.textContent).not.toContain('Save doorbell settings');
		expect(view.container.textContent).not.toContain('Save chime settings');

		await page.getByRole('button', { name: 'Load settings' }).click();
		await vi.waitFor(() => {
			expect(view.container.textContent).toContain('Chime volume');
		});
		const inputs = Array.from(view.container.querySelectorAll('input, select'));
		expect(inputs.length).toBeGreaterThan(0);
		for (const el of inputs) {
			expect((el as HTMLInputElement | HTMLSelectElement).disabled).toBe(true);
		}
		await view.unmount();
	});

	it('gives doorbell controls at least 44px mobile touch targets', async () => {
		await page.viewport(390, 844);
		const view = await render(DoorbellSettingsPanel, {
			cameraId: 'front-door',
			capabilities: FULL_CAPABILITIES,
			quickReplies: [{ id: '1', label: 'Leave package' }],
			chimes: [
				{ id: 'c1', label: 'Hall Chime' },
				{ id: 'c2', label: 'Kitchen Chime' }
			],
			canEdit: true,
			ongetdoorbell: vi.fn(async () =>
				create(DoorbellSettingsResultSchema, {
					sourceId: 'front-door',
					talkAndReplyVolume: 70,
					visitorVolume: 80,
					speakerVolume: 75,
					buttonSoundEnabled: true,
					indicatorLedEnabled: true
				})
			),
			onsetdoorbell: vi.fn(),
			ongetchime: vi.fn(async () =>
				create(ChimeSettingsResultSchema, {
					sourceId: 'front-door',
					chimeId: 'c1',
					volume: 3,
					ledEnabled: true,
					silentSecs: 0,
					hardwiredChimeType: HardwiredChimeType.NONE
				})
			),
			onsetchime: vi.fn()
		});

		await page.getByRole('button', { name: 'Load settings' }).click();
		await vi.waitFor(() => {
			expect(view.container.textContent).toContain('Save doorbell settings');
		});

		for (const buttonName of ['Save doorbell settings', 'Save chime settings']) {
			const button = page.getByRole('button', { name: buttonName }).element();
			expect(button.getBoundingClientRect().height).toBeGreaterThanOrEqual(44);
		}
		for (const label of [
			'Speaker volume (0–100)',
			'Local doorbell button sound',
			'Wireless chime',
			'Chime volume (0–4)'
		]) {
			const control = page.getByLabelText(label).element();
			const hitTarget = control.closest('label') ?? control;
			expect(
				Math.max(control.getBoundingClientRect().height, hitTarget.getBoundingClientRect().height)
			).toBeGreaterThanOrEqual(44);
		}
		await view.unmount();
	});
});
