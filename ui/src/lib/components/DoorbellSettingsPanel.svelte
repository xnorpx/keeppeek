<script lang="ts">
	import { untrack } from 'svelte';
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
	let loadedHardwiredType = $state<HardwiredChimeType>(HardwiredChimeType.UNSPECIFIED);
	let loadSeq = 0;

	function resetFormState(): void {
		loading = false;
		saving = false;
		error = null;
		statusMessage = null;
		loadedCameraId = null;
		autoReplyEnabled = false;
		autoReplyFileId = '1';
		autoReplyTimeoutSecs = 10;
		talkAndReplyVolume = 70;
		visitorVolume = 80;
		speakerVolume = 75;
		buttonSoundEnabled = true;
		indicatorLedEnabled = true;
		selectedChimeId = '';
		chimeVolume = 3;
		chimeLedEnabled = true;
		chimeSilentSecs = 0;
		hardwiredType = HardwiredChimeType.UNSPECIFIED;
		loadedHardwiredType = HardwiredChimeType.UNSPECIFIED;
	}

	let previousCameraId = untrack(() => cameraId);
	$effect(() => {
		const currentCameraId = cameraId;
		if (currentCameraId !== previousCameraId) {
			previousCameraId = currentCameraId;
			loadSeq += 1;
			resetFormState();
		}
	});

	let hasDoorbellFields = $derived(
		capabilities.autoReply ||
			capabilities.doorbellVolumes ||
			capabilities.buttonSound ||
			capabilities.doorbellLed
	);
	let hasChimeFields = $derived(capabilities.chimeSettings || capabilities.hardwiredChime);

	function clampedInt(value: number, min: number, max: number, label: string): number {
		if (!Number.isFinite(value)) {
			throw new Error(`${label} must be a number between ${min} and ${max}.`);
		}
		return Math.max(min, Math.min(max, Math.round(value)));
	}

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
		loadedHardwiredType = result.hardwiredChimeType;
		hardwiredType = result.hardwiredChimeType;
	}

	async function loadSettings(overrideChimeId?: string): Promise<void> {
		const requestCameraId = cameraId;
		const seq = ++loadSeq;
		loading = true;
		error = null;
		statusMessage = null;
		try {
			const tasks: Promise<void>[] = [];
			if (hasDoorbellFields && overrideChimeId === undefined) {
				tasks.push(
					ongetdoorbell(requestCameraId).then((result) => {
						if (seq === loadSeq && requestCameraId === cameraId) {
							applyDoorbellResult(result);
						}
					})
				);
			}
			if (hasChimeFields) {
				const chimeId = overrideChimeId ?? (selectedChimeId || chimes[0]?.id);
				tasks.push(
					ongetchime(requestCameraId, chimeId).then((result) => {
						if (seq === loadSeq && requestCameraId === cameraId) {
							applyChimeResult(result);
						}
					})
				);
			}
			await Promise.all(tasks);
			if (seq === loadSeq && requestCameraId === cameraId) {
				loadedCameraId = requestCameraId;
			}
		} catch (caught) {
			if (seq === loadSeq && requestCameraId === cameraId) {
				error = caught instanceof Error ? caught.message : 'Unable to read doorbell settings.';
			}
		} finally {
			if (seq === loadSeq && requestCameraId === cameraId) {
				loading = false;
			}
		}
	}

	async function saveDoorbellSettings(): Promise<void> {
		const requestCameraId = cameraId;
		const seq = ++loadSeq;
		saving = true;
		error = null;
		statusMessage = null;
		try {
			const trimmedFileId = autoReplyFileId.trim();
			if (capabilities.autoReply && autoReplyEnabled && trimmedFileId === '') {
				throw new Error('Select or enter an auto-reply clip ID when auto-reply is enabled.');
			}
			const includeAutoReply = capabilities.autoReply && (autoReplyEnabled || trimmedFileId !== '');
			const update: DoorbellSettingsUpdate = {
				...(includeAutoReply
					? {
							autoReply: {
								enabled: autoReplyEnabled,
								fileId: trimmedFileId,
								timeoutSecs: clampedInt(autoReplyTimeoutSecs, 0, 300, 'Auto-reply delay')
							}
						}
					: {}),
				...(capabilities.doorbellVolumes
					? {
							talkAndReplyVolume: clampedInt(
								talkAndReplyVolume,
								0,
								100,
								'Talk / quick-reply volume'
							),
							visitorVolume: clampedInt(visitorVolume, 0, 100, 'Visitor volume'),
							speakerVolume: clampedInt(speakerVolume, 0, 100, 'Speaker volume')
						}
					: {}),
				...(capabilities.buttonSound ? { buttonSoundEnabled } : {}),
				...(capabilities.doorbellLed ? { indicatorLedEnabled } : {})
			};
			const saved = await onsetdoorbell(requestCameraId, update);
			if (seq === loadSeq && requestCameraId === cameraId) {
				applyDoorbellResult(saved);
				statusMessage = 'Doorbell settings saved.';
			}
		} catch (caught) {
			if (seq === loadSeq && requestCameraId === cameraId) {
				error = caught instanceof Error ? caught.message : 'Unable to save doorbell settings.';
			}
		} finally {
			if (seq === loadSeq && requestCameraId === cameraId) {
				saving = false;
			}
		}
	}

	async function saveChimeSettings(): Promise<void> {
		const requestCameraId = cameraId;
		const seq = ++loadSeq;
		saving = true;
		error = null;
		statusMessage = null;
		try {
			const includeHardwired =
				capabilities.hardwiredChime &&
				hardwiredType !== HardwiredChimeType.UNSPECIFIED &&
				hardwiredType !== loadedHardwiredType;
			const update: ChimeSettingsUpdate = {
				...(selectedChimeId ? { chimeId: selectedChimeId } : {}),
				...(capabilities.chimeSettings
					? {
							volume: clampedInt(chimeVolume, 0, 4, 'Chime volume'),
							ledEnabled: chimeLedEnabled,
							silentSecs: clampedInt(chimeSilentSecs, 0, 43_200, 'Chime silent timer')
						}
					: {}),
				...(includeHardwired ? { hardwiredChimeType: hardwiredType } : {})
			};
			const saved = await onsetchime(requestCameraId, update);
			if (seq === loadSeq && requestCameraId === cameraId) {
				applyChimeResult(saved);
				statusMessage = 'Chime settings saved.';
			}
		} catch (caught) {
			if (seq === loadSeq && requestCameraId === cameraId) {
				error = caught instanceof Error ? caught.message : 'Unable to save chime settings.';
			}
		} finally {
			if (seq === loadSeq && requestCameraId === cameraId) {
				saving = false;
			}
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
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono max-md:min-h-11"
							/>
						</label>
					{/if}
					{#if capabilities.buttonSound}
						<label class="flex items-center gap-2 max-md:min-h-11">
							<input
								type="checkbox"
								disabled={!canEdit || saving}
								bind:checked={buttonSoundEnabled}
							/>
							<span>Local doorbell button sound</span>
						</label>
					{/if}
					{#if capabilities.doorbellLed}
						<label class="flex items-center gap-2 max-md:min-h-11">
							<input
								type="checkbox"
								disabled={!canEdit || saving}
								bind:checked={indicatorLedEnabled}
							/>
							<span>Doorbell indicator LED</span>
						</label>
					{/if}
					{#if capabilities.autoReply}
						<label class="flex items-center gap-2 max-md:min-h-11">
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
										class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 max-md:min-h-11"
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
										class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono max-md:min-h-11"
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
									class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono max-md:min-h-11"
								/>
							</label>
						</div>
					{/if}
					{#if canEdit}
						<button
							type="button"
							class="rounded-sm border border-hairline-strong px-2.5 py-1 font-medium hover:bg-accent disabled:opacity-50 max-md:min-h-11"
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
								aria-label="Wireless chime"
								disabled={loading || saving}
								bind:value={selectedChimeId}
								onchange={(event) => void loadSettings(event.currentTarget.value)}
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 max-md:min-h-11"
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
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono max-md:min-h-11"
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
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 font-mono max-md:min-h-11"
							/>
						</label>
						<label class="flex items-center gap-2 max-md:min-h-11">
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
								class="w-full rounded-sm border border-hairline-strong bg-background px-2 py-1 max-md:min-h-11"
							>
								<option value={HardwiredChimeType.UNSPECIFIED}>Unchanged</option>
								<option value={HardwiredChimeType.NONE}>None</option>
								<option value={HardwiredChimeType.MECHANICAL}>Mechanical</option>
								<option value={HardwiredChimeType.DIGITAL_NEGATIVE}>Digital (negative wave)</option>
								<option value={HardwiredChimeType.DIGITAL_POSITIVE}>Digital (positive wave)</option>
							</select>
							<span class="block text-[11px] text-activity">
								Warning: changing hardwired chime type may physically actuate or rattle your
								doorbell chime.
							</span>
						</label>
					{/if}
					{#if canEdit}
						<button
							type="button"
							class="rounded-sm border border-hairline-strong px-2.5 py-1 font-medium hover:bg-accent disabled:opacity-50 max-md:min-h-11"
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
