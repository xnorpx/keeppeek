import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';

type Listener = (event: { preventDefault: () => void }) => unknown;

class MockElement {
	value = '';
	checked = false;
	disabled = false;
	hidden = false;
	textContent = '';
	focused = false;
	attributes = new Map<string, string>();
	listeners = new Map<string, Listener[]>();

	setAttribute(name: string, value: string): void {
		this.attributes.set(name, value);
	}

	focus(): void {
		this.focused = true;
	}

	addEventListener(type: string, listener: Listener): void {
		const list = this.listeners.get(type) ?? [];
		list.push(listener);
		this.listeners.set(type, list);
	}

	async trigger(type: string): Promise<void> {
		for (const listener of this.listeners.get(type) ?? []) {
			await listener({ preventDefault: () => {} });
		}
	}
}

function mountDesktopLauncher(invokeImpl: (command: string, args?: unknown) => Promise<unknown>) {
	const ids = [
		'connect-form',
		'server-url',
		'save-default',
		'manage-local-server',
		'connect-button',
		'retry-button',
		'restart-local-button',
		'status-message',
		'error-message',
		'config-meta'
	] as const;
	const elements = Object.fromEntries(ids.map((id) => [id, new MockElement()])) as Record<
		(typeof ids)[number],
		MockElement
	>;

	const windowListeners = new Map<string, Array<() => void>>();
	const mockWindow = {
		location: { search: '?manual=1' },
		setTimeout: (fn: () => void) => setTimeout(fn, 60_000),
		clearTimeout: (id: ReturnType<typeof setTimeout>) => clearTimeout(id),
		addEventListener: (type: string, fn: () => void) => {
			const list = windowListeners.get(type) ?? [];
			list.push(fn);
			windowListeners.set(type, list);
		},
		__TAURI_INTERNALS__: {
			invoke: invokeImpl
		}
	};
	const mockDocument = {
		getElementById: (id: string) => elements[id as keyof typeof elements] ?? null
	};

	const source = readFileSync(
		resolve(import.meta.dirname, '../../../crates/keeppeek-desktop/frontend/app.js'),
		'utf8'
	);
	const run = new Function('window', 'document', 'URLSearchParams', source) as (
		w: unknown,
		d: unknown,
		usp: typeof URLSearchParams
	) => void;
	run(mockWindow, mockDocument, URLSearchParams);

	return { elements, mockWindow };
}

describe('keeppeek-desktop launcher app.js', () => {
	it('proceeds to connect_server after restart_managed_server instead of dropping on busy', async () => {
		const calls: Array<{ command: string; args: unknown }> = [];
		const { elements } = mountDesktopLauncher(async (command, args) => {
			calls.push({ command, args });
			if (command === 'get_desktop_state') {
				return {
					server_url: 'http://127.0.0.1:8081',
					manage_local_server: true,
					managed_server: { core: { phase: 'Running' } },
					config_path: '/tmp/config.toml',
					os: 'windows',
					arch: 'x86_64',
					auto_connect: false,
					last_error: null
				};
			}
			return {};
		});

		await new Promise((r) => setTimeout(r, 10));
		expect(elements['restart-local-button'].hidden).toBe(false);

		await elements['restart-local-button'].trigger('click');

		expect(calls.map((c) => c.command)).toEqual([
			'get_desktop_state',
			'restart_managed_server',
			'connect_server'
		]);
		expect(elements['status-message'].textContent).toBe('Opening http://127.0.0.1:8081...');
		expect(elements['error-message'].hidden).toBe(true);
	});

	it('unlocks controls and surfaces error if restart_managed_server or reconnect fails', async () => {
		const { elements } = mountDesktopLauncher(async (command) => {
			if (command === 'get_desktop_state') {
				return {
					server_url: 'http://127.0.0.1:8081',
					manage_local_server: true,
					managed_server: { core: { phase: 'Running' } },
					config_path: '/tmp/config.toml',
					os: 'windows',
					arch: 'x86_64',
					auto_connect: false,
					last_error: null
				};
			}
			if (command === 'restart_managed_server') return {};
			if (command === 'connect_server') throw new Error('Connection refused after restart');
			return {};
		});

		await new Promise((r) => setTimeout(r, 10));
		await elements['restart-local-button'].trigger('click');

		expect(elements['connect-button'].disabled).toBe(false);
		expect(elements['restart-local-button'].disabled).toBe(false);
		expect(elements['error-message'].hidden).toBe(false);
		expect(elements['error-message'].textContent).toBe('Connection refused after restart');
		expect(elements['server-url'].focused).toBe(true);
	});
});
