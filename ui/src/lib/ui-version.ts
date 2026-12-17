import type { SupervisorUpdateStatus } from '$lib/types';

export const uiVersionManifestPath = '/_app/version.json';
export const uiUpdateReloadGuardKey = 'keeppeek.ui-update-reload';

const maxVersionBytes = 128;
const defaultMinCheckIntervalMs = 15_000;
const versionFetchTimeoutMs = 5_000;

export type UiUpdatePending = {
	targetVersion: string;
	blockedByGuard: boolean;
};

export type UiReloadStorage = Pick<Storage, 'getItem' | 'setItem' | 'removeItem'>;

export type UiUpdateMonitorOptions = {
	currentVersion?: string | null;
	fetch?: typeof fetch;
	storage?: UiReloadStorage | null;
	reload: () => void;
	navigate?: (href: string) => void;
	canAutoReload: () => boolean;
	onPendingChange: (pending: UiUpdatePending | null) => void;
	minIntervalMs?: number;
	now?: () => number;
};

export type UiUpdateMonitor = {
	check: (options?: { force?: boolean }) => Promise<boolean>;
	handlePreloadError: () => Promise<void>;
	observeSupervisor: (supervisor: SupervisorUpdateStatus | null | undefined) => void;
	navigateForUpdate: (href: string) => boolean;
	reloadNow: () => void;
	dispose: () => void;
};

export function parseUiVersionManifest(payload: unknown): string | null {
	if (typeof payload !== 'object' || payload === null || Array.isArray(payload)) return null;
	const raw = (payload as Record<string, unknown>).version;
	if (typeof raw !== 'string') return null;
	const trimmed = raw.trim();
	if (trimmed.length === 0 || trimmed.length > maxVersionBytes) return null;
	return trimmed;
}

export function serverBuildSignature(
	supervisor: SupervisorUpdateStatus | null | undefined
): string | null {
	if (!supervisor) return null;
	const parts = [
		supervisor.running_slot?.trim() ?? '',
		supervisor.running_version?.trim() ?? '',
		supervisor.build_commit_sha?.trim() ?? '',
		typeof supervisor.build_seq === 'number' && Number.isFinite(supervisor.build_seq)
			? String(supervisor.build_seq)
			: ''
	];
	return parts.some((part) => part.length > 0) ? parts.join('|') : null;
}

export function clearStaleUiReloadGuard(
	currentVersion: string,
	storage: UiReloadStorage | null
): void {
	if (!storage || currentVersion.length === 0) return;
	try {
		const recorded = storage.getItem(uiUpdateReloadGuardKey);
		if (recorded !== null && !recorded.startsWith(`${currentVersion}->`)) {
			storage.removeItem(uiUpdateReloadGuardKey);
		}
	} catch {
		// Ignore restricted browser storage; claimUiReloadGuard fails closed.
	}
}

export function claimUiReloadGuard(
	currentVersion: string,
	targetVersion: string,
	storage: UiReloadStorage | null
): boolean {
	if (!storage || currentVersion.length === 0 || targetVersion.length === 0) return false;
	const token = `${currentVersion}->${targetVersion}`;
	try {
		if (storage.getItem(uiUpdateReloadGuardKey) === token) return false;
		storage.setItem(uiUpdateReloadGuardKey, token);
		return true;
	} catch {
		return false;
	}
}

export async function fetchServerUiVersion(
	fetchImpl: typeof fetch,
	signal?: AbortSignal
): Promise<string | null> {
	const controller = new AbortController();
	const onAbort = () => controller.abort();
	if (signal?.aborted) return null;
	signal?.addEventListener('abort', onAbort, { once: true });
	const timer = setTimeout(() => controller.abort(), versionFetchTimeoutMs);
	try {
		const response = await fetchImpl(uiVersionManifestPath, {
			cache: 'no-store',
			credentials: 'same-origin',
			redirect: 'error',
			headers: { Accept: 'application/json' },
			signal: controller.signal
		});
		if (!response.ok) return null;
		return parseUiVersionManifest(await response.json());
	} catch {
		return null;
	} finally {
		clearTimeout(timer);
		signal?.removeEventListener('abort', onAbort);
	}
}

export function createUiUpdateMonitor(options: UiUpdateMonitorOptions): UiUpdateMonitor {
	const currentVersion = (options.currentVersion ?? '').trim();
	const fetchImpl = options.fetch ?? (typeof fetch === 'function' ? fetch : undefined);
	const storage = options.storage ?? null;
	const minIntervalMs = options.minIntervalMs ?? defaultMinCheckIntervalMs;
	const now = options.now ?? (() => Date.now());
	clearStaleUiReloadGuard(currentVersion, storage);

	let disposed = false;
	let inFlight: Promise<boolean> | null = null;
	let activeAbort: AbortController | null = null;
	let lastCheckAtMs = Number.NEGATIVE_INFINITY;
	let initialSignature: string | null = null;
	let pending: UiUpdatePending | null = null;

	function setPending(next: UiUpdatePending | null): void {
		if (
			pending?.targetVersion === next?.targetVersion &&
			pending?.blockedByGuard === next?.blockedByGuard
		) {
			return;
		}
		pending = next;
		options.onPendingChange(next);
	}

	function applyDetectedUpdate(targetVersion: string): boolean {
		if (disposed) return false;
		if (!options.canAutoReload()) {
			setPending({ targetVersion, blockedByGuard: false });
			return true;
		}
		if (!claimUiReloadGuard(currentVersion, targetVersion, storage)) {
			setPending({ targetVersion, blockedByGuard: true });
			return true;
		}
		setPending(null);
		options.reload();
		return true;
	}

	async function runCheck(force: boolean): Promise<boolean> {
		if (disposed || currentVersion.length === 0 || !fetchImpl) return false;
		if (!force && now() - lastCheckAtMs < minIntervalMs) return false;
		if (inFlight) return inFlight;

		lastCheckAtMs = now();
		const controller = new AbortController();
		activeAbort = controller;
		const task = (async () => {
			const remoteVersion = await fetchServerUiVersion(fetchImpl, controller.signal);
			if (disposed || remoteVersion === null || remoteVersion === currentVersion) return false;
			return applyDetectedUpdate(remoteVersion);
		})();
		inFlight = task;
		try {
			return await task;
		} finally {
			if (inFlight === task) inFlight = null;
			if (activeAbort === controller) activeAbort = null;
		}
	}

	return {
		check(checkOptions) {
			return runCheck(checkOptions?.force === true);
		},
		async handlePreloadError() {
			if (disposed || currentVersion.length === 0) return;
			const handled = await runCheck(true);
			if (!handled && !disposed) {
				applyDetectedUpdate('preload');
			}
		},
		observeSupervisor(supervisor) {
			if (disposed) return;
			const signature = serverBuildSignature(supervisor);
			if (signature === null) return;
			if (initialSignature === null) {
				initialSignature = signature;
				return;
			}
			if (signature !== initialSignature) {
				initialSignature = signature;
				void runCheck(true);
			}
		},
		navigateForUpdate(href) {
			if (disposed || pending === null || pending.blockedByGuard || !options.navigate) return false;
			if (!claimUiReloadGuard(currentVersion, pending.targetVersion, storage)) {
				setPending({ targetVersion: pending.targetVersion, blockedByGuard: true });
				return false;
			}
			options.navigate(href);
			return true;
		},
		reloadNow() {
			if (!disposed) options.reload();
		},
		dispose() {
			disposed = true;
			activeAbort?.abort();
			activeAbort = null;
		}
	};
}
