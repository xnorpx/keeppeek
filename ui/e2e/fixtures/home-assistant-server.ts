import { execFile, spawn, type ChildProcess } from 'node:child_process';
import { createHash } from 'node:crypto';
import { once } from 'node:events';
import { access, cp, mkdir, mkdtemp, readdir, rm, stat, writeFile } from 'node:fs/promises';
import { createServer } from 'node:net';
import { tmpdir } from 'node:os';
import { basename, resolve } from 'node:path';
import { setTimeout as delay } from 'node:timers/promises';
import { promisify } from 'node:util';
import { observeSpeaker, type SpeakerObservation } from './hikvision-speaker';
import { seedCalibrationRecording } from './calibration-recording';
import { resolveReleaseRoot } from '../../scripts/release-target';

export const cardTestKeys = [
	'550e8400-e29b-41d4-a716-446655440001',
	'550e8400-e29b-41d4-a716-446655440002',
	'550e8400-e29b-41d4-a716-446655440003'
] as const;
export const cardAdminKey = '550e8400-e29b-41d4-a716-446655440004';
export const cardSourceIds = ['192.0.2.101', '192.0.2.102'] as const;
export const reviewSourceIds = [...cardSourceIds, '192.0.2.103', '192.0.2.104'] as const;
const repositoryRoot = resolve(import.meta.dirname, '../../..');
export type RuntimeProfileCapacity = { cameras: number; profiles: number };
type FixtureOptions = {
	profileCapacity?: RuntimeProfileCapacity;
	releaseDirectory?: string;
	hikvisionSpeaker?: boolean;
	trustedLocal?: boolean;
	archiveFixture?: boolean;
	reviewFixture?: boolean | 'four' | 'mixed-codec';
	calibrationFixture?: { mediaPath: string; bothCameras?: boolean };
	frameStepMedia?: string;
};

async function availablePort(): Promise<number> {
	const reservation = createServer();
	reservation.listen(0, '127.0.0.1');
	await once(reservation, 'listening');
	const address = reservation.address();
	if (!address || typeof address === 'string') throw new Error('No fixture port was allocated.');
	await new Promise<void>((resolveClose, reject) =>
		reservation.close((error) => (error ? reject(error) : resolveClose()))
	);
	return address.port;
}

async function cameraConfig(child: ChildProcess): Promise<string> {
	return new Promise((resolveConfig, reject) => {
		let output = '';
		const timer = setTimeout(
			() => finish(new Error('Test camera configuration timed out.')),
			10_000
		);
		const onExit = () => finish(new Error('Test camera exited before initialization.'));
		const onData = (chunk: Buffer) => {
			output += chunk.toString();
			if (output.length > 16_384) {
				finish(new Error('Test camera configuration exceeded its bound.'));
				return;
			}
			const end = /transport = "tcp"\r?\n/.exec(output);
			if (end) finish(null, output.slice(0, end.index + end[0].length));
		};
		function finish(error: Error | null, config = '') {
			clearTimeout(timer);
			child.off('exit', onExit);
			child.stdout?.off('data', onData);
			child.stdout?.resume();
			if (error) reject(error);
			else resolveConfig(config);
		}
		child.once('exit', onExit);
		child.stdout?.on('data', onData);
	});
}

function credentialRecord(key: string, administrator: boolean): string {
	const verifier = [
		...createHash('sha256')
			.update(Buffer.from(key.replaceAll('-', ''), 'hex'))
			.digest()
	];
	return `[[access_credentials.credentials]]
id = ${JSON.stringify(key)}
name = ${JSON.stringify(administrator ? 'Card test administrator' : `Card test ${key.slice(-1)}`)}
role = ${JSON.stringify(administrator ? 'administrator' : 'user')}
verifier = [${verifier.join(', ')}]
created_at_ms = 0
disabled = false
revision = 1
legacy = false
initial_secret_pending = false
`;
}

async function stop(child: ChildProcess): Promise<void> {
	if (child.pid === undefined || child.exitCode !== null || child.signalCode !== null) return;
	const exited = once(child, 'exit');
	child.kill('SIGINT');
	const timer = setTimeout(() => child.kill('SIGKILL'), 5000);
	try {
		await exited;
	} finally {
		clearTimeout(timer);
	}
}

async function writeFixtureConfiguration(options: {
	profileCapacity?: RuntimeProfileCapacity;
	directory: string;
	origin: string;
	port: number;
	configurations: string[];
	trustedLocal?: boolean;
	archiveFixture?: boolean;
	reviewFixture?: boolean | 'four' | 'mixed-codec';
	calibrationFixture?: { mediaPath: string; bothCameras?: boolean };
	frameStepMedia?: string;
}): Promise<string> {
	const { directory, origin, port, configurations, trustedLocal = false } = options;
	const configPath = resolve(directory, 'config.toml');
	await writeFile(
		configPath,
		`host = "127.0.0.1"
port = ${port}
[access]
local_networks = ${trustedLocal ? '["127.0.0.1/32"]' : '[]'}
require_secure_remote = false
[direct_card]
allowed_origins = [${JSON.stringify(origin)}]
[storage]
short_term_secs = 5
medium_term_secs = ${options.frameStepMedia || options.reviewFixture === 'mixed-codec' ? 8 : 60}
long_term_max_gb = 0
${options.frameStepMedia || options.reviewFixture === 'mixed-codec' ? 'flush_interval_secs = 1\n' : ''}${options.archiveFixture || options.calibrationFixture || options.reviewFixture || options.frameStepMedia || options.profileCapacity ? '\n[camera_defaults]\nrecording_mode = "off"\n' : ''}
[access_credentials]
version = 1
${[...cardTestKeys, cardAdminKey].map((key) => credentialRecord(key, key === cardAdminKey)).join('\n')}
${options.profileCapacity ? capacityConfiguration(configurations, options.profileCapacity) : configurations.map((configuration, index) => fixtureCameraConfiguration(configuration, index, options)).join('\n')}`,
		{ mode: 0o600 }
	);
	return configPath;
}

function capacityConfiguration(sources: string[], size: RuntimeProfileCapacity): string {
	if (
		!Number.isInteger(size.cameras) ||
		size.cameras < 4 ||
		size.cameras > 127 ||
		!Number.isInteger(size.profiles) ||
		size.profiles < 2 ||
		size.profiles > 32
	) {
		throw new Error('Invalid runtime profile fixture dimensions.');
	}
	const identity = (index: number) =>
		`00000000-0000-4000-8000-${String(index + 1).padStart(12, '0')}`;
	const cameras = Array.from({ length: size.cameras }, (_, index) => {
		const source = sources[index % sources.length]!;
		return (
			source
				.replace(/^\[test-camera\."[^"]+"\]$/m, `[cameras.source-${index}]`)
				.replace(/^ip = "[^"]+"$/m, `ip = "127.0.2.${index + 1}"`) +
			`\nprofile_identity = "${identity(index)}"\nevents = { mode = "disabled" }\n`
		);
	});
	const fields = [
		'availability = false',
		'recording_mode = "sub"',
		'privacy_enforced = true',
		'notifications_suppressed = true'
	];
	const profiles = Array.from({ length: size.profiles }, (_, index) => {
		const id = `qual-${String(index).padStart(2, '0')}`;
		const prefix = `runtime_profiles.profiles.${id}`;
		const overrides = fields.map(
			(field, offset) =>
				`[${prefix}.cameras."${identity((index * 5 + offset) % size.cameras)}"]\n${field}`
		);
		return [
			`[${prefix}]\nid = "${id}"\nname = "Qualification ${index}"\nrevision = 1`,
			...overrides
		].join('\n');
	});
	return ['[runtime_profiles]\nidentity_schema = 1\nrevision = 0', ...profiles, ...cameras].join(
		'\n'
	);
}

function fixtureCameraConfiguration(configuration: string, index: number, options: FixtureOptions) {
	if (options.frameStepMedia && index === 0) return `${configuration}\nrecording_mode = "sub"\n`;
	if (options.reviewFixture === 'mixed-codec') return `${configuration}\nrecording_mode = "sub"\n`;
	if (options.calibrationFixture) {
		return `${configuration}\nrecorded_audio = { default_offset_ms = 200 }\n`;
	}
	return options.archiveFixture && index === 1
		? `${configuration}\nrecording_mode = "sub"\n`
		: configuration;
}

async function waitForFixture(server: ChildProcess, url: string): Promise<void> {
	const deadline = performance.now() + 30_000;
	let lastResult = 'no response';
	while (performance.now() < deadline) {
		if (server.exitCode !== null || server.signalCode !== null) {
			throw new Error(
				`The isolated KeepPeek fixture exited before readiness (exit ${server.exitCode}, signal ${server.signalCode}).`
			);
		}
		try {
			// The authenticated log snapshot is available as soon as the listener is serving.
			const response = await fetch(`${url}/logs/snapshot`, {
				headers: { Authorization: `Bearer ${cardAdminKey}` },
				signal: AbortSignal.timeout(1_000)
			});
			await response.body?.cancel();
			if (response.ok) return;
			lastResult = `HTTP ${response.status}`;
		} catch (error) {
			if (!(error instanceof TypeError) && !(error instanceof DOMException)) throw error;
			lastResult = error.name;
		}
		await delay(100);
	}
	throw new Error(`The isolated KeepPeek fixture did not become ready (${lastResult}).`);
}

async function startFixtureRecorder(options: {
	binary: string;
	configPath: string;
	directory: string;
	url: string;
	children: ChildProcess[];
	onLog: (chunk: Buffer) => void;
}): Promise<ChildProcess> {
	const server = spawn(options.binary, [`--config=${options.configPath}`], {
		cwd: options.directory,
		env: { ...process.env, RUST_LOG: 'warn' },
		stdio: ['ignore', 'ignore', 'pipe']
	});
	options.children.push(server);
	server.stderr?.on('data', options.onLog);
	await once(server, 'spawn');
	await waitForFixture(server, options.url);
	return server;
}

async function fixtureCameras(
	binary: string,
	children: ChildProcess[],
	nameBySource: boolean,
	sourceIds: readonly string[] = cardSourceIds,
	media: string | ((index: number) => string) = resolve(
		repositoryRoot,
		'crates/test-camera/testdata/cc-4k-640x360-h264.mp4'
	)
): Promise<string[]> {
	const configurations: string[] = [];
	for (const [index, sourceId] of sourceIds.entries()) {
		const sourceMedia = typeof media === 'function' ? media(index) : media;
		const child = spawn(
			binary,
			[
				'rtsp',
				'--main',
				sourceMedia,
				'--sub',
				sourceMedia,
				'--start-at-seconds',
				'0',
				'--config-ip',
				sourceId,
				'--name',
				nameBySource ? sourceId : `card-camera-${index}`
			],
			{ stdio: ['ignore', 'pipe', 'ignore'] }
		);
		children.push(child);
		await once(child, 'spawn');
		const configuration = await cameraConfig(child);
		configurations.push(
			nameBySource ? `${configuration}\ndisplay_name = "card-camera-${index}"\n` : configuration
		);
	}
	return configurations;
}

async function prepareArchiveFixture(
	binary: string,
	directory: string,
	configPath: string,
	children: ChildProcess[],
	enabled: boolean
) {
	const archiveRoot = resolve(directory, 'fourth-tier-archive');
	let seededAtMs = Date.now() - 120_000;
	let seededObjectId = '';
	let seededObjectBytes = 0;
	if (enabled) {
		await privateArchiveDirectory(archiveRoot, directory);
		const seed = spawn(
			binary,
			[
				'seed-recording',
				'--source',
				resolve(repositoryRoot, 'crates/test-camera/testdata/cc-4k-640x360-h264.mp4'),
				'--config',
				configPath,
				'--stream-id',
				`${cardSourceIds[0]}/sub`,
				'--duration-seconds',
				'40',
				'--age-seconds',
				'120'
			],
			{ cwd: directory, stdio: 'ignore', windowsHide: true, timeout: 30_000, killSignal: 'SIGKILL' }
		);
		children.push(seed);
		const [code] = await once(seed, 'exit');
		if (code !== 0) throw new Error('The isolated archive recording seed failed.');
		seededAtMs = Date.now() - 120_000;
		const media = (await readdir(directory, { recursive: true })).filter((path) =>
			path.endsWith('.mp4')
		);
		if (media.length !== 1)
			throw new Error('The archive fixture requires exactly one seeded object before launch.');
		seededObjectId = basename(media[0]!, '.mp4');
		seededObjectBytes = (await stat(resolve(directory, media[0]!))).size;
		if (!/^[0-9a-f-]{36}$/.test(seededObjectId))
			throw new Error('The seeded recording is missing its UUID.');
	}
	return { archiveRoot, seededAtMs, seededObjectId, seededObjectBytes };
}

async function archiveAclEvidence(root: string, script: string, maxBuffer: number) {
	// Windows PowerShell cannot load the PowerShell 7 modules inherited from the CI shell.
	const { stdout } = await promisify(execFile)(
		'powershell.exe',
		[
			'-NoProfile',
			'-NonInteractive',
			'-Command',
			`$ErrorActionPreference = 'Stop'
$env:PSModulePath = [System.IO.Path]::Combine($PSHOME, 'Modules')
${script}`
		],
		{
			env: { ...process.env, KEEPPEEK_ARCHIVE_FIXTURE_ROOT: root },
			windowsHide: true,
			timeout: 10_000,
			maxBuffer
		}
	);
	return stdout;
}

async function privateArchiveDirectory(root: string, directory: string) {
	if (resolve(root) !== resolve(directory, 'fourth-tier-archive'))
		throw new Error('Archive directory must be the generated fixture child.');
	await mkdir(root, { mode: 0o700 });
	if (process.platform !== 'win32') return;
	const evidence = await archiveAclEvidence(
		root,
		`
$archiveBefore = Get-Acl -LiteralPath $env:KEEPPEEK_ARCHIVE_FIXTURE_ROOT
$archiveOwner = [System.Security.Principal.WindowsIdentity]::GetCurrent().User
$archiveAcl = [System.Security.AccessControl.DirectorySecurity]::new()
$archiveAcl.SetOwner($archiveOwner)
$archiveAcl.SetAccessRuleProtection($true, $false)
$archiveAcl.AddAccessRule([System.Security.AccessControl.FileSystemAccessRule]::new($archiveOwner, 'FullControl', 'ContainerInherit,ObjectInherit', 'None', 'Allow'))
Set-Acl -LiteralPath $env:KEEPPEEK_ARCHIVE_FIXTURE_ROOT -AclObject $archiveAcl
@{before = $archiveBefore.Sddl; after = (Get-Acl -LiteralPath $env:KEEPPEEK_ARCHIVE_FIXTURE_ROOT).Sddl} | ConvertTo-Json`,
		16_384
	);
	await writeFile(resolve(directory, 'archive-directory-acl.json'), evidence);
}

async function preserveFixture(server: ChildProcess, directory: string, destination: string) {
	await stop(server);
	if (process.platform === 'win32') {
		const evidence = await archiveAclEvidence(
			directory,
			`Get-ChildItem -LiteralPath $env:KEEPPEEK_ARCHIVE_FIXTURE_ROOT -Directory -Recurse | ForEach-Object { $fixtureAcl = Get-Acl -LiteralPath $_.FullName; @{path = $_.FullName; owner = $fixtureAcl.Owner; sddl = $fixtureAcl.Sddl; protected = $fixtureAcl.AreAccessRulesProtected} } | ConvertTo-Json`,
			65_536
		);
		await writeFile(resolve(directory, 'fixture-directory-acls.json'), evidence);
	}
	await cp(directory, destination, {
		recursive: true,
		filter: (source) => !/(?:secrets\.toml|\.(?:mp4|tmp|jpg|png))$/i.test(source)
	});
}

export async function startHomeAssistantServer(origin: string, options: FixtureOptions = {}) {
	const extension = process.platform === 'win32' ? '.exe' : '';
	const binary = (name: string) =>
		resolve(options.releaseDirectory ?? resolveReleaseRoot(repositoryRoot), `${name}${extension}`);
	await Promise.all([access(binary('keeppeek')), access(binary('test_camera'))]);
	const parent = process.platform === 'win32' ? tmpdir() : resolve(repositoryRoot, 'target');
	const directory = await mkdtemp(resolve(parent, 'home-assistant-e2e-'));
	const children: ChildProcess[] = [];
	const close = async () => {
		await Promise.all(children.map(stop));
		await rm(directory, { recursive: true, force: true });
	};
	let log = '';
	const captureLog = (chunk: Buffer) => {
		log = (log + chunk.toString()).slice(-16_384);
	};
	const sanitizedLog = () =>
		[...cardTestKeys, cardAdminKey].reduce(
			(text, key) => text.replaceAll(key, '[redacted]'),
			log.replaceAll('test:test@', '[redacted]@')
		);

	try {
		const port = await availablePort();
		const { configPath, archive, calibration, secondCalibration, speakerObservation } =
			await prepareFixture(
				binary('test_camera'),
				directory,
				origin,
				port,
				children,
				options,
				captureLog
			);
		const url = `http://127.0.0.1:${port}`;
		const launch = () =>
			startFixtureRecorder({
				binary: binary('keeppeek'),
				configPath,
				directory,
				url,
				children,
				onLog: captureLog
			});
		let server = await launch();
		return {
			url,
			backendProcessId: () => server.pid,
			...archive,
			calibration,
			secondCalibration,
			speakerObservation,
			close,
			preserveArchiveEvidence: (destination: string) =>
				preserveFixture(server, directory, destination),
			restart: async () => {
				await stop(server);
				server = await launch();
			},
			logs: sanitizedLog
		};
	} catch (error) {
		await close();
		const evidence = sanitizedLog();
		if (options.hikvisionSpeaker && evidence) {
			throw new Error(`The Hikvision recorder fixture could not start.\n${evidence}`, {
				cause: error
			});
		}
		throw error;
	}
}

async function seedComparisonStreams(
	binary: string,
	directory: string,
	configPath: string,
	sourceIds: readonly string[]
) {
	// The four-camera case starts just before the same UTC boundary on every run.
	const reviewBoundary = Math.floor(Date.now() / 60_000) * 60_000 - 120_000;
	for (const [index, id] of sourceIds.entries()) {
		const ageSeconds =
			sourceIds.length === 4
				? Math.round((Date.now() - reviewBoundary) / 1_000) + (index === 1 ? 5 : 15)
				: index === 1
					? 110
					: 120;
		await promisify(execFile)(
			binary,
			[
				'seed-recording',
				'--source',
				resolve(repositoryRoot, 'crates/test-camera/testdata/cc-4k-640x360-h264.mp4'),
				'--config',
				configPath,
				'--stream-id',
				id + '/sub',
				'--duration-seconds',
				'40',
				'--age-seconds',
				String(ageSeconds)
			],
			{
				cwd: directory,
				maxBuffer: 64 * 1024,
				windowsHide: true,
				timeout: 30_000,
				killSignal: 'SIGKILL'
			}
		);
	}
}

async function prepareFixture(
	binary: string,
	directory: string,
	origin: string,
	port: number,
	children: ChildProcess[],
	options: FixtureOptions,
	onLog: (chunk: Buffer) => void
) {
	if (
		[options.archiveFixture, options.calibrationFixture, options.reviewFixture].filter(Boolean)
			.length > 1
	) {
		throw new Error('Recording seed modes must use separate fixtures.');
	}
	const sourceIds = options.reviewFixture === 'four' ? reviewSourceIds : cardSourceIds;
	let configurations: string[];
	let speakerObservation: (() => Promise<SpeakerObservation>) | undefined;
	if (options.hikvisionSpeaker) {
		const media = resolve(repositoryRoot, 'crates/test-camera/testdata/cc-4k-640x360-h264.mp4');
		const camera = spawn(binary, ['hikvision', '--media', media, '--speaker-observations'], {
			stdio: ['pipe', 'pipe', 'pipe'],
			windowsHide: true
		});
		camera.stderr.on('data', onLog);
		children.push(camera);
		await once(camera, 'spawn');
		configurations = [await cameraConfig(camera)];
		speakerObservation = () => observeSpeaker(camera);
	} else {
		const mediaSelector =
			options.reviewFixture === 'mixed-codec'
				? (index: number) =>
						resolve(
							repositoryRoot,
							index === 1
								? 'crates/test-camera/testdata/cc-4k-640x360-h265.mp4'
								: 'crates/test-camera/testdata/cc-4k-640x360-h264.mp4'
						)
				: options.frameStepMedia;
		configurations = await fixtureCameras(
			binary,
			children,
			Boolean(
				options.archiveFixture ||
				options.calibrationFixture ||
				options.reviewFixture ||
				options.frameStepMedia
			),
			sourceIds,
			mediaSelector
		);
	}
	const configPath = await writeFixtureConfiguration({
		directory,
		origin,
		port,
		configurations,
		...options
	});
	if (options.reviewFixture && options.reviewFixture !== 'mixed-codec')
		await seedComparisonStreams(binary, directory, configPath, sourceIds);
	const archive = await prepareArchiveFixture(
		binary,
		directory,
		configPath,
		children,
		options.archiveFixture ?? false
	);
	const calibration = options.calibrationFixture
		? await seedCalibrationRecording(
				binary,
				directory,
				configPath,
				cardSourceIds[0],
				options.calibrationFixture.mediaPath
			)
		: undefined;
	const secondCalibration = options.calibrationFixture?.bothCameras
		? await seedCalibrationRecording(
				binary,
				directory,
				configPath,
				cardSourceIds[1],
				options.calibrationFixture.mediaPath
			)
		: undefined;
	return { configPath, archive, calibration, secondCalibration, speakerObservation };
}
