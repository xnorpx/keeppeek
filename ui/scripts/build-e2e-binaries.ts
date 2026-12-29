import { existsSync } from 'node:fs';
import path from 'node:path';
import { resolveCargoTargetRoot, resolveReleaseRoot } from './release-target';

const repositoryRoot = path.resolve(import.meta.dir, '../..');
const uiRoot = path.resolve(repositoryRoot, 'ui');
const executableExtension = process.platform === 'win32' ? '.exe' : '';
const releaseRoot = resolveReleaseRoot(repositoryRoot);
const mixedCodecFixtureRoot = path.join(resolveCargoTargetRoot(repositoryRoot), 'e2e-mixed-codec');
const keeppeekFeatures =
	process.platform === 'darwin' ? ['--features', 'keeppeek/macos-test-aws-crypto'] : [];

const prebuiltUiDir = await ensurePrebuiltUi();
// ponytail: opt-level=1 and strip=none cut E2E release compile time while preserving real-time media speed.
const cargoEnv: Record<string, string | undefined> = {
	...process.env,
	KEEPPEEK_PREBUILT_UI_DIR: prebuiltUiDir,
	CARGO_PROFILE_RELEASE_OPT_LEVEL: process.env.CARGO_PROFILE_RELEASE_OPT_LEVEL ?? '1',
	CARGO_PROFILE_RELEASE_STRIP: process.env.CARGO_PROFILE_RELEASE_STRIP ?? 'none'
};

await runCargo([
	'build',
	'--locked',
	'--release',
	'-p',
	'keeppeek',
	'-p',
	'test-camera',
	'--bin',
	'keeppeek',
	'--bin',
	'test_camera',
	...keeppeekFeatures
]);

for (const binaryName of ['keeppeek', 'test_camera']) {
	const requiredPath = binaryPath(binaryName);
	if (!existsSync(requiredPath)) throw new Error(`Cargo did not produce ${requiredPath}`);
}

await runCargo([
	'run',
	'--locked',
	'--release',
	'-p',
	'mp4',
	'--example',
	'mixed_gop_fixture',
	'--',
	path.join(repositoryRoot, 'crates/test-camera/testdata/cc-4k-640x360-h264.mp4'),
	path.join(repositoryRoot, 'crates/test-camera/testdata/cc-4k-3840x2160-h264.mp4'),
	path.join(repositoryRoot, 'crates/test-camera/testdata/cc-4k-640x360-h265.mp4'),
	mixedCodecFixtureRoot
]);

console.log(`Release E2E binaries are ready in ${releaseRoot}`);

function binaryPath(binaryName: string): string {
	return path.join(releaseRoot, `${binaryName}${executableExtension}`);
}

async function ensurePrebuiltUi(): Promise<string> {
	const configured = process.env.KEEPPEEK_PREBUILT_UI_DIR?.trim();
	if (configured) return path.resolve(repositoryRoot, configured);
	const defaultBuildDir = path.join(uiRoot, 'build');
	const child = Bun.spawn(['bun', 'run', 'build'], {
		cwd: uiRoot,
		stdin: 'inherit',
		stdout: 'inherit',
		stderr: 'inherit'
	});
	const exitCode = await child.exited;
	if (exitCode !== 0) throw new Error(`bun run build exited with ${exitCode}`);
	if (!existsSync(path.join(defaultBuildDir, 'index.html'))) {
		throw new Error(`UI build did not produce ${path.join(defaultBuildDir, 'index.html')}`);
	}
	return defaultBuildDir;
}

async function runCargo(arguments_: string[]): Promise<void> {
	const child = Bun.spawn(['cargo', ...arguments_], {
		cwd: repositoryRoot,
		env: cargoEnv,
		stdin: 'inherit',
		stdout: 'inherit',
		stderr: 'inherit'
	});
	const exitCode = await child.exited;
	if (exitCode !== 0) throw new Error(`cargo ${arguments_.join(' ')} exited with ${exitCode}`);
}
