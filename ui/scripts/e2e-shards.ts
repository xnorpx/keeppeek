import { readdirSync } from 'node:fs';
import path from 'node:path';

export const IGNORED_E2E_SPECS = new Set(['external-analysis-conformance.e2e.ts']);

// Measured PR #726 spec weights (seconds) keep LPT shard totals balanced.
export const E2E_SPEC_WEIGHTS: Readonly<Record<string, number>> = {
	'synchronized-recordings.e2e.ts': 93,
	'exact-frame-step.e2e.ts': 73,
	'local-archive.e2e.ts': 69,
	'keep-timeline.e2e.ts': 56,
	'settings.e2e.ts': 47,
	'camera.e2e.ts': 43,
	'peek-wall.e2e.ts': 43,
	'add-camera.e2e.ts': 40,
	'mobile-keep.e2e.ts': 40,
	'events.e2e.ts': 35,
	'state-store.e2e.ts': 33,
	'dashboard.e2e.ts': 31,
	'runtime-profiles.e2e.ts': 31,
	'keep-export.e2e.ts': 30,
	'peek-layout.e2e.ts': 26,
	'guest-range-https.e2e.ts': 26,
	'keyboard.e2e.ts': 25,
	'digital-zoom.e2e.ts': 24,
	'recorded-audio.e2e.ts': 23,
	'recording-links.e2e.ts': 23,
	'recorded-comparison-accessibility.e2e.ts': 21,
	'health.e2e.ts': 19,
	'home-assistant.e2e.ts': 18,
	'external-authentication.e2e.ts': 18,
	'guest-export-https.e2e.ts': 14,
	'logging.e2e.ts': 13,
	'peek-live.e2e.ts': 12,
	'display-timezone.e2e.ts': 12,
	'shell.e2e.ts': 11,
	'event-workflow.e2e.ts': 11,
	'settings-notifications.e2e.ts': 11,
	'configuration.e2e.ts': 10
};

const DEFAULT_SPEC_WEIGHT = 5;

export function discoverE2eSpecs(e2eDirectory: string): string[] {
	const files: string[] = [];
	const walk = (directory: string, prefix: string): void => {
		const entries = readdirSync(directory, { withFileTypes: true }).sort((left, right) =>
			left.name.localeCompare(right.name)
		);
		for (const entry of entries) {
			const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
			if (entry.isDirectory()) {
				walk(path.join(directory, entry.name), relative);
				continue;
			}
			if (
				entry.isFile() &&
				/\.e2e\.(?:ts|js)$/.test(entry.name) &&
				!IGNORED_E2E_SPECS.has(relative)
			) {
				files.push(relative);
			}
		}
	};
	walk(e2eDirectory, '');
	return files;
}

export function partitionE2eSpecs(
	specs: readonly string[],
	shardIndex: number,
	shardTotal: number,
	weights: Readonly<Record<string, number>> = E2E_SPEC_WEIGHTS
): string[] {
	if (!Number.isInteger(shardTotal) || shardTotal < 1 || shardTotal > 64) {
		throw new Error(`Invalid shard total: ${shardTotal}`);
	}
	if (!Number.isInteger(shardIndex) || shardIndex < 1 || shardIndex > shardTotal) {
		throw new Error(`Invalid shard index ${shardIndex} for ${shardTotal} shards`);
	}
	const sorted = [...specs].sort((left, right) => {
		const delta = (weights[right] ?? DEFAULT_SPEC_WEIGHT) - (weights[left] ?? DEFAULT_SPEC_WEIGHT);
		return delta !== 0 ? delta : left.localeCompare(right);
	});
	const buckets: string[][] = Array.from({ length: shardTotal }, () => []);
	const loads = Array.from<number>({ length: shardTotal }).fill(0);
	for (const spec of sorted) {
		let target = 0;
		for (let index = 1; index < shardTotal; index++) {
			if (loads[index]! < loads[target]!) target = index;
		}
		buckets[target]!.push(spec);
		loads[target] = loads[target]! + (weights[spec] ?? DEFAULT_SPEC_WEIGHT);
	}
	return buckets[shardIndex - 1]!;
}

export function parseShardOption(
	args: readonly string[]
): { shardIndex: number; shardTotal: number; remaining: string[] } | null {
	for (let index = 0; index < args.length; index++) {
		const arg = args[index]!;
		let raw: string | undefined;
		let consume = 0;
		if (arg.startsWith('--shard=')) {
			raw = arg.slice('--shard='.length);
			consume = 1;
		} else if (arg === '--shard' && index + 1 < args.length) {
			raw = args[index + 1];
			consume = 2;
		}
		if (raw === undefined) continue;
		const match = /^(\d+)\/(\d+)$/.exec(raw);
		if (!match) throw new Error(`Invalid --shard value: ${raw}`);
		const remaining = [...args.slice(0, index), ...args.slice(index + consume)];
		return {
			shardIndex: Number(match[1]),
			shardTotal: Number(match[2]),
			remaining
		};
	}
	return null;
}
