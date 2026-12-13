export type StorageProfileId = 'low-memory' | 'balanced' | 'low-disk-writes' | 'high-durability';
export type StorageProfileChoice = StorageProfileId | 'custom';

export type StorageProfileSettings = {
	short_term_secs: number;
	medium_term_secs: number;
	flush_interval_secs: number;
	write_buffer_bytes: number;
	short_term_max_bytes: number;
	pre_recording_stream_max_bytes: number;
	pre_recording_global_max_bytes: number;
};

export type RuntimeStorageProfileInput = Omit<StorageProfileSettings, 'short_term_max_bytes'>;

export type StorageProfileDefinition = {
	id: StorageProfileId;
	label: string;
	tagline: string;
	hardwareFit: string;
	ramTradeoff: string;
	diskTradeoff: string;
	crashWindow: string;
	settings: StorageProfileSettings;
};

const KIB = 1_024;
const MIB = 1_024 * KIB;
const GIB = 1_024 * MIB;

export const STORAGE_PROFILES: readonly StorageProfileDefinition[] = [
	{
		id: 'low-memory',
		label: 'Low memory',
		tagline: 'Minimize RAM footprint',
		hardwareFit: 'Raspberry Pi, small containers, many cameras',
		ramTradeoff: 'Lowest (~0 B idle buffer; 64 MiB pre-roll cap)',
		diskTradeoff: 'Highest write frequency (1 GOP per keyframe)',
		crashWindow: '~1 GOP (2–4 s)',
		settings: {
			short_term_secs: 0,
			medium_term_secs: 900,
			flush_interval_secs: 0,
			write_buffer_bytes: 64 * KIB,
			short_term_max_bytes: 0,
			pre_recording_stream_max_bytes: 16 * MIB,
			pre_recording_global_max_bytes: 64 * MIB
		}
	},
	{
		id: 'balanced',
		label: 'Balanced',
		tagline: 'Moderate RAM and batched disk writes',
		hardwareFit: 'Home servers, desktops, mini-PCs with SSD/NVMe',
		ramTradeoff: 'Moderate (60 s buffer, capped at 256 MiB)',
		diskTradeoff: 'Batched every 30 s (~10–15x fewer commits)',
		crashWindow: 'Up to 60–90 s idle',
		settings: {
			short_term_secs: 60,
			medium_term_secs: 1_800,
			flush_interval_secs: 30,
			write_buffer_bytes: 256 * KIB,
			short_term_max_bytes: 256 * MIB,
			pre_recording_stream_max_bytes: 64 * MIB,
			pre_recording_global_max_bytes: 256 * MIB
		}
	},
	{
		id: 'low-disk-writes',
		label: 'Low disk writes',
		tagline: 'Minimize flash wear and disk wakeups',
		hardwareFit: 'MicroSD cards, consumer QLC SSDs, USB flash, NAS/HDD',
		ramTradeoff: 'High (5 min buffer, capped at 1 GiB)',
		diskTradeoff: 'Batched every 3 min (~45–90x fewer commits)',
		crashWindow: 'Up to 5–8 min idle',
		settings: {
			short_term_secs: 300,
			medium_term_secs: 3_600,
			flush_interval_secs: 180,
			write_buffer_bytes: MIB,
			short_term_max_bytes: GIB,
			pre_recording_stream_max_bytes: 64 * MIB,
			pre_recording_global_max_bytes: 256 * MIB
		}
	},
	{
		id: 'high-durability',
		label: 'High durability',
		tagline: 'Minimize crash-loss window with full pre-roll',
		hardwareFit: 'Security NVR without UPS on reliable SSD/NVMe',
		ramTradeoff: 'Low (~0 B idle buffer; full 256 MiB pre-roll cap)',
		diskTradeoff: 'Highest write frequency + 10 min finalization',
		crashWindow: '~1 GOP (2–4 s)',
		settings: {
			short_term_secs: 0,
			medium_term_secs: 600,
			flush_interval_secs: 0,
			write_buffer_bytes: 256 * KIB,
			short_term_max_bytes: 0,
			pre_recording_stream_max_bytes: 64 * MIB,
			pre_recording_global_max_bytes: 256 * MIB
		}
	}
];

export function matchStorageProfile(input: RuntimeStorageProfileInput): StorageProfileChoice {
	const found = STORAGE_PROFILES.find((profile) => {
		const preset = profile.settings;
		return (
			preset.short_term_secs === input.short_term_secs &&
			preset.medium_term_secs === input.medium_term_secs &&
			preset.flush_interval_secs === input.flush_interval_secs &&
			preset.write_buffer_bytes === input.write_buffer_bytes &&
			preset.pre_recording_stream_max_bytes === input.pre_recording_stream_max_bytes &&
			preset.pre_recording_global_max_bytes === input.pre_recording_global_max_bytes
		);
	});
	return found ? found.id : 'custom';
}

export function estimateShortTermRamBytes(
	bytesPerDay: number,
	shortTermSecs: number,
	flushIntervalSecs: number,
	shortTermMaxBytes: number
): number | null {
	if (shortTermSecs === 0 && flushIntervalSecs === 0) return 0;
	if (!Number.isFinite(bytesPerDay) || bytesPerDay <= 0) return null;
	const peakSeconds = Math.max(0, shortTermSecs) + Math.max(0, flushIntervalSecs);
	const rawBytes = (bytesPerDay / 86_400) * peakSeconds;
	const bounded = shortTermMaxBytes > 0 ? Math.min(rawBytes, shortTermMaxBytes) : rawBytes;
	return Math.round(bounded);
}
