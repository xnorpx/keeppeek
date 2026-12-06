<script lang="ts">
	import { useControlClient } from '$lib/control-context';
	import type { StoredMediaPlayback } from '$lib/control-client';
	import LoaderCircleIcon from '@lucide/svelte/icons/loader-circle';

	type Props = {
		sourceId: string;
		startTimeMs: number;
		endTimeMs?: number | null;
		fallbackFrameUrl?: string | null;
		mediaFit?: 'contain' | 'cover';
		muted?: boolean;
		controls?: boolean;
		maxPlayDurationMs?: number | null;
		onended?: () => void;
		onunavailable?: () => void;
		onframecaptured?: (dataUrl: string) => void;
		class?: string;
	};

	const POINT_EVENT_LOOKBACK_MS = 3_000;
	const POINT_EVENT_LOOKAHEAD_MS = 15_000;
	const FRESH_EVENT_RETRY_AGE_MS = 20_000;
	const FRESH_EVENT_RETRY_DELAY_MS = 1_000;
	const MAX_BUFFERED_GAP_BRIDGE_SECONDS = 2;
	const CAPTURE_MAX_WIDTH = 640;

	let {
		sourceId,
		startTimeMs,
		endTimeMs = null,
		fallbackFrameUrl = null,
		mediaFit = 'contain',
		muted = true,
		controls = false,
		maxPlayDurationMs = null,
		onended,
		onunavailable,
		onframecaptured,
		class: className = ''
	}: Props = $props();

	const controlClient = useControlClient();

	let video = $state<HTMLVideoElement>();
	let playback = $state.raw<StoredMediaPlayback | null>(null);
	let effectiveMuted = $derived(muted);
	let forcedMuted = $state(false);
	let presented = $state(false);
	let initialOffsetApplied = false;
	let finished = false;
	let destroyed = false;
	let onPlaybackError: (() => void) | null = null;
	let playbackTail: Promise<void> = Promise.resolve();

	let clipWindow = $derived.by(() => {
		if (endTimeMs !== null && endTimeMs > startTimeMs) {
			return { startMs: startTimeMs, endMs: endTimeMs };
		}
		return {
			startMs: Math.max(0, startTimeMs - POINT_EVENT_LOOKBACK_MS),
			endMs: startTimeMs + POINT_EVENT_LOOKAHEAD_MS
		};
	});

	let videoMuted = $derived(effectiveMuted || forcedMuted);

	function captureCurrentFrame(): string | undefined {
		if (!video || video.readyState < HTMLMediaElement.HAVE_CURRENT_DATA) return undefined;
		const width = video.videoWidth;
		const height = video.videoHeight;
		if (width <= 0 || height <= 0) return undefined;
		try {
			const scale = Math.min(1, CAPTURE_MAX_WIDTH / width);
			const canvas = document.createElement('canvas');
			canvas.width = Math.max(1, Math.round(width * scale));
			canvas.height = Math.max(1, Math.round(height * scale));
			const context = canvas.getContext('2d');
			if (!context) return undefined;
			context.drawImage(video, 0, 0, canvas.width, canvas.height);
			return canvas.toDataURL('image/jpeg', 0.8);
		} catch {
			return undefined;
		}
	}

	function finishOnce(kind: 'ended' | 'unavailable'): void {
		if (destroyed || finished) return;
		finished = true;
		if (kind === 'ended') {
			const frame = captureCurrentFrame();
			if (video && !video.paused) {
				video.pause();
			}
			if (frame) onframecaptured?.(frame);
			onended?.();
		} else {
			onunavailable?.();
		}
	}

	function handleResume(restartIfAtEnd: boolean): void {
		if (destroyed) return;
		const wasFinished = finished;
		finished = false;
		if (restartIfAtEnd && wasFinished && video && playback) {
			const currentMs = playback.anchorTimeMs + video.currentTime * 1_000;
			if (currentMs >= clipWindow.endMs - 150) {
				video.currentTime = Math.max(0, playback.initialOffsetSeconds);
			}
		}
	}

	function applyInitialOffsetAndPlay(): void {
		if (destroyed || !video || !playback) return;
		if (!initialOffsetApplied && video.readyState >= HTMLMediaElement.HAVE_METADATA) {
			const finiteDuration =
				Number.isFinite(video.duration) && video.duration > 0 ? video.duration : null;
			let targetTime = Math.max(0, playback.initialOffsetSeconds);
			if (finiteDuration !== null) targetTime = Math.min(targetTime, finiteDuration);
			if (video.buffered.length > 0) {
				targetTime = Math.max(video.buffered.start(0), targetTime);
				if (Math.abs(video.currentTime - targetTime) >= 0.001) {
					video.currentTime = targetTime;
				}
				initialOffsetApplied = true;
			} else if (Math.abs(video.currentTime - targetTime) >= 0.001) {
				video.currentTime = targetTime;
			}
		}
		if (video.paused && !finished) {
			void video.play().catch((error: unknown) => {
				if (destroyed) return;
				if (error instanceof DOMException && error.name === 'NotAllowedError' && !videoMuted) {
					forcedMuted = true;
					if (video && !finished) {
						video.muted = true;
						void video.play().catch(() => undefined);
					}
				}
			});
		}
	}

	function bridgeBufferedGap(): void {
		if (
			destroyed ||
			!video ||
			!playback ||
			finished ||
			video.paused ||
			video.seeking ||
			video.readyState < HTMLMediaElement.HAVE_METADATA ||
			video.buffered.length === 0
		) {
			return;
		}
		const currentTime = video.currentTime;
		for (let index = 0; index < video.buffered.length; index += 1) {
			const start = video.buffered.start(index);
			const end = video.buffered.end(index);
			if (start <= currentTime + 0.001 && currentTime + 0.15 < end) return;
		}
		for (let index = 0; index < video.buffered.length; index += 1) {
			const start = video.buffered.start(index);
			const end = video.buffered.end(index);
			if (start > currentTime && start - currentTime <= MAX_BUFFERED_GAP_BRIDGE_SECONDS) {
				const targetTime = Math.min(start + 0.001, end);
				video.currentTime = targetTime;
				playback.observe(targetTime);
				return;
			}
		}
	}

	function handlePresented(): void {
		if (destroyed) return;
		presented = true;
		applyInitialOffsetAndPlay();
	}

	function handleTimeUpdate(): void {
		if (destroyed || !video || !playback || finished) return;
		if (video.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA && video.currentTime > 0) {
			presented = true;
		}
		playback.observe(video.currentTime);
		bridgeBufferedGap();
		if (presented) {
			const currentMs = playback.anchorTimeMs + video.currentTime * 1_000;
			if (currentMs >= clipWindow.endMs - 150) {
				finishOnce('ended');
			}
		}
	}

	async function openClipStream(
		id: string,
		streamId: 'main' | 'sub',
		startMs: number,
		endMs: number,
		signal: AbortSignal
	): Promise<StoredMediaPlayback> {
		return await controlClient.openStoredMedia({
			sourceId: id,
			streamId,
			timestampMs: startMs,
			endTimeMs: endMs,
			playing: true,
			playbackRate: 1,
			signal
		});
	}

	async function openClipWithFallback(
		id: string,
		startMs: number,
		endMs: number,
		signal: AbortSignal
	): Promise<{ opened: StoredMediaPlayback; streamId: 'main' | 'sub' }> {
		const tryStreams = async () => {
			try {
				return {
					opened: await openClipStream(id, 'main', startMs, endMs, signal),
					streamId: 'main' as const
				};
			} catch (primaryError) {
				if (signal.aborted) throw primaryError;
				return {
					opened: await openClipStream(id, 'sub', startMs, endMs, signal),
					streamId: 'sub' as const
				};
			}
		};

		try {
			return await tryStreams();
		} catch (initialError) {
			const latestEventMs = Math.max(startTimeMs, endTimeMs ?? startTimeMs);
			const isFreshEvent = Date.now() - latestEventMs < FRESH_EVENT_RETRY_AGE_MS;
			if (signal.aborted || !isFreshEvent) throw initialError;
			await sleepAbortable(FRESH_EVENT_RETRY_DELAY_MS, signal);
			return await tryStreams();
		}
	}

	function sleepAbortable(ms: number, signal: AbortSignal): Promise<void> {
		if (signal.aborted) return Promise.reject(new DOMException('Aborted', 'AbortError'));
		return new Promise((resolve, reject) => {
			const timer = window.setTimeout(() => {
				signal.removeEventListener('abort', onAbort);
				resolve();
			}, ms);
			const onAbort = () => {
				window.clearTimeout(timer);
				reject(new DOMException('Aborted', 'AbortError'));
			};
			signal.addEventListener('abort', onAbort, { once: true });
		});
	}

	$effect(() => {
		destroyed = false;
		const id = sourceId;
		const { startMs, endMs } = clipWindow;
		const capMs = maxPlayDurationMs;
		const abort = new AbortController();
		let acquired: StoredMediaPlayback | undefined;
		let offError: (() => void) | undefined;
		let capTimer: number | undefined;
		let subFallbackAttempted = false;

		function attachPlayback(opened: StoredMediaPlayback, streamId: 'main' | 'sub'): void {
			if (destroyed || abort.signal.aborted) {
				void opened.close().catch(() => undefined);
				return;
			}
			acquired = opened;
			playback = opened;
			const handlePlaybackError = () => {
				if (destroyed || abort.signal.aborted) return;
				if (presented) {
					finishOnce('ended');
					return;
				}
				if (streamId === 'main' && !subFallbackAttempted) {
					subFallbackAttempted = true;
					offError?.();
					offError = undefined;
					onPlaybackError = null;
					const failed = acquired;
					acquired = undefined;
					playback = null;
					initialOffsetApplied = false;
					forcedMuted = false;
					playbackTail = playbackTail.then(async () => {
						await failed?.close().catch(() => undefined);
						if (destroyed || abort.signal.aborted) return;
						try {
							const fallback = await openClipStream(id, 'sub', startMs, endMs, abort.signal);
							attachPlayback(fallback, 'sub');
						} catch {
							if (!destroyed && !abort.signal.aborted) finishOnce('unavailable');
						}
					});
					return;
				}
				finishOnce('unavailable');
			};
			onPlaybackError = handlePlaybackError;
			offError = opened.onError(handlePlaybackError);
			if (opened.error !== null) handlePlaybackError();
		}

		playback = null;
		presented = false;
		forcedMuted = false;
		initialOffsetApplied = false;
		finished = false;
		onPlaybackError = null;

		if (typeof controlClient?.openStoredMedia !== 'function') {
			finishOnce('unavailable');
			return () => {
				destroyed = true;
			};
		}

		if (capMs !== null && capMs > 0) {
			capTimer = window.setTimeout(() => {
				if (!destroyed && !abort.signal.aborted) finishOnce('ended');
			}, capMs);
		}

		playbackTail = playbackTail.then(async () => {
			if (destroyed || abort.signal.aborted) return;
			try {
				const { opened, streamId } = await openClipWithFallback(id, startMs, endMs, abort.signal);
				attachPlayback(opened, streamId);
			} catch {
				if (!destroyed && !abort.signal.aborted) finishOnce('unavailable');
			}
		});

		return () => {
			destroyed = true;
			abort.abort();
			onPlaybackError = null;
			if (capTimer !== undefined) window.clearTimeout(capTimer);
			offError?.();
			playbackTail = playbackTail.then(async () => {
				await acquired?.close().catch(() => undefined);
			});
		};
	});
</script>

<div
	data-event-clip-player
	data-event-clip-state={presented ? 'playing' : 'loading'}
	class="relative size-full overflow-hidden bg-video {className}"
>
	{#if playback}
		<!-- svelte-ignore a11y_media_has_caption (security camera recordings do not include caption tracks) -->
		<video
			bind:this={video}
			src={playback.url}
			autoplay
			playsinline
			muted={videoMuted}
			{controls}
			preload="auto"
			class="size-full {mediaFit === 'cover' ? 'object-cover' : 'object-contain'}"
			onloadedmetadata={applyInitialOffsetAndPlay}
			onprogress={applyInitialOffsetAndPlay}
			oncanplay={applyInitialOffsetAndPlay}
			onloadeddata={handlePresented}
			onplaying={handlePresented}
			onplay={() => handleResume(true)}
			onseeked={() => handleResume(false)}
			ontimeupdate={handleTimeUpdate}
			onwaiting={bridgeBufferedGap}
			onstalled={bridgeBufferedGap}
			onended={() => finishOnce('ended')}
			onerror={() => {
				if (!destroyed) onPlaybackError?.();
			}}
		></video>
	{/if}
	{#if !presented}
		{#if fallbackFrameUrl}
			<img
				src={fallbackFrameUrl}
				alt=""
				class="pointer-events-none absolute inset-0 size-full {mediaFit === 'cover'
					? 'object-cover'
					: 'object-contain'}"
			/>
		{/if}
		<div
			class="pointer-events-none absolute right-2 bottom-2 inline-flex items-center gap-1.5 rounded-sm bg-video/80 px-2 py-1 font-mono text-[10px] tracking-caps text-white/90"
			aria-live="polite"
		>
			<LoaderCircleIcon class="size-3 animate-spin" aria-hidden="true" />
			<span>LOADING CLIP</span>
		</div>
	{/if}
</div>
