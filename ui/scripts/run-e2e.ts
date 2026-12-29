import { spawnSync } from 'node:child_process';
import { existsSync } from 'node:fs';
import { join, resolve } from 'node:path';
import { discoverE2eSpecs, parseShardOption, partitionE2eSpecs } from './e2e-shards';
import { resolveCargoTargetRoot } from './release-target';

const repositoryRoot = resolve(import.meta.dirname, '../..');
const uiRoot = resolve(repositoryRoot, 'ui');
const executableExtension = process.platform === 'win32' ? '.exe' : '';
const executable = process.env.KEEPPEEK_AUTH_E2E_BINARY ?? buildAuthenticationFixture();
if (!existsSync(executable)) throw new Error('Authentication fixture executable is missing.');

const rawArguments = process.argv.slice(2);
if (rawArguments[0] === '--') rawArguments.shift();
const playwrightArguments = applyBalancedSharding(rawArguments);

const child = spawnSync(
	'bun',
	['x', '--no-install', 'playwright', 'test', ...playwrightArguments],
	{
		cwd: uiRoot,
		env: { ...process.env, KEEPPEEK_AUTH_E2E_BINARY: executable },
		stdio: 'inherit',
		windowsHide: true
	}
);
if (child.error) throw child.error;
process.exit(child.status ?? 1);

function applyBalancedSharding(args: readonly string[]): string[] {
	const shard = parseShardOption(args);
	if (!shard) return [...args];
	const hasExplicitSpec = shard.remaining.some((arg) => !arg.startsWith('-'));
	if (hasExplicitSpec) return [...args];
	const specs = discoverE2eSpecs(resolve(uiRoot, 'e2e'));
	const assigned = partitionE2eSpecs(specs, shard.shardIndex, shard.shardTotal);
	return [...shard.remaining, ...assigned.map((spec) => `e2e/${spec}`)];
}

function buildAuthenticationFixture(): string {
	const features =
		process.platform === 'darwin' ? 'auth-e2e-fixture,macos-test-aws-crypto' : 'auth-e2e-fixture';
	const env = { ...process.env };
	const prebuiltUi = resolve(uiRoot, 'build');
	if (!env.KEEPPEEK_PREBUILT_UI_DIR && existsSync(join(prebuiltUi, 'index.html'))) {
		env.KEEPPEEK_PREBUILT_UI_DIR = prebuiltUi;
	}
	const build = spawnSync(
		'cargo',
		['build', '--locked', '--example', 'authentication_browser_fixture', '--features', features],
		{
			cwd: repositoryRoot,
			env,
			timeout: 15 * 60 * 1000,
			windowsHide: true,
			stdio: 'inherit'
		}
	);
	if (build.error) throw build.error;
	if (build.status !== 0) throw new Error('Authentication fixture compilation failed.');
	return join(
		resolveCargoTargetRoot(repositoryRoot),
		'debug',
		'examples',
		`authentication_browser_fixture${executableExtension}`
	);
}
