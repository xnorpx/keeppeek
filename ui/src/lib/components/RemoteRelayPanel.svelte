<script lang="ts">
	import { onMount } from 'svelte';
	import {
		formatRemoteRelayState,
		type RemoteRelayControlClient
	} from '$lib/control-client-remote-relay';
	import {
		RemoteRelayState,
		type RemoteRelaySettings,
		type RemoteRelayStatus
	} from '$lib/proto/webrtc_pb';
	import ShieldCheckIcon from '@lucide/svelte/icons/shield-check';

	let { controller }: { controller: RemoteRelayControlClient } = $props();

	let settings = $state<RemoteRelaySettings | null>(null);
	let status = $state<RemoteRelayStatus | null>(null);
	let pairingCode = $state('');
	let serviceOrigin = $state('');
	let confirmUnpair = $state(false);
	let busy = $state(false);
	let error = $state<string | null>(null);
	let message = $state<string | null>(null);

	let stateLabel = $derived(status ? formatRemoteRelayState(status.state) : 'Loading');
	let statusTone = $derived(
		status?.state === RemoteRelayState.CONNECTED
			? 'bg-healthy'
			: status?.state === RemoteRelayState.ERROR || status?.state === RemoteRelayState.REVOKED
				? 'bg-danger'
				: 'bg-text-muted'
	);

	async function load(): Promise<void> {
		error = null;
		try {
			const [nextSettings, nextStatus] = await Promise.all([
				controller.getSettings(),
				controller.getStatus()
			]);
			settings = nextSettings;
			status = nextStatus;
			if (!serviceOrigin && nextSettings.serviceOrigin) {
				serviceOrigin = nextSettings.serviceOrigin;
			}
		} catch (err) {
			error = err instanceof Error ? err.message : 'Could not load remote relay status.';
		}
	}

	onMount(() => {
		void load();
	});

	async function handlePair(event: SubmitEvent): Promise<void> {
		event.preventDefault();
		busy = true;
		error = null;
		message = null;
		try {
			const paired = await controller.redeemPairingCode(pairingCode, serviceOrigin);
			pairingCode = '';
			message = `Paired recorder ${paired.nvrId}.`;
			await load();
		} catch (err) {
			error = err instanceof Error ? err.message : 'Pairing failed.';
		} finally {
			busy = false;
		}
	}

	async function handleUnpair(): Promise<void> {
		busy = true;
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
		{#if settings?.paired || status?.paired}
			<div
				class="flex flex-wrap items-center justify-between gap-3 rounded-sm border border-hairline bg-raised px-4 py-3 text-xs"
			>
				<div class="space-y-1">
					<p class="font-medium text-foreground"
						>Recorder ID: <code class="font-mono">{status?.nvrId || settings?.nvrId}</code></p
					>
					<p class="text-text-muted">
						Active sessions: {status?.activeSessions ?? 0} / {status?.maxSessions ?? 32}
					</p>
				</div>
				{#if confirmUnpair}
					<div class="flex items-center gap-2">
						<button
							type="button"
							class="border-danger text-danger rounded-sm border px-3 py-1.5 text-xs font-medium hover:bg-surface"
							disabled={busy}
							onclick={() => void handleUnpair()}
						>
							Confirm unpair
						</button>
						<button
							type="button"
							class="rounded-sm border border-hairline px-3 py-1.5 text-xs text-text-muted hover:bg-surface"
							disabled={busy}
							onclick={() => (confirmUnpair = false)}
						>
							Cancel
						</button>
					</div>
				{:else}
					<button
						type="button"
						class="rounded-sm border border-hairline-strong bg-surface px-3 py-1.5 text-xs font-medium text-foreground hover:bg-raised"
						disabled={busy}
						onclick={() => (confirmUnpair = true)}
					>
						Unpair relay
					</button>
				{/if}
			</div>
		{:else}
			<form class="flex flex-wrap items-end gap-3" onsubmit={(event) => void handlePair(event)}>
				<label class="flex min-w-44 flex-1 flex-col gap-1 text-xs text-text-muted">
					Relay service URL
					<input
						type="url"
						class="h-9 rounded-sm border border-hairline bg-raised px-3 text-sm text-foreground"
						placeholder="https://signal.example.com"
						bind:value={serviceOrigin}
						required
					/>
				</label>
				<label class="flex w-44 flex-col gap-1 text-xs text-text-muted">
					Pairing code
					<input
						type="text"
						class="h-9 rounded-sm border border-hairline bg-raised px-3 font-mono text-sm text-foreground uppercase"
						placeholder="ABCD-1234"
						bind:value={pairingCode}
						required
					/>
				</label>
				<button
					type="submit"
					class="h-9 rounded-sm border border-hairline-strong bg-raised px-4 text-xs font-medium text-foreground hover:bg-surface"
					disabled={busy}
				>
					Pair recorder
				</button>
			</form>
		{/if}

		{#if error}
			<p class="text-danger text-xs" role="alert">{error}</p>
		{/if}
		{#if message}
			<p class="text-xs text-healthy" role="status">{message}</p>
		{/if}
	</div>
</article>
