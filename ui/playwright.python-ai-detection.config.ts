import { defineConfig } from '@playwright/test';
import { RETINA_CHROMIUM_LAUNCH_ARGS } from './scripts/demo-director';

const backendPort = process.env.KEEPPEEK_E2E_BACKEND_PORT ?? '4322';
const backendURL = `http://127.0.0.1:${backendPort}`;
const frontendPort = process.env.KEEPPEEK_E2E_FRONTEND_PORT ?? '4177';
const baseURL = `http://127.0.0.1:${frontendPort}`;
const environment = Object.fromEntries(
	Object.entries(process.env).filter((entry): entry is [string, string] => entry[1] !== undefined)
);

export default defineConfig({
	testDir: './demo',
	testMatch: '**/python-ai-detection.demo.ts',
	fullyParallel: false,
	workers: 1,
	timeout: 240_000,
	reporter: 'list',
	outputDir: 'test-results/python-ai-detection-playwright',
	expect: { timeout: 30_000 },
	use: {
		baseURL,
		headless: true,
		colorScheme: 'dark',
		trace: 'retain-on-failure',
		launchOptions: {
			args: [...RETINA_CHROMIUM_LAUNCH_ARGS]
		}
	},
	webServer: [
		{
			command: 'bun scripts/start-logging-e2e-server.ts',
			url: `${backendURL}/metrics`,
			env: {
				...environment,
				KEEPPEEK_E2E_RUN_ID: 'python-ai-detection',
				KEEPPEEK_E2E_SEED_STABLE_ID: '1',
				KEEPPEEK_E2E_BACKEND_PORT: backendPort,
				KEEPPEEK_E2E_FRONTEND_PORT: frontendPort
			},
			reuseExistingServer: false,
			timeout: 180_000
		},
		{
			command: `bun run dev -- --host 127.0.0.1 --port ${frontendPort}`,
			url: baseURL,
			env: { ...environment, KEEPPEEK_API_TARGET: backendURL },
			reuseExistingServer: false
		}
	]
});
