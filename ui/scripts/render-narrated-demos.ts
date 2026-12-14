import { spawn } from 'node:child_process';
import {
	access,
	copyFile,
	mkdir,
	readFile,
	readdir,
	rename,
	rm,
	writeFile
} from 'node:fs/promises';
import { basename, dirname, join, resolve } from 'node:path';
import { overviewKeepPeekTourMovie } from '../demo/movies/overview-keeppeek-tour.movie';
import { publicDemoWizardStory } from '../demo/public-demo-wizard.story';
import { pythonAiDetectionStory } from '../demo/python-ai-detection.story';
import { publicDemoWizardMovie, pythonAiDetectionMovie } from './render-flagship-movies';
import type { DemoNarrationManifest } from '../src/lib/server/storybook/demo-narration';
import { demoAssetId, type StoryScenarioMetadata } from '../src/lib/storybook/demo';
import { demoScenarios } from '../visual-harness/demo-scenarios';

const rawArgs = process.argv.slice(2);
const voiceLedOnly = rawArgs.includes('--voice-led');
const seedContinuous = rawArgs.includes('--seed-continuous');
const positionalArgs = rawArgs.filter((argument) => !argument.startsWith('--'));
const assetsDirectory = resolve(positionalArgs[0] ?? 'test-results/demo-videos/assets');
const rootDirectory = dirname(assetsDirectory);
const narrationDirectory = join(rootDirectory, 'narration');
const silentDirectory = join(rootDirectory, 'silent');
const renderedDirectory = join(rootDirectory, 'narrated');

await mkdir(assetsDirectory, { recursive: true });
await Promise.all(
	[narrationDirectory, silentDirectory, renderedDirectory].map(async (directory) => {
		await rm(directory, { recursive: true, force: true });
		await mkdir(directory, { recursive: true });
	})
);

const storybookAssets = new Set(demoScenarios.map((scenario) => demoAssetId(scenario.metadata)));
const realServerFlagshipConfigs = new Map<string, string>([
	[publicDemoWizardMovie.assetId, 'playwright.public-demo-wizard.config.ts'],
	[pythonAiDetectionMovie.assetId, 'playwright.python-ai-detection.config.ts']
]);

if (voiceLedOnly) {
	await runAudioFirstStorybookPipeline();
} else {
	await runDirectoryNarrationPipeline();
}

async function runAudioFirstStorybookPipeline(): Promise<void> {
	const seedDirectory = join(rootDirectory, 'seed-metadata');
	await rm(seedDirectory, { recursive: true, force: true });
	await mkdir(seedDirectory, { recursive: true });

	for (const scenario of demoScenarios) {
		if (!scenario.metadata.demo?.narration) continue;
		const assetId = demoAssetId(scenario.metadata);
		const seedMetadataPath = join(seedDirectory, `${assetId}.json`);
		await writeFile(seedMetadataPath, `${JSON.stringify(scenario.metadata, null, 2)}\n`);
		const scenarioNarrationDirectory = join(narrationDirectory, assetId);
		await runBunScript('scripts/synthesize-demo-narration.ts', [
			seedMetadataPath,
			scenarioNarrationDirectory
		]);
		const manifestPath = join(scenarioNarrationDirectory, 'manifest.json');
		await runBunScript(
			'scripts/render-story-demos.ts',
			['--narration-manifest', manifestPath, assetId],
			{ ...process.env, DEMO_OUTPUT_DIR: assetsDirectory }
		);
		await muxScenarioFromAssets(assetId, manifestPath);
	}
	await rm(seedDirectory, { recursive: true, force: true });
	console.log(`Rendered ${demoScenarios.length} voice-led Storybook demo(s)`);
}

async function seedMissingContinuousMetadata(): Promise<void> {
	const continuousStories: readonly StoryScenarioMetadata[] = [
		...demoScenarios.map((scenario) => scenario.metadata),
		publicDemoWizardStory,
		pythonAiDetectionStory
	];
	for (const story of continuousStories) {
		if (!story.demo?.narration?.script) {
			throw new Error(`Continuous story ${story.storyId} is missing a narration script`);
		}
		const metadataPath = join(assetsDirectory, `${demoAssetId(story)}.json`);
		try {
			await access(metadataPath);
		} catch {
			await writeFile(metadataPath, `${JSON.stringify(story, null, 2)}\n`);
		}
	}
}

async function runDirectoryNarrationPipeline(): Promise<void> {
	if (seedContinuous) {
		await seedMissingContinuousMetadata();
	}
	const metadataFiles = (await readdir(assetsDirectory))
		.filter((fileName) => fileName.endsWith('.json'))
		.toSorted();
	if (metadataFiles.length === 0) throw new Error('No demo metadata found for narration');

	for (const metadataFile of metadataFiles) {
		const assetId = basename(metadataFile, '.json');
		const metadataPath = join(assetsDirectory, metadataFile);
		const metadata = JSON.parse(await readFile(metadataPath, 'utf8')) as StoryScenarioMetadata;
		if (!metadata.demo?.narration) throw new Error(`Scenario ${assetId} has no narration`);
		const scenarioNarrationDirectory = join(narrationDirectory, assetId);
		const manifestPath = join(scenarioNarrationDirectory, 'manifest.json');

		await runBunScript('scripts/synthesize-demo-narration.ts', [
			metadataPath,
			scenarioNarrationDirectory
		]);
		const manifest = JSON.parse(await readFile(manifestPath, 'utf8')) as DemoNarrationManifest;

		// Re-record continuous Storybook and real-server flagship scenarios against spoken beat timestamps.
		const flagshipPlaywrightConfig = realServerFlagshipConfigs.get(assetId);
		if (manifest.mode === 'continuous' && storybookAssets.has(assetId)) {
			await runBunScript(
				'scripts/render-story-demos.ts',
				['--narration-manifest', manifestPath, assetId],
				{ ...process.env, DEMO_OUTPUT_DIR: assetsDirectory }
			);
		} else if (manifest.mode === 'continuous' && flagshipPlaywrightConfig !== undefined) {
			await runPlaywrightConfig(flagshipPlaywrightConfig, {
				...process.env,
				DEMO_OUTPUT_DIR: assetsDirectory,
				DEMO_NARRATION_MANIFEST: manifestPath
			});
		}
		if (flagshipPlaywrightConfig !== undefined) {
			await runBunScript('scripts/render-flagship-movies.ts', [
				'--assets-dir',
				assetsDirectory,
				'--silent-dir',
				silentDirectory,
				'--narration-manifest',
				manifestPath,
				assetId
			]);
		} else {
			await muxScenarioFromAssets(assetId, manifestPath);
		}
	}

	let renderedCount = metadataFiles.length;
	if (!metadataFiles.includes(`${overviewKeepPeekTourMovie.assetId}.json`)) {
		const assembled = await assembleOverviewMovieIfSourcesPresent();
		if (assembled) renderedCount += 1;
	}

	console.log(`Rendered ${renderedCount} narrated demo(s)`);
}

async function assembleOverviewMovieIfSourcesPresent(): Promise<boolean> {
	const requiredSources = [
		...new Set(overviewKeepPeekTourMovie.scenes.map((scene) => scene.sourceAssetId))
	];
	for (const sourceAssetId of requiredSources) {
		try {
			await access(join(assetsDirectory, `${sourceAssetId}.mp4`));
		} catch {
			return false;
		}
	}

	const seedDirectory = join(rootDirectory, 'seed-metadata');
	await mkdir(seedDirectory, { recursive: true });
	const seedMetadataPath = join(seedDirectory, `${overviewKeepPeekTourMovie.assetId}.json`);
	const movieNarrationDirectory = join(narrationDirectory, overviewKeepPeekTourMovie.assetId);
	const manifestPath = join(movieNarrationDirectory, 'manifest.json');
	try {
		await writeFile(
			seedMetadataPath,
			`${JSON.stringify(overviewKeepPeekTourMovie.metadata, null, 2)}\n`
		);
		await runBunScript('scripts/synthesize-demo-narration.ts', [
			seedMetadataPath,
			movieNarrationDirectory
		]);
		await runBunScript('scripts/render-flagship-movies.ts', [
			'--assets-dir',
			assetsDirectory,
			'--silent-dir',
			silentDirectory,
			'--narration-manifest',
			manifestPath,
			overviewKeepPeekTourMovie.assetId
		]);
		return true;
	} finally {
		await rm(seedDirectory, { recursive: true, force: true });
	}
}

async function muxScenarioFromAssets(assetId: string, manifestPath: string): Promise<void> {
	const metadataFile = `${assetId}.json`;
	const metadataPath = join(assetsDirectory, metadataFile);
	const sourceVideoPath = join(assetsDirectory, `${assetId}.mp4`);
	const sourceCaptionsPath = join(assetsDirectory, `${assetId}.vtt`);
	const sourcePosterPath = join(assetsDirectory, `${assetId}.jpg`);
	const silentVideoPath = join(silentDirectory, `${assetId}.mp4`);
	const silentCaptionsPath = join(silentDirectory, `${assetId}.vtt`);
	const silentMetadataPath = join(silentDirectory, metadataFile);
	const narratedVideoPath = join(renderedDirectory, `${assetId}.mp4`);
	const narratedCaptionsPath = join(renderedDirectory, `${assetId}.vtt`);
	const narratedPosterPath = join(renderedDirectory, `${assetId}.jpg`);

	await Promise.all([
		copyFile(sourceVideoPath, silentVideoPath),
		copyFile(sourceCaptionsPath, silentCaptionsPath),
		copyFile(metadataPath, silentMetadataPath)
	]);
	await runBunScript('scripts/mux-demo-video.ts', [
		metadataPath,
		silentVideoPath,
		manifestPath,
		narratedVideoPath,
		narratedCaptionsPath,
		narratedPosterPath
	]);
	await Promise.all([
		rename(narratedVideoPath, sourceVideoPath),
		rename(narratedCaptionsPath, sourceCaptionsPath),
		rename(narratedPosterPath, sourcePosterPath)
	]);
}

async function runPlaywrightConfig(
	configPath: string,
	environment: NodeJS.ProcessEnv = process.env
): Promise<void> {
	await new Promise<void>((resolveProcess, rejectProcess) => {
		const processHandle = spawn(
			process.execPath,
			['x', 'playwright', 'test', '--config', resolve(configPath)],
			{
				stdio: 'inherit',
				env: environment
			}
		);
		processHandle.on('error', rejectProcess);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProcess(new Error(`playwright (${configPath}) exited with code ${exitCode}`));
				return;
			}
			resolveProcess();
		});
	});
}

async function runBunScript(
	scriptPath: string,
	args: string[],
	environment: NodeJS.ProcessEnv = process.env
): Promise<void> {
	await new Promise<void>((resolveProcess, rejectProcess) => {
		const processHandle = spawn(process.execPath, [resolve(scriptPath), ...args], {
			stdio: 'inherit',
			env: environment
		});
		processHandle.on('error', rejectProcess);
		processHandle.on('close', (exitCode) => {
			if (exitCode !== 0) {
				rejectProcess(new Error(`${scriptPath} exited with code ${exitCode}`));
				return;
			}
			resolveProcess();
		});
	});
}
