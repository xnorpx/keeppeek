import { createHash } from 'node:crypto';
import { execFileSync, spawn } from 'node:child_process';
import { mkdir, readFile, readdir, rm, writeFile } from 'node:fs/promises';
import { join, resolve } from 'node:path';
import {
	loadAzureOpenAiTtsConfig,
	synthesizeAzureOpenAiNarration
} from '../src/lib/server/storybook/azure-openai-tts';
import {
	AZURE_SPEECH_SAMPLE_RATE_HZ,
	loadAzureSpeechTtsConfig,
	synthesizeAzureSpeechNarration
} from '../src/lib/server/storybook/azure-speech-tts';
import {
	resolveEffectiveNarrationVoice,
	type DemoNarrationManifest,
	type DemoNarrationManifestCue
} from '../src/lib/server/storybook/demo-narration';
import {
	createFfprobeDurationArgs,
	parseFfprobeDurationMs
} from '../src/lib/server/storybook/demo-video';
import {
	type DemoNarration,
	type DemoNarrationProvider,
	type StoryScenarioMetadata,
	validateStoryScenarioMetadata
} from '../src/lib/storybook/demo';

const [metadataArgument, outputArgument] = process.argv.slice(2);
if (metadataArgument === undefined || outputArgument === undefined) {
	throw new Error('Usage: bun run demo:narrate -- <scenario.json> <output-directory>');
}

const metadataPath = resolve(metadataArgument);
const outputDirectory = resolve(outputArgument);

const metadata = JSON.parse(await readFile(metadataPath, 'utf8')) as StoryScenarioMetadata;
const issues = validateStoryScenarioMetadata(metadata);
if (issues.length > 0) {
	throw new Error(issues.map((issue) => `${issue.path} ${issue.message}`).join('; '));
}
if (metadata.demo?.narration === undefined) {
	throw new Error(`Scenario ${metadata.storyId} has no narration`);
}

const narration = metadata.demo.narration;
const provider = resolveProvider(narration, process.env);

await mkdir(outputDirectory, { recursive: true });
for (const fileName of await readdir(outputDirectory)) {
	if (fileName.endsWith('.wav') || fileName.endsWith('.stream') || fileName === 'manifest.json') {
		await rm(join(outputDirectory, fileName), { force: true });
	}
}

const manifest =
	provider === 'azure-speech'
		? await synthesizeWithAzureSpeech(metadata, narration, outputDirectory)
		: await synthesizeWithAzureOpenAi(metadata, narration, outputDirectory);

await writeFile(join(outputDirectory, 'manifest.json'), `${JSON.stringify(manifest, null, 2)}\n`);
console.log(
	`Wrote ${manifest.cues.length} ${provider} WAV file(s) (${manifest.mode ?? 'cues'}, ${manifest.voice}) for ${metadata.storyId}`
);

function resolveProvider(
	narrationConfig: DemoNarration,
	environment: Readonly<Record<string, string | undefined>>
): DemoNarrationProvider {
	if (narrationConfig.provider !== undefined) return narrationConfig.provider;
	if (environment.AZURE_SPEECH_REGION?.trim()) return 'azure-speech';
	if (environment.AZURE_OPENAI_ENDPOINT?.trim() && narrationConfig.script === undefined) {
		return 'azure-openai';
	}
	return 'azure-speech';
}

async function synthesizeWithAzureSpeech(
	story: StoryScenarioMetadata,
	narrationConfig: DemoNarration,
	targetDir: string
): Promise<DemoNarrationManifest> {
	const config = loadAzureSpeechTtsConfig(process.env);
	const voice = resolveEffectiveNarrationVoice(narrationConfig, 'azure-speech');
	const cacheDir = resolve(config.cacheDir ?? '.cache/narration');

	if (narrationConfig.script !== undefined) {
		const result = await synthesizeAzureSpeechNarration({
			script: narrationConfig.script,
			voice,
			speed: narrationConfig.speed,
			config,
			cacheDir
		});
		const fileName = 'narration.wav';
		const normalized = await writeNormalizedWav(targetDir, fileName, result.audio);
		const summaryCue: DemoNarrationManifestCue = {
			index: 0,
			sourceAtMs: 0,
			pauseAfterMs: 0,
			text: result.compiled.plainText,
			fileName,
			durationMs: normalized.durationMs,
			bytes: normalized.bytes,
			sha256: normalized.sha256,
			wordBoundaries: result.wordBoundaries
		};
		return {
			schemaVersion: 1,
			mode: 'continuous',
			provider: 'azure-speech',
			region: config.region,
			storyId: story.storyId,
			scenarioId: story.paper.scenarioId,
			commitSha: commitSha(),
			generatedAt: new Date().toISOString(),
			deployment: `azure-speech:${config.region}`,
			voice,
			...(narrationConfig.speed === undefined ? {} : { speed: narrationConfig.speed }),
			scriptSha256: createHash('sha256').update(narrationConfig.script).digest('hex'),
			plainText: result.compiled.plainText,
			audio: {
				fileName,
				durationMs: normalized.durationMs,
				bytes: normalized.bytes,
				sha256: normalized.sha256,
				sampleRateHz: AZURE_SPEECH_SAMPLE_RATE_HZ
			},
			beats: result.beats,
			wordBoundaries: result.wordBoundaries,
			cues: [summaryCue]
		};
	}

	const sourceCues = narrationConfig.cues ?? [];
	const cues: DemoNarrationManifestCue[] = [];
	for (const [index, cue] of sourceCues.entries()) {
		const result = await synthesizeAzureSpeechNarration({
			script: cue.text,
			voice,
			speed: narrationConfig.speed,
			config,
			cacheDir
		});
		const fileName = `${(index + 1).toString().padStart(3, '0')}.wav`;
		const normalized = await writeNormalizedWav(targetDir, fileName, result.audio);
		cues.push({
			index,
			sourceAtMs: cue.atMs,
			pauseAfterMs: cue.pauseAfterMs ?? 0,
			text: cue.text,
			fileName,
			durationMs: normalized.durationMs,
			bytes: normalized.bytes,
			sha256: normalized.sha256,
			wordBoundaries: result.wordBoundaries
		});
	}

	return {
		schemaVersion: 1,
		mode: 'cues',
		provider: 'azure-speech',
		region: config.region,
		storyId: story.storyId,
		scenarioId: story.paper.scenarioId,
		commitSha: commitSha(),
		generatedAt: new Date().toISOString(),
		deployment: `azure-speech:${config.region}`,
		voice,
		...(narrationConfig.speed === undefined ? {} : { speed: narrationConfig.speed }),
		cues
	};
}

async function synthesizeWithAzureOpenAi(
	story: StoryScenarioMetadata,
	narrationConfig: DemoNarration,
	targetDir: string
): Promise<DemoNarrationManifest> {
	const config = loadAzureOpenAiTtsConfig(process.env);
	const sourceCues = narrationConfig.cues ?? [];
	if (sourceCues.length === 0) {
		throw new Error('Azure OpenAI narration requires cue-based narration.cues');
	}
	const cues: DemoNarrationManifestCue[] = [];
	for (const [index, cue] of sourceCues.entries()) {
		const audio = new Uint8Array(
			await synthesizeAzureOpenAiNarration(
				{
					text: cue.text,
					voice: narrationConfig.voice,
					...(narrationConfig.instructions === undefined
						? {}
						: { instructions: narrationConfig.instructions }),
					...(narrationConfig.speed === undefined ? {} : { speed: narrationConfig.speed })
				},
				config
			)
		);
		const fileName = `${(index + 1).toString().padStart(3, '0')}.wav`;
		const normalized = await writeNormalizedWav(targetDir, fileName, audio);
		cues.push({
			index,
			sourceAtMs: cue.atMs,
			pauseAfterMs: cue.pauseAfterMs ?? 0,
			text: cue.text,
			fileName,
			durationMs: normalized.durationMs,
			bytes: normalized.bytes,
			sha256: normalized.sha256
		});
	}

	return {
		schemaVersion: 1,
		mode: 'cues',
		provider: 'azure-openai',
		storyId: story.storyId,
		scenarioId: story.paper.scenarioId,
		commitSha: commitSha(),
		generatedAt: new Date().toISOString(),
		deployment: config.deployment,
		voice: narrationConfig.voice,
		...(narrationConfig.instructions === undefined
			? {}
			: { instructions: narrationConfig.instructions }),
		...(narrationConfig.speed === undefined ? {} : { speed: narrationConfig.speed }),
		cues
	};
}

async function writeNormalizedWav(
	targetDir: string,
	fileName: string,
	rawAudio: Uint8Array
): Promise<{ durationMs: number; bytes: number; sha256: string }> {
	const audioPath = join(targetDir, fileName);
	const streamedAudioPath = join(targetDir, `${fileName}.stream`);
	await writeFile(streamedAudioPath, rawAudio);
	try {
		await normalizeWav(streamedAudioPath, audioPath);
	} finally {
		await rm(streamedAudioPath, { force: true });
	}
	const normalizedAudio = await readFile(audioPath);
	return {
		durationMs: await probeDurationMs(audioPath),
		bytes: normalizedAudio.byteLength,
		sha256: createHash('sha256').update(normalizedAudio).digest('hex')
	};
}

async function probeDurationMs(mediaPath: string): Promise<number> {
	return new Promise((resolveProbe, rejectProbe) => {
		const processHandle = spawn('ffprobe', createFfprobeDurationArgs(mediaPath), {
			stdio: ['ignore', 'pipe', 'pipe']
		});
		let stdout = '';
		let stderr = '';
		processHandle.stdout.setEncoding('utf8');
		processHandle.stderr.setEncoding('utf8');
		processHandle.stdout.on('data', (chunk: string) => (stdout += chunk));
		processHandle.stderr.on('data', (chunk: string) => (stderr += chunk));
		processHandle.on('error', rejectProbe);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProbe(new Error(`ffprobe failed: ${stderr.trim()}`));
				return;
			}
			resolveProbe(parseFfprobeDurationMs(stdout));
		});
	});
}

async function normalizeWav(inputPath: string, outputPath: string): Promise<void> {
	await new Promise<void>((resolveProcess, rejectProcess) => {
		const processHandle = spawn(
			'ffmpeg',
			[
				'-v',
				'error',
				'-y',
				'-i',
				inputPath,
				'-ar',
				`${AZURE_SPEECH_SAMPLE_RATE_HZ}`,
				'-ac',
				'1',
				'-c:a',
				'pcm_s16le',
				outputPath
			],
			{ stdio: ['ignore', 'ignore', 'pipe'] }
		);
		let stderr = '';
		processHandle.stderr.setEncoding('utf8');
		processHandle.stderr.on('data', (chunk: string) => (stderr += chunk));
		processHandle.on('error', rejectProcess);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProcess(new Error(`ffmpeg WAV normalization failed: ${stderr.trim()}`));
				return;
			}
			resolveProcess();
		});
	});
}

function commitSha(): string {
	if (process.env.GITHUB_SHA?.trim()) return process.env.GITHUB_SHA.trim();
	try {
		return execFileSync('git', ['rev-parse', 'HEAD'], { encoding: 'utf8' }).trim();
	} catch {
		return 'local';
	}
}
