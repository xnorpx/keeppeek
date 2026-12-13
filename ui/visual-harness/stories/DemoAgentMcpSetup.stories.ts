import type { Meta, StoryObj } from '@storybook/svelte';
import { agentMcpSetupDemo } from '../demo-scenarios-integrations';
import DemoAgentMcpSetupStory from './DemoAgentMcpSetupStory.svelte';

const meta = {
	title: 'Demos/Agent MCP Setup',
	component: DemoAgentMcpSetupStory,
	parameters: {
		layout: 'fullscreen',
		docs: {
			description: {
				component:
					'Playwright records setting up KeepPeek end to end with an AI agent and MCP: exporting the bundled skill, discovering a camera, completing loopback zero-plaintext secret handoff, verifying streams, approving the redacted config diff, and confirming live recording.'
			}
		}
	}
} satisfies Meta<typeof DemoAgentMcpSetupStory>;

export default meta;
type Story = StoryObj<typeof meta>;

export const SetupWithAgentAndMcp: Story = {
	parameters: {
		paper: agentMcpSetupDemo.metadata.paper,
		demo: agentMcpSetupDemo.metadata.demo
	}
};
