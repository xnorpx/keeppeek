import { createHash } from 'node:crypto';
import { spawn } from 'node:child_process';
import { readFile, writeFile } from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import {
	assertDemoNarrationManifest,
	createNarratedDemoWebVtt,
	createPhraseWrappedWebVtt,
	type DemoNarrationManifest,
	type DemoWordBoundary
} from '../src/lib/server/storybook/demo-narration';
import {
	assertH264AacVideo,
	assertNarrationFreezeBudget,
	computeContinuousFreezeDurationMs,
	createEditedMovieMuxArgs,
	createEditedMoviePlan,
	createFfprobeDurationArgs,
	createFfprobeStreamsArgs,
	createNarratedDemoPlan,
	createPacedDemoVideoMuxArgs,
	createPosterExtractArgs,
	NARRATED_DEMO_FRAME_RATE,
	parseFfprobeDurationMs
} from '../src/lib/server/storybook/demo-video';
import {
	type StoryScenarioMetadata,
	validateStoryScenarioMetadata
} from '../src/lib/storybook/demo';

const [
	metadataArgument,
	videoArgument,
	manifestArgument,
	outputArgument,
	captionsArgument,
	posterArgument
] = process.argv.slice(2);
if (
	metadataArgument === undefined ||
	videoArgument === undefined ||
	manifestArgument === undefined ||
	outputArgument === undefined ||
	captionsArgument === undefined
) {
	throw new Error(
		'Usage: bun run demo:mux -- <scenario.json> <silent.mp4> <narration-manifest.json> <narrated.mp4> <narration.vtt> [poster.jpg]'
	);
}

const metadataPath = resolve(metadataArgument);
const videoPath = resolve(videoArgument);
const manifestPath = resolve(manifestArgument);
const outputPath = resolve(outputArgument);
const captionsPath = resolve(captionsArgument);
const posterPath = resolve(posterArgument ?? outputPath.replace(/\.mp4$/, '.jpg'));

async function probeDurationMs(mediaPath: string): Promise<number> {
	return parseFfprobeDurationMs(
		await runProcess('ffprobe', createFfprobeDurationArgs(mediaPath), true)
	);
}

const metadata = JSON.parse(await readFile(metadataPath, 'utf8')) as StoryScenarioMetadata & {
	recording?: Record<string, unknown>;
};
const issues = validateStoryScenarioMetadata(metadata);
if (issues.length > 0) {
	throw new Error(issues.map((issue) => `${issue.path} ${issue.message}`).join('; '));
}
if (!metadata.demo?.narration) {
	throw new Error(`Scenario ${metadata.storyId} has no narration`);
}

const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as DemoNarrationManifest;
assertDemoNarrationManifest(metadata, manifest);
const audioDirectory = dirname(manifestPath);

const verifiedCues = await Promise.all(
	manifest.cues.map(async (cue) => {
		const audioPath = join(audioDirectory, cue.fileName);
		const contents = await readFile(audioPath);
		if (contents.byteLength !== cue.bytes) throw new Error(`WAV size changed: ${cue.fileName}`);
		if (createHash('sha256').update(contents).digest('hex') !== cue.sha256) {
			throw new Error(`WAV hash changed: ${cue.fileName}`);
		}
		const durationMs = await probeDurationMs(audioPath);
		if (durationMs !== cue.durationMs) throw new Error(`WAV duration changed: ${cue.fileName}`);
		return {
			sourceAtMs: cue.sourceAtMs,
			audioPath,
			audioDurationMs: durationMs,
			pauseAfterMs: cue.pauseAfterMs,
			wordBoundaries: cue.wordBoundaries
		};
	})
);

const sourceDurationMs = await probeDurationMs(videoPath);

if (manifest.mode === 'continuous' && manifest.audio !== undefined) {
	await muxContinuousVoiceLed(metadata, manifest, verifiedCues[0]!.audioPath, sourceDurationMs);
} else {
	await muxPacedCues(metadata, manifest, verifiedCues, sourceDurationMs);
}

async function muxContinuousVoiceLed(
	story: StoryScenarioMetadata & { recording?: Record<string, unknown> },
	narrationManifest: DemoNarrationManifest,
	narrationAudioPath: string,
	recordedDurationMs: number
): Promise<void> {
	const demo = story.demo!;
	const clips =
		demo.cuts !== undefined && demo.cuts.length > 0
			? demo.cuts.map((cut) => ({
					videoPath,
					startMs: cut.startMs,
					endMs: Math.min(cut.endMs, recordedDurationMs),
					transition: cut.transition,
					transitionDurationMs: cut.transitionDurationMs,
					audioLeadInMs: cut.audioLeadInMs
				}))
			: [{ videoPath, startMs: 0, endMs: recordedDurationMs }];

	const editOptions = {
		clips,
		narrationAudioPath,
		outputPath,
		frameRate: NARRATED_DEMO_FRAME_RATE,
		...(demo.introCard === undefined
			? {}
			: { introSlate: { durationMs: demo.introCard.durationMs } }),
		...(demo.outroCard === undefined
			? {}
			: { outroSlate: { durationMs: demo.outroCard.durationMs } })
	};
	const plan = createEditedMoviePlan(editOptions);
	const audioDurationMs = narrationManifest.audio!.durationMs;
	const freezeDurationMs = computeContinuousFreezeDurationMs(plan, audioDurationMs);
	assertNarrationFreezeBudget([{ freezeDurationMs }]);

	const wordBoundaries = narrationManifest.wordBoundaries ?? [];
	const shiftedBoundaries = wordBoundaries.map((boundary) => ({
		...boundary,
		startMs: boundary.startMs + plan.narrationDelayMs
	}));
	const captionsText =
		shiftedBoundaries.length > 0
			? createPhraseWrappedWebVtt(shiftedBoundaries, plan.outputDurationMs)
			: createNarratedDemoWebVtt(demo.narration!, {
					frameRate: NARRATED_DEMO_FRAME_RATE,
					outputDurationMs: plan.outputDurationMs,
					outputFrameCount: plan.outputFrameCount,
					segments: [
						{
							sourceStartMs: 0,
							sourceEndMs: recordedDurationMs,
							outputStartMs: plan.narrationDelayMs,
							outputDurationMs: plan.outputDurationMs,
							audioDurationMs,
							freezeDurationMs,
							sourceStartFrame: 0,
							sourceEndFrame: plan.outputFrameCount,
							freezeFrameCount: 0
						}
					]
				});
	await writeFile(captionsPath, captionsText);
	await runProcess('ffmpeg', createEditedMovieMuxArgs(editOptions));

	const outputDurationMs = await probeDurationMs(outputPath);
	if (Math.abs(outputDurationMs - plan.outputDurationMs) > 120) {
		throw new Error(
			`Edited MP4 duration ${outputDurationMs}ms does not match planned ${plan.outputDurationMs}ms`
		);
	}
	assertH264AacVideo(
		await runProcess('ffprobe', createFfprobeStreamsArgs(outputPath), true),
		plan.outputDurationMs
	);
	await extractPoster(outputPath, outputDurationMs, demo.posterAtMs);
	await writeMetadata(story, narrationManifest, outputDurationMs, [
		{ ...narrationManifest.cues[0]!, outputStartMs: plan.narrationDelayMs, freezeDurationMs }
	]);
	console.log(
		JSON.stringify({
			scenarioId: story.paper.scenarioId,
			mode: 'continuous',
			sourceDurationMs: recordedDurationMs,
			outputDurationMs,
			poster: posterPath,
			freezeDurationMs
		})
	);
}

async function muxPacedCues(
	story: StoryScenarioMetadata & { recording?: Record<string, unknown> },
	narrationManifest: DemoNarrationManifest,
	cues: readonly {
		sourceAtMs: number;
		audioPath: string;
		audioDurationMs: number;
		pauseAfterMs: number;
		wordBoundaries?: DemoWordBoundary[];
	}[],
	recordedDurationMs: number
): Promise<void> {
	const demo = story.demo!;
	if (Math.abs(recordedDurationMs - demo.durationMs) > 120) {
		throw new Error('Silent source duration does not match the authored demo timeline');
	}
	const plan = createNarratedDemoPlan(demo.durationMs, cues);
	const shiftedBoundaries = cues.flatMap((cue, index) => {
		const segment = plan.segments[index]!;
		return (cue.wordBoundaries ?? []).map((word) => ({
			...word,
			startMs: word.startMs + segment.outputStartMs
		}));
	});
	await writeFile(
		captionsPath,
		createNarratedDemoWebVtt(
			demo.narration!,
			plan,
			shiftedBoundaries.length > 0 ? { wordBoundaries: shiftedBoundaries } : undefined
		)
	);

	await runProcess(
		'ffmpeg',
		createPacedDemoVideoMuxArgs({
			videoPath,
			outputPath,
			sourceDurationMs: demo.durationMs,
			cues
		})
	);
	const outputDurationMs = await probeDurationMs(outputPath);
	if (Math.abs(outputDurationMs - plan.outputDurationMs) > 120) {
		throw new Error(
			`Narrated MP4 duration ${outputDurationMs}ms does not match the audio-led timeline ${plan.outputDurationMs}ms`
		);
	}
	assertH264AacVideo(
		await runProcess('ffprobe', createFfprobeStreamsArgs(outputPath), true),
		plan.outputDurationMs
	);
	await extractPoster(outputPath, outputDurationMs, demo.posterAtMs);
	await writeMetadata(
		story,
		narrationManifest,
		outputDurationMs,
		narrationManifest.cues.map((cue, index) => ({
			...cue,
			outputStartMs: plan.segments[index]!.outputStartMs,
			freezeDurationMs: plan.segments[index]!.freezeDurationMs
		}))
	);
	console.log(
		JSON.stringify({
			scenarioId: story.paper.scenarioId,
			mode: 'cues',
			sourceDurationMs: recordedDurationMs,
			outputDurationMs,
			poster: posterPath,
			segments: plan.segments
		})
	);
}

async function extractPoster(
	mediaPath: string,
	outputDurationMs: number,
	authoredPosterAtMs: number | undefined
): Promise<void> {
	const posterAtMs = Math.min(
		Math.max(0, outputDurationMs - 100),
		authoredPosterAtMs ?? Math.round(outputDurationMs * 0.35)
	);
	await runProcess(
		'ffmpeg',
		createPosterExtractArgs({ videoPath: mediaPath, outputPath: posterPath, atMs: posterAtMs })
	);
}

async function writeMetadata(
	story: StoryScenarioMetadata & { recording?: Record<string, unknown> },
	narrationManifest: DemoNarrationManifest,
	outputDurationMs: number,
	cues: Array<Record<string, unknown>>
): Promise<void> {
	await writeFile(
		metadataPath,
		`${JSON.stringify(
			{
				...story,
				recording: {
					...story.recording,
					durationMs: outputDurationMs,
					frameRate: NARRATED_DEMO_FRAME_RATE,
					streamCount: 2,
					audioCodec: 'aac',
					posterFileName: basename(posterPath),
					narration: {
						schemaVersion: 1,
						mode: narrationManifest.mode ?? 'cues',
						provider: narrationManifest.provider ?? 'azure-speech',
						...(narrationManifest.region === undefined ? {} : { region: narrationManifest.region }),
						commitSha: narrationManifest.commitSha,
						generatedAt: narrationManifest.generatedAt,
						deployment: narrationManifest.deployment,
						voice: narrationManifest.voice,
						...(narrationManifest.instructions === undefined
							? {}
							: { instructions: narrationManifest.instructions }),
						...(narrationManifest.speed === undefined ? {} : { speed: narrationManifest.speed }),
						...(narrationManifest.beats === undefined ? {} : { beats: narrationManifest.beats }),
						cues
					}
				}
			},
			null,
			2
		)}\n`
	);
}

async function runProcess(command: string, args: string[], captureStdout = false): Promise<string> {
	return new Promise((resolveProcess, rejectProcess) => {
		const processHandle = spawn(command, args, {
			stdio: captureStdout ? ['ignore', 'pipe', 'pipe'] : 'inherit'
		});
		let stdout = '';
		let stderr = '';
		if (captureStdout) {
			processHandle.stdout?.setEncoding('utf8');
			processHandle.stderr?.setEncoding('utf8');
			processHandle.stdout?.on('data', (chunk: string) => (stdout += chunk));
			processHandle.stderr?.on('data', (chunk: string) => (stderr += chunk));
		}
		processHandle.on('error', rejectProcess);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProcess(new Error(`${command} failed: ${stderr.trim()}`));
				return;
			}
			resolveProcess(stdout);
		});
	});
}
