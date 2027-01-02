import { create } from '@bufbuild/protobuf';
import { describe, expect, it } from 'vitest';
import {
	TalkbackCapabilitySchema,
	TalkbackDuplexMode as ProtoTalkbackDuplexMode,
	TalkbackMethod as ProtoTalkbackMethod,
	TalkbackStatus as ProtoTalkbackStatus
} from './proto/webrtc_pb';
import { presentCameraTalkback, talkbackCapabilityFromProto } from './talkback';
import type { CameraCapabilities } from './types';

function baseCapabilities(overrides: Partial<CameraCapabilities> = {}): CameraCapabilities {
	return {
		ptz: false,
		audio: true,
		events: true,
		recording: true,
		analytics: false,
		imaging: true,
		two_way_audio: false,
		...overrides
	};
}

describe('talkback capability presentation', () => {
	it('maps protobuf TalkbackCapability across supported vendor methods', () => {
		const cases = [
			{
				method: ProtoTalkbackMethod.HIKVISION_ISAPI,
				duplex: ProtoTalkbackDuplexMode.UNSPECIFIED,
				codec: 'G.711u',
				label: 'Talkback · Hikvision ISAPI (G.711u)',
				reason: 'ISAPI TwoWayAudio channel 1 (G.711u)',
				badgeLabel: 'Talkback · ISAPI',
				detail: 'G.711u'
			},
			{
				method: ProtoTalkbackMethod.DAHUA_CGI,
				duplex: ProtoTalkbackDuplexMode.UNSPECIFIED,
				codec: 'G.711A',
				label: 'Talkback · Dahua CGI (G.711A)',
				reason: 'Dahua devAudioOutput.cgi channel 1 (G.711A, 8000 Hz)',
				badgeLabel: 'Talkback · Dahua',
				detail: 'G.711A'
			},
			{
				method: ProtoTalkbackMethod.TAPO_8800,
				duplex: ProtoTalkbackDuplexMode.HALF_DUPLEX,
				codec: 'PCMA',
				label: 'Talkback · Tapo 8800 (PCMA, half-duplex)',
				reason: 'Tapo TCP 8800 backchannel (PCMA, half-duplex)',
				badgeLabel: 'Talkback · Tapo 8800',
				detail: 'PCMA · half-duplex'
			},
			{
				method: ProtoTalkbackMethod.TAPO_HUB_8800,
				duplex: ProtoTalkbackDuplexMode.HALF_DUPLEX,
				codec: 'PCMA',
				label: 'Talkback · Tapo H200 hub (PCMA, half-duplex)',
				reason: 'Tapo H200 hub audio backchannel (PCMA, half-duplex)',
				badgeLabel: 'Talkback · Tapo H200',
				detail: 'PCMA · half-duplex'
			},
			{
				method: ProtoTalkbackMethod.REOLINK_BAICHUAN,
				duplex: ProtoTalkbackDuplexMode.FULL_DUPLEX,
				codec: 'ADPCM 16 kHz',
				label: 'Talkback · Reolink Baichuan (ADPCM 16 kHz, full-duplex)',
				reason: 'Reolink Baichuan ADPCM 16 kHz (full-duplex)',
				badgeLabel: 'Talkback · Reolink',
				detail: 'ADPCM 16 kHz · full-duplex'
			}
		] as const;

		for (const item of cases) {
			const parsed = talkbackCapabilityFromProto(
				create(TalkbackCapabilitySchema, {
					status: ProtoTalkbackStatus.SUPPORTED,
					method: item.method,
					duplex: item.duplex,
					codec: item.codec,
					label: item.label,
					reason: item.reason
				})
			);
			expect(parsed).toBeDefined();
			const presented = presentCameraTalkback(
				baseCapabilities({ two_way_audio: true, talkback: parsed })
			);
			expect(presented).toEqual({
				status: 'supported',
				label: item.label,
				badgeLabel: item.badgeLabel,
				detail: item.detail,
				reason: item.reason
			});
		}
	});

	it('presents pending and unsupported talkback evaluations with server reasons', () => {
		const pending = presentCameraTalkback(
			baseCapabilities({
				talkback: {
					status: 'pending',
					duplex: 'unknown',
					label: 'Checking talkback',
					reason: 'Probing Hikvision ISAPI TwoWayAudio channels'
				}
			})
		);
		expect(pending).toEqual({
			status: 'pending',
			label: 'Checking talkback',
			badgeLabel: 'Checking',
			detail: 'Probing speaker',
			reason: 'Probing Hikvision ISAPI TwoWayAudio channels'
		});

		const unsupported = presentCameraTalkback(
			baseCapabilities({
				talkback: {
					status: 'unsupported',
					duplex: 'unknown',
					label: 'No talkback',
					reason: 'ISAPI speaker output is disabled (lineOutForbidden)'
				}
			})
		);
		expect(unsupported).toEqual({
			status: 'unsupported',
			label: 'No talkback',
			badgeLabel: 'No talkback',
			detail: 'ISAPI speaker output is disabled (lineOutForbidden)',
			reason: 'ISAPI speaker output is disabled (lineOutForbidden)'
		});
	});

	it('falls back cleanly when talking to older servers without TalkbackCapability', () => {
		const legacySupported = presentCameraTalkback(
			baseCapabilities({ two_way_audio: true, talkback_duplex: 'half_duplex' })
		);
		expect(legacySupported).toEqual({
			status: 'supported',
			label: 'Talkback (half-duplex)',
			badgeLabel: 'Talkback',
			detail: 'half-duplex',
			reason: 'Camera reported two-way audio (half-duplex)'
		});

		const legacyUnsupported = presentCameraTalkback(baseCapabilities({ two_way_audio: false }));
		expect(legacyUnsupported.status).toBe('unsupported');
		expect(legacyUnsupported.badgeLabel).toBe('No talkback');
	});
});
