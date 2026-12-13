export type MobileSettingsRenderTarget =
	| 'access'
	| 'appearance'
	| 'backups'
	| 'dashboards'
	| 'event-sources'
	| 'groups'
	| 'integrations'
	| 'notifications'
	| 'runtime-profiles'
	| 'server-settings'
	| 'storage';

export type MobileSettingsSection = {
	id: MobileSettingsRenderTarget | 'system' | 'logs';
	label: string;
	group: 'administration' | 'system';
	href: string;
	renderTarget: MobileSettingsRenderTarget | null;
	keywords: readonly string[];
};

export const mobileSettingsSections = Object.freeze<MobileSettingsSection[]>([
	{
		id: 'dashboards',
		label: 'Dashboards',
		group: 'administration',
		href: '#dashboards',
		renderTarget: 'dashboards',
		keywords: ['dashboards', 'peek', 'layouts', 'grids', 'live views', 'access']
	},
	{
		id: 'runtime-profiles',
		label: 'Runtime profiles',
		group: 'administration',
		href: '#runtime-profiles',
		renderTarget: 'runtime-profiles',
		keywords: ['profiles', 'camera mode', 'away', 'privacy', 'recording']
	},
	{
		id: 'storage',
		label: 'Storage & retention',
		group: 'administration',
		href: '#storage',
		renderTarget: 'storage',
		keywords: ['storage', 'retention', 'disk', 'archive', 'recordings']
	},
	{
		id: 'backups',
		label: 'Backup & restore',
		group: 'administration',
		href: '#backups',
		renderTarget: 'backups',
		keywords: ['backup', 'restore', 'recovery', 'migration', 'rollback']
	},
	{
		id: 'event-sources',
		label: 'Event sources',
		group: 'administration',
		href: '#event-sources',
		renderTarget: 'event-sources',
		keywords: ['events', 'sources', 'publishers', 'catalog']
	},
	{
		id: 'groups',
		label: 'Groups',
		group: 'administration',
		href: '#groups',
		renderTarget: 'groups',
		keywords: ['groups', 'audio', 'members', 'talk']
	},
	{
		id: 'notifications',
		label: 'Notifications',
		group: 'administration',
		href: '#notifications',
		renderTarget: 'notifications',
		keywords: ['notifications', 'rules', 'quiet hours', 'push', 'email']
	},
	{
		id: 'access',
		label: 'Access',
		group: 'administration',
		href: '#access',
		renderTarget: 'access',
		keywords: ['access', 'roles', 'people', 'tokens', 'identity']
	},
	{
		id: 'integrations',
		label: 'Integrations',
		group: 'system',
		href: '#integrations',
		renderTarget: 'integrations',
		keywords: [
			'integrations',
			'mcp',
			'model context protocol',
			'home assistant',
			'mqtt',
			'prometheus'
		]
	},
	{
		id: 'appearance',
		label: 'Appearance & time',
		group: 'system',
		href: '#appearance',
		renderTarget: 'appearance',
		keywords: ['appearance', 'theme', 'time', 'timezone', 'language']
	},
	{
		id: 'system',
		label: 'System & updates',
		group: 'system',
		href: '#system',
		renderTarget: 'appearance',
		keywords: ['system', 'updates', 'version', 'restart', 'config', 'usage reporting', 'telemetry']
	},
	{
		id: 'server-settings',
		label: 'Server',
		group: 'system',
		href: '#server-settings',
		renderTarget: 'server-settings',
		keywords: ['server', 'host', 'port', 'bind', 'network', 'address']
	},
	{
		id: 'logs',
		label: 'Logs & diagnostics',
		group: 'system',
		href: '/settings/logs',
		renderTarget: null,
		keywords: ['logs', 'diagnostics', 'browser', 'server', 'export']
	}
]);

function isUnbuiltStubSection(id: MobileSettingsSection['id']): boolean {
	return id === 'event-sources' || id === 'groups';
}

export function filterMobileSettingsSections(
	query: string,
	backupAvailable = true,
	includeUnbuiltStubs = true
): MobileSettingsSection[] {
	const normalized = query.trim().toLocaleLowerCase();
	return mobileSettingsSections.filter(
		(section) =>
			(includeUnbuiltStubs || !isUnbuiltStubSection(section.id)) &&
			(section.id !== 'backups' || backupAvailable) &&
			(!normalized ||
				[section.label, ...section.keywords].some((value) =>
					value.toLocaleLowerCase().includes(normalized)
				))
	);
}

export function mobileSettingsFocus(
	hash: string,
	backupAvailable = true,
	includeUnbuiltStubs = true
): MobileSettingsSection | null {
	const rawId = hash.startsWith('#') ? hash.slice(1) : hash;
	const id =
		rawId === 'usage-reporting'
			? 'system'
			: rawId === 'runtime-settings-form'
				? 'server-settings'
				: rawId;
	return (
		mobileSettingsSections.find(
			(section) =>
				section.id === id &&
				section.renderTarget &&
				(includeUnbuiltStubs || !isUnbuiltStubSection(section.id)) &&
				(section.id !== 'backups' || backupAvailable)
		) ?? null
	);
}
