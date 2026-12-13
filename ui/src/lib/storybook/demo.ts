export const DEFAULT_AZURE_SPEECH_VOICE = 'en-US-Andrew:DragonHDLatestNeural';

export type PaperStoryMetadata = {
	fileId: string;
	tokenHash: string;
	boardId: string;
	frameId: string;
	scenarioId: string;
};

export type DemoViewport = {
	width: number;
	height: number;
};

export type DemoCaption = {
	atMs: number;
	endMs?: number;
	text: string;
};

export type DemoNarrationCue = {
	atMs: number;
	text: string;
	pauseAfterMs?: number;
};

export type DemoNarrationProvider = 'azure-speech' | 'azure-openai';

export type DemoNarration = {
	provider?: DemoNarrationProvider;
	voice: string;
	instructions?: string;
	speed?: number;
	script?: string;
	cues?: readonly DemoNarrationCue[];
};

export type DemoNarrationSpeech = Omit<DemoNarration, 'cues' | 'script'> & { text: string };

export type DemoActionTiming = {
	atMs: number;
	beat?: string;
	offsetMs?: number;
};

export type DemoAction =
	| (DemoActionTiming & {
			kind: 'click';
			selector: string;
	  })
	| (DemoActionTiming & {
			kind: 'fill';
			selector: string;
			value: string;
	  })
	| (DemoActionTiming & {
			kind: 'select';
			selector: string;
			value: string;
	  })
	| (DemoActionTiming & {
			kind: 'press';
			key: string;
			selector?: string;
	  })
	| (DemoActionTiming & {
			kind: 'pointer-drag';
			selector: string;
			deltaX: number;
			deltaY: number;
			durationMs: number;
			holdAfterMs?: number;
			steps?: number;
	  })
	| (DemoActionTiming & {
			kind: 'type';
			selector: string;
			value: string;
			charDelayMs?: number;
	  })
	| (DemoActionTiming & {
			kind: 'focus-camera';
			selector?: string;
			scale: number;
			durationMs?: number;
	  })
	| (DemoActionTiming & {
			kind: 'lower-third';
			badge: string;
			headline?: string;
			durationMs: number;
	  })
	| (DemoActionTiming & {
			kind: 'scroll';
			selector: string;
			behavior?: 'smooth' | 'instant';
	  })
	| (DemoActionTiming & {
			kind: 'wait-beat';
			beat: string;
	  });

export type DemoEditorialCut = {
	startMs: number;
	endMs: number;
	transition?: 'cut' | 'xfade';
	transitionDurationMs?: number;
	audioLeadInMs?: number;
};

export type DemoTitleCard = {
	title: string;
	subtitle?: string;
	durationMs: number;
};

export type DemoCompletionSignal = {
	selector: string;
	state: 'attached' | 'detached' | 'hidden' | 'visible';
};

export type DemoMetadata = {
	assetId?: string;
	title: string;
	purpose: string;
	narration?: DemoNarration;
	durationMs: number;
	viewport: DemoViewport;
	posterAtMs?: number;
	cuts?: readonly DemoEditorialCut[];
	introCard?: DemoTitleCard;
	outroCard?: DemoTitleCard;
	captions: readonly DemoCaption[];
	actions: readonly DemoAction[];
	completionSignal: DemoCompletionSignal;
};

export type StoryScenarioMetadata = {
	storyId: string;
	paper: PaperStoryMetadata;
	demo?: DemoMetadata;
};

export type DemoScenarioDefinition = {
	metadata: StoryScenarioMetadata;
	previewScenarioId: string;
	storySource: string;
	fixtureSources: readonly string[];
};

export type MetadataValidationIssue = {
	path: string;
	message: string;
};

export type ScriptBeatExtraction = {
	beatIds: string[];
	invalidMarkers: string[];
	duplicateBeatIds: string[];
};

const storyIdPattern = /^[a-z0-9]+(?:(?:--|[.-])[a-z0-9]+)*$/;
const tokenHashPattern = /^[a-f0-9]{8,64}$/;
const beatIdPattern = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const beatTokenPattern = /\[\[([^\]]*)\]\]/g;
const actionOffsetMsLimit = 30_000;
const focusScaleMax = 4;
const focusDurationMsMax = 5_000;
const lowerThirdDurationMsMax = 15_000;
const charDelayMsMax = 1_000;
const cutTransitionDurationMsMin = 50;
const cutTransitionDurationMsMax = 2_000;
const cutLeadInMsMax = 2_000;
const titleCardDurationMsMax = 10_000;

export function extractScriptBeatIds(script: string): ScriptBeatExtraction {
	const seen = new Set<string>();
	const beatIds: string[] = [];
	const invalidMarkers: string[] = [];
	const duplicateBeatIds: string[] = [];

	for (const match of script.matchAll(beatTokenPattern)) {
		const rawBody = match[1] ?? '';
		if (!rawBody.startsWith('beat:')) {
			invalidMarkers.push(match[0]);
			continue;
		}
		const beatId = rawBody.slice('beat:'.length);
		if (!beatIdPattern.test(beatId)) {
			invalidMarkers.push(match[0]);
			continue;
		}
		if (seen.has(beatId)) {
			duplicateBeatIds.push(beatId);
			continue;
		}
		seen.add(beatId);
		beatIds.push(beatId);
	}

	return { beatIds, invalidMarkers, duplicateBeatIds };
}

function requireText(
	issues: MetadataValidationIssue[],
	path: string,
	value: string | undefined
): void {
	if (value === undefined || value.trim().length === 0) {
		issues.push({ path, message: 'must not be empty' });
	}
}

function requirePositiveInteger(
	issues: MetadataValidationIssue[],
	path: string,
	value: number
): void {
	if (!Number.isInteger(value) || value <= 0) {
		issues.push({ path, message: 'must be a positive integer' });
	}
}

function validateNarrationCues(
	issues: MetadataValidationIssue[],
	cues: readonly DemoNarrationCue[],
	durationMs: number
): void {
	if (cues.length === 0) {
		issues.push({ path: 'demo.narration.cues', message: 'must contain at least one cue' });
	}
	let previousCueAtMs = -1;
	for (const [index, cue] of cues.entries()) {
		const path = `demo.narration.cues[${index}]`;
		requireText(issues, `${path}.text`, cue.text);
		if (!Number.isInteger(cue.atMs) || cue.atMs < 0 || cue.atMs >= durationMs) {
			issues.push({ path: `${path}.atMs`, message: 'must occur within the demo duration' });
		}
		if (index === 0 && cue.atMs !== 0) {
			issues.push({ path: `${path}.atMs`, message: 'must start at source time zero' });
		}
		if (cue.atMs <= previousCueAtMs) {
			issues.push({ path: `${path}.atMs`, message: 'must be later than the previous cue' });
		}
		if (
			cue.pauseAfterMs !== undefined &&
			(!Number.isInteger(cue.pauseAfterMs) || cue.pauseAfterMs < 0)
		) {
			issues.push({ path: `${path}.pauseAfterMs`, message: 'must be a non-negative integer' });
		}
		previousCueAtMs = cue.atMs;
	}
}

function validateNarration(
	issues: MetadataValidationIssue[],
	narration: DemoNarration,
	durationMs: number
): ReadonlySet<string> | null {
	requireText(issues, 'demo.narration.voice', narration.voice);
	if (
		narration.provider !== undefined &&
		narration.provider !== 'azure-speech' &&
		narration.provider !== 'azure-openai'
	) {
		issues.push({
			path: 'demo.narration.provider',
			message: 'must be azure-speech or azure-openai'
		});
	}
	if (narration.instructions !== undefined) {
		requireText(issues, 'demo.narration.instructions', narration.instructions);
	}
	if (narration.speed !== undefined && (narration.speed < 0.25 || narration.speed > 4)) {
		issues.push({ path: 'demo.narration.speed', message: 'must be between 0.25 and 4' });
	}

	let declaredBeats: ReadonlySet<string> | null = null;
	if (narration.script !== undefined) {
		requireText(issues, 'demo.narration.script', narration.script);
		const extraction = extractScriptBeatIds(narration.script);
		if (extraction.invalidMarkers.length > 0) {
			issues.push({
				path: 'demo.narration.script',
				message: `contains invalid beat marker(s): ${extraction.invalidMarkers.join(', ')}`
			});
		}
		if (extraction.duplicateBeatIds.length > 0) {
			issues.push({
				path: 'demo.narration.script',
				message: `contains duplicate beat ID(s): ${extraction.duplicateBeatIds.join(', ')}`
			});
		}
		declaredBeats = new Set(extraction.beatIds);
	}

	if (narration.cues !== undefined) {
		if (narration.cues.length > 0 || narration.script === undefined) {
			validateNarrationCues(issues, narration.cues, durationMs);
		}
	} else if (narration.script === undefined) {
		issues.push({
			path: 'demo.narration',
			message: 'must provide a script or at least one cue'
		});
	}

	return declaredBeats;
}

function validateActionTiming(
	issues: MetadataValidationIssue[],
	action: DemoAction,
	path: string,
	durationMs: number,
	previousActionEndMs: number,
	declaredBeats: ReadonlySet<string> | null
): void {
	if (!Number.isInteger(action.atMs) || action.atMs < 0 || action.atMs >= durationMs) {
		issues.push({ path: `${path}.atMs`, message: 'must occur within the demo duration' });
	}
	if (action.atMs < previousActionEndMs) {
		issues.push({ path: `${path}.atMs`, message: 'must not overlap the previous action' });
	}
	if (action.beat !== undefined) {
		if (!beatIdPattern.test(action.beat)) {
			issues.push({ path: `${path}.beat`, message: 'must be a lowercase kebab-case beat ID' });
		} else if (declaredBeats !== null && !declaredBeats.has(action.beat)) {
			issues.push({
				path: `${path}.beat`,
				message: `references unknown script beat "${action.beat}"`
			});
		}
	}
	if (
		action.offsetMs !== undefined &&
		(!Number.isInteger(action.offsetMs) || Math.abs(action.offsetMs) > actionOffsetMsLimit)
	) {
		issues.push({
			path: `${path}.offsetMs`,
			message: `must be an integer between -${actionOffsetMsLimit} and ${actionOffsetMsLimit}`
		});
	}
}

function validateActionPayload(
	issues: MetadataValidationIssue[],
	action: DemoAction,
	path: string,
	durationMs: number
): number {
	switch (action.kind) {
		case 'click':
		case 'fill':
		case 'scroll':
			requireText(issues, `${path}.selector`, action.selector);
			return action.atMs;
		case 'select':
			requireText(issues, `${path}.selector`, action.selector);
			requireText(issues, `${path}.value`, action.value);
			return action.atMs;
		case 'press':
			requireText(issues, `${path}.key`, action.key);
			if (action.selector !== undefined) requireText(issues, `${path}.selector`, action.selector);
			return action.atMs;
		case 'type':
			requireText(issues, `${path}.selector`, action.selector);
			if (action.charDelayMs !== undefined) {
				requirePositiveInteger(issues, `${path}.charDelayMs`, action.charDelayMs);
				if (action.charDelayMs > charDelayMsMax) {
					issues.push({
						path: `${path}.charDelayMs`,
						message: `must be at most ${charDelayMsMax}`
					});
				}
			}
			return action.atMs;
		case 'focus-camera':
			if (action.selector !== undefined) requireText(issues, `${path}.selector`, action.selector);
			if (!Number.isFinite(action.scale) || action.scale < 1 || action.scale > focusScaleMax) {
				issues.push({ path: `${path}.scale`, message: `must be between 1 and ${focusScaleMax}` });
			}
			if (action.durationMs !== undefined) {
				requirePositiveInteger(issues, `${path}.durationMs`, action.durationMs);
				if (action.durationMs > focusDurationMsMax) {
					issues.push({
						path: `${path}.durationMs`,
						message: `must be at most ${focusDurationMsMax}`
					});
				}
			}
			return action.atMs;
		case 'lower-third':
			requireText(issues, `${path}.badge`, action.badge);
			if (action.headline !== undefined) requireText(issues, `${path}.headline`, action.headline);
			requirePositiveInteger(issues, `${path}.durationMs`, action.durationMs);
			if (action.durationMs > lowerThirdDurationMsMax) {
				issues.push({
					path: `${path}.durationMs`,
					message: `must be at most ${lowerThirdDurationMsMax}`
				});
			}
			return action.atMs;
		case 'wait-beat':
			requireText(issues, `${path}.beat`, action.beat);
			return action.atMs;
		case 'pointer-drag': {
			requireText(issues, `${path}.selector`, action.selector);
			requirePositiveInteger(issues, `${path}.durationMs`, action.durationMs);
			if (action.holdAfterMs !== undefined) {
				requirePositiveInteger(issues, `${path}.holdAfterMs`, action.holdAfterMs);
			}
			if (action.steps !== undefined) requirePositiveInteger(issues, `${path}.steps`, action.steps);
			const actionEndMs = action.atMs + action.durationMs + (action.holdAfterMs ?? 0);
			if (actionEndMs > durationMs) {
				issues.push({ path, message: 'must finish within the demo duration' });
			}
			return actionEndMs;
		}
	}
}

function validateTitleCard(
	issues: MetadataValidationIssue[],
	path: string,
	card: DemoTitleCard
): void {
	requireText(issues, `${path}.title`, card.title);
	if (card.subtitle !== undefined) requireText(issues, `${path}.subtitle`, card.subtitle);
	requirePositiveInteger(issues, `${path}.durationMs`, card.durationMs);
	if (card.durationMs > titleCardDurationMsMax) {
		issues.push({
			path: `${path}.durationMs`,
			message: `must be at most ${titleCardDurationMsMax}`
		});
	}
}

function validateEditorial(issues: MetadataValidationIssue[], demo: DemoMetadata): void {
	if (
		demo.posterAtMs !== undefined &&
		(!Number.isInteger(demo.posterAtMs) ||
			demo.posterAtMs < 0 ||
			demo.posterAtMs >= demo.durationMs)
	) {
		issues.push({ path: 'demo.posterAtMs', message: 'must occur within the demo duration' });
	}
	if (demo.introCard !== undefined) validateTitleCard(issues, 'demo.introCard', demo.introCard);
	if (demo.outroCard !== undefined) validateTitleCard(issues, 'demo.outroCard', demo.outroCard);
	if (demo.cuts === undefined) return;
	if (demo.cuts.length === 0) {
		issues.push({ path: 'demo.cuts', message: 'must contain at least one cut when provided' });
		return;
	}
	let previousEndMs = 0;
	for (const [index, cut] of demo.cuts.entries()) {
		const path = `demo.cuts[${index}]`;
		if (!Number.isInteger(cut.startMs) || cut.startMs < 0 || cut.startMs >= demo.durationMs) {
			issues.push({ path: `${path}.startMs`, message: 'must occur within the demo duration' });
		}
		if (!Number.isInteger(cut.endMs) || cut.endMs <= cut.startMs || cut.endMs > demo.durationMs) {
			issues.push({ path: `${path}.endMs`, message: 'must end after the cut starts' });
		}
		if (cut.startMs < previousEndMs) {
			issues.push({ path: `${path}.startMs`, message: 'must not overlap the previous cut' });
		}
		if (
			cut.transitionDurationMs !== undefined &&
			(!Number.isInteger(cut.transitionDurationMs) ||
				cut.transitionDurationMs < cutTransitionDurationMsMin ||
				cut.transitionDurationMs > cutTransitionDurationMsMax)
		) {
			issues.push({
				path: `${path}.transitionDurationMs`,
				message: `must be between ${cutTransitionDurationMsMin} and ${cutTransitionDurationMsMax}`
			});
		}
		if (
			cut.audioLeadInMs !== undefined &&
			(!Number.isInteger(cut.audioLeadInMs) ||
				cut.audioLeadInMs < 0 ||
				cut.audioLeadInMs > cutLeadInMsMax)
		) {
			issues.push({
				path: `${path}.audioLeadInMs`,
				message: `must be between 0 and ${cutLeadInMsMax}`
			});
		}
		previousEndMs = cut.endMs;
	}
}

function validateCaptions(
	issues: MetadataValidationIssue[],
	captions: readonly DemoCaption[],
	durationMs: number
): void {
	if (captions.length === 0) {
		issues.push({ path: 'demo.captions', message: 'must contain at least one caption' });
	}
	let previousAtMs = -1;
	for (const [index, caption] of captions.entries()) {
		const path = `demo.captions[${index}]`;
		requireText(issues, `${path}.text`, caption.text);
		if (!Number.isInteger(caption.atMs) || caption.atMs < 0 || caption.atMs >= durationMs) {
			issues.push({ path: `${path}.atMs`, message: 'must occur within the demo duration' });
		}
		if (caption.atMs <= previousAtMs) {
			issues.push({ path: `${path}.atMs`, message: 'must be later than the previous caption' });
		}
		if (
			caption.endMs !== undefined &&
			(!Number.isInteger(caption.endMs) ||
				caption.endMs <= caption.atMs ||
				caption.endMs > durationMs)
		) {
			issues.push({ path: `${path}.endMs`, message: 'must end after the caption starts' });
		}
		previousAtMs = caption.atMs;
	}
}

export function validateStoryScenarioMetadata(
	metadata: StoryScenarioMetadata
): MetadataValidationIssue[] {
	const issues: MetadataValidationIssue[] = [];

	requireText(issues, 'storyId', metadata.storyId);
	if (!storyIdPattern.test(metadata.storyId)) {
		issues.push({ path: 'storyId', message: 'must be a stable lowercase identifier' });
	}

	requireText(issues, 'paper.fileId', metadata.paper.fileId);
	requireText(issues, 'paper.boardId', metadata.paper.boardId);
	requireText(issues, 'paper.frameId', metadata.paper.frameId);
	requireText(issues, 'paper.scenarioId', metadata.paper.scenarioId);
	if (!storyIdPattern.test(metadata.paper.scenarioId)) {
		issues.push({
			path: 'paper.scenarioId',
			message: 'must be a stable lowercase identifier'
		});
	}
	if (!tokenHashPattern.test(metadata.paper.tokenHash)) {
		issues.push({ path: 'paper.tokenHash', message: 'must be a lowercase hexadecimal hash' });
	}

	const demo = metadata.demo;
	if (demo === undefined) return issues;

	if (demo.assetId !== undefined) {
		requireText(issues, 'demo.assetId', demo.assetId);
		if (!storyIdPattern.test(demo.assetId)) {
			issues.push({ path: 'demo.assetId', message: 'must be a stable lowercase identifier' });
		}
	}
	requireText(issues, 'demo.title', demo.title);
	requireText(issues, 'demo.purpose', demo.purpose);
	requirePositiveInteger(issues, 'demo.durationMs', demo.durationMs);
	requirePositiveInteger(issues, 'demo.viewport.width', demo.viewport.width);
	requirePositiveInteger(issues, 'demo.viewport.height', demo.viewport.height);

	const declaredBeats =
		demo.narration === undefined
			? null
			: validateNarration(issues, demo.narration, demo.durationMs);

	validateEditorial(issues, demo);
	validateCaptions(issues, demo.captions, demo.durationMs);

	if (demo.actions.length === 0) {
		issues.push({ path: 'demo.actions', message: 'must contain at least one action' });
	}
	requireText(issues, 'demo.completionSignal.selector', demo.completionSignal.selector);

	let previousActionEndMs = -1;
	for (const [index, action] of demo.actions.entries()) {
		const path = `demo.actions[${index}]`;
		validateActionTiming(issues, action, path, demo.durationMs, previousActionEndMs, declaredBeats);
		previousActionEndMs = validateActionPayload(issues, action, path, demo.durationMs);
	}

	return issues;
}

export function demoAssetId(metadata: StoryScenarioMetadata): string {
	const demo = metadata.demo;
	if (demo === undefined) throw new Error(`Story ${metadata.storyId} has no demo metadata`);
	return demo.assetId ?? metadata.paper.scenarioId;
}

export function formatWebVttTime(timeMs: number): string {
	const safeMs = Math.max(0, Math.round(timeMs));
	const hours = Math.floor(safeMs / 3_600_000);
	const minutes = Math.floor((safeMs % 3_600_000) / 60_000);
	const seconds = Math.floor((safeMs % 60_000) / 1_000);
	const milliseconds = safeMs % 1_000;

	return `${hours.toString().padStart(2, '0')}:${minutes
		.toString()
		.padStart(2, '0')}:${seconds.toString().padStart(2, '0')}.${milliseconds
		.toString()
		.padStart(3, '0')}`;
}

export function escapeWebVttText(text: string): string {
	return text.replaceAll('&', '&amp;').replaceAll('<', '&lt;');
}

export function createDemoWebVtt(metadata: DemoMetadata): string {
	const issues = validateStoryScenarioMetadata({
		storyId: 'demo.validation',
		paper: {
			fileId: 'validation',
			tokenHash: '00000000',
			boardId: 'validation',
			frameId: 'validation',
			scenarioId: 'demo.validation'
		},
		demo: metadata
	});
	if (issues.length > 0) {
		throw new Error(issues.map((issue) => `${issue.path} ${issue.message}`).join('; '));
	}

	const cues = metadata.captions.map((caption, index) => {
		const nextCaption = metadata.captions[index + 1];
		const endMs = caption.endMs ?? nextCaption?.atMs ?? metadata.durationMs;
		return `${index + 1}\n${formatWebVttTime(caption.atMs)} --> ${formatWebVttTime(endMs)}\n${escapeWebVttText(caption.text)}`;
	});

	return `WEBVTT\n\n${cues.join('\n\n')}\n`;
}
