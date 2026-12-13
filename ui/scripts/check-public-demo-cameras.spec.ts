import { describe, expect, test } from 'vitest';
import {
	formatUnavailableReport,
	hasRtptimeInRtpInfo,
	parseRtspResponse,
	parseSdpH264Track,
	resolveControlUrl,
	type DemoCameraCheckResult
} from './check-public-demo-cameras';

describe('check-public-demo-cameras', () => {
	test('parses RTSP response status, headers, and body', () => {
		const raw = [
			'RTSP/1.0 200 OK',
			'CSeq: 1',
			'Content-Base: rtsp://192.0.2.10/axis-media/media.amp/',
			'Content-Type: application/sdp',
			'Content-Length: 11',
			'',
			'v=0\r\nm=video'
		].join('\r\n');

		const parsed = parseRtspResponse(raw);
		expect(parsed.statusCode).toBe(200);
		expect(parsed.headers.get('content-base')).toBe('rtsp://192.0.2.10/axis-media/media.amp/');
		expect(parsed.body).toBe('v=0\r\nm=video');
	});

	test('extracts H.264 track URL, payload type, and sprop-parameter-sets from SDP', () => {
		const sdp = [
			'v=0',
			'm=video 0 RTP/AVP 96',
			'a=rtpmap:96 H264/90000',
			'a=fmtp:96 packetization-mode=1; sprop-parameter-sets=Z0IAKeKQFge2BqwYBBuHiRFQ,aM48gA==',
			'a=control:trackID=1',
			'm=audio 0 RTP/AVP 8',
			'a=rtpmap:8 PCMA/8000',
			'a=control:trackID=2'
		].join('\r\n');

		const track = parseSdpH264Track(sdp, 'rtsp://192.0.2.10/axis-media/media.amp/');
		expect(track.payloadType).toBe(96);
		expect(track.trackUrl).toBe('rtsp://192.0.2.10/axis-media/media.amp/trackID=1');
		expect(track.hasSpropParameterSets).toBe(true);
		expect(resolveControlUrl('*', 'rtsp://192.0.2.10/live')).toBe('rtsp://192.0.2.10/live');
	});

	test('requires rtptime in RTP-Info header to match Retina requirements', () => {
		expect(
			hasRtptimeInRtpInfo(
				'url=rtsp://192.0.2.10/axis-media/media.amp/trackID=1;seq=1234;rtptime=567890'
			)
		).toBe(true);
		expect(hasRtptimeInRtpInfo('url=rtsp://192.0.2.10/11/trackID=0;seq=42')).toBe(false);
		expect(hasRtptimeInRtpInfo(undefined)).toBe(false);
	});

	test('reports unavailable sources and instructs maintainers to remove them', () => {
		const results: DemoCameraCheckResult[] = [
			{
				camera: {
					name: 'Healthy Cam',
					ip: '192.0.2.1',
					rtspUrl: 'rtsp://192.0.2.1/live',
					location: 'Test'
				},
				ok: true,
				elapsedMs: 420,
				attempts: 1,
				detail: 'H264 PT=96, 5 RTP packets (sprop-parameter-sets)'
			},
			{
				camera: {
					name: 'Dead Cam',
					ip: '192.0.2.2',
					rtspUrl: 'rtsp://192.0.2.2/live',
					location: 'Test'
				},
				ok: false,
				elapsedMs: 8000,
				attempts: 2,
				detail: 'TCP connect timed out after 8000ms'
			}
		];

		const report = formatUnavailableReport(results);
		expect(report.failureMessage).toContain('Dead Cam');
		expect(report.failureMessage).toContain('should be removed');
		expect(report.failureMessage).toContain('ui/src/lib/public-demo-cameras.ts');
		expect(report.summaryMarkdown).toContain('FAIL (remove)');
		expect(report.summaryMarkdown).toContain('PASS');
	});
});
