<script lang="ts">
	import type { DoorbellCapabilityFlags } from '$lib/stream-peer.svelte';
	import {
		HardwiredChimeType,
		type ChimeSettingsResult,
		type DoorbellSettingsResult
	} from '$lib/proto/webrtc_pb';

	type DoorbellSettingsUpdate = {
		autoReply?: { enabled: boolean; fileId: string; timeoutSecs: number };
		talkAndReplyVolume?: number;
		visitorVolume?: number;
		speakerVolume?: number;
		buttonSoundEnabled?: boolean;
		indicatorLedEnabled?: boolean;
	};

	type ChimeSettingsUpdate = {
		chimeId?: string;
		volume?: number;
		ledEnabled?: boolean;
		silentSecs?: number;
		hardwiredChimeType?: HardwiredChimeType;
	};

	type Props = {
		cameraId: string;
		capabilities: DoorbellCapabilityFlags;
		quickReplies: ReadonlyArray<{ id: string; label: string }>;
		chimes: ReadonlyArray<{ id: string; label: string }>;
		canEdit: boolean;
		ongetdoorbell: (sourceId: string) => Promise<DoorbellSettingsResult>;
		onsetdoorbell: (
			sourceId: string,
			update: DoorbellSettingsUpdate
		) => Promise<DoorbellSettingsResult>;
		ongetchime: (sourceId: string, chimeId?: string) => Promise<ChimeSettingsResult>;
		onsetchime: (sourceId: string, update: ChimeSettingsUpdate) => Promise<ChimeSettingsResult>;
	};

	let {
		cameraId,
		capabilities,
		quickReplies,
		chimes,
		canEdit,
		ongetdoorbell,
		onsetdoorbell,
		ongetchime,
		onsetchime
	}: Props = $props();

	let loading = $state(false);
	let saving = $state(false);
	let error = $state<string | null>(null);
	let statusMessage = $state<string | null>(null);
	let loadedCameraId = $state<string | null>(null);

	let autoReplyEnabled = $state(false);
	let autoReplyFileId = $state('1');
	let autoReplyTimeoutSecs = $state(10);
	let talkAndReplyVolume = $state(70);
	let visitorVolume = $state(80);
	let speakerVolume = $state(75);
	let buttonSoundEnabled = $state(true);
	let indicatorLedEnabled = $state(true);

	let selectedChimeId = $state('');
	let chimeVolume = $state(3);
	let chimeLedEnabled = $state(true);
	let chimeSilentSecs = $state(0);
	let hardwiredType = $state<HardwiredChimeType>(HardwiredChimeType.UNSPECIFIED);

	let hasDoorbellFields = $derived(
		capabilities.autoReply ||
			capabilities.doorbellVolumes ||
			capabilities.buttonSound ||
			capabilities.doorbellLed
	);
	let hasChimeFields = $derived(capabilities.chimeSettings || capabilities.hardwiredChime);

	function applyDoorbellResult(result: DoorbellSettingsResult): void {
		if (result.autoReply) {
			autoReplyEnabled = result.autoReply.enabled;
			autoReplyFileId = result.autoReply.fileId;
			autoReplyTimeoutSecs = result.autoReply.timeoutSecs;
		}
		if (result.talkAndReplyVolume !== undefined) {
			talkAndReplyVolume = result.talkAndReplyVolume;
		}
		if (result.visitorVolume !== undefined) {
			visitorVolume = result.visitorVolume;
		}
		if (result.speakerVolume !== undefined) {
			speakerVolume = result.speakerVolume;
		}
		if (result.buttonSoundEnabled !== undefined) {
			buttonSoundEnabled = result.buttonSoundEnabled;
		}
		if (result.indicatorLedEnabled !== undefined) {
			indicatorLedEnabled = result.indicatorLedEnabled;
		}
	}

	function applyChimeResult(result: ChimeSettingsResult): void {
		if (result.chimeId) {
			selectedChimeId = result.chimeId;
		}
		if (result.volume !== undefined) {
			chimeVolume = result.volume;
		}
		if (result.ledEnabled !== undefined) {
			chimeLedEnabled = result.ledEnabled;
		}
		if (result.silentSecs !== undefined) {
			chimeSilentSecs = result.silentSecs;
		}
		hardwiredType = result.hardwiredChimeType;
	}

	async function loadSettings(): Promise<void> {
		loading = true;
		error = null;
		statusMessage = null;
		try {
			const tasks: Promise<void>[] = [];
			if (hasDoorbellFields) {
				tasks.push(ongetdoorbell(cameraId).then(applyDoorbellResult));
			}
			if (hasChimeFields) {
				const chimeId = selectedChimeId || chimes[0]?.id;
				tasks.push(ongetchime(cameraId, chimeId).then(applyChimeResult));
			}
			await Promise.all(tasks);
			loadedCameraId = cameraId;
		} catch (caught) {
			error = caught instanceof Error ? caught.message : 'Unable to read doorbell settings.';
		} finally {
			loading = false;
		}
	}

	async function saveDoorbellSettings(): Promise<void> {
		saving = true;
		error = null;
		statusMessage = null;
		try {
			const update: DoorbellSettingsUpdate = {
				...(capabilities.autoReply
					? {
							autoReply: {
								enabled: autoReplyEnabled,
								fileId: autoReplyFileId,
								timeoutSecs: Math.max(0, Math.min(300, Math.round(autoReplyTimeoutSecs)))
							}
						}
					: {}),
				...(capabilities.doorbellVolumes
					? {
							talkAndReplyVolume: Math.max(0, Math.min(100, Math.round(talkAndReplyVolume))),
							visitorVolume: Math.max(0, Math.min(100, Math.round(visitorVolume))),
							speakerVolume: Math.max(0, Math.min(100, Math.round(speakerVolume)))
						}
					: {}),
				...(capabilities.buttonSound ? { buttonSoundEnabled } : {}),
				...(capabilities.doorbellLed ? { indicatorLedEnabled } : {})
			};
			const saved = await onsetdoorbell(cameraId, update);
			applyDoorbellResult(saved);
			statusMessage = 'Doorbell settings saved.';
		} catch (caught) {
			error = caught instanceof Error ? caught.message : 'Unable to save doorbell settings.';
		} finally {
			saving = false;
		}
	}

	async function saveChimeSettings(): Promise<void> {
		saving = true;
		error = null;
		statusMessage = null;
		try {
			const update: ChimeSettingsUpdate = {
				...(selectedChimeId ? { chimeId: selectedChimeId } : {}),
				...(capabilities.chimeSettings
					? {
							volume: Math.max(0, Math.min(4, Math.round(chimeVolume))),
							ledEnabled: chimeLedEnabled,
							silentSecs: Math.max(0, Math.min(43_200, Math.round(chimeSilentSecs)))
						}
					: {}),
				...(capabilities.hardwiredChime && hardwiredType !== HardwiredChimeType.UNSPECIFIED
					? { hardwiredChimeType: hardwiredType }
					: {})
			};
			const saved = await onsetchime(cameraId, update);
			applyChimeResult(saved);
			statusMessage = 'Chime settings saved.';
		} catch (caught) {
			error = caught instanceof Error ? caught.message : 'Unable to save chime settings.';
		} finally {
			saving = false;
		}
	}
</script>

<div class="rounded-sm border border-hairline bg-raised p-3 text-xs">
	<div class="flex flex-wrap items-center justify-between gap-2">
		<div>
			<h3 class="font-medium">Doorbell & Chime Controls</h3>
			<p class="mt-0.5 text-[11px] text-text-muted">
				Best-effort Reolink doorbell/chime controls — not yet verified on physical doorbell
				hardware.
			</p>
		</div>
		<button
			type="button"
			class="rounded-sm border border-hairline-strong px-2.5 py-1 text-xs font-medium hover:bg-accent disabled:opacity-50"
			disabled={loading || saving}
			onclick={() => void loadSettings()}
		>
			{loading ? 'Loading...' : loadedCameraId === cameraId ? 'Refresh' : 'Load settings'}
		</button>
	</div>

	{#if error}
		<p role="alert" class="mt-2 text-destructive">{error}</p>
	{/if}
	{#if statusMessage}
		<p role="status" class="mt-2 text-healthy">{statusMessage}</p>
	{/if}

	{#if loadedCameraId === cameraId}
		<div class="mt-3 grid gap-4 sm:grid-cols-2">
			{#if hasDoorbellFields}
				<div class="space-y-2.5">
					{#if capabilities.doorbellVolumes}
						<label class="block space-y-1">
							<span class="text-text-muted">Talk / quick-reply volume (0–100)</span>
							<input
								type="number"
								min="0"
								max="100"
								disabled={!canEdit || saving}
								bind:value={talkAndReplyVolume}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
							/>
						</label>
						<label class="block space-y-1">
							<span class="text-text-muted">Visitor / button ring volume (0–100)</span>
							<input
								type="number"
								min="0"
								max="100"
								disabled={!canEdit || saving}
								bind:value={visitorVolume}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
							/>
						</label>
						<label class="block space-y-1">
							<span class="text-text-muted">Speaker volume (0–100)</span>
							<input
								type="number"
								min="0"
								max="100"
								disabled={!canEdit || saving}
								bind:value={speakerVolume}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
							/>
						</label>
					{/if}
					{#if capabilities.buttonSound}
						<label class="flex items-center gap-2">
							<input
								type="checkbox"
								disabled={!canEdit || saving}
								bind:checked={buttonSoundEnabled}
							/>
							<span>Local doorbell button sound</span>
						</label>
					{/if}
					{#if capabilities.doorbellLed}
						<label class="flex items-center gap-2">
							<input
								type="checkbox"
								disabled={!canEdit || saving}
								bind:checked={indicatorLedEnabled}
							/>
							<span>Doorbell indicator LED</span>
						</label>
					{/if}
					{#if capabilities.autoReply}
						<label class="flex items-center gap-2">
							<input
								type="checkbox"
								disabled={!canEdit || saving}
								bind:checked={autoReplyEnabled}
							/>
							<span>Auto-reply enabled</span>
						</label>
						<div class="grid grid-cols-2 gap-2">
							<label class="block space-y-1">
								<span class="text-text-muted">Auto-reply clip</span>
								{#if quickReplies.length > 0}
									<select
										disabled={!canEdit || saving}
										bind:value={autoReplyFileId}
										class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1"
									>
										{#each quickReplies as reply (reply.id)}
											<option value={reply.id}>{reply.label}</option>
										{/each}
									</select>
								{:else}
									<input
										type="text"
										disabled={!canEdit || saving}
										bind:value={autoReplyFileId}
										class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
									/>
								{/if}
							</label>
							<label class="block space-y-1">
								<span class="text-text-muted">Delay (s)</span>
								<input
									type="number"
									min="0"
									max="300"
									disabled={!canEdit || saving}
									bind:value={autoReplyTimeoutSecs}
									class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
								/>
							</label>
						</div>
					{/if}
					{#if canEdit}
						<button
							type="button"
							class="rounded-sm border border-hairline-strong px-2.5 py-1 font-medium hover:bg-accent disabled:opacity-50"
							disabled={saving}
							onclick={() => void saveDoorbellSettings()}
						>
							Save doorbell settings
						</button>
					{/if}
				</div>
			{/if}

			{#if hasChimeFields}
				<div class="space-y-2.5">
					{#if chimes.length > 1}
						<label class="block space-y-1">
							<span class="text-text-muted">Wireless chime</span>
							<select
								disabled={loading || saving}
								bind:value={selectedChimeId}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1"
							>
								{#each chimes as chime (chime.id)}
									<option value={chime.id}>{chime.label}</option>
								{/each}
							</select>
						</label>
					{/if}
					{#if capabilities.chimeSettings}
						<label class="block space-y-1">
							<span class="text-text-muted">Chime volume (0–4)</span>
							<input
								type="number"
								min="0"
								max="4"
								disabled={!canEdit || saving}
								bind:value={chimeVolume}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
							/>
						</label>
						<label class="block space-y-1">
							<span class="text-text-muted">Chime silent timer (0–43200 s)</span>
							<input
								type="number"
								min="0"
								max="43200"
								disabled={!canEdit || saving}
								bind:value={chimeSilentSecs}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono"
							/>
						</label>
						<label class="flex items-center gap-2">
							<input type="checkbox" disabled={!canEdit || saving} bind:checked={chimeLedEnabled} />
							<span>Chime LED</span>
						</label>
					{/if}
					{#if capabilities.hardwiredChime}
						<label class="block space-y-1">
							<span class="text-text-muted">Hardwired chime type</span>
							<select
								disabled={!canEdit || saving}
								bind:value={hardwiredType}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1"
							>
								<option value={HardwiredChimeType.UNSPECIFIED}>Unchanged</option>
								<option value={HardwiredChimeType.NONE}>None</option>
								<option value={HardwiredChimeType.MECHANICAL}>Mechanical</option>
								<option value={HardwiredChimeType.DIGITAL_NEGATIVE}>Digital (negative wave)</option>
								<option value={HardwiredChimeType.DIGITAL_POSITIVE}>Digital (positive wave)</option>
							</select>
							<span class="block text-[11px] text-amber-500">
								Warning: changing hardwired chime type may physically actuate or rattle your
								doorbell chime.
							</span>
						</label>
					{/if}
					{#if canEdit}
						<button
							type="button"
							class="rounded-sm border border-hairline-strong px-2.5 py-1 font-medium hover:bg-accent disabled:opacity-50"
							disabled={saving}
							onclick={() => void saveChimeSettings()}
						>
							Save chime settings
						</button>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
</div>
