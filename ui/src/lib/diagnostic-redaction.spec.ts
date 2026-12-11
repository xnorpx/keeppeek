import { describe, expect, it } from 'vitest';
import { createDiagnosticRedactor } from './diagnostic-redaction';

describe('diagnostic redaction', () => {
	it('scrubs exact short private values, substring values longest-first, and nested fallbacks', () => {
		const redactor = createDiagnosticRedactor([
			{ value: 'ab', replacement: '[SHORT]' },
			{ value: 'camera-north', replacement: '[CAMERA_NORTH]' },
			{ value: 'camera-north-gate', replacement: '[CAMERA_NORTH_GATE]' }
		]);

		expect(redactor.text('ab')).toBe('[SHORT]');
		expect(redactor.text('cab ab')).toBe('cab ab');
		expect(redactor.text('stream camera-north-gate and camera-north')).toBe(
			'stream [CAMERA_NORTH_GATE] and [CAMERA_NORTH]'
		);

		const nested = createDiagnosticRedactor([
			{ value: 'alpha-beta', replacement: 'beta-token' },
			{ value: 'beta', replacement: '[BETA]' }
		]);
		expect(nested.text('alpha-beta')).toBe('[BETA]-token');

		const shortDoesNotCascade = createDiagnosticRedactor([
			{ value: 'ab', replacement: 'foo-secret' },
			{ value: 'foo', replacement: '[FOO]' }
		]);
		expect(shortDoesNotCascade.text('ab')).toBe('foo-secret');
	});

	it('redacts built-in URLs, credentials, tokens, network identifiers, and home paths', () => {
		const redactor = createDiagnosticRedactor();
		const sample = [
			'rtsp://operator:pass123@192.168.10.50/stream1',
			'password=my-secret cookie="abc" token:xyz',
			'Bearer abc.def_123 Basic dXNlcjpwYXNz',
			'eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjMifQ.signature123',
			'550e8400-e29b-41d4-a716-446655440000',
			'ops@example.com aa:bb:cc:dd:ee:ff 10.0.0.42 2001:db8:85a3::1',
			'nvr-box.local /Users/alice/docs /home/bob/data C:\\Users\\carol\\AppData'
		].join(' ');

		const redacted = redactor.text(sample);
		for (const sensitive of [
			'operator',
			'pass123',
			'192.168.10.50',
			'my-secret',
			'abc.def_123',
			'dXNlcjpwYXNz',
			'signature123',
			'550e8400',
			'ops@example.com',
			'aa:bb:cc:dd:ee:ff',
			'10.0.0.42',
			'2001:db8:85a3::1',
			'nvr-box.local',
			'alice',
			'bob',
			'carol'
		]) {
			expect(redacted).not.toContain(sensitive);
		}
		expect(redacted).toContain('rtsp://[REDACTED_HOST]/stream1');
		expect(redacted).toContain('/[REDACTED_HOME]/docs');
		expect(redacted).toContain('/[REDACTED_HOME]/data');
		expect(redacted).toContain('[REDACTED_HOME]\\AppData');
	});

	it('handles sensitive keys, private keys, and circular objects safely', () => {
		const redactor = createDiagnosticRedactor([{ value: 'k9', replacement: '[SHORT_ID]' }]);
		const payload: Record<string, unknown> = {
			id: 'k9',
			secret_key: 'top-secret',
			mount_point: '/mnt/keeppeek',
			mac_address: 'aa:bb:cc:dd:ee:ff',
			host: 'nvr.internal',
			nested: { message: 'ok 10.1.2.3' }
		};
		payload.self = payload;

		const scrubbed = redactor.value(payload) as Record<string, unknown>;
		expect(scrubbed.id).toBe('[SHORT_ID]');
		expect(scrubbed.secret_key).toBe('[REDACTED]');
		expect(scrubbed.mount_point).toBe('[REDACTED_PATH]');
		expect(scrubbed.mac_address).toBe('[REDACTED_IDENTIFIER]');
		expect(scrubbed.host).toBe('[REDACTED_ADDRESS]');
		expect(scrubbed.self).toBe('[Circular]');
		expect((scrubbed.nested as Record<string, unknown>).message).toBe('ok [REDACTED_IP]');
	});
});
