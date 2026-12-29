import { realpathSync } from 'node:fs';
import { availableParallelism } from 'node:os';
import { resolve } from 'node:path';
import { defineConfig } from 'vitest/config';
import { playwright } from '@vitest/browser-playwright';
import tailwindcss from '@tailwindcss/vite';
import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';

const apiTarget = process.env.KEEPPEEK_API_TARGET ?? 'http://localhost:3000';
const buildDir = process.env.KEEPPEEK_UI_BUILD_DIR ?? 'build';
const isCI = Boolean(process.env.CI);
const vitestWorkers = Math.max(1, Math.min(2, Math.floor(availableParallelism() / 2)));
const uiRoot = resolve('.');
const appCssPath = resolve(uiRoot, 'src/app.css').replaceAll('\\', '/');
const fontSourceRoots = [
	realpathSync(resolve(uiRoot, 'node_modules/@fontsource/archivo')),
	realpathSync(resolve(uiRoot, 'node_modules/@fontsource/ibm-plex-mono'))
];

export default defineConfig({
	plugins: [
		{
			name: 'keeppeek:skip-ssr-app-css',
			apply: 'build',
			enforce: 'pre',
			load(id) {
				// ponytail: SPA build (`ssr = false`, `prerender = false`) discards SSR stylesheets.
				// Skipping `src/app.css` in SSR avoids compiling Tailwind and 20 font files twice.
				if (
					this.environment?.name === 'ssr' &&
					id.replaceAll('\\', '/').split('?', 1)[0] === appCssPath
				) {
					return '';
				}
			}
		},
		tailwindcss(),
		sveltekit({
			adapter: adapter({
				pages: buildDir,
				assets: buildDir,
				fallback: 'index.html',
				strict: false
			})
		})
	],
	resolve: {
		alias: {
			$lib: resolve(uiRoot, 'src/lib')
		}
	},
	environments: {
		ssr: {
			build: {
				// ponytail: SPA build (`ssr = false`, `prerender = false`) discards SSR maps and CSS.
				cssMinify: false,
				sourcemap: false
			}
		}
	},
	build: {
		reportCompressedSize: false,
		sourcemap: false,
		rolldownOptions: {
			output: {
				codeSplitting: {
					groups: [
						{
							name: 'lucide-icons',
							// ponytail: coalesce app icons into one chunk while keeping /share's icon isolated.
							test: /@lucide[\\/]svelte[\\/]dist[\\/]icons[\\/](?!lock-keyhole)/
						}
					]
				}
			}
		}
	},
	optimizeDeps: {
		include: [
			'bits-ui',
			'@lucide/svelte/icons/activity',
			'@lucide/svelte/icons/archive',
			'@lucide/svelte/icons/arrow-up',
			'@lucide/svelte/icons/audio-lines',
			'@lucide/svelte/icons/bell-off',
			'@lucide/svelte/icons/bell-ring',
			'@lucide/svelte/icons/bookmark',
			'@lucide/svelte/icons/bot',
			'@lucide/svelte/icons/car-front',
			'@lucide/svelte/icons/check',
			'@lucide/svelte/icons/check-check',
			'@lucide/svelte/icons/chevron-left',
			'@lucide/svelte/icons/chevron-right',
			'@lucide/svelte/icons/chevron-up',
			'@lucide/svelte/icons/circle-check',
			'@lucide/svelte/icons/copy',
			'@lucide/svelte/icons/download',
			'@lucide/svelte/icons/eye',
			'@lucide/svelte/icons/eye-off',
			'@lucide/svelte/icons/file-json',
			'@lucide/svelte/icons/film',
			'@lucide/svelte/icons/flask-conical',
			'@lucide/svelte/icons/hard-drive',
			'@lucide/svelte/icons/inbox',
			'@lucide/svelte/icons/key-round',
			'@lucide/svelte/icons/layers',
			'@lucide/svelte/icons/layout-dashboard',
			'@lucide/svelte/icons/images',
			'@lucide/svelte/icons/link',
			'@lucide/svelte/icons/loader-circle',
			'@lucide/svelte/icons/log-out',
			'@lucide/svelte/icons/maximize',
			'@lucide/svelte/icons/minimize',
			'@lucide/svelte/icons/moon',
			'@lucide/svelte/icons/package',
			'@lucide/svelte/icons/pause',
			'@lucide/svelte/icons/paw-print',
			'@lucide/svelte/icons/play',
			'@lucide/svelte/icons/plus',
			'@lucide/svelte/icons/refresh-cw',
			'@lucide/svelte/icons/rotate-ccw',
			'@lucide/svelte/icons/rotate-cw',
			'@lucide/svelte/icons/rows-3',
			'@lucide/svelte/icons/scan',
			'@lucide/svelte/icons/scan-line',
			'@lucide/svelte/icons/scan-search',
			'@lucide/svelte/icons/save',
			'@lucide/svelte/icons/settings',
			'@lucide/svelte/icons/settings-2',
			'@lucide/svelte/icons/shield-alert',
			'@lucide/svelte/icons/shield-off',
			'@lucide/svelte/icons/sun',
			'@lucide/svelte/icons/triangle-alert',
			'@lucide/svelte/icons/undo-2',
			'@lucide/svelte/icons/trash-2',
			'@lucide/svelte/icons/user-round',
			'@lucide/svelte/icons/volume-2',
			'@lucide/svelte/icons/volume-x',
			'@lucide/svelte/icons/zoom-in',
			'@lucide/svelte/icons/zoom-out'
		]
	},
	server: {
		fs: {
			allow: [uiRoot, ...fontSourceRoots]
		},
		proxy: {
			'/auth/': apiTarget,
			'/guest/': apiTarget,
			'/create': apiTarget,
			'/config/': apiTarget,
			'/delete': apiTarget,
			'/metrics': apiTarget,
			'/mcp': apiTarget,
			'/api': apiTarget
		}
	},
	test: {
		expect: { requireAssertions: true },
		maxWorkers: vitestWorkers,
		reporters: isCI
			? [
					'default',
					'github-actions',
					['junit', { outputFile: 'test-results/vitest.junit.xml' }],
					['json', { outputFile: 'test-results/vitest.json' }]
				]
			: ['default'],
		coverage: {
			provider: 'v8',
			reporter: ['text-summary', 'json-summary', 'lcov', 'html'],
			reportsDirectory: 'coverage'
		},
		projects: [
			{
				extends: './vite.config.ts',
				test: {
					name: 'client',
					browser: {
						enabled: true,
						provider: playwright(),
						instances: [{ browser: 'chromium', headless: true }]
					},
					include: ['src/**/*.svelte.{test,spec}.{js,ts}'],
					exclude: ['src/lib/server/**', 'src/**/*.story.svelte.spec.ts']
				}
			},
			{
				extends: './vite.config.ts',
				test: {
					name: 'visual',
					browser: {
						enabled: true,
						provider: playwright(),
						instances: [
							{
								browser: 'chromium',
								headless: true,
								viewport: { width: 1440, height: 900 }
							}
						]
					},
					include: ['src/**/*.story.svelte.spec.ts']
				}
			},

			{
				extends: './vite.config.ts',
				test: {
					name: 'server-compat',
					environment: 'node',
					pool: 'threads',
					include: [
						'src/lib/api.spec.ts',
						'src/lib/browser-logs.spec.ts',
						'src/lib/guest-api.spec.ts',
						'src/lib/capability-state.spec.ts',
						'src/lib/control-client.spec.ts',
						'src/lib/control-client-runtime-profiles.spec.ts',
						'src/lib/home-assistant/connection-manager.spec.ts',
						'src/lib/home-assistant/direct-http.spec.ts',
						'src/lib/home-assistant/direct-peer.spec.ts',
						'src/lib/home-assistant/direct-session.spec.ts',
						'src/lib/runtime-profiles.spec.ts'
					]
				}
			},
			{
				extends: './vite.config.ts',
				test: {
					name: 'server',
					environment: 'node',
					pool: 'threads',
					include: ['src/**/*.{test,spec}.{js,ts}'],
					exclude: ['src/**/*.svelte.{test,spec}.{js,ts}']
				}
			}
		]
	}
});
