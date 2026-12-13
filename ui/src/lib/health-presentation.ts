import type { CameraHealth, HealthIssue, ServerHealthResponse, StreamHealth } from '$lib/types';
import { isBatterySleeping } from './peek-camera';

type HealthPresentationSnapshot = Pick<
	ServerHealthResponse,
	'cameras' | 'issues' | 'operational_events'
>;

export type RankedHealthFinding = {
	issue: HealthIssue;
	camera: CameraHealth | null;
	priority: number;
};

export type CameraDiagnosisEvidence = {
	camera: CameraHealth;
	relatedIssues: HealthIssue[];
	latestStreamReportAtMs: number | null;
	reconnects: number | null;
	drops: number | null;
	errors: number | null;
	recordingGapStartMs: number | null;
	retryEvidence: null;
	credentialProbeAvailable: boolean;
	canSuggestTcp: boolean;
	reportingNormally: number;
	otherUnhealthyCameras: number;
};

const severityPriority: Record<HealthIssue['severity'], number> = {
	critical: 0,
	warning: 100,
	info: 200
};

export function rankHealthFindings(snapshot: HealthPresentationSnapshot): RankedHealthFinding[] {
	return snapshot.issues
		.map((issue, index) => {
			const matchedCamera = cameraForIssue(snapshot.cameras, issue);
			return {
				issue,
				camera: matchedCamera,
				priority: severityPriority[issue.severity] + impactPriority(matchedCamera, issue.scope),
				index
			};
		})
		.toSorted((left, right) => left.priority - right.priority || left.index - right.index)
		.map(({ issue, camera, priority }) => ({ issue, camera, priority }));
}

export function cameraDiagnosisEvidence(
	snapshot: HealthPresentationSnapshot,
	cameraId: string
): CameraDiagnosisEvidence | null {
	const cameras = snapshot.cameras;
	const camera = cameras.find((candidate) => candidate.id === cameraId) ?? null;
	if (camera === null) return null;
	const currentDrops =
		camera.dimensions?.recent_drops ??
		camera.streams.reduce((total, stream) => total + (stream.recent_drops ?? 0), 0);
	const recordingGapStartMs =
		snapshot.operational_events
			?.filter(
				(event) =>
					event.source_id === camera.id &&
					event.operational?.recording_interrupted === true &&
					!event.operational.recovered
			)
			.map((event) => event.start_time_ms)
			.toSorted((left, right) => left - right)[0] ?? null;

	return {
		camera,
		relatedIssues: snapshot.issues.filter(
			(issue) => cameraForIssue(snapshot.cameras, issue)?.id === camera.id
		),
		latestStreamReportAtMs:
			camera.streams.length === 0
				? null
				: Math.max(...camera.streams.map((stream) => stream.updated_at_ms)),
		reconnects: sumOptional(camera.streams, 'reconnects'),
		drops: sumOptional(camera.streams, 'drops'),
		errors: sumOptional(camera.streams, 'errors'),
		recordingGapStartMs,
		retryEvidence: null,
		credentialProbeAvailable: true,
		canSuggestTcp: camera.transport === 'udp' && camera.state === 'degraded' && currentDrops > 0,
		reportingNormally: cameras.filter((candidate) => candidate.state === 'healthy').length,
		otherUnhealthyCameras: cameras.filter(
			(candidate) =>
				candidate.id !== camera.id && candidate.state !== 'healthy' && !isBatterySleeping(candidate)
		).length
	};
}

export function runningVersion(health: ServerHealthResponse | null): string | null {
	if (health === null) return null;
	const paths = [health.system?.process?.executable, health.system?.process?.working_directory];
	for (const candidate of paths) {
		if (!candidate) continue;
		const match =
			/(?:^|[\\/])(?:local|main|release)-(\d+\.\d+\.\d+(?:\+\d+)?)-[^\\/]+(?:[\\/]|$)/i.exec(
				candidate
			);
		if (match?.[1]) return match[1];
	}
	return health.version;
}

function cameraForIssue(cameras: readonly CameraHealth[], issue: HealthIssue): CameraHealth | null {
	if (issue.camera_id) {
		const byId = cameras.find((camera) => camera.id === issue.camera_id);
		if (byId) return byId;
	}
	return (
		cameras.find(
			(camera) =>
				issue.scope === camera.id || issue.scope === camera.ip || issue.scope === camera.name
		) ?? null
	);
}

function impactPriority(camera: CameraHealth | null, scope: string): number {
	if (camera?.state === 'offline') return -60;
	if (camera?.state === 'reconnecting') return -50;
	if (camera?.state === 'stale') return -40;
	if (camera?.state === 'degraded') return -30;
	if (camera?.state === 'unknown') return -20;
	if (scope === 'storage') return -20;
	if (scope === 'runtime') return -10;
	return 0;
}

function sumOptional(
	streams: readonly StreamHealth[],
	field: 'drops' | 'errors' | 'reconnects'
): number | null {
	const values = streams.map((stream) => stream[field]).filter((value) => value !== undefined);
	return values.length === 0 ? null : values.reduce((sum, value) => sum + value, 0);
}
