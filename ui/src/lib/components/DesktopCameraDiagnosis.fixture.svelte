<script lang="ts">
	import { untrack } from 'svelte';
	import { setCapabilityState } from '$lib/capability-context';
	import type { CameraDiagnosisEvidence } from '$lib/health-presentation';
	import type { CameraLoginProbeResult } from '$lib/types';
	import DesktopCameraDiagnosis from './DesktopCameraDiagnosis.svelte';

	type Props = {
		advertisedCapabilities?: readonly string[];
		evidence: CameraDiagnosisEvidence;
		runtimeConfigSupported?: boolean;
		updatingTransport?: boolean;
		probingLogin?: boolean;
		loginProbeResult?: CameraLoginProbeResult | null;
		loginProbeError?: string | null;
		loginProbeAllowed?: boolean;
		statusMessage?: string | null;
		errorMessage?: string | null;
		onswitchtotcp?: () => void | Promise<void>;
		ontestlogin?: () => void | Promise<void>;
	};

	let {
		advertisedCapabilities = [],
		evidence,
		runtimeConfigSupported = false,
		updatingTransport = false,
		probingLogin = false,
		loginProbeResult = null,
		loginProbeError = null,
		loginProbeAllowed = true,
		statusMessage = null,
		errorMessage = null,
		onswitchtotcp,
		ontestlogin
	}: Props = $props();

	setCapabilityState(untrack(() => advertisedCapabilities));
</script>

<DesktopCameraDiagnosis
	{evidence}
	{runtimeConfigSupported}
	{updatingTransport}
	{probingLogin}
	{loginProbeResult}
	{loginProbeError}
	{loginProbeAllowed}
	{statusMessage}
	{errorMessage}
	{onswitchtotcp}
	{ontestlogin}
/>
