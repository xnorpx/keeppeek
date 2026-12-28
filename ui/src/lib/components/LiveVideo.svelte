<script module lang="ts">
	const compactNumber = new Intl.NumberFormat(undefined, {
		notation: 'compact',
		maximumFractionDigits: 1
	});
	const VIDEO_PLAY_NUDGE_STALL_MS = 6_000;
	const VIDEO_PLAY_NUDGE_COOLDOWN_MS = 5_000;
	const TRACK_STALL_RECOVERY_MS = 12_000;
</script>

<script lang="ts">
	import { onMount, untrack, type Snippet } from 'svelte';
	import { observeGridVisibility, type GridTileVisibility } from '$lib/grid-visibility';
	import { useLivePeer } from '$lib/stream-peer-context';
	import type { LiveQuality } from '$lib/types';
	import { liveQualityReason, liveVariantLabel, safeBitrate } from '$lib/live-quality';
	import { LiveQualitySelectionReason } from '$lib/proto/webrtc_pb';
	import type { PeekMediaFit } from '$lib/peek-wall-preferences';
	import { emitTimelinePerformanceEvent } from '$lib/timeline-observability';
	import CameraIcon from '@lucide/svelte/icons/camera';
	import InfoIcon from '@lucide/svelte/icons/info';
	import MicIcon from '@lucide/svelte/icons/mic';
	import MicOffIcon from '@lucide/svelte/icons/mic-off';
	import XIcon from '@lucide/svelte/icons/x';
	import { Popover } from 'bits-ui';
	import FocusedMediaViewport from './FocusedMediaViewport.svelte';

	type ExtendedInboundStats = RTCInboundRtpStreamStats & {
		powerEfficientDecoder?: boolean;
	};

	type StatsSample = {
		ssrc: number;
		timestamp: number;
		bytesReceived: number;
		framesReceived: number;
		videoFrames: number;
		presentedFrames: number;
	};

	type VideoDiagnostics = {
		width: number | null;
		height: number | null;
		streamFramesPerSecond: number | null;
		framesPerSecond: number | null;
		receiveBitrateBps: number | null;
		packetsReceived: number;
		packetsLost: number;
		packetLossPercent: number | null;
		framesDecoded: number;
		presentedFramesPerSecond: number | null;
		keyFramesDecoded: number;
		rtcFramesDropped: number;
		renderFramesDropped: number;
		freezeCount: number;
		totalFreezeDurationSeconds: number;
		jitterMs: number | null;
		jitterBufferMs: number | null;
		roundTripTimeMs: number | null;
		averageDecodeTimeMs: number | null;
		nackCount: number;
		pliCount: number;
		decoderImplementation: string | null;
		powerEfficientDecoder: boolean | null;
	};

	const EMPTY_DIAGNOSTICS: VideoDiagnostics = {
		width: null,
		height: null,
		streamFramesPerSecond: null,
		framesPerSecond: null,
		receiveBitrateBps: null,
		packetsReceived: 0,
		packetsLost: 0,
		packetLossPercent: null,
		framesDecoded: 0,
		presentedFramesPerSecond: null,
		keyFramesDecoded: 0,
		rtcFramesDropped: 0,
		renderFramesDropped: 0,
		freezeCount: 0,
		totalFreezeDurationSeconds: 0,
		jitterMs: null,
		jitterBufferMs: null,
		roundTripTimeMs: null,
		averageDecodeTimeMs: null,
		nackCount: 0,
		pliCount: 0,
		decoderImplementation: null,
		powerEfficientDecoder: null
	};

	type Props = {
		cameraId: string;
		cameraName?: string;
		stream: 'main' | 'sub';
		quality?: LiveQuality;
		audioEnabled?: boolean;
		digitalZoom?: boolean;
		focusedControls?: Snippet;
		matchVideoAspectRatio?: boolean;
		mediaFit?: PeekMediaFit;
		mediaAspectRatio?: number;
		suspensionReason?: string | null;
		showFreshness?: boolean;
		showDiagnostics?: boolean;
		showQueuedOverlay?: boolean;
		standbyLabel?: string;
		showTalkbackError?: boolean;
		statusOverlay?: Snippet;
		diagnosticsLabel?: string;
		diagnosticsStatusClass?: string;
		diagnosticsPosition?: 'top-right' | 'bottom-right';
		cameraHref?: string;
		fallbackFrameUrl?: string | null;
		diagnosticsRecording?: {
			state: 'recording' | 'not-progressing' | 'pending' | 'off' | 'unknown';
			detail: string;
			sessionDurationMs: number | null;
			mainDurationMs: number | null;
			subDurationMs: number | null;
			totalDurationMs: number | null;
		};
		onframeactivitychange?: (active: boolean) => void;
		onframepresented?: (frame: {
			width: number;
			height: number;
			stream: 'main' | 'sub';
			status: 'queued' | 'connecting' | 'live' | 'unavailable';
		}) => void;
		onvisibilitychange?: (visibility: GridTileVisibility) => void;
		onvideosizechange?: (size: { width: number; height: number; stream: 'main' | 'sub' }) => void;
		onaudioautoplayblocked?: (blocked: boolean) => void;
		class?: string;
	};

	let {
		cameraId,
		cameraName,
		stream,
		quality,
		audioEnabled = false,
		digitalZoom = false,
		focusedControls,
		matchVideoAspectRatio = false,
		mediaFit = 'contain',
		mediaAspectRatio,
		suspensionReason = null,
		showFreshness = false,
		showDiagnostics = true,
		showQueuedOverlay = true,
		standbyLabel,
		showTalkbackError = true,
		statusOverlay,
		diagnosticsLabel,
		diagnosticsStatusClass = 'bg-white/65',
		diagnosticsPosition = 'top-right',
		cameraHref,
		fallbackFrameUrl = null,
		diagnosticsRecording,
		onframeactivitychange,
		onframepresented,
		onvisibilitychange,
		onvideosizechange,
		onaudioautoplayblocked,
		class: className = ''
	}: Props = $props();

	const livePeer = useLivePeer();
	let track = $derived(livePeer.track(cameraId));
	let container: HTMLDivElement | null = $state(null);
	let video = $state<HTMLVideoElement | null>(null);
	let audio = $state<HTMLAudioElement | null>(null);
	let videoAspectRatio = $state<number | null>(null);
	let digitalZoomScale = $state(1);
	let negotiatedCodec = $state<string | null>(null);
	let diagnosticsOpen = $state(false);
	let compactPopover = $state(false);
	let diagnostics = $state.raw<VideoDiagnostics>(EMPTY_DIAGNOSTICS);
	let previousStatsSample: StatsSample | null = null;
	let dropBaseline: {
		source: string;
		rtcFramesDropped: number;
		renderFramesDropped: number;
	} | null = null;
	let statsRefreshInFlight = false;
	let presentedFrames = 0;
	let presentedFrameReady = $state(false);
	let lastPresentedFrameAt = 0;
	let stallBaselineAt: number | null = null;
	let lastPlayNudgeAt = 0;
	let frameAgeSeconds = $state<number | null>(null);
	let frameActivityActive = $state(false);
	let frozenFrameUrl = $state<string | null>(null);
	let detachingForFrozenFrame = $state(false);
	let streamTransitionId = 0;
	let capturedCameraId = '';
	let reportedVideoSize = '';
	let mounted = false;
	let audioPlaySequence = 0;
	// The compositor discards every frame while the tab is hidden. Those are not render drops.
	let renderDropsNeedRebaseline = false;
	let status = $derived(track?.status ?? 'connecting');
	let videoHoldingFrozenFrame = $derived(detachingForFrozenFrame && presentedFrameReady);
	let coverVisible = $derived(
		!videoHoldingFrozenFrame && (!presentedFrameReady || status !== 'live')
	);
	let freshnessVisible = $derived(
		showFreshness && (suspensionReason !== null || status !== 'live' || !frameActivityActive)
	);
	let freshnessLabel = $derived(
		frameAgeSeconds !== null
			? `Frame ${frameAgeSeconds}s old`
			: fallbackFrameUrl
				? 'Frame time unknown'
				: 'No frame received'
	);
	let sessionId = $derived(livePeer.sessionId);
	let activeStream = $derived(track?.activeStream ?? 'sub');
	let estimatedBitrateBps = $derived(livePeer.estimatedBitrateBps);
	let liveQuality = $derived(track?.liveQuality);
	let allocatedBitrateBps = $derived(safeBitrate(liveQuality?.allocatedBitrateBps));
	let activeVariantLabel = $derived(
		liveVariantLabel(liveQuality?.activeVariantId ?? activeStream, 'Awaiting media')
	);
	let pendingVariantLabel = $derived(
		liveVariantLabel(liveQuality?.pendingVariantId ?? track?.pendingStream ?? '', 'No change')
	);
	let connectionState = $derived(livePeer.connectionState);
	let iceConnectionState = $derived(livePeer.iceConnectionState);
	let receiver = $derived(track?.receiver ?? null);
	let requestedQuality = $derived<LiveQuality>(
		track?.requestedQuality ?? quality ?? (stream === 'main' ? 'auto' : 'low')
	);
	let cameraBudget = $derived.by(() => {
		if (liveQuality === undefined) return 'Unavailable';
		if (liveQuality.selectionReason === LiveQualitySelectionReason.FIXED_DELIVERY)
			return 'Fixed delivery';
		if (
			requestedQuality !== 'auto' ||
			track?.requestedVariantId != null ||
			liveQuality.selectionReason === LiveQualitySelectionReason.MANUAL
		)
			return 'Not used for manual';
		if (liveQuality.selectionReason === LiveQualitySelectionReason.SINGLE_VARIANT)
			return 'Single variant';
		return allocatedBitrateBps === null ? 'Unknown' : formatBitrate(allocatedBitrateBps);
	});
	let resolution = $derived(
		diagnostics.width && diagnostics.height
			? `${diagnostics.width} × ${diagnostics.height}`
			: video?.videoWidth && video.videoHeight
				? `${video.videoWidth} × ${video.videoHeight}`
				: '—'
	);
	let packetLoss = $derived(
		diagnostics.packetLossPercent === null
			? compactNumber.format(diagnostics.packetsLost)
			: `${compactNumber.format(diagnostics.packetsLost)} (${diagnostics.packetLossPercent.toFixed(2)}%)`
	);
	let diagnosticsAccessibleLabel = $derived(
		diagnosticsLabel ? `${diagnosticsLabel} camera information` : 'WebRTC stream diagnostics'
	);
	let talkbackTarget = $derived(cameraName?.trim() || diagnosticsLabel?.trim() || cameraId);
	let audioAssets = $derived(livePeer.cameraAudioAssets?.[cameraId]);
	let failedCommand = $state<{ cameraId: string; message: string }>();
	let talkbackControls = $derived(livePeer.canUseMicrophone && audioAssets?.twoWayAudio === true);
	let talkbackActive = $derived(
		talkbackControls &&
			(typeof livePeer.isTalkbackActiveFor === 'function'
				? livePeer.isTalkbackActiveFor(cameraId)
				: livePeer.talkbackActive)
	);
	let activeTalkbackError = $derived(
		failedCommand?.cameraId === cameraId
			? failedCommand.message
			: showTalkbackError && talkbackControls
				? livePeer.talkbackError
				: null
	);
	let halfDuplexTalkback = $derived(audioAssets?.talkbackDuplex === 'half');
	let talkbackButtonTitle = $derived(
		talkbackActive
			? halfDuplexTalkback
				? 'Stop talkback (half-duplex)'
				: 'Stop talkback'
			: halfDuplexTalkback
				? 'Talkback (half-duplex)'
				: 'Talkback'
	);
	let cameraControlSurfaceClass = $derived(
		digitalZoom
			? 'border border-hairline-strong bg-surface/95 text-foreground shadow-sm hover:bg-accent focus-visible:z-10 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50'
			: 'border border-white/20 bg-video/85 text-white/90 shadow-sm backdrop-blur-sm hover:bg-video hover:text-white focus-visible:z-10 focus-visible:ring-2 focus-visible:ring-white/80 focus-visible:outline-none disabled:opacity-50'
	);
	let cameraControlIconClass = $derived(
		digitalZoom
			? 'grid h-full min-h-11 w-[calc(var(--focused-media-control-size,1.75rem)+4px)] min-w-11 shrink-0 place-items-center md:min-h-0 md:min-w-0'
			: 'grid h-[26px] w-7 place-items-center'
	);

	function dismissTalkbackError(): void {
		failedCommand = undefined;
		livePeer.clearTalkbackError?.();
	}

	async function runCameraCommand(command: () => Promise<void>): Promise<void> {
		const target = cameraId;
		failedCommand = undefined;
		try {
			await command();
		} catch (error) {
			failedCommand = {
				cameraId: target,
				message:
					livePeer.talkbackError ??
					(error instanceof Error
						? error.message
						: 'The recorder could not confirm the audio command.')
			};
		}
	}

	function playAudioAsset(kind: 'quickReply' | 'chime', assetId: string): Promise<void> {
		return runCameraCommand(() =>
			kind === 'quickReply'
				? livePeer.playQuickReply(cameraId, assetId)
				: livePeer.playChime(cameraId, assetId)
		);
	}

	let canForceStopTalkback = $derived(
		talkbackControls &&
			typeof livePeer.forceStopTalkback === 'function' &&
			activeTalkbackError !== null &&
			/\b(owned|already|busy|active|session)\b/i.test(activeTalkbackError)
	);

	function forceStopTalkback(): Promise<void> {
		return runCameraCommand(() => livePeer.forceStopTalkback());
	}

	function toggleTalkback(): Promise<void> {
		return runCameraCommand(() =>
			talkbackActive ? livePeer.stopTalkback() : livePeer.startTalkback({ sourceId: cameraId })
		);
	}

	onMount(() => {
		mounted = true;
		const compactMedia = window.matchMedia('(max-width: 767px)');
		const updateCompactPopover = () => {
			compactPopover = compactMedia.matches;
		};
		updateCompactPopover();
		compactMedia.addEventListener('change', updateCompactPopover);
		const detach = livePeer.attach(cameraId);
		return () => {
			mounted = false;
			streamTransitionId += 1;
			compactMedia.removeEventListener('change', updateCompactPopover);
			detach();
			clearFrozenFrameUrl();
		};
	});

	$effect(() => {
		if (!container || !onvisibilitychange) return;
		return observeGridVisibility(container, cameraId, onvisibilitychange);
	});

	$effect(() => {
		const element = video;
		if (!element) return;
		const activeCameraId = cameraId;
		const stream = track?.subscribed === false ? null : (track?.stream ?? null);
		untrack(() => {
			if (capturedCameraId !== activeCameraId) {
				capturedCameraId = activeCameraId;
				streamTransitionId += 1;
				detachingForFrozenFrame = false;
				clearFrozenFrameUrl();
			}
			if (stream) {
				streamTransitionId += 1;
				detachingForFrozenFrame = false;
				if (element.srcObject !== stream) {
					presentedFrameReady = false;
					stallBaselineAt = suspensionReason === null ? performance.now() : null;
					lastPlayNudgeAt = 0;
					element.srcObject = stream;
					element.load();
				} else if (stallBaselineAt === null && suspensionReason === null) {
					stallBaselineAt = performance.now();
					lastPlayNudgeAt = 0;
				}
				element.autoplay = true;
				element.muted = true;
				element.playsInline = true;
				void element.play().catch(() => {});
				return;
			}
			if (element.srcObject !== null) {
				stallBaselineAt = null;
				lastPlayNudgeAt = 0;
				const canCapture =
					element.videoWidth > 0 &&
					element.videoHeight > 0 &&
					element.readyState >= HTMLMediaElement.HAVE_CURRENT_DATA;
				if (canCapture) {
					if (!detachingForFrozenFrame) {
						const transitionId = ++streamTransitionId;
						detachingForFrozenFrame = true;
						void detachToFrozenFrame(element, activeCameraId, transitionId);
					}
					return;
				}
				streamTransitionId += 1;
				detachingForFrozenFrame = false;
				presentedFrameReady = false;
				element.srcObject = null;
				element.load();
			}
		});
	});

	function attemptAudioPlay(element: HTMLAudioElement): void {
		const sequence = ++audioPlaySequence;
		try {
			const playResult = element.play();
			if (playResult && typeof playResult.then === 'function') {
				void playResult.then(
					() => {
						if (mounted && sequence === audioPlaySequence && element === audio) {
							onaudioautoplayblocked?.(element.paused);
						}
					},
					() => {
						if (mounted && sequence === audioPlaySequence && element === audio) {
							onaudioautoplayblocked?.(true);
						}
					}
				);
			} else {
				onaudioautoplayblocked?.(element.paused);
			}
		} catch {
			onaudioautoplayblocked?.(true);
		}
	}

	function handleContainerPointerDown(): void {
		void livePeer.resumeAudioPlayback();
		if (audio && audioEnabled && track?.audioEnabled && audio.srcObject && audio.paused) {
			attemptAudioPlay(audio);
		}
	}

	$effect(() => {
		if (!audio) return;
		const stream = audioEnabled && track?.audioEnabled ? (track.audioStream ?? null) : null;
		audio.muted = stream === null;
		if (audio.srcObject !== stream) audio.srcObject = stream;
		if (stream) {
			attemptAudioPlay(audio);
		} else {
			audioPlaySequence += 1;
			audio.pause();
			onaudioautoplayblocked?.(false);
		}
	});

	$effect(() => {
		const element = video;
		const stream = track?.subscribed === false ? null : (track?.stream ?? null);
		if (!element || !stream || typeof element.requestVideoFrameCallback !== 'function') return;
		let active = true;
		let handle: number | null = element.requestVideoFrameCallback(function onFrame(_now, metadata) {
			if (!active || element.srcObject !== stream) return;
			if (element.videoWidth > 0 && element.videoHeight > 0) {
				presentedFrames = metadata.presentedFrames;
				presentedFrameReady = true;
				markFrameActivity();
				onframepresented?.({
					width: element.videoWidth,
					height: element.videoHeight,
					stream: activeStream,
					status
				});
			}
			if (active) handle = element.requestVideoFrameCallback(onFrame);
		});
		return () => {
			active = false;
			if (handle !== null) element.cancelVideoFrameCallback?.(handle);
		};
	});

	$effect(() => {
		if (suspensionReason !== null) {
			stallBaselineAt = null;
			lastPlayNudgeAt = 0;
		} else if (video?.srcObject != null && stallBaselineAt === null) {
			stallBaselineAt = performance.now();
			lastPlayNudgeAt = 0;
		}
	});

	$effect(() => {
		if (!video) return;
		const element = video;
		const monitor = window.setInterval(() => {
			const now = performance.now();
			if (frameActivityActive && now - lastPresentedFrameAt >= 5_000) {
				setFrameActivity(false);
			}
			if (showFreshness && lastPresentedFrameAt > 0) {
				frameAgeSeconds = Math.max(0, Math.floor((now - lastPresentedFrameAt) / 1_000));
			}
			const hiddenContainer = container?.closest('[aria-hidden="true"], [inert]') !== null;
			if (hiddenContainer) {
				if (stallBaselineAt !== null) stallBaselineAt = now;
			} else if (
				(typeof document === 'undefined' || document.visibilityState !== 'hidden') &&
				suspensionReason === null &&
				status === 'live' &&
				track?.subscribed !== false &&
				element.srcObject != null
			) {
				const stalledMs = stallBaselineAt !== null ? now - stallBaselineAt : 0;
				if (
					stalledMs >= VIDEO_PLAY_NUDGE_STALL_MS &&
					element.paused &&
					!element.ended &&
					now - lastPlayNudgeAt >= VIDEO_PLAY_NUDGE_COOLDOWN_MS
				) {
					lastPlayNudgeAt = now;
					void element.play().catch(() => {});
				}
				if (stalledMs >= TRACK_STALL_RECOVERY_MS) {
					void livePeer.recoverStalledTrack?.(cameraId)?.catch(() => undefined);
				}
			}
		}, 500);
		return () => {
			window.clearInterval(monitor);
			setFrameActivity(false);
		};
	});

	$effect(() => {
		const onVisibility = () => {
			if (document.visibilityState === 'visible') {
				renderDropsNeedRebaseline = true;
				if (stallBaselineAt !== null) stallBaselineAt = performance.now();
			}
		};
		document.addEventListener('visibilitychange', onVisibility);
		return () => document.removeEventListener('visibilitychange', onVisibility);
	});

	$effect(() => {
		if (!diagnosticsOpen) {
			previousStatsSample = null;
			return;
		}
		void refreshReceiverStats(true);
		const statsTimer = window.setInterval(() => void refreshReceiverStats(true), 1_000);
		return () => {
			window.clearInterval(statsTimer);
		};
	});

	async function handlePlaying() {
		markFrameActivity();
		livePeer.markPlaying(cameraId);
		reportPresentedFrame(typeof video?.requestVideoFrameCallback !== 'function');
		refreshVideoAspectRatio();
		void refreshReceiverStats(false);
	}

	function handleLoadedData() {
		markFrameActivity();
		if (typeof video?.requestVideoFrameCallback !== 'function') reportPresentedFrame();
	}

	function reportPresentedFrame(markReady = true) {
		if (!video || video.videoWidth <= 0 || video.videoHeight <= 0) return;
		if (markReady && track?.subscribed !== false) presentedFrameReady = true;
		onframepresented?.({
			width: video.videoWidth,
			height: video.videoHeight,
			stream: activeStream,
			status
		});
	}

	function refreshVideoAspectRatio() {
		const width = video?.videoWidth ?? 0;
		const height = video?.videoHeight ?? 0;
		videoAspectRatio = width > 0 && height > 0 ? width / height : null;
		if (width <= 0 || height <= 0) return;
		const signature = `${activeStream}:${width}x${height}`;
		if (signature === reportedVideoSize) return;
		reportedVideoSize = signature;
		onvideosizechange?.({ width, height, stream: activeStream });
	}

	function handleVideoResize() {
		refreshVideoAspectRatio();
		void refreshReceiverStats(false);
	}

	function clearFrozenFrameUrl(): void {
		if (!frozenFrameUrl) return;
		URL.revokeObjectURL(frozenFrameUrl);
		frozenFrameUrl = null;
	}

	async function decodeImageUrl(url: string): Promise<void> {
		if (typeof Image === 'undefined') return;
		const image = new Image();
		image.src = url;
		if (image.complete && image.naturalWidth > 0) return;
		await image.decode().catch(() => undefined);
	}

	async function detachToFrozenFrame(
		element: HTMLVideoElement,
		activeCameraId: string,
		transitionId: number
	): Promise<void> {
		const finishDetach = () => {
			if (!mounted || transitionId !== streamTransitionId || element !== video) return;
			detachingForFrozenFrame = false;
			presentedFrameReady = false;
			element.srcObject = null;
			element.load();
		};
		if (element.videoWidth <= 0 || element.videoHeight <= 0) {
			finishDetach();
			return;
		}
		const scale = Math.min(1, 640 / Math.max(element.videoWidth, element.videoHeight));
		const canvas = document.createElement('canvas');
		canvas.width = Math.max(1, Math.round(element.videoWidth * scale));
		canvas.height = Math.max(1, Math.round(element.videoHeight * scale));
		const context = canvas.getContext('2d');
		if (!context) {
			finishDetach();
			return;
		}
		context.drawImage(element, 0, 0, canvas.width, canvas.height);
		const blob = await new Promise<Blob | null>((resolve) =>
			canvas.toBlob(resolve, 'image/jpeg', 0.78)
		);
		if (!blob || !mounted || transitionId !== streamTransitionId || element !== video) {
			finishDetach();
			return;
		}
		const url = URL.createObjectURL(blob);
		await decodeImageUrl(url);
		if (
			!mounted ||
			transitionId !== streamTransitionId ||
			element !== video ||
			activeCameraId !== cameraId
		) {
			URL.revokeObjectURL(url);
			return;
		}
		clearFrozenFrameUrl();
		frozenFrameUrl = url;
		detachingForFrozenFrame = false;
		presentedFrameReady = false;
		element.srcObject = null;
		element.load();
		emitTimelinePerformanceEvent('GridTileFrozen', { sourceId: activeCameraId });
	}

	function markFrameActivity(): void {
		const now = performance.now();
		lastPresentedFrameAt = now;
		stallBaselineAt = now;
		lastPlayNudgeAt = 0;
		livePeer.noteTrackActivity?.(cameraId);
		if (showFreshness && frameAgeSeconds !== 0) frameAgeSeconds = 0;
		setFrameActivity(true);
	}

	function setFrameActivity(active: boolean): void {
		if (frameActivityActive === active) return;
		frameActivityActive = active;
		onframeactivitychange?.(active);
	}

	function handlePlaybackInactive(): void {
		setFrameActivity(false);
	}

	async function refreshReceiverStats(measureRate: boolean) {
		if (!receiver || statsRefreshInFlight) return;
		statsRefreshInFlight = true;
		try {
			const stats = await receiver.getStats();
			if (!mounted) return;
			const inbound = [...stats.values()].find(
				(report) => report.type === 'inbound-rtp' && report.kind === 'video'
			) as ExtendedInboundStats | undefined;
			if (!inbound) return;

			if (inbound.codecId) {
				const codec = stats.get(inbound.codecId) as { type: string; mimeType?: string } | undefined;
				if (codec?.type === 'codec' && codec.mimeType) {
					negotiatedCodec = codec.mimeType.toLowerCase();
				}
			}

			const sample: StatsSample = {
				ssrc: inbound.ssrc,
				timestamp: inbound.timestamp,
				bytesReceived: (inbound.bytesReceived ?? 0) + (inbound.headerBytesReceived ?? 0),
				framesReceived: inbound.framesReceived ?? 0,
				videoFrames: Math.max(
					video?.getVideoPlaybackQuality().totalVideoFrames ?? 0,
					inbound.framesDecoded ?? 0,
					presentedFrames
				),
				presentedFrames
			};
			let receiveBitrateBps = diagnostics.receiveBitrateBps;
			let streamFramesPerSecond = diagnostics.streamFramesPerSecond;
			let measuredFramesPerSecond = diagnostics.framesPerSecond;
			let presentedFramesPerSecond = diagnostics.presentedFramesPerSecond;
			if (
				measureRate &&
				previousStatsSample?.ssrc === sample.ssrc &&
				sample.timestamp > previousStatsSample.timestamp
			) {
				const elapsedSeconds = (sample.timestamp - previousStatsSample.timestamp) / 1_000;
				receiveBitrateBps =
					(Math.max(0, sample.bytesReceived - previousStatsSample.bytesReceived) * 8) /
					elapsedSeconds;
				streamFramesPerSecond =
					Math.max(0, sample.framesReceived - previousStatsSample.framesReceived) / elapsedSeconds;
				measuredFramesPerSecond =
					Math.max(0, sample.videoFrames - previousStatsSample.videoFrames) / elapsedSeconds;
				presentedFramesPerSecond =
					Math.max(0, sample.presentedFrames - previousStatsSample.presentedFrames) /
					elapsedSeconds;
			}
			if (measureRate) previousStatsSample = sample;

			const packetsReceived = inbound.packetsReceived ?? 0;
			const packetsLost = Math.max(0, inbound.packetsLost ?? 0);
			const packetTotal = packetsReceived + packetsLost;
			const transport = inbound.transportId
				? (stats.get(inbound.transportId) as RTCTransportStats | undefined)
				: undefined;
			const candidatePair = transport?.selectedCandidatePairId
				? (stats.get(transport.selectedCandidatePairId) as RTCIceCandidatePairStats | undefined)
				: undefined;
			const jitterBufferEmittedCount = inbound.jitterBufferEmittedCount ?? 0;
			const playbackQuality = video?.getVideoPlaybackQuality();
			const rtcFramesDropped = inbound.framesDropped ?? 0;
			const renderFramesDropped = playbackQuality?.droppedVideoFrames ?? 0;
			const dropSource = [
				inbound.ssrc,
				inbound.codecId,
				activeStream,
				inbound.frameWidth,
				inbound.frameHeight
			].join(':');
			if (dropBaseline === null) {
				dropBaseline = {
					source: dropSource,
					rtcFramesDropped: 0,
					renderFramesDropped: 0
				};
			} else if (dropBaseline.source !== dropSource) {
				dropBaseline = { source: dropSource, rtcFramesDropped, renderFramesDropped };
			}
			// The compositor never draws frames discarded while hidden, so they do not indicate a
			// rendering problem.
			if (renderDropsNeedRebaseline) {
				dropBaseline.renderFramesDropped = renderFramesDropped;
				renderDropsNeedRebaseline = false;
			}
			const framesDecoded = Math.max(
				inbound.framesDecoded ?? 0,
				playbackQuality?.totalVideoFrames ?? 0
			);

			diagnostics = {
				width: inbound.frameWidth ?? video?.videoWidth ?? null,
				height: inbound.frameHeight ?? video?.videoHeight ?? null,
				streamFramesPerSecond,
				framesPerSecond:
					inbound.framesPerSecond && inbound.framesPerSecond > 0
						? inbound.framesPerSecond
						: measuredFramesPerSecond,
				receiveBitrateBps,
				packetsReceived,
				packetsLost,
				packetLossPercent: packetTotal > 0 ? (packetsLost / packetTotal) * 100 : null,
				framesDecoded,
				presentedFramesPerSecond,
				keyFramesDecoded: inbound.keyFramesDecoded ?? 0,
				rtcFramesDropped: Math.max(0, rtcFramesDropped - dropBaseline.rtcFramesDropped),
				renderFramesDropped: Math.max(0, renderFramesDropped - dropBaseline.renderFramesDropped),
				freezeCount: inbound.freezeCount ?? 0,
				totalFreezeDurationSeconds: inbound.totalFreezesDuration ?? 0,
				jitterMs: inbound.jitter === undefined ? null : inbound.jitter * 1_000,
				jitterBufferMs:
					jitterBufferEmittedCount > 0 && inbound.jitterBufferDelay !== undefined
						? (inbound.jitterBufferDelay / jitterBufferEmittedCount) * 1_000
						: null,
				roundTripTimeMs:
					candidatePair?.currentRoundTripTime === undefined
						? null
						: candidatePair.currentRoundTripTime * 1_000,
				averageDecodeTimeMs:
					framesDecoded > 0 && inbound.totalDecodeTime !== undefined
						? (inbound.totalDecodeTime / framesDecoded) * 1_000
						: null,
				nackCount: inbound.nackCount ?? 0,
				pliCount: inbound.pliCount ?? 0,
				decoderImplementation: inbound.decoderImplementation ?? null,
				powerEfficientDecoder: inbound.powerEfficientDecoder ?? null
			};
		} finally {
			statsRefreshInFlight = false;
		}
	}

	function formatBitrate(bitsPerSecond: number | null): string {
		if (bitsPerSecond === null) return '—';
		if (bitsPerSecond >= 1_000_000) return `${(bitsPerSecond / 1_000_000).toFixed(1)} Mbps`;
		if (bitsPerSecond >= 1_000) return `${Math.round(bitsPerSecond / 1_000)} kbps`;
		return `${Math.round(bitsPerSecond)} bps`;
	}

	function formatMilliseconds(milliseconds: number | null): string {
		return milliseconds === null ? '—' : `${milliseconds.toFixed(milliseconds < 10 ? 1 : 0)} ms`;
	}

	function formatFramesPerSecond(framesPerSecond: number | null): string {
		return framesPerSecond === null ? '—' : framesPerSecond.toFixed(1);
	}

	function formatDuration(milliseconds: number | null): string {
		if (milliseconds === null) return '—';
		const totalSeconds = Math.floor(milliseconds / 1_000);
		const days = Math.floor(totalSeconds / 86_400);
		const hours = Math.floor((totalSeconds % 86_400) / 3_600);
		const minutes = Math.floor((totalSeconds % 3_600) / 60);
		const seconds = totalSeconds % 60;
		if (days > 0)
			return `${days}d ${hours.toString().padStart(2, '0')}h ${minutes.toString().padStart(2, '0')}m`;
		if (hours > 0)
			return `${hours}h ${minutes.toString().padStart(2, '0')}m ${seconds.toString().padStart(2, '0')}s`;
		if (minutes > 0) return `${minutes}m ${seconds.toString().padStart(2, '0')}s`;
		return `${seconds}s`;
	}

	function recordingIndicatorClass(
		state: NonNullable<Props['diagnosticsRecording']>['state']
	): string {
		if (state === 'recording') return 'bg-emerald-400';
		if (state === 'not-progressing') return 'bg-red-400';
		if (state === 'pending') return 'bg-amber-400';
		return 'bg-white/35';
	}

	function handleDiagnosticsEscape(event: KeyboardEvent) {
		event.stopPropagation();
	}
</script>

<div
	bind:this={container}
	role="group"
	onpointerdown={handleContainerPointerDown}
	class={[
		'relative',
		digitalZoom ? 'bg-ground' : 'bg-video',
		className,
		{ 'media-framed': mediaAspectRatio !== undefined }
	]}
	style={matchVideoAspectRatio && videoAspectRatio !== null
		? `aspect-ratio: ${videoAspectRatio}`
		: undefined}
	data-status={status}
	data-camera-id={cameraId}
	data-session-id={sessionId}
	data-stream={activeStream}
	data-pending-stream={track?.pendingStream ?? undefined}
	data-requested-quality={requestedQuality}
	data-requested-variant={track?.requestedVariantId ?? undefined}
	data-estimated-bitrate-bps={estimatedBitrateBps}
	data-codec={negotiatedCodec}
	data-frame-activity={frameActivityActive ? 'active' : 'idle'}
>
	<FocusedMediaViewport
		mediaKey={cameraId}
		enabled={digitalZoom}
		aspectRatio={videoAspectRatio ?? 16 / 9}
		onzoomchange={(scale) => (digitalZoomScale = scale)}
	>
		{#snippet toolbar()}
			{@render focusedControls?.()}
			{@render diagnosticsControls()}
		{/snippet}
		<div
			data-live-media-frame
			class="{mediaAspectRatio === undefined ? 'relative size-full' : 'media-frame'} bg-video"
			style:--live-media-ratio={mediaAspectRatio}
		>
			<video
				bind:this={video}
				autoplay
				playsinline
				muted
				onplaying={handlePlaying}
				onloadeddata={handleLoadedData}
				onloadedmetadata={handleVideoResize}
				onwaiting={handlePlaybackInactive}
				onstalled={handlePlaybackInactive}
				onpause={handlePlaybackInactive}
				onemptied={handlePlaybackInactive}
				ontimeupdate={() => {
					if (typeof video?.requestVideoFrameCallback !== 'function') {
						markFrameActivity();
						reportPresentedFrame();
					}
				}}
				onresize={handleVideoResize}
				onerror={() => {
					handlePlaybackInactive();
					livePeer.markUnavailable(cameraId);
				}}
				class="h-full w-full"
				style:object-fit={mediaFit}
			></video>
			<audio
				bind:this={audio}
				muted={!audioEnabled || !track?.audioEnabled}
				autoplay
				playsinline
				onplaying={() => onaudioautoplayblocked?.(false)}
				onpause={() => {
					if (audioEnabled && track?.audioEnabled && audio?.srcObject) {
						onaudioautoplayblocked?.(true);
					}
				}}
				class="sr-only"
				aria-label={`Audio from ${cameraId}`}
			></audio>
			{#if !presentedFrameReady}
				<div
					data-live-frame-pending
					aria-hidden="true"
					class="pointer-events-none absolute inset-0 z-10 bg-video"
				></div>
			{/if}
			{#if fallbackFrameUrl && coverVisible}
				<img
					data-peek-cached-frame
					src={fallbackFrameUrl}
					alt=""
					class="pointer-events-none absolute inset-0 z-10 size-full bg-black"
					style:object-fit={mediaFit}
				/>
			{/if}
			{#if frozenFrameUrl && coverVisible}
				<img
					src={frozenFrameUrl}
					alt=""
					class="pointer-events-none absolute inset-0 z-20 size-full bg-black"
					style:object-fit={mediaFit}
				/>
			{/if}
		</div>
	</FocusedMediaViewport>
	{#if activeTalkbackError}
		<div
			class="pointer-events-auto absolute right-2 z-40 flex max-w-[calc(100%-1rem)] items-start gap-2 rounded-sm border border-destructive/40 bg-popover/95 px-2.5 py-1.5 text-xs text-destructive shadow-md {digitalZoom
				? 'top-2'
				: diagnosticsPosition === 'bottom-right'
					? 'bottom-12'
					: 'top-10'}"
		>
			<p role="status" class="min-w-0 flex-1">{activeTalkbackError}</p>
			{#if canForceStopTalkback}
				<button
					type="button"
					class="shrink-0 rounded-xs border border-destructive/40 px-1.5 py-0.5 text-[11px] font-medium hover:bg-destructive/15 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
					onclick={() => void forceStopTalkback()}
				>
					Force stop
				</button>
			{/if}
			<button
				type="button"
				class="grid size-5 shrink-0 place-items-center rounded-xs hover:bg-destructive/15 focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none"
				aria-label="Dismiss audio alert"
				onclick={dismissTalkbackError}
			>
				<XIcon class="size-3.5" />
			</button>
		</div>
	{/if}
	{#if statusOverlay || freshnessVisible || mediaFit === 'cover'}
		<div
			class="pointer-events-none absolute inset-x-2 bottom-2 z-30 flex flex-col items-start gap-1"
		>
			{@render statusOverlay?.()}
			{#if freshnessVisible || mediaFit === 'cover'}
				<div
					data-live-frame-freshness
					class="max-w-full rounded-sm bg-black/80 px-2 py-1 text-[11px] leading-4 text-white"
				>
					{#if mediaFit === 'cover'}<span>Cropped</span>{/if}
					{#if freshnessVisible}
						<p>
							{track?.admissionError ??
								suspensionReason ??
								(status === 'unavailable' ? 'Stream unavailable' : 'Waiting for live frame')}
						</p>
						<p class="text-white/75">{freshnessLabel}</p>
					{/if}
				</div>
			{/if}
		</div>
	{/if}
	{#if !digitalZoom}
		{@render diagnosticsControls()}
	{/if}
	{#snippet diagnosticsControls()}
		{#if showDiagnostics}
			<Popover.Root bind:open={diagnosticsOpen}>
				<div
					data-live-video-camera-controls={cameraHref ? '' : undefined}
					class="z-30 flex items-stretch justify-end {digitalZoom
						? 'relative min-h-11 shrink-0 md:min-h-0'
						: `absolute right-2 max-w-[calc(100%-1rem)] ${diagnosticsPosition === 'bottom-right' ? 'bottom-2' : 'top-2'}`}"
					style:height={digitalZoom
						? 'calc(var(--focused-media-control-size, 1.75rem) + 4px)'
						: undefined}
				>
					{#if talkbackControls}
						<button
							type="button"
							class="{cameraControlIconClass} {cameraControlSurfaceClass} rounded-sm"
							aria-label={talkbackActive
								? `Stop talkback to ${talkbackTarget}${halfDuplexTalkback ? ' (half-duplex)' : ''}`
								: `Talk to ${talkbackTarget}${halfDuplexTalkback ? ' (half-duplex)' : ''}`}
							title={talkbackButtonTitle}
							disabled={status !== 'live'}
							onclick={() => void toggleTalkback()}
						>
							{#if talkbackActive}
								<MicOffIcon class="size-3.5 text-amber-400" />
							{:else}
								<MicIcon class="size-3.5" />
							{/if}
						</button>
					{/if}
					{#if (audioAssets?.quickReplies.length ?? 0) > 0 || (audioAssets?.chimes.length ?? 0) > 0}
						<details class="relative">
							<summary
								class="{cameraControlIconClass} {cameraControlSurfaceClass} cursor-pointer list-none rounded-sm"
								aria-label="Play doorbell sound"
								onkeydown={(event) => {
									const details = event.currentTarget.closest('details');
									if (event.key === 'Escape' && details?.open) {
										event.preventDefault();
										event.stopPropagation();
										details.open = false;
									}
								}}>♫</summary
							>
							<div
								class="absolute top-full right-0 z-40 mt-1 flex min-w-44 flex-col gap-1 rounded-md border border-hairline-strong bg-popover p-1.5 text-left text-popover-foreground shadow-xl"
							>
								{#each audioAssets?.quickReplies ?? [] as asset (asset.id)}
									<button
										type="button"
										class="min-h-9 rounded px-2 py-1 text-left text-xs hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50"
										disabled={livePeer.talkbackActive}
										onkeydown={(event) => {
											const details = event.currentTarget.closest('details');
											if (event.key === 'Escape' && details?.open) {
												event.preventDefault();
												event.stopPropagation();
												details.open = false;
												details.querySelector('summary')?.focus();
											}
										}}
										onclick={() => void playAudioAsset('quickReply', asset.id)}
										>{asset.label}</button
									>
								{/each}
								{#each audioAssets?.chimes ?? [] as asset (asset.id)}
									<button
										type="button"
										class="min-h-9 rounded px-2 py-1 text-left text-xs hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring focus-visible:outline-none disabled:opacity-50"
										disabled={livePeer.talkbackActive}
										onkeydown={(event) => {
											const details = event.currentTarget.closest('details');
											if (event.key === 'Escape' && details?.open) {
												event.preventDefault();
												event.stopPropagation();
												details.open = false;
												details.querySelector('summary')?.focus();
											}
										}}
										onclick={() => void playAudioAsset('chime', asset.id)}>{asset.label}</button
									>
								{/each}
							</div>
						</details>
					{/if}
					{#if cameraHref && diagnosticsLabel}
						<!-- eslint-disable svelte/no-navigation-without-resolve -->
						<a
							href={cameraHref}
							class="{cameraControlIconClass} {cameraControlSurfaceClass} rounded-l-sm border-r-0"
							aria-label={`Open ${diagnosticsLabel} camera`}
							title={`Open ${diagnosticsLabel} camera`}
						>
							<CameraIcon class="size-3.5" />
						</a>
						<!-- eslint-enable svelte/no-navigation-without-resolve -->
					{/if}
					<Popover.Trigger
						data-peek-camera-label={diagnosticsLabel ?? undefined}
						class="min-w-0 {cameraControlSurfaceClass} {cameraHref && diagnosticsLabel
							? 'rounded-r-sm'
							: 'rounded-sm'} {digitalZoom
							? 'inline-flex h-full min-h-11 min-w-11 items-center gap-2 px-2 md:min-h-0 md:min-w-[calc(var(--focused-media-control-size,1.75rem)+4px)]'
							: diagnosticsLabel
								? 'inline-flex h-[26px] items-center gap-2 px-2'
								: 'grid size-6 place-items-center'} {diagnosticsOpen
							? digitalZoom
								? 'bg-accent ring-1 ring-ring'
								: 'bg-video text-white ring-1 ring-white/40'
							: ''}"
						aria-label={diagnosticsAccessibleLabel}
					>
						{#if diagnosticsLabel}
							<span class="size-1.5 shrink-0 rounded-full {diagnosticsStatusClass}"></span>
							<span class="max-w-32 truncate text-xs font-medium lg:max-w-44"
								>{diagnosticsLabel}</span
							>
							<span class="h-3.5 w-px shrink-0 {digitalZoom ? 'bg-hairline-strong' : 'bg-white/20'}"
							></span>
						{/if}
						<InfoIcon class="size-3.5 shrink-0" />
					</Popover.Trigger>
				</div>
				<Popover.Portal>
					<Popover.Content
						role="dialog"
						side={compactPopover ? 'bottom' : 'left'}
						align={compactPopover ? 'end' : 'start'}
						sideOffset={6}
						collisionPadding={8}
						class="z-50 flex max-h-[min(70vh,calc(100vh-1rem),var(--bits-popover-content-available-height))] w-72 max-w-[calc(100vw-1rem)] flex-col overflow-hidden rounded-md border border-hairline-strong bg-popover text-left text-[11px] text-popover-foreground shadow-2xl dark:border-white/15 dark:bg-zinc-950/97 dark:text-white dark:backdrop-blur-md"
						aria-label={diagnosticsAccessibleLabel}
						trapFocus={false}
						onEscapeKeydown={handleDiagnosticsEscape}
					>
						<div data-web-rtc-diagnostics={cameraId} class="flex min-h-0 flex-1 flex-col">
							<div
								class="flex shrink-0 items-center justify-between gap-3 border-b border-hairline px-3 py-2.5 dark:border-white/10"
							>
								<div class="flex items-center gap-2">
									<span
										class="size-1.5 rounded-full {status === 'live'
											? 'bg-emerald-500 dark:bg-emerald-400'
											: 'bg-amber-500 dark:bg-amber-400'}"
									></span>
									<span class="font-semibold text-foreground dark:text-white"
										>{diagnosticsLabel ? 'Camera info' : 'WebRTC'}</span
									>
								</div>
								<span class="font-mono text-2xs text-text-faint tabular-nums dark:text-white/45"
									>#{sessionId ?? '—'}</span
								>
							</div>

							<dl
								class="grid min-h-0 flex-1 grid-cols-[auto_minmax(0,1fr)] items-baseline gap-x-4 gap-y-1.5 overflow-y-auto px-3 py-2.5 pb-4 [&>dd]:min-w-0 [&>dd]:text-right [&>dd]:break-words [&>dd]:tabular-nums [&>dt]:whitespace-nowrap [&>dt]:text-text-muted dark:[&>dt]:text-white/60"
							>
								{#if diagnosticsRecording}
									<dt>Recording</dt>
									<dd
										data-web-rtc-recording={cameraId}
										data-recording-state={diagnosticsRecording.state}
										class="flex max-w-full items-center justify-end gap-1.5 justify-self-end text-right font-medium"
									>
										<span
											class="size-1.5 shrink-0 rounded-full {recordingIndicatorClass(
												diagnosticsRecording.state
											)}"
										></span>
										<span>{diagnosticsRecording.detail}</span>
									</dd>
									<dt>Camera session</dt>
									<dd data-camera-session-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.sessionDurationMs)}
									</dd>
									<dt>Main recorded</dt>
									<dd data-main-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.mainDurationMs)}
									</dd>
									<dt>Sub recorded</dt>
									<dd data-sub-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.subDurationMs)}
									</dd>
									<dt>Total recorded</dt>
									<dd data-total-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.totalDurationMs)}
									</dd>
									<div class="col-span-2 my-1 border-t border-hairline dark:border-white/10"></div>
								{/if}
								<dt>Requested quality</dt>
								<dd class="text-right font-medium capitalize">
									{track?.requestedVariantId ?? requestedQuality}
								</dd>
								<dt>Active stream</dt>
								<dd class="font-mono" data-web-rtc-metric="active-stream">{activeVariantLabel}</dd>
								<dt>Pending stream</dt>
								<dd class="font-mono" data-web-rtc-metric="pending-stream">
									{pendingVariantLabel}
								</dd>
								<dt>Codec</dt>
								<dd class="font-mono uppercase">{negotiatedCodec?.replace('video/', '') ?? '—'}</dd>
								<dt>Resolution</dt>
								<dd class="font-mono">{resolution}</dd>
								{#if digitalZoom}
									<dt>Digital zoom</dt>
									<dd class="font-mono">{digitalZoomScale.toFixed(1)}x</dd>
								{/if}
								<dt>Stream FPS</dt>
								<dd class="font-mono">
									{formatFramesPerSecond(diagnostics.streamFramesPerSecond)}
								</dd>
								<dt>Decoded FPS</dt>
								<dd class="font-mono">{formatFramesPerSecond(diagnostics.framesPerSecond)}</dd>
								<dt>Receive bitrate</dt>
								<dd class="font-mono" data-web-rtc-metric="receive-bitrate">
									{formatBitrate(diagnostics.receiveBitrateBps)}
								</dd>
								<dt>Session network estimate</dt>
								<dd class="font-mono" data-web-rtc-metric="session-network-estimate">
									{estimatedBitrateBps === null ? 'Unknown' : formatBitrate(estimatedBitrateBps)}
								</dd>
								<dt>Camera budget</dt>
								<dd class="font-mono" data-web-rtc-metric="allocated-bitrate">{cameraBudget}</dd>
								<dt>Auto status</dt>
								<dd
									class="font-mono text-amber-700 dark:text-amber-300"
									data-web-rtc-metric="quality-reason"
								>
									{liveQualityReason(liveQuality?.selectionReason)}
								</dd>

								<div class="col-span-2 my-1 border-t border-hairline dark:border-white/10"></div>

								<dt>Packets received</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.packetsReceived)}</dd>
								<dt>Packets lost</dt>
								<dd
									class="font-mono {diagnostics.packetsLost > 0
										? 'text-amber-700 dark:text-amber-300'
										: ''}"
								>
									{packetLoss}
								</dd>
								<dt>Jitter</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.jitterMs)}</dd>
								{#if track?.liveAudio}
									<dt>Live timing{track.liveAudio.preview ? ' preview' : ''}</dt>
									<dd class="font-mono"
										>{track.liveAudio.appliedOffsetMs === 0
											? '0 ms'
											: track.liveAudio.appliedOffsetMs > 0
												? `Audio +${track.liveAudio.appliedOffsetMs} ms`
												: `Video +${-track.liveAudio.appliedOffsetMs} ms`}</dd
									>
									{#if track.liveAudio.preview}
										<dt>Saved audio offset</dt>
										<dd class="font-mono">{track.liveAudio.configuredOffsetMs} ms</dd>
									{/if}
									<dt>Profile timing queue</dt>
									<dd class="font-mono"
										>Audio {track.liveAudio.heldAudioBytes} B · Video {track.liveAudio
											.heldVideoBytes} B ({track.liveAudio.heldVideoFrames} frames)</dd
									>
									<dt>Profile timing drops</dt>
									<dd class="font-mono"
										>{track.liveAudio.capacityDrops.toString()} capacity · {track.liveAudio.expiredDrops.toString()}
										expired</dd
									>

									{#if track.audioTiming && track.audioVariantId !== track.activeStream}
										<dt>Audio profile</dt>
										<dd class="font-mono"
											>{track.audioVariantId} · {track.audioTiming.appliedOffsetMs} ms</dd
										>
									{/if}
								{/if}
								<dt>Jitter buffer</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.jitterBufferMs)}</dd>
								<dt>Round trip</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.roundTripTimeMs)}</dd>
								<dt>Feedback</dt>
								<dd class="font-mono">
									{diagnostics.pliCount} PLI · {diagnostics.nackCount} NACK
								</dd>

								<div class="col-span-2 my-1 border-t border-hairline dark:border-white/10"></div>

								<dt>Frames decoded</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.framesDecoded)}</dd>
								<dt>Presented</dt>
								<dd class="font-mono">
									{diagnostics.presentedFramesPerSecond === null
										? '—'
										: `${diagnostics.presentedFramesPerSecond.toFixed(1)} fps`}
								</dd>
								<dt>Keyframes decoded</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.keyFramesDecoded)}</dd>
								<dt>RTC drops</dt>
								<dd
									class="font-mono {diagnostics.rtcFramesDropped > 0
										? 'text-amber-700 dark:text-amber-300'
										: ''}"
								>
									{compactNumber.format(diagnostics.rtcFramesDropped)}
								</dd>
								<dt>Render drops</dt>
								<dd
									class="font-mono {diagnostics.renderFramesDropped > 0
										? 'text-amber-700 dark:text-amber-300'
										: ''}"
								>
									{compactNumber.format(diagnostics.renderFramesDropped)}
								</dd>
								<dt>Decode time</dt>
								<dd class="font-mono">
									{formatMilliseconds(diagnostics.averageDecodeTimeMs)}
								</dd>
								<dt>Freezes</dt>
								<dd class="font-mono">
									{diagnostics.freezeCount} · {diagnostics.totalFreezeDurationSeconds.toFixed(1)} s
								</dd>
								<dt>Decoder</dt>
								<dd
									class="max-w-full justify-self-end truncate text-right"
									title={diagnostics.decoderImplementation ?? ''}
								>
									{diagnostics.decoderImplementation ??
										'Browser'}{diagnostics.powerEfficientDecoder === true ? ' · HW' : ''}
								</dd>
								<dt>Connection</dt>
								<dd class="font-mono">{connectionState} · {iceConnectionState}</dd>
							</dl>
						</div>
					</Popover.Content>
				</Popover.Portal>
			</Popover.Root>
		{/if}
	{/snippet}
	{#if standbyLabel && !frozenFrameUrl && !fallbackFrameUrl && !presentedFrameReady && (status === 'queued' || status === 'unavailable')}
		<div
			data-live-filmstrip-standby={status}
			class="pointer-events-none absolute inset-0 z-20 flex flex-col items-center justify-center gap-0.5 bg-surface/95 px-2 text-center"
		>
			<span class="max-w-full truncate text-[11px] font-medium text-foreground">{standbyLabel}</span
			>
			<span class="text-[10px] text-text-muted">
				{status === 'unavailable' ? 'Unavailable' : 'Standby'}
			</span>
		</div>
	{:else if !showFreshness && status === 'unavailable'}
		<div class="pointer-events-none absolute inset-0 z-20 grid place-items-center bg-black/35">
			<span class="rounded-sm bg-black/70 px-2 py-1 text-xs font-medium text-white/70"
				>Live view unavailable</span
			>
		</div>
	{:else if !showFreshness && status === 'queued' && showQueuedOverlay && !frozenFrameUrl}
		<div
			class="pointer-events-none absolute inset-0 z-20 grid place-items-center {fallbackFrameUrl
				? ''
				: 'bg-black/35'}"
		>
			<span
				class="rounded-sm bg-black/70 px-2 py-1 text-xs font-medium {fallbackFrameUrl
					? 'text-amber-200'
					: 'text-white/70'}"
			>
				{fallbackFrameUrl ? 'RESTORING' : 'Queued'}
			</span>
		</div>
	{/if}
</div>

<style>
	.media-framed {
		container-type: size;
	}
	.media-frame {
		position: absolute;
		top: 50%;
		left: 50%;
		width: min(100cqw, calc(100cqh * var(--live-media-ratio)));
		height: min(100cqh, calc(100cqw / var(--live-media-ratio)));
		transform: translate(-50%, -50%);
		overflow: hidden;
	}
</style>
