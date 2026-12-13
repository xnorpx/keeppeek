import type { Meta, StoryObj } from '@storybook/svelte';
import { homeKitExportDemo } from '../demo-scenarios-integrations';
import DemoHomeKitStory from './DemoHomeKitStory.svelte';

const meta = {
	title: 'Demos/Apple HomeKit',
	component: DemoHomeKitStory,
	parameters: {
		layout: 'fullscreen',
		docs: {
			description: {
				component:
					'Playwright records enabling Apple HomeKit export, opting in Front Door and Driveway cameras, saving, and revealing the 60-second setup QR and 8-digit code.'
			}
		}
	}
} satisfies Meta<typeof DemoHomeKitStory>;

export default meta;
type Story = StoryObj<typeof meta>;

export const ExportAndPair: Story = {
	parameters: {
		paper: homeKitExportDemo.metadata.paper,
		demo: homeKitExportDemo.metadata.demo
	}
};
