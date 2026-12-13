import { rm } from 'node:fs/promises';

export const NARRATED_DEMO_FRAME_RATE = 30;
export const NARRATED_DEMO_AUDIO_BITRATE = '160k';
export const NARRATED_DEMO_AUDIO_SAMPLE_RATE = 48_000;
export const VOICE_LED_MAX_FREEZE_MS = 200;
export const BROADCAST_VOICE_AUDIO_FILTER =
	'highpass=f=70,acompressor=threshold=-20dB:ratio=2.5:attack=10:release=120,loudnorm=I=-16:TP=-1.5:LRA=7';

const DEFAULT_XFADE_DURATION_MS = 200;
const DEFAULT_POSTER_MAX_WIDTH = 1_280;
const DEFAULT_POSTER_JPEG_QUALITY = 3;
const DEFAULT_SLATE_COLOR = '#090d16';
const DEFAULT_BED_VOLUME_DB = -26;
const DEFAULT_BED_FADE_OUT_MS = 900;

export type SilentDemoVideoMuxOptions = {
	videoPath: string;
	captionsPath?: string;
	outputPath: string;
	durationMs: number;
	recordingPreRollMs: number;
	frameRate?: number;
};

export type NarrationCueMedia = {
	sourceAtMs: number;
	audioPath: string;
	audioDurationMs: number;
	pauseAfterMs?: number;
};

export type NarratedDemoSegment = {
	sourceStartMs: number;
	sourceEndMs: number;
	outputStartMs: number;
	outputDurationMs: number;
	audioDurationMs: number;
	freezeDurationMs: number;
	sourceStartFrame: number;
	sourceEndFrame: number;
	freezeFrameCount: number;
};

export type NarratedDemoPlan = {
	frameRate: number;
	outputDurationMs: number;
	outputFrameCount: number;
	segments: NarratedDemoSegment[];
};

export type PacedDemoVideoMuxOptions = {
	videoPath: string;
	outputPath: string;
	sourceDurationMs: number;
	cues: readonly NarrationCueMedia[];
	masterAudio?: boolean;
};

export type EditedMovieClip = {
	videoPath: string;
	startMs: number;
	endMs: number;
	transition?: 'cut' | 'xfade';
	transitionDurationMs?: number;
	audioLeadInMs?: number;
};

export type EditedMovieSlate = {
	durationMs: number;
	imagePath?: string;
	backgroundColor?: string;
	transition?: 'cut' | 'xfade';
	transitionDurationMs?: number;
};

export type EditedMovieBackgroundBed = {
	audioPath: string;
	volumeDb?: number;
	duckThreshold?: number;
	duckRatio?: number;
	fadeOutMs?: number;
};

export type EditedMovieMuxOptions = {
	clips: readonly EditedMovieClip[];
	narrationAudioPath: string;
	outputPath: string;
	width?: number;
	height?: number;
	frameRate?: number;
	introSlate?: EditedMovieSlate;
	outroSlate?: EditedMovieSlate;
	narrationDelayMs?: number;
	backgroundBed?: EditedMovieBackgroundBed;
	masterAudio?: boolean;
};

export type EditedMoviePlan = {
	frameRate: number;
	outputDurationMs: number;
	outputFrameCount: number;
	narrationDelayMs: number;
};

export type PosterExtractOptions = {
	videoPath: string;
	outputPath: string;
	atMs: number;
	maxWidth?: number;
	quality?: number;
};

export async function finalizeDemoRecordingDirectory(options: {
	recordingDirectory: string;
	completed: boolean;
}): Promise<void> {
	if (!options.completed) return;
	await rm(options.recordingDirectory, { recursive: true, force: true });
}

function requireNonNegativeInteger(name: string, value: number): void {
	if (!Number.isInteger(value) || value < 0) {
		throw new Error(`${name} must be a non-negative integer`);
	}
}

function requirePositiveInteger(name: string, value: number): void {
	if (!Number.isInteger(value) || value <= 0) {
		throw new Error(`${name} must be a positive integer`);
	}
}

function formatSeconds(timeMs: number): string {
	return (timeMs / 1_000).toFixed(3);
}

function msToFrameCeil(timeMs: number, frameRate = NARRATED_DEMO_FRAME_RATE): number {
	return Math.ceil((timeMs * frameRate) / 1_000);
}

function framesToMs(frameCount: number, frameRate = NARRATED_DEMO_FRAME_RATE): number {
	return Math.round((frameCount * 1_000) / frameRate);
}

export function createNarratedDemoPlan(
	sourceDurationMs: number,
	cues: readonly NarrationCueMedia[]
): NarratedDemoPlan {
	requirePositiveInteger('sourceDurationMs', sourceDurationMs);
	if (cues.length === 0) throw new Error('Narrated demos require at least one cue');

	let cumulativeOutputFrames = 0;
	const segments = cues.map((cue, index): NarratedDemoSegment => {
		requireNonNegativeInteger(`cues[${index}].sourceAtMs`, cue.sourceAtMs);
		requirePositiveInteger(`cues[${index}].audioDurationMs`, cue.audioDurationMs);
		const pauseAfterMs = cue.pauseAfterMs ?? 0;
		requireNonNegativeInteger(`cues[${index}].pauseAfterMs`, pauseAfterMs);
		if (index === 0 && cue.sourceAtMs !== 0) {
			throw new Error('The first narration cue must start at source time zero');
		}
		const nextSourceAtMs = cues[index + 1]?.sourceAtMs ?? sourceDurationMs;
		if (nextSourceAtMs <= cue.sourceAtMs || nextSourceAtMs > sourceDurationMs) {
			throw new Error('Narration cue source times must increase within the source video');
		}

		// Use integer frame counts so 30 fps segments never accumulate fractional drift.
		const sourceStartFrame = msToFrameCeil(cue.sourceAtMs);
		const sourceEndFrame = msToFrameCeil(nextSourceAtMs);
		const sourceFrameCount = sourceEndFrame - sourceStartFrame;
		if (sourceFrameCount <= 0) {
			throw new Error('Each narration segment must contain a video frame');
		}
		const narrationFrameCount = msToFrameCeil(cue.audioDurationMs + pauseAfterMs);
		const outputFrameCount = Math.max(sourceFrameCount, narrationFrameCount);
		const freezeFrameCount = outputFrameCount - sourceFrameCount;
		const outputStartMs = framesToMs(cumulativeOutputFrames);
		const outputEndMs = framesToMs(cumulativeOutputFrames + outputFrameCount);
		const outputDurationMs = outputEndMs - outputStartMs;
		const freezeDurationMs = freezeFrameCount === 0 ? 0 : framesToMs(freezeFrameCount);

		cumulativeOutputFrames += outputFrameCount;
		return {
			sourceStartMs: cue.sourceAtMs,
			sourceEndMs: nextSourceAtMs,
			outputStartMs,
			outputDurationMs,
			audioDurationMs: cue.audioDurationMs,
			freezeDurationMs,
			sourceStartFrame,
			sourceEndFrame,
			freezeFrameCount
		};
	});

	return {
		frameRate: NARRATED_DEMO_FRAME_RATE,
		outputDurationMs: framesToMs(cumulativeOutputFrames),
		outputFrameCount: cumulativeOutputFrames,
		segments
	};
}

export function createPacedDemoVideoMuxArgs(options: PacedDemoVideoMuxOptions): string[] {
	const plan = createNarratedDemoPlan(options.sourceDurationMs, options.cues);
	const filters = plan.segments.flatMap((segment, index) => {
		const freeze =
			segment.freezeFrameCount === 0
				? ''
				: `,tpad=stop_mode=clone:stop=${segment.freezeFrameCount}`;
		return [
			`[0:v]fps=${NARRATED_DEMO_FRAME_RATE},trim=start_frame=${segment.sourceStartFrame}:end_frame=${segment.sourceEndFrame},setpts=PTS-STARTPTS${freeze}[v${index}]`,
			`[${index + 1}:a]aresample=${NARRATED_DEMO_AUDIO_SAMPLE_RATE},apad,atrim=duration=${formatSeconds(segment.outputDurationMs)},asetpts=PTS-STARTPTS[a${index}]`
		];
	});
	const concatInputs = plan.segments.map((_, index) => `[v${index}][a${index}]`).join('');
	const masterAudio = options.masterAudio ?? true;
	if (masterAudio) {
		filters.push(`${concatInputs}concat=n=${plan.segments.length}:v=1:a=1[video][raw_narration]`);
		filters.push(
			`[raw_narration]${BROADCAST_VOICE_AUDIO_FILTER},aresample=${NARRATED_DEMO_AUDIO_SAMPLE_RATE},apad,atrim=duration=${formatSeconds(plan.outputDurationMs)},asetpts=PTS-STARTPTS[narration]`
		);
	} else {
		filters.push(`${concatInputs}concat=n=${plan.segments.length}:v=1:a=1[video][narration]`);
	}

	return [
		'-y',
		'-i',
		options.videoPath,
		...options.cues.flatMap((cue) => ['-i', cue.audioPath]),
		'-filter_complex',
		filters.join(';'),
		'-map',
		'[video]',
		'-map',
		'[narration]',
		'-c:v',
		'libx264',
		'-preset',
		'medium',
		'-crf',
		'18',
		'-pix_fmt',
		'yuv420p',
		'-c:a',
		'aac',
		'-b:a',
		NARRATED_DEMO_AUDIO_BITRATE,
		'-ar',
		`${NARRATED_DEMO_AUDIO_SAMPLE_RATE}`,
		'-movflags',
		'+faststart',
		options.outputPath
	];
}

type VisualSegmentSpec = {
	kind: 'clip' | 'slate-color' | 'slate-image';
	inputIndex: number;
	startMs: number;
	frameCount: number;
	durationMs: number;
	transition: 'cut' | 'xfade';
	transitionFrames: number;
	color?: string;
};

function appendSlateSegment(
	slate: EditedMovieSlate,
	isIntro: boolean,
	frameRate: number,
	inputArgs: string[],
	segments: VisualSegmentSpec[],
	nextInputIndex: number
): number {
	requirePositiveInteger(
		isIntro ? 'introSlate.durationMs' : 'outroSlate.durationMs',
		slate.durationMs
	);
	const frameCount = Math.max(1, msToFrameCeil(slate.durationMs, frameRate));
	const durationMs = framesToMs(frameCount, frameRate);
	const transition = isIntro ? 'cut' : (slate.transition ?? 'xfade');
	const transitionFrames =
		transition === 'xfade'
			? msToFrameCeil(slate.transitionDurationMs ?? DEFAULT_XFADE_DURATION_MS, frameRate)
			: 0;
	if (slate.imagePath !== undefined) {
		inputArgs.push('-loop', '1', '-t', formatSeconds(durationMs), '-i', slate.imagePath);
		segments.push({
			kind: 'slate-image',
			inputIndex: nextInputIndex,
			startMs: 0,
			frameCount,
			durationMs,
			transition,
			transitionFrames
		});
		return nextInputIndex + 1;
	}
	segments.push({
		kind: 'slate-color',
		inputIndex: -1,
		startMs: 0,
		frameCount,
		durationMs,
		transition,
		transitionFrames,
		color: slate.backgroundColor ?? DEFAULT_SLATE_COLOR
	});
	return nextInputIndex;
}

function buildEditedVisualSegments(options: EditedMovieMuxOptions): {
	frameRate: number;
	inputArgs: string[];
	segments: VisualSegmentSpec[];
	narrationInputIndex: number;
	bedInputIndex: number | null;
	narrationDelayMs: number;
} {
	if (options.clips.length === 0) {
		throw new Error('Edited movie assembly requires at least one video clip');
	}
	const frameRate = options.frameRate ?? NARRATED_DEMO_FRAME_RATE;
	requirePositiveInteger('frameRate', frameRate);
	if (options.width !== undefined) requirePositiveInteger('width', options.width);
	if (options.height !== undefined) requirePositiveInteger('height', options.height);

	const inputArgs: string[] = [];
	const segments: VisualSegmentSpec[] = [];
	let nextInputIndex = 0;

	if (options.introSlate !== undefined) {
		nextInputIndex = appendSlateSegment(
			options.introSlate,
			true,
			frameRate,
			inputArgs,
			segments,
			nextInputIndex
		);
	}

	for (const [index, clip] of options.clips.entries()) {
		requireNonNegativeInteger(`clips[${index}].startMs`, clip.startMs);
		requirePositiveInteger(`clips[${index}].endMs`, clip.endMs);
		if (clip.endMs <= clip.startMs) {
			throw new Error(`clips[${index}].endMs must exceed startMs`);
		}
		const frameCount = Math.max(1, msToFrameCeil(clip.endMs - clip.startMs, frameRate));
		const transition = segments.length === 0 ? 'cut' : (clip.transition ?? 'cut');
		const transitionFrames =
			transition === 'xfade'
				? msToFrameCeil(clip.transitionDurationMs ?? DEFAULT_XFADE_DURATION_MS, frameRate)
				: 0;
		inputArgs.push('-i', clip.videoPath);
		segments.push({
			kind: 'clip',
			inputIndex: nextInputIndex++,
			startMs: clip.startMs,
			frameCount,
			durationMs: framesToMs(frameCount, frameRate),
			transition,
			transitionFrames
		});
	}

	if (options.outroSlate !== undefined) {
		nextInputIndex = appendSlateSegment(
			options.outroSlate,
			false,
			frameRate,
			inputArgs,
			segments,
			nextInputIndex
		);
	}

	const narrationInputIndex = nextInputIndex++;
	inputArgs.push('-i', options.narrationAudioPath);
	let bedInputIndex: number | null = null;
	if (options.backgroundBed !== undefined) {
		bedInputIndex = nextInputIndex++;
		inputArgs.push('-stream_loop', '-1', '-i', options.backgroundBed.audioPath);
	}

	const firstLeadInMs = options.clips[0]?.audioLeadInMs ?? 0;
	requireNonNegativeInteger('clips[0].audioLeadInMs', firstLeadInMs);
	const defaultDelayMs = Math.max(0, (options.introSlate?.durationMs ?? 0) - firstLeadInMs);
	const narrationDelayMs = options.narrationDelayMs ?? defaultDelayMs;
	requireNonNegativeInteger('narrationDelayMs', narrationDelayMs);

	return { frameRate, inputArgs, segments, narrationInputIndex, bedInputIndex, narrationDelayMs };
}

export function createEditedMoviePlan(options: EditedMovieMuxOptions): EditedMoviePlan {
	const { frameRate, segments, narrationDelayMs } = buildEditedVisualSegments(options);
	let totalFrames = segments[0]!.frameCount;
	for (let index = 1; index < segments.length; index += 1) {
		const segment = segments[index]!;
		const overlapFrames =
			segment.transition === 'xfade'
				? Math.min(segment.transitionFrames, Math.max(0, totalFrames - 1), segment.frameCount - 1)
				: 0;
		totalFrames = totalFrames + segment.frameCount - overlapFrames;
	}
	return {
		frameRate,
		outputDurationMs: framesToMs(totalFrames, frameRate),
		outputFrameCount: totalFrames,
		narrationDelayMs
	};
}

function buildEditedAudioFilters(options: {
	narrationInputIndex: number;
	bedInputIndex: number | null;
	narrationDelayMs: number;
	outputDurationMs: number;
	masterAudio: boolean;
	backgroundBed?: EditedMovieBackgroundBed;
}): { filters: string[]; outputLabel: string } {
	const filters: string[] = [];
	const delayFilter =
		options.narrationDelayMs > 0
			? `adelay=${options.narrationDelayMs}|${options.narrationDelayMs},`
			: '';
	const masterFilter = options.masterAudio ? `${BROADCAST_VOICE_AUDIO_FILTER},` : '';
	filters.push(
		`[${options.narrationInputIndex}:a]${delayFilter}${masterFilter}aresample=${NARRATED_DEMO_AUDIO_SAMPLE_RATE},apad,atrim=duration=${formatSeconds(options.outputDurationMs)},asetpts=PTS-STARTPTS[voice]`
	);

	if (options.bedInputIndex === null || options.backgroundBed === undefined) {
		return { filters, outputLabel: '[voice]' };
	}

	const volumeDb = options.backgroundBed.volumeDb ?? DEFAULT_BED_VOLUME_DB;
	const threshold = options.backgroundBed.duckThreshold ?? 0.03;
	const ratio = options.backgroundBed.duckRatio ?? 8;
	const fadeOutMs = Math.min(
		options.backgroundBed.fadeOutMs ?? DEFAULT_BED_FADE_OUT_MS,
		Math.max(100, Math.floor(options.outputDurationMs / 2))
	);
	const fadeStartSeconds = formatSeconds(Math.max(0, options.outputDurationMs - fadeOutMs));
	filters.push('[voice]asplit=2[voice_mix][voice_sc]');
	filters.push(
		`[${options.bedInputIndex}:a]aresample=${NARRATED_DEMO_AUDIO_SAMPLE_RATE},volume=${volumeDb}dB,atrim=duration=${formatSeconds(options.outputDurationMs)},afade=t=out:st=${fadeStartSeconds}:d=${formatSeconds(fadeOutMs)},asetpts=PTS-STARTPTS[bed_trim]`
	);
	filters.push(
		`[bed_trim][voice_sc]sidechaincompress=threshold=${threshold}:ratio=${ratio}:attack=25:release=350[bed_ducked]`
	);
	filters.push(
		`[voice_mix][bed_ducked]amix=inputs=2:duration=first:normalize=0,alimiter=limit=0.95,aresample=${NARRATED_DEMO_AUDIO_SAMPLE_RATE},atrim=duration=${formatSeconds(options.outputDurationMs)},asetpts=PTS-STARTPTS[audio_out]`
	);
	return { filters, outputLabel: '[audio_out]' };
}

function buildEditedVideoFilters(
	segments: readonly VisualSegmentSpec[],
	frameRate: number,
	width: number,
	height: number,
	scaleFilter: string
): { filters: string[]; outputLabel: string } {
	const timebase = `1/${frameRate * 1_000}`;
	const filters: string[] = [];

	for (const [index, segment] of segments.entries()) {
		if (segment.kind === 'slate-color') {
			filters.push(
				`color=c=${segment.color ?? DEFAULT_SLATE_COLOR}:s=${width}x${height}:r=${frameRate}:d=${formatSeconds(segment.durationMs)},format=yuv420p,settb=${timebase},setpts=PTS-STARTPTS[v${index}]`
			);
		} else if (segment.kind === 'slate-image') {
			filters.push(
				`[${segment.inputIndex}:v]fps=${frameRate}${scaleFilter},trim=start_frame=0:end_frame=${segment.frameCount},format=yuv420p,settb=${timebase},setpts=PTS-STARTPTS[v${index}]`
			);
		} else {
			const startFrame = msToFrameCeil(segment.startMs, frameRate);
			const endFrame = startFrame + segment.frameCount;
			filters.push(
				`[${segment.inputIndex}:v]fps=${frameRate},trim=start_frame=${startFrame}:end_frame=${endFrame},setpts=PTS-STARTPTS${scaleFilter},format=yuv420p,settb=${timebase}[v${index}]`
			);
		}
	}

	let currentLabel = '[v0]';
	let timelineFrames = segments[0]!.frameCount;
	for (let index = 1; index < segments.length; index += 1) {
		const segment = segments[index]!;
		const nextLabel = `[vx${index}]`;
		const overlapFrames =
			segment.transition === 'xfade'
				? Math.min(
						segment.transitionFrames,
						Math.max(0, timelineFrames - 1),
						segment.frameCount - 1
					)
				: 0;
		if (overlapFrames > 0) {
			const offsetSeconds = ((timelineFrames - overlapFrames) / frameRate).toFixed(3);
			const durationSeconds = (overlapFrames / frameRate).toFixed(3);
			filters.push(
				`${currentLabel}[v${index}]xfade=transition=fade:duration=${durationSeconds}:offset=${offsetSeconds},settb=${timebase}${nextLabel}`
			);
			timelineFrames = timelineFrames + segment.frameCount - overlapFrames;
		} else {
			filters.push(`${currentLabel}[v${index}]concat=n=2:v=1:a=0,settb=${timebase}${nextLabel}`);
			timelineFrames += segment.frameCount;
		}
		currentLabel = nextLabel;
	}

	return { filters, outputLabel: currentLabel };
}

export function computeContinuousFreezeDurationMs(
	plan: Pick<EditedMoviePlan, 'narrationDelayMs' | 'outputDurationMs'>,
	audioDurationMs: number
): number {
	return Math.max(0, plan.narrationDelayMs + audioDurationMs - plan.outputDurationMs);
}

export function createEditedMovieMuxArgs(options: EditedMovieMuxOptions): string[] {
	const setup = buildEditedVisualSegments(options);
	const plan = createEditedMoviePlan(options);
	const width = options.width ?? 1_920;
	const height = options.height ?? 1_080;
	const hasSlates = setup.segments.some((segment) => segment.kind !== 'clip');
	const scaleFilter =
		hasSlates || (options.width !== undefined && options.height !== undefined)
			? `,scale=${width}:${height}:force_original_aspect_ratio=decrease,pad=${width}:${height}:(ow-iw)/2:(oh-ih)/2:color=${DEFAULT_SLATE_COLOR},setsar=1`
			: '';

	const videoChain = buildEditedVideoFilters(
		setup.segments,
		setup.frameRate,
		width,
		height,
		scaleFilter
	);
	const audioChain = buildEditedAudioFilters({
		narrationInputIndex: setup.narrationInputIndex,
		bedInputIndex: setup.bedInputIndex,
		narrationDelayMs: setup.narrationDelayMs,
		outputDurationMs: plan.outputDurationMs,
		masterAudio: options.masterAudio ?? true,
		backgroundBed: options.backgroundBed
	});

	return [
		'-y',
		...setup.inputArgs,
		'-filter_complex',
		[...videoChain.filters, ...audioChain.filters].join(';'),
		'-map',
		videoChain.outputLabel,
		'-map',
		audioChain.outputLabel,
		'-c:v',
		'libx264',
		'-preset',
		'medium',
		'-crf',
		'18',
		'-pix_fmt',
		'yuv420p',
		'-c:a',
		'aac',
		'-b:a',
		NARRATED_DEMO_AUDIO_BITRATE,
		'-ar',
		`${NARRATED_DEMO_AUDIO_SAMPLE_RATE}`,
		'-movflags',
		'+faststart',
		options.outputPath
	];
}

export function createPosterExtractArgs(options: PosterExtractOptions): string[] {
	requireNonNegativeInteger('atMs', options.atMs);
	const maxWidth = options.maxWidth ?? DEFAULT_POSTER_MAX_WIDTH;
	const quality = options.quality ?? DEFAULT_POSTER_JPEG_QUALITY;
	requirePositiveInteger('maxWidth', maxWidth);
	if (!Number.isInteger(quality) || quality < 1 || quality > 31) {
		throw new Error('quality must be an integer between 1 and 31');
	}
	return [
		'-y',
		'-ss',
		formatSeconds(options.atMs),
		'-i',
		options.videoPath,
		'-frames:v',
		'1',
		'-update',
		'1',
		'-vf',
		`scale='min(${maxWidth},iw)':-2`,
		'-q:v',
		`${quality}`,
		options.outputPath
	];
}

export function assertNarrationFreezeBudget(
	segments: readonly { freezeDurationMs: number }[],
	maxFreezeDurationMs = VOICE_LED_MAX_FREEZE_MS
): void {
	requireNonNegativeInteger('maxFreezeDurationMs', maxFreezeDurationMs);
	for (const [index, segment] of segments.entries()) {
		if (!Number.isFinite(segment.freezeDurationMs) || segment.freezeDurationMs < 0) {
			throw new Error(`Segment ${index} has invalid freezeDurationMs`);
		}
		if (segment.freezeDurationMs > maxFreezeDurationMs) {
			throw new Error(
				`Segment ${index} freeze duration ${segment.freezeDurationMs}ms exceeds ${maxFreezeDurationMs}ms budget`
			);
		}
	}
}

export function createFfprobeDurationArgs(mediaPath: string): string[] {
	return [
		'-v',
		'error',
		'-show_entries',
		'format=duration',
		'-of',
		'default=noprint_wrappers=1:nokey=1',
		mediaPath
	];
}

export function parseFfprobeDurationMs(output: string): number {
	const durationSeconds = Number(output.trim());
	if (!Number.isFinite(durationSeconds) || durationSeconds <= 0) {
		throw new Error('ffprobe returned an invalid media duration');
	}
	return Math.round(durationSeconds * 1_000);
}

export function createFfprobeStreamsArgs(mediaPath: string): string[] {
	return [
		'-v',
		'error',
		'-show_entries',
		'stream=codec_name,codec_type,pix_fmt,duration',
		'-of',
		'json',
		mediaPath
	];
}

export function assertH264OnlyVideo(output: string): void {
	let probe: {
		streams?: Array<{ codec_name?: string; codec_type?: string; pix_fmt?: string }>;
	};
	try {
		probe = JSON.parse(output) as typeof probe;
	} catch {
		throw new Error('ffprobe returned invalid stream metadata');
	}
	if (
		probe.streams?.length !== 1 ||
		probe.streams[0].codec_name !== 'h264' ||
		probe.streams[0].codec_type !== 'video' ||
		probe.streams[0].pix_fmt !== 'yuv420p'
	) {
		throw new Error(`Expected one H.264 yuv420p video stream, received ${output.trim()}`);
	}
}

export function assertH264AacVideo(output: string, expectedDurationMs?: number): void {
	let probe: {
		streams?: Array<{
			codec_name?: string;
			codec_type?: string;
			pix_fmt?: string;
			duration?: string;
		}>;
	};
	try {
		probe = JSON.parse(output) as typeof probe;
	} catch {
		throw new Error('ffprobe returned invalid stream metadata');
	}
	const videoStreams = probe.streams?.filter((stream) => stream.codec_type === 'video') ?? [];
	const audioStreams = probe.streams?.filter((stream) => stream.codec_type === 'audio') ?? [];
	if (
		probe.streams?.length !== 2 ||
		videoStreams.length !== 1 ||
		videoStreams[0].codec_name !== 'h264' ||
		videoStreams[0].pix_fmt !== 'yuv420p' ||
		audioStreams.length !== 1 ||
		audioStreams[0].codec_name !== 'aac'
	) {
		throw new Error(`Expected H.264 yuv420p video with AAC audio, received ${output.trim()}`);
	}
	if (expectedDurationMs !== undefined) {
		for (const stream of probe.streams) {
			const durationMs = Number(stream.duration) * 1_000;
			if (!Number.isFinite(durationMs) || Math.abs(durationMs - expectedDurationMs) > 100) {
				throw new Error(`Media stream duration does not match ${expectedDurationMs}ms`);
			}
		}
	}
}

export function assertDemoRecordingCovers(options: {
	demoDurationMs: number;
	videoDurationMs: number;
	recordingPreRollMs: number;
}): void {
	requireNonNegativeInteger('demoDurationMs', options.demoDurationMs);
	requireNonNegativeInteger('videoDurationMs', options.videoDurationMs);
	requireNonNegativeInteger('recordingPreRollMs', options.recordingPreRollMs);
	if (options.demoDurationMs === 0) throw new Error('demoDurationMs must be greater than zero');
	if (options.recordingPreRollMs + options.demoDurationMs > options.videoDurationMs) {
		throw new Error('Playwright recording does not cover the complete demo timeline');
	}
}

export function createSilentDemoVideoMuxArgs(options: SilentDemoVideoMuxOptions): string[] {
	requireNonNegativeInteger('recordingPreRollMs', options.recordingPreRollMs);
	requirePositiveInteger('durationMs', options.durationMs);
	if (options.frameRate !== undefined) requirePositiveInteger('frameRate', options.frameRate);
	const durationSeconds = formatSeconds(options.durationMs);
	const fpsPrefix = options.frameRate === undefined ? '' : `fps=${options.frameRate},`;
	return [
		'-y',
		'-i',
		options.videoPath,
		...(options.captionsPath === undefined ? [] : ['-i', options.captionsPath]),
		'-filter_complex',
		`[0:v]${fpsPrefix}trim=start=${formatSeconds(options.recordingPreRollMs)}:duration=${durationSeconds},setpts=PTS-STARTPTS[video]`,
		'-map',
		'[video]',
		...(options.captionsPath === undefined ? [] : ['-map', '1:s:0']),
		'-c:v',
		'libx264',
		'-preset',
		'medium',
		'-crf',
		'18',
		'-pix_fmt',
		'yuv420p',
		'-an',
		...(options.captionsPath === undefined ? [] : ['-c:s', 'mov_text']),
		'-movflags',
		'+faststart',
		options.outputPath
	];
}
