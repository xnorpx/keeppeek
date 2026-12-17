import { describe, expect, it, vi } from 'vitest';
import type { SupervisorUpdateStatus } from '$lib/types';
import {
	claimUiReloadGuard,
	clearStaleUiReloadGuard,
	createUiUpdateMonitor,
	fetchServerUiVersion,
	parseUiVersionManifest,
	serverBuildSignature,
	uiUpdateReloadGuardKey,
	uiVersionManifestPath,
	type UiReloadStorage,
	type UiUpdatePending
} from './ui-version';

function memoryStorage(initial: Record<string, string> = {}): UiReloadStorage & {
	values: Map<string, string>;
} {
	const values = new Map(Object.entries(initial));
	return {
		values,
		getItem: (key) => values.get(key) ?? null,
		setItem: (key, value) => {
			values.set(key, value);
		},
		removeItem: (key) => {
			values.delete(key);
		}
	};
}

function versionFetch(version: string | null, status = 200) {
	return vi.fn(async () => {
		if (version === null) {
			return new Response('unavailable', { status });
		}
		return new Response(JSON.stringify({ version }), {
			status,
			headers: { 'Content-Type': 'application/json' }
		});
	}) as unknown as typeof fetch;
}

function supervisor(overrides: Partial<SupervisorUpdateStatus> = {}): SupervisorUpdateStatus {
	return {
		supervised: true,
		active_channel: 'main',
		configured_channel: 'main',
		update_mode: 'auto',
		update_check_supported: true,
		update_check_unavailable_reason: null,
		running_slot: 'main-400',
		running_version: '0.1.0',
		pending_slot: null,
		pending_version: null,
		last_checked_unix_ms: null,
		allow_local: false,
		status_detail: null,
		build_commit_sha: '910ea0fd',
		build_seq: 400,
		...overrides
	};
}

describe('UI version update monitor', () => {
	it('parses bounded version manifests and rejects malformed payloads', () => {
		expect(parseUiVersionManifest({ version: '1797492698285' })).toBe('1797492698285');
		expect(parseUiVersionManifest({ version: '  v2  ' })).toBe('v2');
		expect(parseUiVersionManifest({ version: '' })).toBeNull();
		expect(parseUiVersionManifest({ version: 'x'.repeat(129) })).toBeNull();
		expect(parseUiVersionManifest({ version: 123 })).toBeNull();
		expect(parseUiVersionManifest(null)).toBeNull();
		expect(parseUiVersionManifest([])).toBeNull();
	});

	it('derives deterministic server build signatures from supervisor provenance', () => {
		expect(serverBuildSignature(null)).toBeNull();
		expect(
			serverBuildSignature(
				supervisor({
					running_slot: null,
					running_version: null,
					build_commit_sha: null,
					build_seq: null
				})
			)
		).toBeNull();
		expect(serverBuildSignature(supervisor())).toBe('main-400|0.1.0|910ea0fd|400');
		expect(
			serverBuildSignature(
				supervisor({ running_slot: 'main-401', build_commit_sha: '38657247', build_seq: 401 })
			)
		).toBe('main-401|0.1.0|38657247|401');
	});

	it('fetches /_app/version.json with cache no-store and fails closed on errors', async () => {
		const fetchOk = versionFetch('build-2');
		expect(await fetchServerUiVersion(fetchOk)).toBe('build-2');
		expect(fetchOk).toHaveBeenCalledWith(
			uiVersionManifestPath,
			expect.objectContaining({
				cache: 'no-store',
				credentials: 'same-origin',
				redirect: 'error'
			})
		);

		expect(await fetchServerUiVersion(versionFetch(null, 503))).toBeNull();
		const throwing = vi.fn(async () => {
			throw new Error('offline');
		}) as unknown as typeof fetch;
		expect(await fetchServerUiVersion(throwing)).toBeNull();
	});

	it('reloads once on a new version and stops reload loops when stale HTML persists', async () => {
		const storage = memoryStorage({ [uiUpdateReloadGuardKey]: 'build-0->build-1' });
		const reload = vi.fn();
		const pendingHistory: Array<UiUpdatePending | null> = [];
		const monitor = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: versionFetch('build-2'),
			storage,
			reload,
			canAutoReload: () => true,
			onPendingChange: (pending) => pendingHistory.push(pending)
		});

		// Booting into build-1 cleared the previous build-0->build-1 guard.
		expect(storage.values.has(uiUpdateReloadGuardKey)).toBe(false);

		expect(await monitor.check({ force: true })).toBe(true);
		expect(reload).toHaveBeenCalledTimes(1);
		expect(storage.values.get(uiUpdateReloadGuardKey)).toBe('build-1->build-2');

		// Simulate a misconfigured proxy serving build-1 again after reload.
		const secondReload = vi.fn();
		const secondPending: Array<UiUpdatePending | null> = [];
		const afterStaleReload = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: versionFetch('build-2'),
			storage,
			reload: secondReload,
			canAutoReload: () => true,
			onPendingChange: (pending) => secondPending.push(pending)
		});
		expect(await afterStaleReload.check({ force: true })).toBe(true);
		expect(secondReload).not.toHaveBeenCalled();
		expect(secondPending).toEqual([{ targetVersion: 'build-2', blockedByGuard: true }]);

		// Explicit user reload click still reloads without clearing the proxy-loop guard.
		afterStaleReload.reloadNow();
		expect(secondReload).toHaveBeenCalledTimes(1);
		expect(storage.values.get(uiUpdateReloadGuardKey)).toBe('build-1->build-2');

		// A still-newer version gets one fresh attempt.
		expect(claimUiReloadGuard('build-1', 'build-3', storage)).toBe(true);
		clearStaleUiReloadGuard('build-3', storage);
		expect(storage.values.has(uiUpdateReloadGuardKey)).toBe(false);
		expect(pendingHistory).toEqual([]);
	});

	it('defers reload while editing a form and navigates with a full load when leaving', async () => {
		const storage = memoryStorage();
		const reload = vi.fn();
		const navigate = vi.fn();
		let editing = true;
		let pending: UiUpdatePending | null = null;
		const monitor = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: versionFetch('build-2'),
			storage,
			reload,
			navigate,
			canAutoReload: () => !editing,
			onPendingChange: (next) => {
				pending = next;
			}
		});

		expect(await monitor.check({ force: true })).toBe(true);
		expect(reload).not.toHaveBeenCalled();
		expect(pending).toEqual({ targetVersion: 'build-2', blockedByGuard: false });

		expect(monitor.navigateForUpdate('http://127.0.0.1:8081/settings')).toBe(true);
		expect(navigate).toHaveBeenCalledWith('http://127.0.0.1:8081/settings');
		expect(storage.values.get(uiUpdateReloadGuardKey)).toBe('build-1->build-2');
	});

	it('triggers a forced version check when supervisor build provenance changes', async () => {
		const storage = memoryStorage();
		let resolveReload!: () => void;
		const reloaded = new Promise<void>((resolve) => {
			resolveReload = resolve;
		});
		const reload = vi.fn(() => resolveReload());
		const fetchMock = versionFetch('build-2');
		const monitor = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: fetchMock,
			storage,
			reload,
			canAutoReload: () => true,
			onPendingChange: () => {}
		});

		monitor.observeSupervisor(supervisor());
		expect(fetchMock).not.toHaveBeenCalled();

		// Unchanged provenance does not refetch.
		monitor.observeSupervisor(supervisor());
		expect(fetchMock).not.toHaveBeenCalled();

		// Changed build_seq / commit triggers check and reload.
		monitor.observeSupervisor(
			supervisor({ running_slot: 'main-401', build_commit_sha: '38657247', build_seq: 401 })
		);
		await reloaded;
		expect(reload).toHaveBeenCalledTimes(1);
	});

	it('throttles passive checks, fails closed without storage, and handles preload errors', async () => {
		let currentMs = 1_000;
		const fetchSame = versionFetch('build-1');
		const monitor = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: fetchSame,
			storage: memoryStorage(),
			reload: vi.fn(),
			canAutoReload: () => true,
			onPendingChange: () => {},
			minIntervalMs: 15_000,
			now: () => currentMs
		});

		expect(await monitor.check()).toBe(false);
		expect(fetchSame).toHaveBeenCalledTimes(1);
		currentMs = 10_000;
		expect(await monitor.check()).toBe(false);
		expect(fetchSame).toHaveBeenCalledTimes(1);
		currentMs = 16_000;
		expect(await monitor.check()).toBe(false);
		expect(fetchSame).toHaveBeenCalledTimes(2);

		// Missing storage must fail closed to the manual banner rather than looping.
		const unguardedReload = vi.fn();
		const unguardedPending: Array<UiUpdatePending | null> = [];
		const noStorageMonitor = createUiUpdateMonitor({
			currentVersion: 'build-1',
			fetch: versionFetch(null, 404),
			storage: null,
			reload: unguardedReload,
			canAutoReload: () => true,
			onPendingChange: (next) => unguardedPending.push(next)
		});
		await noStorageMonitor.handlePreloadError();
		expect(unguardedReload).not.toHaveBeenCalled();
		expect(unguardedPending).toEqual([{ targetVersion: 'preload', blockedByGuard: true }]);
	});
});
