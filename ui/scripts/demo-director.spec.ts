import { describe, expect, it } from 'vitest';
import type { DemoNarrationManifest } from '../src/lib/server/storybook/demo-narration';
import type { DemoAction, DemoMetadata } from '../src/lib/storybook/demo';
import {
	computeCameraFocusTransform,
	computeRemainingStepWaitMs,
	computeTypingDelaysMs,
	easeInOutCubic,
	invertCameraFocusBox,
	resolveActionSchedule,
	resolveRetinaCaptureSize,
	resolveVoiceLedDurationMs,
	sampleCubicBezierPath
} from './demo-director';

describe('demo marketing director pure math and scheduling', () => {
	it('samples smooth eased cubic-Bezier cursor paths with bounded steps', () => {
		expect(easeInOutCubic(-0.2)).toBe(0);
		expect(easeInOutCubic(0.5)).toBe(0.5);
		expect(easeInOutCubic(1.5)).toBe(1);

		const path = sampleCubicBezierPath({ x: 100, y: 100 }, { x: 700, y: 400 }, 16);
		expect(path).toHaveLength(17);
		expect(path[0]).toEqual({ x: 100, y: 100 });
		expect(path[path.length - 1]).toEqual({ x: 700, y: 400 });

		// The midpoint curves gently away from the straight chord for natural hand motion.
		const mid = path[8]!;
		expect(mid.x).not.toBe(400);
		expect(() => sampleCubicBezierPath({ x: 0, y: 0 }, { x: 10, y: 10 }, 0)).toThrow(
			'steps must be an integer'
		);
		expect(() => sampleCubicBezierPath({ x: 0, y: 0 }, { x: 10, y: 10 }, 200)).toThrow(
			'steps must be an integer'
		);
	});

	it('computes deterministic human typing cadence with bounded per-character delays', () => {
		const delays = computeTypingDelaysMs('rtsp://cam.local/main', 45);
		expect(delays).toHaveLength('rtsp://cam.local/main'.length);
		expect(computeTypingDelaysMs('rtsp://cam.local/main', 45)).toEqual(delays);
		for (const delay of delays) {
			expect(delay).toBeGreaterThanOrEqual(15);
			expect(delay).toBeLessThanOrEqual(250);
		}
		// Punctuation adds a subtle pause compared to standard letters.
		expect(delays[4]!).toBeGreaterThan(delays[0]!);
	});

	it('paces animation steps against wall clock without stacking transport latency', () => {
		expect(computeRemainingStepWaitMs(1_000, 100, 1_040)).toBe(60);
		expect(computeRemainingStepWaitMs(1_000, 100, 1_100)).toBe(0);
		expect(computeRemainingStepWaitMs(1_000, 100, 1_145)).toBe(0);
	});

	it('computes viewport-clamped GPU focus camera transforms and inverts chained zoom boxes', () => {
		const viewport = { width: 1_280, height: 720 };
		expect(computeCameraFocusTransform(viewport, null, 1)).toEqual({
			scale: 1,
			translateX: 0,
			translateY: 0,
			transformCss: 'translate3d(0px, 0px, 0px) scale(1)'
		});

		// Corner targets clamp cleanly so no blank edge ever leaks into the frame.
		const topLeftFocus = computeCameraFocusTransform(
			viewport,
			{ x: 20, y: 20, width: 100, height: 40 },
			1.5
		);
		expect(topLeftFocus.translateX).toBe(0);
		expect(topLeftFocus.translateY).toBe(0);

		const bottomRightFocus = computeCameraFocusTransform(
			viewport,
			{ x: 1_180, y: 650, width: 80, height: 40 },
			1.5
		);
		expect(bottomRightFocus.translateX).toBe(-640);
		expect(bottomRightFocus.translateY).toBe(-360);

		const centerBox = { x: 540, y: 310, width: 200, height: 100 };
		const centerFocus = computeCameraFocusTransform(viewport, centerBox, 1.5);
		const renderedBox = {
			x: centerBox.x * centerFocus.scale + centerFocus.translateX,
			y: centerBox.y * centerFocus.scale + centerFocus.translateY,
			width: centerBox.width * centerFocus.scale,
			height: centerBox.height * centerFocus.scale
		};
		expect(invertCameraFocusBox(renderedBox, centerFocus)).toEqual(centerBox);
		expect(() => computeCameraFocusTransform(viewport, centerBox, 5)).toThrow('between 1 and 4');
	});

	it('scales demo viewports to even Retina capture sizes capped at 1080p', () => {
		expect(resolveRetinaCaptureSize({ width: 1_280, height: 720 })).toEqual({
			width: 1_920,
			height: 1_080
		});
		expect(resolveRetinaCaptureSize({ width: 1_280, height: 800 })).toEqual({
			width: 1_728,
			height: 1_080
		});
		expect(resolveRetinaCaptureSize({ width: 928, height: 524 })).toEqual({
			width: 1_856,
			height: 1_048
		});
		expect(resolveRetinaCaptureSize({ width: 1_920, height: 1_080 })).toEqual({
			width: 1_920,
			height: 1_080
		});
	});

	it('resolves beat-anchored action schedules and continuous voice-led recording durations', () => {
		const actions: DemoAction[] = [
			{
				kind: 'lower-third',
				atMs: 500,
				beat: 'open-wall',
				offsetMs: -150,
				badge: 'LIVE',
				durationMs: 2_000
			},
			{ kind: 'focus-camera', atMs: 1_000, beat: 'open-wall', selector: '[data-wall]', scale: 1.4 },
			{ kind: 'click', atMs: 2_500, beat: 'open-keep', offsetMs: 100, selector: '[data-keep]' }
		];
		const beats = { 'open-wall': 1_200, 'open-keep': 3_400 };
		const schedule = resolveActionSchedule(actions, beats);
		expect(schedule.map((entry) => entry.resolvedAtMs)).toEqual([1_050, 1_200, 3_500]);

		// Falls back to authored atMs when recording silently without a narration manifest.
		expect(resolveActionSchedule(actions).map((entry) => entry.resolvedAtMs)).toEqual([
			500, 1_000, 2_500
		]);

		expect(() => resolveActionSchedule(actions, { 'open-wall': 1_200 })).toThrow(
			'missing narration beat "open-keep"'
		);
		expect(() =>
			resolveActionSchedule(actions, { 'open-wall': 4_000, 'open-keep': 2_000 })
		).toThrow('occurs before action');

		// Ordered beats spoken faster than a prior action's offsetMs clamp forward cleanly.
		const fastCadenceActions: DemoAction[] = [
			{ kind: 'click', atMs: 1_000, beat: 'open-wall', offsetMs: 850, selector: '[data-wall]' },
			{ kind: 'click', atMs: 2_000, beat: 'open-keep', offsetMs: 0, selector: '[data-keep]' }
		];
		expect(
			resolveActionSchedule(fastCadenceActions, { 'open-wall': 5_990, 'open-keep': 6_710 }).map(
				(entry) => entry.resolvedAtMs
			)
		).toEqual([6_840, 6_840]);

		const demo: DemoMetadata = {
			title: 'Hero',
			purpose: 'Voice-led test',
			durationMs: 10_000,
			viewport: { width: 1_280, height: 720 },
			captions: [{ atMs: 0, text: 'Hello' }],
			actions,
			completionSignal: { selector: 'main', state: 'visible' }
		};
		const manifest: DemoNarrationManifest = {
			schemaVersion: 1,
			mode: 'continuous',
			provider: 'azure-speech',
			region: 'eastus',
			storyId: 'hero',
			scenarioId: 'hero',
			commitSha: 'abc',
			generatedAt: '2026-12-13T00:00:00.000Z',
			deployment: 'azure-speech:eastus',
			voice: 'en-US-Andrew:DragonHDLatestNeural',
			beats,
			audio: {
				fileName: 'narration.wav',
				durationMs: 6_250,
				bytes: 100,
				sha256: 'a'.repeat(64),
				sampleRateHz: 48_000
			},
			cues: [
				{
					index: 0,
					sourceAtMs: 0,
					pauseAfterMs: 0,
					text: 'Hello',
					fileName: 'narration.wav',
					durationMs: 6_250,
					bytes: 100,
					sha256: 'a'.repeat(64)
				}
			]
		};
		expect(resolveVoiceLedDurationMs(demo, manifest)).toBe(6_250);
		expect(resolveVoiceLedDurationMs(demo)).toBe(10_000);
	});
});
