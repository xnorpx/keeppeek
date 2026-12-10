import { createRawSnippet, tick } from 'svelte';
import { page, userEvent } from 'vitest/browser';
import { describe, expect, it, vi } from 'vitest';
import { render } from 'vitest-browser-svelte';
import {
	workspaceAccessChanged,
	type AccessConnectionState,
	type AccessSession
} from '$lib/access';
import AppShell from './AppShell.svelte';
import CameraAccessDialog from './CameraAccessDialog.svelte';
import { cameraAccessCapability } from '$lib/control-client-camera-access';

const connection = vi.hoisted(() => ({
	emit: (_state: AccessConnectionState) => {},
	checkAccess: vi.fn(async () => {}),
	externalAuthentication: {
		error: null as string | null,
		errorStatus: null as number | null,
		session: null as { local: boolean } | null
	}
}));
let peekState: import('$lib/peek-view-context.svelte').PeekViewState;
vi.mock('$lib/peek-view-context.svelte', async (original) => {
	const module = await original<typeof import('$lib/peek-view-context.svelte')>();
	return { ...module, setPeekViewState: () => (peekState = module.setPeekViewState()) };
});
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$app/state', () => ({
	page: { url: new URL('http://localhost/settings') },
	navigating: {}
}));
vi.mock('$app/navigation', () => ({
	goto: vi.fn(),
	afterNavigate: vi.fn(),
	beforeNavigate: vi.fn(),
	onNavigate: vi.fn()
}));
vi.mock('$lib/control-context', () => ({
	setControlClient: () => ({
		onAccessState: (subscribe: typeof connection.emit) => {
			connection.emit = subscribe;
			return () => {};
		},
		onCapabilities: () => () => {},
		checkAccess: () => connection.checkAccess(),
		closeOnPageHide: () => {},
		getHealth: async () => null,
		getCameras: async () => [],
		runtimeProfiles: { watchShellProfile: async () => ({ close: async () => {} }) },
		externalAuthentication: connection.externalAuthentication
	}),
	useControlClient: vi.fn()
}));

function admin(principalId: string): AccessSession {
	return {
		id: 'viewer',
		principalId,
		displayName: principalId,
		role: 'administrator',
		local: true,
		clientClassification: 'local',
		createdAtMs: 1,
		lastActivityAtMs: 2,
		absoluteExpiresAtMs: 100,
		credentialExpiresAtMs: null
	};
}

describe('workspace recovery', () => {
	it('keeps drafts and cached frames on camera grants and discards them on camera loss', async () => {
		const session = admin('viewer');
		const allowed = { session, cameraSourceIds: ['front', 'garage'], generation: 1, message: null };
		const children = createRawSnippet(() => ({
			render: () => '<input aria-label="Camera work" />'
		}));
		const view = await render(AppShell, { props: { children } });
		connection.emit({ ...allowed, cameraSourceIds: ['front'], status: 'authenticated' });
		const input = page.getByRole('textbox', { name: 'Camera work' });
		await input.fill('prior camera detail');
		const previous = input.element();
		peekState.updateCameraFrames({ front: 'retained frame' });
		connection.emit({ ...allowed, status: 'checking', cameraSourceIds: ['front'] });
		await tick();
		connection.emit({ ...allowed, status: 'authenticated' });
		await tick();
		expect(input.element()).toBe(previous);
		await expect.element(input).toHaveValue('prior camera detail');
		expect(peekState.cameraFrame('front')).toBe('retained frame');
		peekState.updateCameraFrames({ garage: 'old cached frame' });
		connection.emit({ ...allowed, status: 'checking' });
		await tick();
		expect(previous.closest('[inert]')).not.toBeNull();
		connection.emit({
			...allowed,
			status: 'authenticated',
			cameraSourceIds: ['front'],
			generation: 2
		});
		await tick();
		expect(peekState.cameraFrame('garage')).toBeNull();
		expect(previous.isConnected).toBe(false);
		await expect.element(input).toHaveValue('');
		expect(input.element().closest('[inert]')).toBeNull();
		await view.unmount();
	});
	it('locks a portaled camera access dialog and restores its unsaved draft on reconnect', async () => {
		const children = createRawSnippet(() => ({ render: () => '<main>Settings</main>' }));
		const session = admin('viewer');
		const access = { session, generation: 1, message: null };
		const shell = await render(AppShell, { props: { children } });
		connection.emit({ ...access, status: 'authenticated' });
		await tick();
		const credential = { id: '11111111-1111-4111-8111-111111111111', name: 'Viewer' };
		const save = vi.fn();
		const close = vi.fn();
		const modal = await render(CameraAccessDialog, {
			props: {
				credential,
				controller: {
					getCameras: vi.fn().mockResolvedValue([{ id: 'front', name: 'Front door' }]),
					getCameraAccess: vi.fn().mockResolvedValue({
						credentialId: credential.id,
						allCameras: false,
						cameraIds: [],
						groupIds: [],
						availableGroupIds: [],
						revision: 1n
					}),
					saveCameraAccess: save,
					onCapabilities: (listener) => {
						listener([cameraAccessCapability]);
						return () => {};
					}
				},
				onclose: close,
				onsaved: vi.fn()
			}
		});
		try {
			const checkbox = page.getByRole('checkbox', { name: 'Front door' });
			await checkbox.click();
			const input = checkbox.element();
			const saveButton = page.getByRole('button', { name: 'Save access' }).element();
			expect(input.closest('[data-keyboard-ready]')).toBeNull();
			expect(input).toBe(document.activeElement);
			connection.emit({ ...access, status: 'checking' });
			const recovery = page.getByRole('dialog', { name: 'Checking access' });
			await expect
				.element(recovery.getByRole('status'))
				.toHaveTextContent('Reconnecting. Checking access…');
			const lock = recovery.element();
			expect(lock.matches(':modal')).toBe(true);
			saveButton.focus();
			expect(lock.contains(document.activeElement)).toBe(true);
			const bounds = saveButton.getBoundingClientRect();
			const hit = document.elementFromPoint(
				bounds.left + bounds.width / 2,
				bounds.top + bounds.height / 2
			);
			expect(lock.contains(hit)).toBe(true);
			await userEvent.keyboard('{Escape}');
			expect(lock.matches(':modal')).toBe(true);
			expect(save).not.toHaveBeenCalled();
			expect(close).not.toHaveBeenCalled();
			connection.emit({ ...access, generation: 2, status: 'authenticated' });
			await expect.element(recovery).not.toBeInTheDocument();
			await expect.element(checkbox).toBeChecked();
			expect(checkbox.element()).toBe(input);
			expect(document.activeElement).toBe(input);
			await page.getByRole('button', { name: 'Save access' }).click();
			expect(save).toHaveBeenCalledWith(expect.objectContaining({ cameraIds: ['front'] }));
		} finally {
			await modal.unmount();
			await shell.unmount();
		}
	});
	it('retains a mounted draft for the same principal and unmounts it on identity change', async () => {
		const children = createRawSnippet(() => ({
			render: () => '<input aria-label="Unsaved setting" />'
		}));
		const session = admin('first');
		const view = await render(AppShell, { props: { children } });
		connection.emit({ status: 'authenticated', session, generation: 1, message: null });
		const input = page.getByRole('textbox', { name: 'Unsaved setting' });
		await input.fill('draft');
		const node = input.element();
		connection.emit({ status: 'checking', session, generation: 2, message: null });
		await tick();
		expect(node.isConnected).toBe(true);
		expect(node.closest('[inert]')).not.toBeNull();
		const pageShortcut = vi.fn();
		window.addEventListener('keydown', pageShortcut);
		try {
			const escape = new KeyboardEvent('keydown', { key: 'Escape', cancelable: true });
			window.dispatchEvent(escape);
			expect(escape.defaultPrevented).toBe(true);
			for (const key of [
				{ key: 'Tab' },
				{ key: 'r', ctrlKey: true },
				{ key: '+', ctrlKey: true }
			]) {
				const event = new KeyboardEvent('keydown', { ...key, cancelable: true });
				window.dispatchEvent(event);
				expect(event.defaultPrevented).toBe(false);
			}
			expect(pageShortcut).not.toHaveBeenCalled();
		} finally {
			window.removeEventListener('keydown', pageShortcut);
		}
		connection.emit({
			status: 'authenticated',
			session: { ...session, id: 'replacement' },
			generation: 3,
			message: null
		});
		await expect.element(input).toHaveValue('draft');
		expect(input.element()).toBe(node);
		connection.emit({
			status: 'authenticated',
			session: admin('second'),
			generation: 4,
			message: null
		});
		await tick();
		expect(node.isConnected).toBe(false);
		await expect.element(input).toHaveValue('');
		await view.unmount();
	});

	it('treats a cleared session as an access change without dereferencing null', () => {
		const session = { ...admin(''), principalId: '' };
		expect(
			workspaceAccessChanged(
				{ status: 'authenticated', session, generation: 1, message: null },
				null
			)
		).toBe(true);
	});

	it('avoids flashing Sign in during cold checking and auto-reconnects interrupted local sessions', async () => {
		vi.useFakeTimers();
		connection.checkAccess.mockClear();
		connection.externalAuthentication.session = null;
		const children = createRawSnippet(() => ({ render: () => '<main>Dashboard</main>' }));
		const view = await render(AppShell, { props: { children } });
		try {
			await tick();
			expect(view.container.querySelector('[data-shell-connecting]')).not.toBeNull();
			expect(document.title).toBe('KeepPeek');
			expect(document.body.textContent).not.toContain('Sign in');
			expect(connection.checkAccess).toHaveBeenCalledTimes(1);

			const session = admin('local-admin');
			connection.externalAuthentication.session = { local: true };
			connection.emit({ status: 'authenticated', session, generation: 1, message: null });
			await tick();

			connection.emit({
				status: 'error',
				session: null,
				generation: 1,
				message: 'The recorder connection was interrupted. Retry to reconnect.'
			});
			await tick();
			await expect
				.element(page.getByRole('heading', { name: 'Reconnecting to KeepPeek' }))
				.toBeVisible();
			expect(document.body.textContent).not.toContain('Retry sign-in');
			expect(connection.checkAccess).toHaveBeenCalledTimes(1);

			await vi.advanceTimersByTimeAsync(150);
			expect(connection.checkAccess).toHaveBeenCalledTimes(2);

			// Subsequent error emissions during reconnect continue advancing backoff retries.
			connection.emit({
				status: 'error',
				session: null,
				generation: 1,
				message: 'KeepPeek could not establish a secure session.'
			});
			await tick();
			await vi.advanceTimersByTimeAsync(600);
			expect(connection.checkAccess).toHaveBeenCalledTimes(3);

			// Manual Reconnect clicks reset attempts and trigger immediately.
			await page.getByRole('button', { name: 'Reconnect', exact: true }).click();
			expect(connection.checkAccess).toHaveBeenCalledTimes(4);

			// Direct auth failures (401/403) fall back to ExternalSignIn instead of looping local reconnect.
			connection.externalAuthentication.errorStatus = 401;
			connection.emit({
				status: 'error',
				session: null,
				generation: 1,
				message: 'Your session expired or was revoked. Sign in again.'
			});
			await tick();
			await expect.element(page.getByRole('button', { name: 'Retry sign-in' })).toBeVisible();
			await vi.advanceTimersByTimeAsync(5_000);
			expect(connection.checkAccess).toHaveBeenCalledTimes(4);

			connection.externalAuthentication.errorStatus = null;
			connection.externalAuthentication.session = { local: false };
			connection.emit({
				status: 'sign-in-required',
				session: null,
				generation: 1,
				message: null
			});
			await tick();
			await vi.advanceTimersByTimeAsync(5_000);
			expect(connection.checkAccess).toHaveBeenCalledTimes(4);
		} finally {
			connection.externalAuthentication.errorStatus = null;
			connection.externalAuthentication.session = null;
			vi.useRealTimers();
			await view.unmount();
		}
	});

	it('does not treat cold unauthenticated session discovery errors as interrupted local sessions', async () => {
		vi.useFakeTimers();
		connection.checkAccess.mockClear();
		connection.externalAuthentication.errorStatus = 401;
		connection.externalAuthentication.session = null;
		const children = createRawSnippet(() => ({ render: () => '<main>Dashboard</main>' }));
		const view = await render(AppShell, { props: { children } });
		try {
			connection.emit({
				status: 'error',
				session: null,
				generation: 0,
				message: 'Your session expired or was revoked. Sign in again.'
			});
			await tick();
			await expect.element(page.getByRole('button', { name: 'Retry sign-in' })).toBeVisible();
			expect(document.body.textContent).not.toContain('Reconnecting to KeepPeek');
			await vi.advanceTimersByTimeAsync(5_000);
			expect(connection.checkAccess).toHaveBeenCalledTimes(1);
		} finally {
			connection.externalAuthentication.errorStatus = null;
			connection.externalAuthentication.session = null;
			vi.useRealTimers();
			await view.unmount();
		}
	});
});
