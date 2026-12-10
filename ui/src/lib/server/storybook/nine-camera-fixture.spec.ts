import path from 'node:path';
import { describe, expect, it } from 'vitest';
import {
	nineCameraCircularStartSeparationSeconds,
	nineCameraDemoRoot,
	nineCameraKeyframeIntervalsSeconds,
	nineCameraKeyframeIntervalSeconds,
	nineCameraMinimumStartSeparationSeconds,
	nineCameraProfileGopFrames,
	nineCameraProfiles,
	nineCameraProfileVariants,
	withinRelativeTolerance
} from './nine-camera-fixture';

describe('nine-camera fixture', () => {
	it('alternates one- and two-second keyframe intervals', () => {
		expect(nineCameraKeyframeIntervalsSeconds).toEqual([1, 2]);
		expect(
			Array.from({ length: 9 }, (_, index) => nineCameraKeyframeIntervalSeconds(index))
		).toEqual([1, 2, 1, 2, 1, 2, 1, 2, 1]);
		expect(nineCameraProfileVariants).toEqual([
			{
				stream: 'main',
				codec: 'h264',
				width: 3840,
				height: 2160,
				framesPerSecond: 25,
				bitrateKbps: 8192
			},
			{
				stream: 'main',
				codec: 'h265',
				width: 3840,
				height: 2160,
				framesPerSecond: 25,
				bitrateKbps: 8192
			},
			{
				stream: 'sub',
				codec: 'h264',
				width: 640,
				height: 360,
				framesPerSecond: 15,
				bitrateKbps: 512
			},
			{
				stream: 'sub',
				codec: 'h265',
				width: 640,
				height: 360,
				framesPerSecond: 15,
				bitrateKbps: 256
			}
		]);
		expect(
			nineCameraProfileVariants.map((profile) =>
				nineCameraKeyframeIntervalsSeconds.map((interval) =>
					nineCameraProfileGopFrames(profile, interval)
				)
			)
		).toEqual([
			[25, 50],
			[25, 50],
			[15, 30],
			[15, 30]
		]);
		expect(Array.from({ length: 6 }, (_, index) => nineCameraProfiles(index))).toEqual([
			[nineCameraProfileVariants[0], nineCameraProfileVariants[2]],
			[nineCameraProfileVariants[1], nineCameraProfileVariants[2]],
			[nineCameraProfileVariants[0], nineCameraProfileVariants[3]],
			[nineCameraProfileVariants[0], nineCameraProfileVariants[2]],
			[nineCameraProfileVariants[1], nineCameraProfileVariants[2]],
			[nineCameraProfileVariants[0], nineCameraProfileVariants[3]]
		]);
		const coverage = new Set(
			Array.from({ length: 9 }, (_, index) =>
				nineCameraProfiles(index).map(
					(profile) =>
						`${profile.stream}:${profile.codec}:${nineCameraKeyframeIntervalSeconds(index)}s`
				)
			).flat()
		);
		expect([...coverage].toSorted()).toEqual([
			'main:h264:1s',
			'main:h264:2s',
			'main:h265:1s',
			'main:h265:2s',
			'sub:h264:1s',
			'sub:h264:2s',
			'sub:h265:1s',
			'sub:h265:2s'
		]);
	});

	it('measures minimum start separation across the source loop boundary', () => {
		expect(nineCameraMinimumStartSeparationSeconds).toBe(1);
		expect(nineCameraCircularStartSeparationSeconds([0.6, 3.4, 47.5], 48)).toBeCloseTo(1.1);
		expect(nineCameraCircularStartSeparationSeconds([1, 1, 30], 48)).toBe(0);
	});

	it('accepts normal measured stream variation within an explicit relative tolerance', () => {
		expect(withinRelativeTolerance(24.9, 25, 0.1)).toBe(true);
		expect(withinRelativeTolerance(25.1, 25, 0.1)).toBe(true);
		expect(withinRelativeTolerance(22.5, 25, 0.1)).toBe(true);
		expect(withinRelativeTolerance(27.5, 25, 0.1)).toBe(true);
		expect(withinRelativeTolerance(22.4, 25, 0.1)).toBe(false);
		expect(withinRelativeTolerance(27.6, 25, 0.1)).toBe(false);
		expect(withinRelativeTolerance(null, 25, 0.1)).toBe(false);
	});

	it('resolves the platform-specific nine-camera runtime root', () => {
		const repoRoot = path.join('e:', 'src', 'keeppeek');
		expect(nineCameraDemoRoot(repoRoot, 'linux', path.join('tmp'))).toBe(
			path.join(repoRoot, 'target', 'nine-camera-demo')
		);
		expect(nineCameraDemoRoot(repoRoot, 'win32', path.join('C:', 'Temp'))).toMatch(
			/^C:[\\/]Temp[\\/]keeppeek-nine-camera-[0-9a-f]{12}$/
		);
		expect(nineCameraDemoRoot()).toContain('nine-camera');
	});
});
