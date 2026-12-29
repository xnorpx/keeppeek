<script lang="ts">
	import Bell from '@lucide/svelte/icons/bell';
	import Camera from '@lucide/svelte/icons/camera';
	import Expand from '@lucide/svelte/icons/expand';
	import ExternalLink from '@lucide/svelte/icons/external-link';
	import Lightbulb from '@lucide/svelte/icons/lightbulb';
	import Lock from '@lucide/svelte/icons/lock';
	import LockOpen from '@lucide/svelte/icons/lock-open';
	import Maximize2 from '@lucide/svelte/icons/maximize-2';
	import Mic from '@lucide/svelte/icons/mic';
	import MicOff from '@lucide/svelte/icons/mic-off';
	import Minus from '@lucide/svelte/icons/minus';
	import Move from '@lucide/svelte/icons/move';
	import PictureInPicture2 from '@lucide/svelte/icons/picture-in-picture-2';
	import Play from '@lucide/svelte/icons/play';
	import Plus from '@lucide/svelte/icons/plus';
	import Power from '@lucide/svelte/icons/power';
	import RotateCcw from '@lucide/svelte/icons/rotate-ccw';
	import Shield from '@lucide/svelte/icons/shield';
	import ShieldOff from '@lucide/svelte/icons/shield-off';
	import VideoOff from '@lucide/svelte/icons/video-off';
	import Volume2 from '@lucide/svelte/icons/volume-2';
	import VolumeX from '@lucide/svelte/icons/volume-x';
	import { createFocusedMediaControls } from '../focused-media-gestures';
	import type {
		CardAction,
		CardActionIcon,
		CardAspectRatio,
		CardFeatures,
		CardFit,
		ControlsMode
	} from './config';
	import type {
		AudioStreamState,
		CameraCapabilities,
		PtzMovement,
		PtzPresetChoice,
		StreamState
	} from './connection-manager';
	import type { VideoTileStats } from './direct-peer';
	import DoorbellPopover from './DoorbellPopover.svelte';
	import PtzOverlay from './PtzOverlay.svelte';

	type BadgeChip = { label: string; value: string; active: boolean };
	type DetectionBadge = { eventType: string; confidence: number | null };

	type Props = {
		title: string;
		state?: StreamState;
		audioState?: AudioStreamState;
		capabilities?: CameraCapabilities;
		recentEvent?: DetectionBadge | null;
		playbackUrl?: string | null;
		playbackPlaying?: boolean;
		playbackRate?: number;
		isAdmin?: boolean;
		talkbackActive?: boolean;
		unmuted?: boolean;
		ratio: CardAspectRatio;
		fit: CardFit;
		controlsMode: ControlsMode;
		showName: boolean;
		showStatus: boolean;
		showStats: boolean;
		focused: boolean;
		compact?: boolean;
		features: CardFeatures;
		badges?: readonly BadgeChip[];
		actions?: readonly CardAction[];
		onfocus?: () => void;
		onplaybacktime?: (currentTimeSeconds: number) => void;
		ontogglemute?: () => void;
		onstarttalkback?: () => void;
		onstoptalkback?: () => void;
		onplayreply?: (assetId: string) => void;
		onplaychime?: (assetId: string) => void;
		onptzmove?: (movement: PtzMovement) => void;
		onptzstop?: () => void;
		onlistpresets?: () => Promise<PtzPresetChoice[]>;
		ongotopreset?: (presetId: number) => void;
		onsnapshot?: () => Promise<{ dataUrl: string; contentType: string } | null>;
		ongetstats?: () => Promise<VideoTileStats | null>;
		onaction?: (action: CardAction) => void;
		onzoomchange?: (scale: number) => void;
	};

	let {
		title,
		state: streamState,
		audioState,
		capabilities,
		recentEvent = null,
		playbackUrl = null,
		playbackPlaying = true,
		playbackRate = 1,
		isAdmin = false,
		talkbackActive = false,
		unmuted = false,
		ratio,
		fit,
		controlsMode,
		showName,
		showStatus,
		showStats,
		focused,
		compact = false,
		features,
		badges = [],
		actions = [],
		onfocus,
		onplaybacktime,
		ontogglemute,
		onstarttalkback,
		onstoptalkback,
		onplayreply,
		onplaychime,
		onptzmove,
		onptzstop,
		onlistpresets,
		ongotopreset,
		onsnapshot,
		ongetstats,
		onaction,
		onzoomchange
	}: Props = $props();

	let tileElement: HTMLElement | undefined = $state();
	let viewportElement: HTMLElement | undefined = $state();
	let layerElement: HTMLElement | undefined = $state();
	let video: HTMLVideoElement | undefined = $state();
	let audioElement: HTMLAudioElement | undefined = $state();
	let playing = $state(false);
	let blocked = $state(false);
	let playbackError = $state(false);
	let volume = $state(0.8);
	let ptzOpen = $state(false);
	let doorbellOpen = $state(false);
	let zoomScale = $state(1);
	let naturalRatio = $state<string | null>(null);
	let stats = $state.raw<VideoTileStats | null>(null);
	let zoomControls: ReturnType<typeof createFocusedMediaControls> | null = null;

	let stream = $derived(streamState?.stream ?? null);
	let rtpAudioStream = $derived(audioState?.delivery === 'rtp' ? audioState.stream : null);
	let computedRatio = $derived(
		ratio === 'auto' ? (naturalRatio ?? '16 / 9') : ratio.replace(':', ' / ')
	);
	let canAudio = $derived(features.audio && Boolean(capabilities?.audio) && !compact);
	let canTalkback = $derived(
		features.talkback && Boolean(capabilities?.twoWayAudio) && isAdmin && !compact
	);
	let isHalfDuplex = $derived(capabilities?.talkbackDuplex !== 'full');
	let hasDoorbell = $derived(
		features.doorbell &&
			!compact &&
			Boolean(
				capabilities && (capabilities.quickReplies.length > 0 || capabilities.chimes.length > 0)
			)
	);
	let canPtz = $derived(features.ptz && Boolean(capabilities?.ptz.supported) && !compact);
	let canZoom = $derived(features.digital_zoom && focused && !compact);
	let canPip = $derived(
		features.fullscreen &&
			!compact &&
			typeof document !== 'undefined' &&
			Boolean(document.pictureInPictureEnabled)
	);
	let hasHud = $derived(
		controlsMode !== 'never' &&
			!compact &&
			(canAudio || canTalkback || hasDoorbell || canPtz || features.snapshot || features.fullscreen)
	);

	function actionIcon(icon?: CardActionIcon) {
		switch (icon) {
			case 'lock':
				return Lock;
			case 'lock-open':
				return LockOpen;
			case 'lightbulb':
				return Lightbulb;
			case 'bell':
				return Bell;
			case 'shield':
				return Shield;
			case 'play':
				return Play;
			case 'external-link':
				return ExternalLink;
			default:
				return Power;
		}
	}

	function formatStats(item: VideoTileStats): string {
		const parts: string[] = [];
		if (item.height > 0) parts.push(`${item.height}p`);
		if (item.fps > 0) parts.push(`${item.fps}fps`);
		if (item.codec) parts.push(item.codec);
		if (item.bitrateKbps >= 1000) parts.push(`${(item.bitrateKbps / 1000).toFixed(1)} Mbps`);
		else if (item.bitrateKbps > 0) parts.push(`${item.bitrateKbps} kbps`);
		return parts.join(' · ');
	}

	$effect(() => {
		const element = video;
		if (!element) return;
		playing = false;
		blocked = false;
		playbackError = false;
		let cancelled = false;
		if (playbackUrl) {
			element.srcObject = null;
			element.src = playbackUrl;
			element.playbackRate = playbackRate;
			if (playbackPlaying) {
				void element.play().catch(() => {
					if (!cancelled) blocked = true;
				});
			}
			return () => {
				cancelled = true;
				element.pause();
				element.removeAttribute('src');
				element.load();
			};
		}
		element.removeAttribute('src');
		element.srcObject = stream;
		if (stream) {
			void element.play().catch(() => {
				if (!cancelled) blocked = true;
			});
		}
		return () => {
			cancelled = true;
			element.pause();
			element.srcObject = null;
		};
	});

	$effect(() => {
		const element = video;
		if (!element || !playbackUrl) return;
		element.playbackRate = playbackRate;
		if (playbackPlaying) void element.play().catch(() => undefined);
		else element.pause();
	});

	$effect(() => {
		const element = audioElement;
		if (!element) return;
		element.srcObject = unmuted ? rtpAudioStream : null;
		element.muted = !unmuted;
		element.volume = volume;
		if (unmuted && rtpAudioStream) {
			void element.play().catch(() => undefined);
		}
		return () => {
			element.pause();
			element.srcObject = null;
		};
	});

	$effect(() => {
		if (!canZoom || !viewportElement || !layerElement) {
			zoomScale = 1;
			onzoomchange?.(1);
			return;
		}
		viewportElement.setAttribute('role', 'application');
		viewportElement.setAttribute('aria-label', `${title} zoomable video`);
		viewportElement.tabIndex = 0;
		const controls = createFocusedMediaControls(viewportElement, layerElement, (scale) => {
			zoomScale = scale;
			onzoomchange?.(scale);
		});
		zoomControls = controls;
		const observer = new ResizeObserver(() => controls.refresh());
		observer.observe(viewportElement);
		return () => {
			observer.disconnect();
			controls.destroy();
			zoomControls = null;
			viewportElement?.removeAttribute('role');
			viewportElement?.removeAttribute('aria-label');
			viewportElement?.removeAttribute('tabindex');
		};
	});

	$effect(() => {
		if (!showStats || !playing || !ongetstats) {
			stats = null;
			return;
		}
		let cancelled = false;
		const poll = () => {
			void ongetstats().then((next) => {
				if (!cancelled) stats = next;
			});
		};
		poll();
		const timer = setInterval(poll, 2000);
		return () => {
			cancelled = true;
			clearInterval(timer);
		};
	});

	function play() {
		void video
			?.play()
			.then(() => {
				blocked = false;
			})
			.catch(() => {
				playbackError = true;
			});
	}

	async function triggerSnapshot() {
		const result = await onsnapshot?.().catch(() => null);
		let url = result?.dataUrl ?? '';
		if (!url && video && video.videoWidth > 0 && video.videoHeight > 0) {
			const canvas = document.createElement('canvas');
			canvas.width = video.videoWidth;
			canvas.height = video.videoHeight;
			const ctx = canvas.getContext('2d');
			if (ctx) {
				ctx.drawImage(video, 0, 0, canvas.width, canvas.height);
				url = canvas.toDataURL('image/jpeg', 0.9);
			}
		}
		if (!url) return;
		const anchor = document.createElement('a');
		anchor.href = url;
		anchor.download = `${title.toLowerCase().replace(/[^a-z0-9]+/g, '-') || 'camera'}-${Date.now()}.jpg`;
		anchor.click();
	}

	function toggleFullscreen() {
		if (!tileElement) return;
		if (document.fullscreenElement === tileElement) {
			void document.exitFullscreen().catch(() => undefined);
		} else {
			void tileElement.requestFullscreen?.().catch(() => undefined);
		}
	}

	function togglePip() {
		if (!video) return;
		if (document.pictureInPictureElement === video) {
			void document.exitPictureInPicture().catch(() => undefined);
		} else {
			void video.requestPictureInPicture?.().catch(() => undefined);
		}
	}

	function handleTalkbackDown(event: PointerEvent) {
		if (!isHalfDuplex) return;
		event.stopPropagation();
		try {
			(event.currentTarget as HTMLElement).setPointerCapture(event.pointerId);
		} catch {
			// Ignore capture failures on synthetic events.
		}
		onstarttalkback?.();
	}

	function handleTalkbackUp(event: Event) {
		if (!isHalfDuplex) return;
		event.stopPropagation();
		onstoptalkback?.();
	}

	function handleTalkbackClick(event: MouseEvent) {
		if (isHalfDuplex) return;
		event.stopPropagation();
		if (talkbackActive) onstoptalkback?.();
		else onstarttalkback?.();
	}
</script>

<figure
	bind:this={tileElement}
	class={[
		'video-tile',
		{
			compact,
			'controls-always': controlsMode === 'always',
			'controls-never': controlsMode === 'never'
		}
	]}
>
	<div bind:this={viewportElement} class="video-surface" style:aspect-ratio={computedRatio}>
		<div bind:this={layerElement} class="video-layer">
			<video
				bind:this={video}
				aria-label={`Live video: ${title}`}
				class={{ cover: fit === 'cover' }}
				autoplay
				muted
				playsinline
				onloadedmetadata={() => {
					if (video && video.videoWidth > 0 && video.videoHeight > 0) {
						naturalRatio = `${video.videoWidth} / ${video.videoHeight}`;
					}
				}}
				onplaying={() => {
					playing = true;
				}}
				onwaiting={() => {
					playing = false;
				}}
				onerror={() => {
					playbackError = true;
				}}
				ontimeupdate={() => {
					if (playbackUrl && video) onplaybacktime?.(video.currentTime);
				}}
			></video>
		</div>
		{#if rtpAudioStream}
			<audio bind:this={audioElement}></audio>
		{/if}
		{#if capabilities?.privacyActive}
			<div class="privacy-overlay" role="status">
				<ShieldOff size={24} />
				<span>Privacy mode active</span>
			</div>
		{:else if (!playbackUrl && streamState?.status === 'unavailable') || playbackError}
			<div class="video-state" role="status">
				<VideoOff size={24} /><span
					>{playbackError
						? 'Video playback failed. Check browser codec support.'
						: streamState?.message}</span
				>
			</div>
		{:else if blocked}
			<div class="video-state">
				<button type="button" onclick={play}><Play size={18} />Play</button>
			</div>
		{:else if !playing}
			<div class="video-state" role="status">
				<span class="loading-line"></span><span
					>{playbackUrl ? 'Loading recording' : 'Waiting for live video'}</span
				>
			</div>
		{/if}
		{#if showStats && stats && playing && !compact}
			<div class="stats-pill" aria-label="Stream statistics">{formatStats(stats)}</div>
		{/if}
		{#if recentEvent && !playbackUrl && !compact}
			<div class="detection-pill" aria-live="polite">
				{recentEvent.eventType}{recentEvent.confidence !== null
					? ` ${Math.round(recentEvent.confidence * 100)}%`
					: ''}
			</div>
		{/if}
		{#if badges.length > 0 && !compact}
			<div class="badge-row">
				{#each badges as badge, index (`${index}:${badge.label}`)}
					<span class={['entity-badge', { active: badge.active }]}>
						{badge.label}: {badge.value}
					</span>
				{/each}
			</div>
		{/if}
		{#if canZoom && zoomScale > 1.01}
			<div
				class="zoom-controls"
				role="group"
				aria-label="Digital zoom controls"
				onpointerdown={(event) => event.stopPropagation()}
				ondblclick={(event) => event.stopPropagation()}
			>
				<button
					type="button"
					class="hud-button"
					aria-label="Zoom out"
					onclick={(event) => {
						event.stopPropagation();
						zoomControls?.zoomOut();
					}}
				>
					<Minus size={14} />
				</button>
				<span class="zoom-readout">{zoomScale.toFixed(1)}×</span>
				<button
					type="button"
					class="hud-button"
					aria-label="Zoom in"
					onclick={(event) => {
						event.stopPropagation();
						zoomControls?.zoomIn();
					}}
				>
					<Plus size={14} />
				</button>
				<button
					type="button"
					class="hud-button"
					aria-label="Reset zoom"
					onclick={(event) => {
						event.stopPropagation();
						zoomControls?.reset();
					}}
				>
					<RotateCcw size={14} />
				</button>
			</div>
		{/if}
		{#if hasHud}
			<div class="tile-hud">
				{#if canAudio}
					<button
						type="button"
						class={['hud-button', { active: unmuted }]}
						aria-label={unmuted ? `Mute ${title}` : `Unmute ${title}`}
						title={unmuted ? 'Mute audio' : 'Unmute audio'}
						onclick={(event) => {
							event.stopPropagation();
							ontogglemute?.();
						}}
					>
						{#if unmuted}<Volume2 size={16} />{:else}<VolumeX size={16} />{/if}
					</button>
					{#if unmuted && rtpAudioStream}
						<input
							type="range"
							class="volume-slider"
							min="0"
							max="1"
							step="0.05"
							aria-label={`Volume for ${title}`}
							value={volume}
							oninput={(event) => {
								volume = Number(event.currentTarget.value);
							}}
						/>
					{/if}
				{/if}
				{#if canTalkback}
					<button
						type="button"
						class={['hud-button', { active: talkbackActive }]}
						aria-label={isHalfDuplex ? `Hold to talk to ${title}` : `Toggle talkback on ${title}`}
						aria-pressed={talkbackActive}
						title={isHalfDuplex ? 'Hold to talk' : 'Toggle talkback'}
						onpointerdown={handleTalkbackDown}
						onpointerup={handleTalkbackUp}
						onpointercancel={handleTalkbackUp}
						onlostpointercapture={handleTalkbackUp}
						onclick={handleTalkbackClick}
					>
						{#if talkbackActive}<Mic size={16} />{:else}<MicOff size={16} />{/if}
					</button>
				{/if}
				{#if hasDoorbell}
					<button
						type="button"
						class={['hud-button', { active: doorbellOpen }]}
						aria-label={`Doorbell actions for ${title}`}
						title="Quick replies & chimes"
						onclick={(event) => {
							event.stopPropagation();
							ptzOpen = false;
							doorbellOpen = !doorbellOpen;
						}}
					>
						<Bell size={16} />
					</button>
				{/if}
				{#if canPtz}
					<button
						type="button"
						class={['hud-button', { active: ptzOpen }]}
						aria-label={`PTZ controls for ${title}`}
						title="PTZ controls"
						onclick={(event) => {
							event.stopPropagation();
							doorbellOpen = false;
							ptzOpen = !ptzOpen;
						}}
					>
						<Move size={16} />
					</button>
				{/if}
				{#if features.snapshot}
					<button
						type="button"
						class="hud-button"
						aria-label={`Download snapshot of ${title}`}
						title="Snapshot"
						onclick={(event) => {
							event.stopPropagation();
							void triggerSnapshot();
						}}
					>
						<Camera size={16} />
					</button>
				{/if}
				{#if canPip}
					<button
						type="button"
						class="hud-button"
						aria-label={`Picture in picture for ${title}`}
						title="Picture in Picture"
						onclick={(event) => {
							event.stopPropagation();
							togglePip();
						}}
					>
						<PictureInPicture2 size={16} />
					</button>
				{/if}
				{#if features.fullscreen}
					<button
						type="button"
						class="hud-button"
						aria-label={`Fullscreen ${title}`}
						title="Fullscreen"
						onclick={(event) => {
							event.stopPropagation();
							toggleFullscreen();
						}}
					>
						<Expand size={16} />
					</button>
				{/if}
			</div>
		{/if}
		{#if ptzOpen && canPtz && capabilities}
			<PtzOverlay
				{title}
				canContinuous={capabilities.ptz.continuous}
				canZoom={capabilities.ptz.zoom}
				canPresets={capabilities.ptz.presets}
				onmove={(movement) => onptzmove?.(movement)}
				onstop={() => onptzstop?.()}
				onlistpresets={() => onlistpresets?.() ?? Promise.resolve([])}
				ongotopreset={(id) => ongotopreset?.(id)}
				onclose={() => {
					ptzOpen = false;
				}}
			/>
		{/if}
		{#if doorbellOpen && hasDoorbell && capabilities}
			<DoorbellPopover
				{title}
				quickReplies={capabilities.quickReplies}
				chimes={capabilities.chimes}
				onplayreply={(id) => onplayreply?.(id)}
				onplaychime={(id) => onplaychime?.(id)}
				onclose={() => {
					doorbellOpen = false;
				}}
			/>
		{/if}
	</div>
	{#if showName || showStatus || onfocus || actions.length > 0}
		<figcaption>
			{#if showName}<strong>{title}</strong>{/if}
			{#if actions.length > 0 && !compact}
				<div class="tile-actions">
					{#each actions as action, index (`${index}:${action.label}:${action.action}`)}
						{const Icon = $derived(actionIcon(action.icon))}
						<button
							type="button"
							class="action-chip"
							aria-label={action.label}
							title={action.label}
							onclick={(event) => {
								event.stopPropagation();
								onaction?.(action);
							}}
						>
							<Icon size={14} /><span>{action.label}</span>
						</button>
					{/each}
				</div>
			{/if}
			{#if showStatus}
				<span class={['tile-status', { live: playing && !playbackUrl }]}>
					{playbackUrl
						? 'Recorded'
						: playing
							? 'Live'
							: streamState?.status === 'unavailable'
								? 'Offline'
								: 'Waiting'}
				</span>
			{/if}
			{#if onfocus}
				<button
					type="button"
					class="icon-button"
					aria-label={`Focus ${title}`}
					title="Focus camera"
					onclick={onfocus}
				>
					<Maximize2 size={16} />
				</button>
			{/if}
		</figcaption>
	{/if}
</figure>
