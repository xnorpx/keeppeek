import { execFileSync } from 'node:child_process';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import {
	assertH264AacVideo,
	createEditedMovieMuxArgs,
	createEditedMoviePlan,
	createFfprobeDurationArgs,
	createFfprobeStreamsArgs,
	createNarratedDemoPlan,
	createPacedDemoVideoMuxArgs,
	createPosterExtractArgs,
	parseFfprobeDurationMs
} from '../src/lib/server/storybook/demo-video';

describe('demo video ffmpeg muxing', () => {
	it.each([25, 30])(
		'keeps %i fps source narration on the planned timeline across fractional-frame cues',
		async (frameRate) => {
			const root = await mkdtemp(join(tmpdir(), 'keeppeek-demo-timing-'));
			const run = (command: string, args: string[]) =>
				execFileSync(command, args, {
					encoding: 'utf8',
					timeout: 30_000,
					stdio: ['ignore', 'pipe', 'pipe']
				});
			try {
				const videoPath = join(root, 'source.mp4');
				const outputPath = join(root, 'narrated.mp4');
				run('ffmpeg', [
					'-y',
					'-f',
					'lavfi',
					'-i',
					`color=size=64x64:rate=${frameRate}:duration=21`,
					'-c:v',
					'libx264',
					videoPath
				]);
				const cues = [
					[0, 4_850, 250],
					[1_800, 7_000, 250],
					[4_500, 7_650, 250],
					[6_500, 5_550, 250],
					[12_000, 9_600, 300],
					[16_000, 6_400, 300]
				].map(([sourceAtMs, audioDurationMs, pauseAfterMs], index) => {
					const audioPath = join(root, `cue-${index}.wav`);
					run('ffmpeg', [
						'-y',
						'-f',
						'lavfi',
						'-i',
						`sine=sample_rate=24000:duration=${audioDurationMs / 1_000}`,
						audioPath
					]);
					return { sourceAtMs, audioDurationMs, pauseAfterMs, audioPath };
				});
				const plan = createNarratedDemoPlan(21_000, cues);
				run(
					'ffmpeg',
					createPacedDemoVideoMuxArgs({ videoPath, outputPath, sourceDurationMs: 21_000, cues })
				);
				const durationMs = parseFfprobeDurationMs(
					run('ffprobe', createFfprobeDurationArgs(outputPath))
				);
				expect(Math.abs(durationMs - plan.outputDurationMs)).toBeLessThanOrEqual(40);
				assertH264AacVideo(
					run('ffprobe', createFfprobeStreamsArgs(outputPath)),
					plan.outputDurationMs
				);
			} finally {
				await rm(root, { recursive: true, force: true });
			}
		},
		60_000
	);

	it('assembles multi-scene editorial movies with xfade, J-cut lead-in, ducked bed, and poster export', async () => {
		const root = await mkdtemp(join(tmpdir(), 'keeppeek-demo-editorial-'));
		const run = (command: string, args: string[]) =>
			execFileSync(command, args, {
				encoding: 'utf8',
				timeout: 30_000,
				stdio: ['ignore', 'pipe', 'pipe']
			});
		try {
			const clipAPath = join(root, 'clip-a.mp4');
			const clipBPath = join(root, 'clip-b.mp4');
			const voicePath = join(root, 'voice.wav');
			const bedPath = join(root, 'bed.wav');
			const outputPath = join(root, 'hero.mp4');
			const posterPath = join(root, 'hero.jpg');

			run('ffmpeg', [
				'-y',
				'-f',
				'lavfi',
				'-i',
				'color=c=#1e293b:size=160x90:rate=30:duration=3',
				'-c:v',
				'libx264',
				'-pix_fmt',
				'yuv420p',
				clipAPath
			]);
			run('ffmpeg', [
				'-y',
				'-f',
				'lavfi',
				'-i',
				'color=c=#0f766e:size=160x90:rate=30:duration=3',
				'-c:v',
				'libx264',
				'-pix_fmt',
				'yuv420p',
				clipBPath
			]);
			run('ffmpeg', [
				'-y',
				'-f',
				'lavfi',
				'-i',
				'sine=frequency=440:sample_rate=48000:duration=5',
				'-c:a',
				'pcm_s16le',
				voicePath
			]);
			run('ffmpeg', [
				'-y',
				'-f',
				'lavfi',
				'-i',
				'sine=frequency=110:sample_rate=48000:duration=2',
				'-c:a',
				'pcm_s16le',
				bedPath
			]);

			const editOptions = {
				width: 160,
				height: 90,
				introSlate: { durationMs: 600 },
				outroSlate: { durationMs: 600, transition: 'xfade' as const, transitionDurationMs: 200 },
				clips: [
					{ videoPath: clipAPath, startMs: 0, endMs: 2_000, audioLeadInMs: 200 },
					{
						videoPath: clipBPath,
						startMs: 500,
						endMs: 2_500,
						transition: 'xfade' as const,
						transitionDurationMs: 200
					}
				],
				narrationAudioPath: voicePath,
				backgroundBed: { audioPath: bedPath },
				outputPath
			};
			const plan = createEditedMoviePlan(editOptions);
			expect(plan.narrationDelayMs).toBe(400);
			expect(plan.outputDurationMs).toBe(4_800);

			run('ffmpeg', createEditedMovieMuxArgs(editOptions));
			assertH264AacVideo(
				run('ffprobe', createFfprobeStreamsArgs(outputPath)),
				plan.outputDurationMs
			);

			run(
				'ffmpeg',
				createPosterExtractArgs({ videoPath: outputPath, outputPath: posterPath, atMs: 1_200 })
			);
			const posterBytes = await readFile(posterPath);
			expect(posterBytes[0]).toBe(0xff);
			expect(posterBytes[1]).toBe(0xd8);
		} finally {
			await rm(root, { recursive: true, force: true });
		}
	}, 60_000);
});
