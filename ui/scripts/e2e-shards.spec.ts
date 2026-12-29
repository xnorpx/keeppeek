import { describe, expect, it } from 'bun:test';
import { resolve } from 'node:path';
import {
	discoverE2eSpecs,
	E2E_SPEC_WEIGHTS,
	parseShardOption,
	partitionE2eSpecs
} from './e2e-shards';

describe('e2e-shards', () => {
	const e2eDir = resolve(import.meta.dir, '../e2e');

	it('covers every non-ignored E2E spec exactly once across all shards', () => {
		const specs = discoverE2eSpecs(e2eDir);
		expect(specs.length).toBeGreaterThan(50);
		expect(specs).not.toContain('external-analysis-conformance.e2e.ts');

		const seen: string[] = [];
		const weights: number[] = [];
		for (let shard = 1; shard <= 4; shard++) {
			const assigned = partitionE2eSpecs(specs, shard, 4);
			expect(assigned.length).toBeGreaterThan(0);
			seen.push(...assigned);
			weights.push(assigned.reduce((sum, spec) => sum + (E2E_SPEC_WEIGHTS[spec] ?? 5), 0));
		}

		expect(seen.length).toBe(specs.length);
		expect(new Set(seen).size).toBe(specs.length);
		expect(seen.toSorted()).toEqual(specs.toSorted());
		expect(Math.max(...weights) - Math.min(...weights)).toBeLessThanOrEqual(15);
	});

	it('parses both --shard=k/n and --shard k/n forms cleanly', () => {
		expect(parseShardOption(['--shard=2/4', '--reporter=list'])).toEqual({
			shardIndex: 2,
			shardTotal: 4,
			remaining: ['--reporter=list']
		});
		expect(parseShardOption(['--shard', '3/4'])).toEqual({
			shardIndex: 3,
			shardTotal: 4,
			remaining: []
		});
		expect(parseShardOption(['e2e/camera.e2e.ts'])).toBeNull();
	});

	it('rejects out-of-range shard indices', () => {
		expect(() => partitionE2eSpecs(['a.e2e.ts'], 0, 4)).toThrow();
		expect(() => partitionE2eSpecs(['a.e2e.ts'], 5, 4)).toThrow();
		expect(() => partitionE2eSpecs(['a.e2e.ts'], 1, 0)).toThrow();
	});
});
