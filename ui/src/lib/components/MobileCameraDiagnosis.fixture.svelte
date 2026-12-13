<script lang="ts">
	import { untrack } from 'svelte';
	import { setCapabilityState } from '$lib/capability-context';
	import type { CameraDiagnosisEvidence } from '$lib/health-presentation';
	import type { CameraLoginProbeResult } from '$lib/types';
	import MobileCameraDiagnosis from './MobileCameraDiagnosis.svelte';

	type Props = {
		advertisedCapabilities?: readonly string[];
		evidence: CameraDiagnosisEvidence;
		generatedAtMs: number;
		updatingTransport?: boolean;
		probingLogin?: boolean;
		loginProbeResult?: CameraLoginProbeResult | null;
		loginProbeError?: string | null;
		loginProbeAllowed?: boolean;
		statusMessage?: string | null;
		errorMessage?: string | null;
		actionFixed?: boolean;
		onswitchtotcp?: () => void | Promise<void>;
		ontestlogin?: () => void | Promise<void>;
	};

	let {
		advertisedCapabilities = [],
		evidence,
		generatedAtMs,
		updatingTransport = false,
		probingLogin = false,
		loginProbeResult = null,
		loginProbeError = null,
		loginProbeAllowed = true,
		statusMessage = null,
		errorMessage = null,
		actionFixed = false,
		onswitchtotcp,
		ontestlogin
	}: Props = $props();

	setCapabilityState(untrack(() => advertisedCapabilities));
</script>

<MobileCameraDiagnosis
	{evidence}
	{generatedAtMs}
	{updatingTransport}
	{probingLogin}
	{loginProbeResult}
	{loginProbeError}
	{loginProbeAllowed}
	{statusMessage}
	{errorMessage}
	{actionFixed}
	{onswitchtotcp}
	{ontestlogin}
/>
