import type { Meta, StoryObj } from '@storybook/svelte';
import { mcpServerDemo } from '../demo-scenarios-integrations';
import DemoMcpStory from './DemoMcpStory.svelte';

const meta = {
	title: 'Demos/MCP Server',
	component: DemoMcpStory,
	parameters: {
		layout: 'fullscreen',
		docs: {
			description: {
				component:
					'Playwright records human Administrator MCP activation, inspecting the read-only boundary, previewing a dry-run plan_configuration_change diff, and completing a loopback secret-entry handoff.'
			}
		}
	}
} satisfies Meta<typeof DemoMcpStory>;

export default meta;
type Story = StoryObj<typeof meta>;

export const HumanEnableAndHandoff: Story = {
	parameters: {
		paper: mcpServerDemo.metadata.paper,
		demo: mcpServerDemo.metadata.demo
	}
};
