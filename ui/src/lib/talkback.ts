import {
	TalkbackDuplexMode as ProtoTalkbackDuplexMode,
	TalkbackMethod as ProtoTalkbackMethod,
	TalkbackStatus as ProtoTalkbackStatus,
	type TalkbackCapability as ProtoTalkbackCapability
} from './proto/webrtc_pb';
import type {
	CameraCapabilities,
	TalkbackCapability,
	TalkbackDuplexMode,
	TalkbackMethod,
	TalkbackStatus
} from './types';

export interface TalkbackPresentation {
	status: TalkbackStatus;
	label: string;
	badgeLabel: string;
	detail: string | null;
	reason: string;
}

export function talkbackDuplexFromProto(mode: ProtoTalkbackDuplexMode): TalkbackDuplexMode {
	if (mode === ProtoTalkbackDuplexMode.HALF_DUPLEX) return 'half_duplex';
	if (mode === ProtoTalkbackDuplexMode.FULL_DUPLEX) return 'full_duplex';
	return 'unknown';
}

function talkbackStatusFromProto(status: ProtoTalkbackStatus): TalkbackStatus | null {
	if (status === ProtoTalkbackStatus.SUPPORTED) return 'supported';
	if (status === ProtoTalkbackStatus.UNSUPPORTED) return 'unsupported';
	if (status === ProtoTalkbackStatus.PENDING) return 'pending';
	return null;
}

function talkbackMethodFromProto(method: ProtoTalkbackMethod): TalkbackMethod | null {
	switch (method) {
		case ProtoTalkbackMethod.HIKVISION_ISAPI:
			return 'hikvision_isapi';
		case ProtoTalkbackMethod.DAHUA_CGI:
			return 'dahua_cgi';
		case ProtoTalkbackMethod.TAPO_8800:
			return 'tapo_8800';
		case ProtoTalkbackMethod.TAPO_HUB_8800:
			return 'tapo_hub_8800';
		case ProtoTalkbackMethod.REOLINK_BAICHUAN:
			return 'reolink_baichuan';
		default:
			return null;
	}
}

export function talkbackCapabilityFromProto(
	proto?: ProtoTalkbackCapability | null
): TalkbackCapability | undefined {
	if (!proto) return undefined;
	const status = talkbackStatusFromProto(proto.status);
	if (!status) return undefined;
	const method = talkbackMethodFromProto(proto.method);
	const duplex = talkbackDuplexFromProto(proto.duplex);
	const label =
		proto.label.trim() ||
		(status === 'supported'
			? 'Talkback'
			: status === 'pending'
				? 'Checking talkback'
				: 'No talkback');
	const reason = proto.reason.trim() || label;
	return {
		status,
		method,
		duplex,
		codec: proto.codec ?? null,
		label,
		reason
	};
}

function methodBadgeLabel(method?: TalkbackMethod | null): string {
	switch (method) {
		case 'hikvision_isapi':
			return 'Talkback · ISAPI';
		case 'dahua_cgi':
			return 'Talkback · Dahua';
		case 'tapo_8800':
			return 'Talkback · Tapo 8800';
		case 'tapo_hub_8800':
			return 'Talkback · Tapo H200';
		case 'reolink_baichuan':
			return 'Talkback · Reolink';
		default:
			return 'Talkback';
	}
}

function duplexText(duplex?: TalkbackDuplexMode | 'unspecified' | 'half' | 'full'): string | null {
	if (duplex === 'full_duplex' || duplex === 'full') return 'full-duplex';
	if (duplex === 'half_duplex' || duplex === 'half') return 'half-duplex';
	return null;
}

export function presentCameraTalkback(
	capabilities?: CameraCapabilities | null,
	live?: {
		twoWayAudio?: boolean;
		talkbackDuplex?: 'unspecified' | 'half' | 'full';
		talkback?: TalkbackCapability;
	} | null
): TalkbackPresentation {
	const evaluated = live?.talkback ?? capabilities?.talkback;
	if (evaluated) {
		if (evaluated.status === 'supported') {
			const detail = [evaluated.codec ?? null, duplexText(evaluated.duplex)]
				.filter((part): part is string => Boolean(part))
				.join(' · ');
			return {
				status: 'supported',
				label: evaluated.label,
				badgeLabel: methodBadgeLabel(evaluated.method),
				detail: detail || 'Supported',
				reason: evaluated.reason
			};
		}
		if (evaluated.status === 'pending') {
			return {
				status: 'pending',
				label: evaluated.label,
				badgeLabel: 'Checking',
				detail: 'Probing speaker',
				reason: evaluated.reason
			};
		}
		return {
			status: 'unsupported',
			label: evaluated.label,
			badgeLabel: 'No talkback',
			detail: evaluated.reason,
			reason: evaluated.reason
		};
	}

	const supported = live?.twoWayAudio === true || capabilities?.two_way_audio === true;
	if (supported) {
		const mode = duplexText(live?.talkbackDuplex ?? capabilities?.talkback_duplex);
		return {
			status: 'supported',
			label: mode ? `Talkback (${mode})` : 'Talkback',
			badgeLabel: 'Talkback',
			detail: mode ?? 'Supported',
			reason: mode
				? `Camera reported two-way audio (${mode})`
				: 'Camera reported two-way audio capability'
		};
	}

	return {
		status: 'unsupported',
		label: 'No talkback',
		badgeLabel: 'No talkback',
		detail: 'Not reported',
		reason: 'Camera has not reported a supported talkback protocol'
	};
}
