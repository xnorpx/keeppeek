<script module lang="ts">
	const compactNumber = new Intl.NumberFormat(undefined, {
		notation: 'compact',
		maximumFractionDigits: 1
	});
</script>

<script lang="ts">
	import { onMount, type Snippet } from 'svelte';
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
		class?: string;
	};

	let {
		cameraId,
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
	let frameAgeSeconds = $state<number | null>(null);
	let frameActivityActive = $state(false);
	let frozenFrameUrl = $state<string | null>(null);
	let reportedVideoSize = '';
	let mounted = false;
	// The compositor discards every frame while the tab is hidden; those are not render drops.
	let renderDropsNeedRebaseline = false;
	let status = $derived(track?.status ?? 'connecting');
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
	let audioAssets = $derived(livePeer.cameraAudioAssets?.[cameraId]);
	let failedCommand = $state<{ cameraId: string; message: string }>();
	let talkbackControls = $derived(livePeer.canUseMicrophone && audioAssets?.twoWayAudio === true);
	let talkbackActive = $derived(talkbackControls && livePeer.talkbackActive);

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

	function toggleTalkback(): Promise<void> {
		return runCameraCommand(() =>
			talkbackActive ? livePeer.stopTalkback() : livePeer.startTalkback({ sourceId: cameraId })
		);
	}

	onMount(() => {
		mounted = true;
		const detach = livePeer.attach(cameraId);
		return () => {
			mounted = false;
			detach();
			if (frozenFrameUrl) URL.revokeObjectURL(frozenFrameUrl);
		};
	});

	$effect(() => {
		if (!container || !onvisibilitychange) return;
		return observeGridVisibility(container, cameraId, onvisibilitychange);
	});

	$effect(() => {
		if (!video) return;
		const stream = track?.subscribed === false ? null : (track?.stream ?? null);
		if (video.srcObject !== stream) {
			presentedFrameReady = false;
			if (video.srcObject && !stream) void captureFrozenFrame(video);
			video.srcObject = stream;
			video.load();
		}
		if (stream) {
			video.autoplay = true;
			video.muted = true;
			video.playsInline = true;
			void video.play().catch(() => {});
		}
	});

	$effect(() => {
		if (!audio) return;
		const stream = audioEnabled && track?.audioEnabled ? (track.audioStream ?? null) : null;
		audio.muted = stream === null;
		if (audio.srcObject !== stream) audio.srcObject = stream;
		if (stream) {
			void audio.play().catch(() => {});
		} else {
			audio.pause();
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
		if (!video) return;
		const monitor = window.setInterval(() => {
			if (frameActivityActive && performance.now() - lastPresentedFrameAt >= 5_000) {
				setFrameActivity(false);
			}
			if (showFreshness && lastPresentedFrameAt > 0) {
				frameAgeSeconds = Math.max(
					0,
					Math.floor((performance.now() - lastPresentedFrameAt) / 1_000)
				);
			}
		}, 500);
		return () => {
			window.clearInterval(monitor);
			setFrameActivity(false);
		};
	});

	$effect(() => {
		const onVisibility = () => {
			if (document.visibilityState === 'visible') renderDropsNeedRebaseline = true;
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
		if (frozenFrameUrl) {
			URL.revokeObjectURL(frozenFrameUrl);
			frozenFrameUrl = null;
		}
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

	async function captureFrozenFrame(element: HTMLVideoElement): Promise<void> {
		if (element.videoWidth <= 0 || element.videoHeight <= 0) return;
		const scale = Math.min(1, 640 / Math.max(element.videoWidth, element.videoHeight));
		const canvas = document.createElement('canvas');
		canvas.width = Math.max(1, Math.round(element.videoWidth * scale));
		canvas.height = Math.max(1, Math.round(element.videoHeight * scale));
		const context = canvas.getContext('2d');
		if (!context) return;
		context.drawImage(element, 0, 0, canvas.width, canvas.height);
		const blob = await new Promise<Blob | null>((resolve) =>
			canvas.toBlob(resolve, 'image/jpeg', 0.78)
		);
		if (!blob || !mounted || element.srcObject) return;
		const url = URL.createObjectURL(blob);
		if (frozenFrameUrl) URL.revokeObjectURL(frozenFrameUrl);
		frozenFrameUrl = url;
		emitTimelinePerformanceEvent('GridTileFrozen', { sourceId: cameraId });
	}

	function markFrameActivity(): void {
		lastPresentedFrameAt = performance.now();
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
			// Frames discarded while the tab was hidden were never composited, so they
			// are not evidence of a rendering problem.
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
	onpointerdown={() => void livePeer.resumeAudioPlayback()}
	class="relative bg-video {className}"
	class:media-framed={mediaAspectRatio !== undefined}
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
			class={mediaAspectRatio === undefined ? 'relative size-full' : 'media-frame'}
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
			{#if fallbackFrameUrl && (!presentedFrameReady || status !== 'live')}
				<img
					data-peek-cached-frame
					src={fallbackFrameUrl}
					alt=""
					class="pointer-events-none absolute inset-0 z-10 size-full bg-black"
					style:object-fit={mediaFit}
				/>
			{/if}
			{#if frozenFrameUrl && status !== 'live'}
				<img
					src={frozenFrameUrl}
					alt=""
					class="pointer-events-none absolute inset-0 z-20 size-full bg-black"
					style:object-fit={mediaFit}
				/>
			{/if}
		</div>
	</FocusedMediaViewport>
	{#if failedCommand?.cameraId === cameraId}
		<p
			role="status"
			class="absolute top-10 right-2 z-30 max-w-[calc(100%-1rem)] rounded bg-black/90 p-2 text-xs text-white"
			>{failedCommand.message}</p
		>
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
						? 'relative mr-2 shrink-0'
						: `absolute right-2 max-w-[calc(100%-1rem)] ${diagnosticsPosition === 'bottom-right' ? 'bottom-2' : 'top-2'}`}"
					style:height={digitalZoom
						? 'calc(var(--focused-media-control-size, 1.75rem) + 4px)'
						: undefined}
				>
					{#if talkbackControls}
						<button
							type="button"
							class="grid size-6 place-items-center rounded-sm border border-white/15 bg-black/65 text-white/65 shadow-sm backdrop-blur-sm hover:bg-black/85 hover:text-white focus-visible:z-10 focus-visible:ring-2 focus-visible:ring-white/70 focus-visible:outline-none disabled:opacity-50"
							aria-label={talkbackActive ? `Stop talkback to ${cameraId}` : `Talk to ${cameraId}`}
							title={talkbackActive ? 'Stop talkback' : 'Talkback'}
							disabled={status !== 'live'}
							onclick={() => void toggleTalkback()}
						>
							{#if talkbackActive}
								<MicOffIcon class="size-3.5 text-amber-300" />
							{:else}
								<MicIcon class="size-3.5" />
							{/if}
						</button>
					{/if}
					{#if (audioAssets?.quickReplies.length ?? 0) > 0 || (audioAssets?.chimes.length ?? 0) > 0}
						<details class="relative">
							<summary
								class="grid size-6 cursor-pointer list-none place-items-center rounded-sm border border-white/15 bg-black/65 text-white/65 hover:bg-black/85 focus-visible:ring-2 focus-visible:ring-white/70"
								aria-label="Play doorbell sound">♫</summary
							>
							<div
								class="absolute top-8 right-0 z-40 flex min-w-40 flex-col gap-1 rounded-md border border-white/15 bg-zinc-950/95 p-2 text-left shadow-xl"
							>
								{#each audioAssets?.quickReplies ?? [] as asset (asset.id)}
									<button
										type="button"
										class="rounded px-2 py-1 text-left text-xs text-white/80 hover:bg-white/10 disabled:opacity-50"
										disabled={livePeer.talkbackActive}
										onclick={() => void playAudioAsset('quickReply', asset.id)}
										>{asset.label}</button
									>
								{/each}
								{#each audioAssets?.chimes ?? [] as asset (asset.id)}
									<button
										type="button"
										class="rounded px-2 py-1 text-left text-xs text-white/80 hover:bg-white/10 disabled:opacity-50"
										disabled={livePeer.talkbackActive}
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
							class="grid shrink-0 place-items-center rounded-l-sm border border-r-0 border-white/15 bg-black/65 text-white/65 shadow-sm backdrop-blur-sm hover:bg-black/85 hover:text-white focus-visible:z-10 focus-visible:ring-2 focus-visible:ring-white/70 focus-visible:outline-none {digitalZoom
								? 'h-full w-[var(--focused-media-control-size,1.75rem)]'
								: 'h-[26px] w-7'}"
							aria-label={`Open ${diagnosticsLabel} camera`}
							title={`Open ${diagnosticsLabel} camera`}
						>
							<CameraIcon class="size-3.5" />
						</a>
						<!-- eslint-enable svelte/no-navigation-without-resolve -->
					{/if}
					<Popover.Trigger
						data-peek-camera-label={diagnosticsLabel ?? undefined}
						class="min-w-0 border border-white/15 bg-black/65 text-white/65 shadow-sm backdrop-blur-sm hover:bg-black/85 hover:text-white focus-visible:z-10 focus-visible:ring-2 focus-visible:ring-white/70 focus-visible:outline-none {cameraHref &&
						diagnosticsLabel
							? 'rounded-r-sm'
							: 'rounded-sm'} {digitalZoom
							? 'inline-flex h-full min-w-[var(--focused-media-control-size,1.75rem)] items-center gap-2 px-2'
							: diagnosticsLabel
								? 'inline-flex h-[26px] items-center gap-2 px-2'
								: 'grid size-6 place-items-center'} {diagnosticsOpen
							? 'bg-black/90 text-white ring-1 ring-white/35'
							: ''}"
						aria-label={diagnosticsAccessibleLabel}
					>
						{#if diagnosticsLabel}
							<span class="size-1.5 shrink-0 rounded-full {diagnosticsStatusClass}"></span>
							<span class="max-w-36 truncate text-xs font-medium">{diagnosticsLabel}</span>
							<span class="h-3.5 w-px shrink-0 bg-white/15"></span>
						{/if}
						<InfoIcon class="size-3.5 shrink-0" />
					</Popover.Trigger>
				</div>
				<Popover.Portal>
					<Popover.Content
						role="dialog"
						side="left"
						align="start"
						sideOffset={6}
						collisionPadding={8}
						class="z-50 max-h-[calc(100vh-1rem)] w-72 max-w-[calc(100vw-1rem)] overflow-y-auto rounded-md border border-white/15 bg-zinc-950/97 p-3 text-left text-[11px] text-white shadow-2xl backdrop-blur-md"
						aria-label={diagnosticsAccessibleLabel}
						trapFocus={false}
						onEscapeKeydown={handleDiagnosticsEscape}
					>
						<div data-web-rtc-diagnostics={cameraId}>
							<div
								class="mb-2 flex items-center justify-between gap-3 border-b border-white/10 pb-2"
							>
								<div class="flex items-center gap-2">
									<span
										class="size-1.5 rounded-full {status === 'live'
											? 'bg-emerald-400'
											: 'bg-amber-400'}"
									></span>
									<span class="font-semibold text-white"
										>{diagnosticsLabel ? 'Camera info' : 'WebRTC'}</span
									>
								</div>
								<span class="font-mono text-[10px] text-white/45">#{sessionId ?? '—'}</span>
							</div>

							<dl class="grid grid-cols-[minmax(0,1fr)_auto] gap-x-4 gap-y-1.5">
								{#if diagnosticsRecording}
									<dt class="text-white/45">Recording</dt>
									<dd
										data-web-rtc-recording={cameraId}
										data-recording-state={diagnosticsRecording.state}
										class="flex max-w-44 items-center justify-end gap-1.5 text-right font-medium"
									>
										<span
											class="size-1.5 shrink-0 rounded-full {recordingIndicatorClass(
												diagnosticsRecording.state
											)}"
										></span>
										<span>{diagnosticsRecording.detail}</span>
									</dd>
									<dt class="text-white/45">Camera session</dt>
									<dd data-camera-session-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.sessionDurationMs)}
									</dd>
									<dt class="text-white/45">Main recorded</dt>
									<dd data-main-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.mainDurationMs)}
									</dd>
									<dt class="text-white/45">Sub recorded</dt>
									<dd data-sub-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.subDurationMs)}
									</dd>
									<dt class="text-white/45">Total recorded</dt>
									<dd data-total-recorded-duration={cameraId} class="font-mono">
										{formatDuration(diagnosticsRecording.totalDurationMs)}
									</dd>
									<div class="col-span-2 my-1 border-t border-white/10"></div>
								{/if}
								<dt class="text-white/45">Requested quality</dt>
								<dd class="text-right font-medium capitalize">
									{track?.requestedVariantId ?? requestedQuality}
								</dd>
								<dt class="text-white/45">Active stream</dt>
								<dd class="font-mono" data-web-rtc-metric="active-stream">{activeVariantLabel}</dd>
								<dt class="text-white/45">Pending stream</dt>
								<dd class="font-mono" data-web-rtc-metric="pending-stream">
									{pendingVariantLabel}
								</dd>
								<dt class="text-white/45">Codec</dt>
								<dd class="font-mono uppercase">{negotiatedCodec?.replace('video/', '') ?? '—'}</dd>
								<dt class="text-white/45">Resolution</dt>
								<dd class="font-mono">{resolution}</dd>
								{#if digitalZoom}
									<dt class="text-white/45">Digital zoom</dt>
									<dd class="font-mono">{digitalZoomScale.toFixed(1)}x</dd>
								{/if}
								<dt class="text-white/45">Stream FPS</dt>
								<dd class="font-mono">
									{formatFramesPerSecond(diagnostics.streamFramesPerSecond)}
								</dd>
								<dt class="text-white/45">Decoded FPS</dt>
								<dd class="font-mono">{formatFramesPerSecond(diagnostics.framesPerSecond)}</dd>
								<dt class="text-white/45">Receive bitrate</dt>
								<dd class="font-mono" data-web-rtc-metric="receive-bitrate">
									{formatBitrate(diagnostics.receiveBitrateBps)}
								</dd>
								<dt class="text-white/45">Session network estimate</dt>
								<dd class="font-mono" data-web-rtc-metric="session-network-estimate">
									{estimatedBitrateBps === null ? 'Unknown' : formatBitrate(estimatedBitrateBps)}
								</dd>
								<dt class="text-white/45">Camera budget</dt>
								<dd class="font-mono" data-web-rtc-metric="allocated-bitrate">{cameraBudget}</dd>
								<dt class="text-white/45">Auto status</dt>
								<dd class="font-mono text-amber-300" data-web-rtc-metric="quality-reason">
									{liveQualityReason(liveQuality?.selectionReason)}
								</dd>

								<div class="col-span-2 my-1 border-t border-white/10"></div>

								<dt class="text-white/45">Packets received</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.packetsReceived)}</dd>
								<dt class="text-white/45">Packets lost</dt>
								<dd class="font-mono {diagnostics.packetsLost > 0 ? 'text-amber-300' : ''}">
									{packetLoss}
								</dd>
								<dt class="text-white/45">Jitter</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.jitterMs)}</dd>
								{#if track?.liveAudio}
									<dt class="text-white/45"
										>Live timing{track.liveAudio.preview ? ' preview' : ''}</dt
									>
									<dd class="font-mono"
										>{track.liveAudio.appliedOffsetMs === 0
											? '0 ms'
											: track.liveAudio.appliedOffsetMs > 0
												? `Audio +${track.liveAudio.appliedOffsetMs} ms`
												: `Video +${-track.liveAudio.appliedOffsetMs} ms`}</dd
									>
									{#if track.liveAudio.preview}
										<dt class="text-white/45">Saved audio offset</dt>
										<dd class="font-mono">{track.liveAudio.configuredOffsetMs} ms</dd>
									{/if}
									<dt class="text-white/45">Profile timing queue</dt>
									<dd class="font-mono"
										>Audio {track.liveAudio.heldAudioBytes} B · Video {track.liveAudio
											.heldVideoBytes} B ({track.liveAudio.heldVideoFrames} frames)</dd
									>
									<dt class="text-white/45">Profile timing drops</dt>
									<dd class="font-mono"
										>{track.liveAudio.capacityDrops.toString()} capacity · {track.liveAudio.expiredDrops.toString()}
										expired</dd
									>

									{#if track.audioTiming && track.audioVariantId !== track.activeStream}
										<dt class="text-white/45">Audio profile</dt>
										<dd class="font-mono"
											>{track.audioVariantId} · {track.audioTiming.appliedOffsetMs} ms</dd
										>
									{/if}
								{/if}
								<dt class="text-white/45">Jitter buffer</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.jitterBufferMs)}</dd>
								<dt class="text-white/45">Round trip</dt>
								<dd class="font-mono">{formatMilliseconds(diagnostics.roundTripTimeMs)}</dd>
								<dt class="text-white/45">Feedback</dt>
								<dd class="font-mono">
									{diagnostics.pliCount} PLI · {diagnostics.nackCount} NACK
								</dd>

								<div class="col-span-2 my-1 border-t border-white/10"></div>

								<dt class="text-white/45">Frames decoded</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.framesDecoded)}</dd>
								<dt class="text-white/45">Presented</dt>
								<dd class="font-mono">
									{diagnostics.presentedFramesPerSecond === null
										? '—'
										: `${diagnostics.presentedFramesPerSecond.toFixed(1)} fps`}
								</dd>
								<dt class="text-white/45">Keyframes decoded</dt>
								<dd class="font-mono">{compactNumber.format(diagnostics.keyFramesDecoded)}</dd>
								<dt class="text-white/45">RTC drops</dt>
								<dd class="font-mono {diagnostics.rtcFramesDropped > 0 ? 'text-amber-300' : ''}">
									{compactNumber.format(diagnostics.rtcFramesDropped)}
								</dd>
								<dt class="text-white/45">Render drops</dt>
								<dd class="font-mono {diagnostics.renderFramesDropped > 0 ? 'text-amber-300' : ''}">
									{compactNumber.format(diagnostics.renderFramesDropped)}
								</dd>
								<dt class="text-white/45">Decode time</dt>
								<dd class="font-mono">
									{formatMilliseconds(diagnostics.averageDecodeTimeMs)}
								</dd>
								<dt class="text-white/45">Freezes</dt>
								<dd class="font-mono">
									{diagnostics.freezeCount} · {diagnostics.totalFreezeDurationSeconds.toFixed(1)} s
								</dd>
								<dt class="text-white/45">Decoder</dt>
								<dd
									class="max-w-40 truncate text-right"
									title={diagnostics.decoderImplementation ?? ''}
								>
									{diagnostics.decoderImplementation ??
										'Browser'}{diagnostics.powerEfficientDecoder === true ? ' · HW' : ''}
								</dd>
								<dt class="text-white/45">Connection</dt>
								<dd class="font-mono">{connectionState} · {iceConnectionState}</dd>
							</dl>
						</div>
					</Popover.Content>
				</Popover.Portal>
			</Popover.Root>
		{/if}
	{/snippet}
	{#if !showFreshness && status === 'unavailable'}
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
