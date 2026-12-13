import { describe, expect, it } from 'vitest';
import {
	STORAGE_PROFILES,
	estimateShortTermRamBytes,
	matchStorageProfile
} from '$lib/storage-profiles';

describe('storage buffering profiles', () => {
	it('matches each built-in profile unambiguously by its runtime writer fields', () => {
		for (const profile of STORAGE_PROFILES) {
			expect(matchStorageProfile(profile.settings)).toBe(profile.id);
		}
	});

	it('returns custom when any field diverges from built-in presets', () => {
		const balanced = STORAGE_PROFILES.find((profile) => profile.id === 'balanced')!;
		expect(
			matchStorageProfile({
				...balanced.settings,
				flush_interval_secs: balanced.settings.flush_interval_secs + 15
			})
		).toBe('custom');
	});

	it('estimates zero RAM for direct-write profiles and clamps buffered estimates by the cap', () => {
		expect(estimateShortTermRamBytes(86_400_000_000, 0, 0, 0)).toBe(0);
		expect(estimateShortTermRamBytes(0, 60, 30, 268_435_456)).toBeNull();
		// 1 MB/s (86.4 GB/day) over 60 s + 30 s peak = 90 MB, below 256 MiB cap.
		expect(estimateShortTermRamBytes(86_400_000_000, 60, 30, 268_435_456)).toBe(90_000_000);
		// 10 MB/s over 300 s + 180 s peak = 4.8 GB, clamped to 1 GiB cap.
		expect(estimateShortTermRamBytes(864_000_000_000, 300, 180, 1_073_741_824)).toBe(1_073_741_824);
	});
});
