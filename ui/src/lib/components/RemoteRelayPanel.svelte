<script lang="ts">
	import { onMount } from 'svelte';
	import {
		DEFAULT_REMOTE_RELAY_ORIGIN,
		MAX_KEEPALIVE_SECS,
		MIN_KEEPALIVE_SECS,
		formatPairingCode,
		formatRemoteRelayState,
		validatePairingCode,
		validateRelayOrigin,
		type RemoteRelayControlClient
	} from '$lib/control-client-remote-relay';
	import {
		RemoteRelayState,
		type RemoteRelaySettings,
		type RemoteRelayStatus
	} from '$lib/proto/webrtc_pb';
	import CheckIcon from '@lucide/svelte/icons/check';
	import CopyIcon from '@lucide/svelte/icons/copy';
	import RefreshCwIcon from '@lucide/svelte/icons/refresh-cw';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';

	let { controller }: { controller: RemoteRelayControlClient } = $props();

	let settings = $state<RemoteRelaySettings | null>(null);
	let status = $state<RemoteRelayStatus | null>(null);
	let loading = $state(true);
	let loadFailed = $state(false);
	let pairingCode = $state('');
	let pairingCodeTouched = $state(false);
	let serviceOrigin = $state('');
	let advancedOrigin = $state('');
	let advancedKeepalive = $state('35');
	let confirmUnpair = $state(false);
	let busy = $state(false);
	let busyAction = $state<'pair' | 'toggle' | 'save' | 'unpair' | 'refresh' | null>(null);
	let error = $state<string | null>(null);
	let message = $state<string | null>(null);
	let copiedField = $state<'nvrId' | 'publicKey' | null>(null);
	let copyTimer: ReturnType<typeof setTimeout> | null = null;
	let unmounted = false;

	let isPaired = $derived(Boolean(settings?.paired || status?.paired));
	let stateLabel = $derived.by(() => {
		if (!status) return loading ? 'Loading' : 'Unavailable';
		if (isPaired && status.state === RemoteRelayState.DISABLED) return 'Paused';
		return formatRemoteRelayState(status.state);
	});
	let statusTone = $derived(
		status?.state === RemoteRelayState.CONNECTED
			? 'bg-healthy'
			: status?.state === RemoteRelayState.ERROR || status?.state === RemoteRelayState.REVOKED
				? 'bg-danger'
				: 'bg-text-muted'
	);
	let originCheck = $derived(validateRelayOrigin(serviceOrigin));
	let codeCheck = $derived(validatePairingCode(pairingCode));
	let showCodeError = $derived(
		pairingCode.length > 0 &&
			(pairingCodeTouched || (codeCheck.normalized === '' && !codeCheck.valid))
	);
	let advancedOriginCheck = $derived(validateRelayOrigin(advancedOrigin));
	let keepaliveNumber = $derived(Number.parseInt(advancedKeepalive, 10));
	let keepaliveValid = $derived(
		Number.isFinite(keepaliveNumber) &&
			keepaliveNumber >= MIN_KEEPALIVE_SECS &&
			keepaliveNumber <= MAX_KEEPALIVE_SECS
	);
	let nvrIdValue = $derived(status?.nvrId || settings?.nvrId || '');
	let publicKeyValue = $derived(status?.publicKeyEd25519 || '');
	let truncatedPublicKey = $derived(
		publicKeyValue.length > 24
			? `${publicKeyValue.slice(0, 12)}...${publicKeyValue.slice(-8)}`
			: publicKeyValue
	);
	let canPair = $derived(!busy && originCheck.valid && codeCheck.valid);
	let canSaveAdvanced = $derived(
		!busy && settings !== null && advancedOriginCheck.valid && keepaliveValid
	);

	function applySettings(nextSettings: RemoteRelaySettings, nextStatus: RemoteRelayStatus): void {
		settings = nextSettings;
		status = nextStatus;
		if (!serviceOrigin) {
			serviceOrigin = nextSettings.serviceOrigin || DEFAULT_REMOTE_RELAY_ORIGIN;
		}
		advancedOrigin = nextSettings.serviceOrigin || DEFAULT_REMOTE_RELAY_ORIGIN;
		advancedKeepalive = String(nextSettings.keepaliveSecs || 35);
	}

	async function load(showSpinner = false): Promise<void> {
		if (showSpinner) busyAction = 'refresh';
		error = null;
		try {
			const [nextSettings, nextStatus] = await Promise.all([
				controller.getSettings(),
				controller.getStatus()
			]);
			if (unmounted) return;
			applySettings(nextSettings, nextStatus);
			loadFailed = false;
		} catch (err) {
			if (unmounted) return;
			if (!settings) loadFailed = true;
			error = err instanceof Error ? err.message : 'Could not load remote relay status.';
		} finally {
			if (!unmounted) {
				loading = false;
				if (busyAction === 'refresh') busyAction = null;
			}
		}
	}

	async function refreshStatusOnly(): Promise<void> {
		try {
			const nextStatus = await controller.getStatus();
			if (!unmounted) status = nextStatus;
		} catch {
			// Keep the last known snapshot until the next manual refresh or poll.
		}
	}

	onMount(() => {
		void load();
		return () => {
			unmounted = true;
			if (copyTimer !== null) clearTimeout(copyTimer);
		};
	});

	$effect(() => {
		const shouldPoll =
			!unmounted &&
			isPaired &&
			(settings?.enabled ?? false) &&
			(status?.state === RemoteRelayState.CONNECTING ||
				status?.state === RemoteRelayState.BACKING_OFF);
		if (!shouldPoll) return;
		const timer = setInterval(() => {
			void refreshStatusOnly();
		}, 2_000);
		return () => clearInterval(timer);
	});

	function handlePairingCodeInput(event: Event): void {
		const target = event.currentTarget as HTMLInputElement;
		const formatted = formatPairingCode(target.value);
		pairingCode = formatted;
		if (target.value !== formatted) target.value = formatted;
		error = null;
	}

	async function handlePair(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		pairingCodeTouched = true;
		if (!originCheck.valid) {
			error = originCheck.error;
			return;
		}
		if (!codeCheck.valid) {
			error = codeCheck.error;
			return;
		}
		busy = true;
		busyAction = 'pair';
		error = null;
		message = null;
		try {
			const paired = await controller.redeemPairingCode(
				codeCheck.normalized,
				originCheck.normalized
			);
			pairingCode = '';
			pairingCodeTouched = false;
			message = `Paired recorder ${paired.nvrId}.`;
			await load();
		} catch (err) {
			error = err instanceof Error ? err.message : 'Pairing failed.';
		} finally {
			busy = false;
			busyAction = null;
		}
	}

	async function handleToggleEnabled(): Promise<void> {
		if (!settings) return;
		busy = true;
		busyAction = 'toggle';
		error = null;
		message = null;
		const nextEnabled = !settings.enabled;
		try {
			await controller.updateSettings({
				expectedRevision: settings.revision,
				enabled: nextEnabled
			});
			message = nextEnabled ? 'Remote relay resumed.' : 'Remote relay paused.';
			await load();
		} catch (err) {
			error = err instanceof Error ? err.message : 'Could not update remote relay state.';
		} finally {
			busy = false;
			busyAction = null;
		}
	}

	async function handleSaveAdvanced(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		if (!settings || !advancedOriginCheck.valid || !keepaliveValid) return;
		busy = true;
		busyAction = 'save';
		error = null;
		message = null;
		try {
			await controller.updateSettings({
				expectedRevision: settings.revision,
				enabled: settings.enabled,
				serviceOrigin: advancedOriginCheck.normalized,
				keepaliveSecs: keepaliveNumber
			});
			message = 'Saved remote relay settings.';
			await load();
		} catch (err) {
			error = err instanceof Error ? err.message : 'Could not save remote relay settings.';
		} finally {
			busy = false;
			busyAction = null;
		}
	}

	async function handleUnpair(): Promise<void> {
		busy = true;
		busyAction = 'unpair';
		error = null;
		message = null;
		try {
			await controller.unpair();
			confirmUnpair = false;
			message = 'Remote relay disconnected and unpaired.';
			await load();
		} catch (err) {
			error = err instanceof Error ? err.message : 'Could not unpair remote relay.';
		} finally {
			busy = false;
			busyAction = null;
		}
	}

	async function copyText(kind: 'nvrId' | 'publicKey', value: string): Promise<void> {
		if (!value) return;
		try {
			await navigator.clipboard.writeText(value);
			copiedField = kind;
			if (copyTimer !== null) clearTimeout(copyTimer);
			copyTimer = setTimeout(() => {
				copiedField = null;
				copyTimer = null;
			}, 2_000);
		} catch {
			error = 'Clipboard access is unavailable.';
		}
	}
</script>

<article
	data-integration-panel="remote-relay"
	class="grid gap-5 p-5 lg:grid-cols-[17rem_minmax(0,1fr)] lg:items-start"
>
	<div class="min-w-0">
		<div class="flex items-center gap-2">
			<span
				class="grid size-8 shrink-0 place-items-center rounded-sm border border-hairline bg-raised text-primary-soft"
			>
				<ShieldCheckIcon class="size-4" />
			</span>
			<div class="min-w-0">
				<h3 class="text-base font-semibold">Remote relay</h3>
				<p class="flex items-center gap-1.5 font-mono text-2xs tracking-caps text-text-muted">
					<span class="size-1.5 rounded-full {statusTone}"></span>
					{stateLabel.toUpperCase()}
				</p>
			</div>
		</div>
		<p class="mt-3 text-xs leading-5 text-text-muted">
			Optional outbound encrypted signaling for remote access without open firewall ports. Direct
			HTTP access stays active.
		</p>
	</div>

	<div class="min-w-0 space-y-4">
		{#if loading && settings === null}
			<div class="rounded-sm border border-hairline bg-raised px-4 py-3 text-xs text-text-muted">
				Loading remote relay status...
			</div>
		{:else if loadFailed && settings === null}
			<div
				class="flex flex-wrap items-center justify-between gap-3 rounded-sm border border-hairline bg-raised px-4 py-3 text-xs"
			>
				<p class="text-danger" role="alert">{error ?? 'Could not load remote relay status.'}</p>
				<button
					type="button"
					class="rounded-sm border border-hairline-strong bg-surface px-3 py-1.5 text-xs font-medium text-foreground hover:bg-raised"
					onclick={() => void load()}
				>
					Retry
				</button>
			</div>
		{:else if isPaired}
			<div class="space-y-3 rounded-sm border border-hairline bg-raised px-4 py-3 text-xs">
				<div class="flex flex-wrap items-start justify-between gap-3">
					<div class="min-w-0 space-y-1.5">
						<div class="flex flex-wrap items-center gap-2">
							<span class="font-medium text-foreground">Recorder ID:</span>
							<code class="font-mono break-all text-foreground">{nvrIdValue}</code>
							{#if nvrIdValue}
								<button
									type="button"
									class="inline-flex h-6 items-center gap-1 rounded-xs border border-hairline bg-surface px-2 text-2xs text-foreground hover:bg-raised"
									onclick={() => void copyText('nvrId', nvrIdValue)}
								>
									{#if copiedField === 'nvrId'}
										<CheckIcon class="size-3 text-healthy" /> Copied
									{:else}
										<CopyIcon class="size-3" /> Copy
									{/if}
								</button>
							{/if}
						</div>
						<p class="break-all text-text-muted">
							Relay URL: <code class="font-mono text-foreground">{settings?.serviceOrigin}</code>
						</p>
						<p class="text-text-muted">
							Active sessions: {status?.activeSessions ?? 0} / {status?.maxSessions ?? 32}
							{#if (status?.reconnectAttempts ?? 0) > 0}
								<span class="ml-2">· Reconnect attempts: {status?.reconnectAttempts}</span>
							{/if}
						</p>
					</div>

					<div class="flex flex-wrap items-center gap-2">
						<button
							type="button"
							class="rounded-sm border border-hairline-strong bg-surface px-3 py-1.5 text-xs font-medium text-foreground hover:bg-raised disabled:opacity-50"
							disabled={busy}
							onclick={() => void handleToggleEnabled()}
						>
							{#if busyAction === 'toggle'}
								Updating...
							{:else if settings?.enabled}
								Pause relay
							{:else}
								Resume relay
							{/if}
						</button>
						<button
							type="button"
							class="inline-flex items-center gap-1.5 rounded-sm border border-hairline bg-surface px-3 py-1.5 text-xs text-text-muted hover:bg-raised disabled:opacity-50"
							disabled={busy || busyAction === 'refresh'}
							onclick={() => void load(true)}
						>
							<RefreshCwIcon class="size-3.5" /> Refresh
						</button>
						{#if confirmUnpair}
							<button
								type="button"
								class="border-danger text-danger rounded-sm border px-3 py-1.5 text-xs font-medium hover:bg-surface disabled:opacity-50"
								disabled={busy}
								onclick={() => void handleUnpair()}
							>
								{busyAction === 'unpair' ? 'Unpairing...' : 'Confirm unpair'}
							</button>
							<button
								type="button"
								class="rounded-sm border border-hairline px-3 py-1.5 text-xs text-text-muted hover:bg-surface disabled:opacity-50"
								disabled={busy}
								onclick={() => (confirmUnpair = false)}
							>
								Cancel
							</button>
						{:else}
							<button
								type="button"
								class="rounded-sm border border-hairline-strong bg-surface px-3 py-1.5 text-xs font-medium text-foreground hover:bg-raised disabled:opacity-50"
								disabled={busy}
								onclick={() => (confirmUnpair = true)}
							>
								Unpair relay
							</button>
						{/if}
					</div>
				</div>

				{#if confirmUnpair}
					<p class="text-2xs leading-4 text-text-muted">
						Unpairing removes the relay token from this recorder. Direct local access stays active.
					</p>
				{/if}

				{#if status?.state === RemoteRelayState.REVOKED}
					<p class="text-danger text-xs" role="alert">
						This recorder was revoked. Unpair and enter a new pairing code.
					</p>
				{:else if status?.state === RemoteRelayState.STOPPED_SUBSCRIPTION_INACTIVE}
					<p class="text-danger text-xs" role="alert">
						Subscription is inactive. Renew your plan to reconnect.
					</p>
				{/if}

				{#if status?.lastError && status.state !== RemoteRelayState.REVOKED && status.state !== RemoteRelayState.STOPPED_SUBSCRIPTION_INACTIVE}
					<p class="text-danger text-xs break-words" role="alert">
						Last error: {status.lastError}
					</p>
				{/if}
			</div>

			<details class="rounded-sm border border-hairline bg-raised/60 px-4 py-3 text-xs">
				<summary class="cursor-pointer font-medium text-foreground">Advanced settings</summary>
				<form class="mt-3 space-y-3" onsubmit={(event) => void handleSaveAdvanced(event)}>
					<div class="flex flex-wrap items-end gap-3">
						<label class="flex min-w-48 flex-1 flex-col gap-1 text-xs text-text-muted">
							Relay service URL
							<input
								type="url"
								class="h-9 rounded-sm border border-hairline bg-surface px-3 text-sm text-foreground"
								placeholder={DEFAULT_REMOTE_RELAY_ORIGIN}
								bind:value={advancedOrigin}
								required
							/>
						</label>
						<label class="flex w-44 flex-col gap-1 text-xs text-text-muted">
							Keepalive interval (seconds)
							<input
								type="number"
								min={MIN_KEEPALIVE_SECS}
								max={MAX_KEEPALIVE_SECS}
								class="h-9 rounded-sm border border-hairline bg-surface px-3 font-mono text-sm text-foreground"
								bind:value={advancedKeepalive}
								required
							/>
						</label>
						<button
							type="submit"
							class="h-9 rounded-sm border border-hairline-strong bg-surface px-4 text-xs font-medium text-foreground hover:bg-raised disabled:opacity-50"
							disabled={!canSaveAdvanced}
						>
							{busyAction === 'save' ? 'Saving...' : 'Save advanced settings'}
						</button>
					</div>
					{#if !advancedOriginCheck.valid}
						<p class="text-danger text-2xs">{advancedOriginCheck.error}</p>
					{/if}
					{#if !keepaliveValid}
						<p class="text-danger text-2xs">
							Keepalive interval must be between {MIN_KEEPALIVE_SECS} and {MAX_KEEPALIVE_SECS} seconds.
						</p>
					{/if}
					<div
						class="flex flex-wrap gap-x-6 gap-y-2 border-t border-hairline pt-3 text-2xs text-text-muted"
					>
						<span>Static ICE servers: {settings?.staticIceServerCount ?? 0}</span>
						{#if publicKeyValue}
							<span class="flex flex-wrap items-center gap-1.5">
								Ed25519 key:
								<code class="font-mono text-foreground">{truncatedPublicKey}</code>
								<button
									type="button"
									class="inline-flex h-5 items-center gap-1 rounded-xs border border-hairline bg-surface px-1.5 text-2xs text-foreground hover:bg-raised"
									onclick={() => void copyText('publicKey', publicKeyValue)}
								>
									{#if copiedField === 'publicKey'}
										<CheckIcon class="size-3 text-healthy" /> Copied
									{:else}
										<CopyIcon class="size-3" /> Copy
									{/if}
								</button>
							</span>
						{/if}
					</div>
				</form>
			</details>
		{:else}
			<form class="space-y-2" onsubmit={(event) => void handlePair(event)}>
				<div class="flex flex-wrap items-end gap-3">
					<label class="flex min-w-44 flex-1 flex-col gap-1 text-xs text-text-muted">
						Relay service URL
						<input
							type="url"
							class="h-9 rounded-sm border border-hairline bg-raised px-3 text-sm text-foreground"
							placeholder={DEFAULT_REMOTE_RELAY_ORIGIN}
							bind:value={serviceOrigin}
							required
						/>
					</label>
					<label class="flex w-44 flex-col gap-1 text-xs text-text-muted">
						Pairing code
						<input
							type="text"
							autocomplete="one-time-code"
							autocapitalize="characters"
							spellcheck={false}
							maxlength={9}
							class="h-9 rounded-sm border border-hairline bg-raised px-3 font-mono text-sm text-foreground uppercase"
							placeholder="ABCD-1234"
							value={pairingCode}
							oninput={handlePairingCodeInput}
							onblur={() => {
								if (pairingCode.length > 0) pairingCodeTouched = true;
							}}
							required
						/>
					</label>
					<button
						type="submit"
						class="h-9 rounded-sm border border-hairline-strong bg-raised px-4 text-xs font-medium text-foreground hover:bg-surface disabled:opacity-50"
						disabled={!canPair}
					>
						{busyAction === 'pair' ? 'Pairing...' : 'Pair recorder'}
					</button>
				</div>
				<p class="text-2xs leading-4 text-text-faint">
					Enter the 8-character code from the KeepPeek app. Dashes are optional.
				</p>
				{#if serviceOrigin.trim() && !originCheck.valid}
					<p class="text-danger text-2xs">{originCheck.error}</p>
				{/if}
				{#if showCodeError}
					<p class="text-danger text-2xs">{codeCheck.error}</p>
				{/if}
			</form>
		{/if}

		{#if error && !(loadFailed && settings === null)}
			<p class="text-danger text-xs" role="alert">{error}</p>
		{/if}
		{#if message}
			<p class="text-xs text-healthy" role="status">{message}</p>
		{/if}
	</div>
</article>
