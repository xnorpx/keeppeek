import { describe, expect, it } from 'vitest';
import {
	isServerCapabilityId,
	serverCapabilityCatalog,
	serverCapabilityIds,
	supportsServerCapability,
	unsupportedCapabilityDiagnostic,
	unsupportedCapabilityLabel
} from './capabilities';

describe('server capability contract', () => {
	it('contains the exact capability identifiers without duplicates', () => {
		expect(serverCapabilityIds).toEqual([
			'keeppeek.live-audio-timing.v1',
			'keeppeek.recorded-audio.v1',
			'keeppeek.local-archive.v1',
			'keeppeek.local-archive-retention.v1',
			'keeppeek.recording.pre-roll.v1',
			'keeppeek.recording-maintenance.v1',
			'keeppeek.event-workflow.v1',
			'keeppeek.event-search.advanced.v1',
			'keeppeek.event-search.semantic.v1',
			'keeppeek.activity-analytics.v1',
			'keeppeek.backup.v1',
			'keeppeek.configuration.v1',
			'keeppeek.runtime-config.v1',
			'keeppeek.media-export.v1',
			'keeppeek.guest-review.v1',
			'keeppeek.guest-range.v1',
			'keeppeek.usage-reporting.v1',
			'keeppeek.mcp-access.v1',
			'keeppeek.remote-relay.v1',
			'stored-media-keyframe-preview.v1',
			'keeppeek.stored-media-channels.v1',
			'keeppeek.stored-media-auto-stream.v1',
			'keeppeek.identity.v1',
			'keeppeek.camera-access.v1',
			'keeppeek.rules.v1',
			'keeppeek.cloud-notifications.v1',
			'keeppeek.mqtt-forwarder.v1',
			'keeppeek.homekit.v1',
			'keeppeek.peek-layouts.v1',
			'keeppeek.group-admin.v1',
			'keeppeek.offsite-archive.v1',
			'keeppeek.bookmarks.v1',
			'keeppeek.timelapse.v1',
			'keeppeek.timelapse-export.v1'
		]);
		expect(new Set(serverCapabilityIds).size).toBe(serverCapabilityIds.length);
	});

	it('requires the exact advertised version', () => {
		expect(supportsServerCapability(['keeppeek.media-export.v1'], 'keeppeek.media-export.v1')).toBe(
			true
		);
		expect(supportsServerCapability(['keeppeek.media-export.v2'], 'keeppeek.media-export.v1')).toBe(
			false
		);
		expect(supportsServerCapability([], 'keeppeek.media-export.v1')).toBe(false);
		expect(
			supportsServerCapability(['keeppeek.recorded-audio.v1'], 'keeppeek.recorded-audio.v1')
		).toBe(true);
		expect(
			supportsServerCapability(['keeppeek.recorded-audio.v2'], 'keeppeek.recorded-audio.v1')
		).toBe(false);
		expect(supportsServerCapability([], 'keeppeek.recorded-audio.v1')).toBe(false);
	});

	it('fails closed for unknown capability identifiers', () => {
		expect(isServerCapabilityId('keeppeek.identity.v1')).toBe(true);
		expect(isServerCapabilityId('keeppeek.identity.v2')).toBe(false);
		expect(isServerCapabilityId('keeppeek.recorded-audio.v1')).toBe(true);
		expect(isServerCapabilityId('keeppeek.recorded-audio.v2')).toBe(false);
	});

	it('uses a plain-English unavailable label while keeping slugs in diagnostics', () => {
		expect(unsupportedCapabilityLabel('keeppeek.recorded-audio.v1')).toBe(
			'Unavailable on this server version'
		);
		expect(unsupportedCapabilityLabel('keeppeek.rules.v1')).toBe(
			'Unavailable on this server version'
		);
		expect(unsupportedCapabilityDiagnostic('keeppeek.recorded-audio.v1')).toBe(
			'Requires server capability keeppeek.recorded-audio.v1'
		);
	});

	it('records ownership, missing behavior, and failure guarantees for every contract', () => {
		for (const capability of serverCapabilityIds) {
			const contract = serverCapabilityCatalog[capability];
			expect(contract.serverOwns.length).toBeGreaterThan(0);
			expect(contract.unlocks.length).toBeGreaterThan(0);
			expect(contract.whenMissing.length).toBeGreaterThan(0);
			expect(contract.failureGuarantee.length).toBeGreaterThan(0);
		}

		expect(serverCapabilityCatalog['keeppeek.runtime-config.v1']).toMatchObject({
			delivery: 'ships',
			unlocks: 'Camera create and update, storage paths, logging, and restart'
		});
		expect(serverCapabilityCatalog['keeppeek.recorded-audio.v1']).toMatchObject({
			delivery: 'ships',
			unlocks: 'Recorded audio timing and explicit unadjusted preview recovery'
		});
		for (const shippedCapability of [
			'keeppeek.guest-review.v1',
			'keeppeek.guest-range.v1',
			'keeppeek.identity.v1',
			'keeppeek.rules.v1'
		] as const) {
			expect(serverCapabilityCatalog[shippedCapability].delivery).toBe('ships');
		}
	});
});
