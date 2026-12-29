import { spawn } from 'node:child_process';
import { availableParallelism } from 'node:os';
import { resolve } from 'node:path';

type CheckTask = {
	name: string;
	command: string[];
};

const uiRoot = resolve(import.meta.dirname, '..');

// Disjoint globs partition "." so every file in ui/ is checked once across parallel workers.
const prettierChunks: CheckTask[] = [
	{
		name: 'format:check (components)',
		command: ['bun', 'x', '--no-install', 'prettier', '--check', 'src/lib/components']
	},
	{
		name: 'format:check (routes)',
		command: ['bun', 'x', '--no-install', 'prettier', '--check', 'src/routes']
	},
	{
		name: 'format:check (lib)',
		command: [
			'bun',
			'x',
			'--no-install',
			'prettier',
			'--check',
			'src/lib',
			'!src/lib/components/**'
		]
	},
	{
		name: 'format:check (e2e)',
		command: ['bun', 'x', '--no-install', 'prettier', '--check', 'e2e']
	},
	{
		name: 'format:check (root)',
		command: [
			'bun',
			'x',
			'--no-install',
			'prettier',
			'--check',
			'.',
			'!src/lib/**',
			'!src/routes/**',
			'!e2e/**'
		]
	}
];

const staticTasks: CheckTask[] = [
	{
		name: 'check',
		command: [
			'bun',
			'x',
			'--no-install',
			'svelte-check',
			'--tsconfig',
			'./tsconfig.json',
			'--fail-on-warnings',
			'--tsgo'
		]
	},
	...prettierChunks,
	{ name: 'format:markdown:check', command: ['bun', 'run', 'format:markdown:check'] },
	{ name: 'lint', command: ['bun', 'run', 'lint'] },
	{ name: 'paper:check', command: ['bun', 'run', 'paper:check'] },
	{ name: 'paper:typecheck', command: ['bun', 'run', 'paper:typecheck'] },
	{ name: 'demo:typecheck', command: ['bun', 'run', 'demo:typecheck'] },
	{ name: 'demo:check', command: ['bun', 'run', 'demo:check'] },
	{ name: 'registry:check', command: ['bun', 'run', 'registry:check'] },
	{ name: 'visual:harness:check', command: ['bun', 'run', 'visual:harness:check'] },
	{
		name: 'e2e:tsc',
		command: ['bun', 'x', '--no-install', 'tsc', '--noEmit', '--project', './e2e/tsconfig.json']
	},
	{ name: 'check:e2e-runner', command: ['bun', 'run', 'check:e2e-runner'] },
	{
		name: 'check:home-assistant-container',
		command: ['bun', 'run', 'check:home-assistant-container']
	},
	{ name: 'check:playback-performance', command: ['bun', 'run', 'check:playback-performance'] }
];

function runCommand(task: CheckTask): Promise<{
	name: string;
	exitCode: number;
	durationMs: number;
	output: string;
}> {
	const started = performance.now();
	return new Promise((resolveResult) => {
		const [executable, ...args] = task.command;
		const child = spawn(executable!, args, {
			cwd: uiRoot,
			stdio: ['ignore', 'pipe', 'pipe'],
			windowsHide: true
		});
		const chunks: string[] = [];
		child.stdout.on('data', (chunk: Buffer) => chunks.push(chunk.toString('utf8')));
		child.stderr.on('data', (chunk: Buffer) => chunks.push(chunk.toString('utf8')));
		child.on('error', (error) => {
			resolveResult({
				name: task.name,
				exitCode: 1,
				durationMs: performance.now() - started,
				output: error.message
			});
		});
		child.on('close', (code) => {
			resolveResult({
				name: task.name,
				exitCode: code ?? 1,
				durationMs: performance.now() - started,
				output: chunks.join('').trim()
			});
		});
	});
}

// Run svelte-kit sync once before concurrent typecheck and lint tasks read .svelte-kit.
const syncResult = await runCommand({
	name: 'svelte-kit sync',
	command: ['bun', 'x', '--no-install', 'svelte-kit', 'sync']
});
if (syncResult.exitCode !== 0) {
	if (syncResult.output) process.stderr.write(`${syncResult.output}\n`);
	process.exit(syncResult.exitCode);
}

const concurrency = Math.max(2, Math.min(6, availableParallelism()));
const queue = [...staticTasks];
const results: Awaited<ReturnType<typeof runCommand>>[] = [];

async function worker(): Promise<void> {
	while (queue.length > 0) {
		const task = queue.shift();
		if (!task) return;
		results.push(await runCommand(task));
	}
}

const started = performance.now();
await Promise.all(Array.from({ length: concurrency }, () => worker()));
const totalSeconds = ((performance.now() - started) / 1000).toFixed(2);

const failed = results.filter((result) => result.exitCode !== 0);
for (const result of failed) {
	process.stderr.write(
		`\n[quality:static] FAILED ${result.name} (exit ${result.exitCode}, ${(result.durationMs / 1000).toFixed(2)}s)\n${result.output}\n`
	);
}

if (failed.length > 0) {
	process.exit(1);
}

console.log(`quality:static passed (${results.length} checks in ${totalSeconds}s)`);
