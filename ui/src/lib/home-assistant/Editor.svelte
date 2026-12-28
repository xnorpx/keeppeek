<script lang="ts">
	import Plus from '@lucide/svelte/icons/plus';
	import RefreshCw from '@lucide/svelte/icons/refresh-cw';
	import Trash2 from '@lucide/svelte/icons/trash-2';
	import {
		cardActionIcons,
		defaultFeatures,
		maxActionsPerSource,
		maxBadgesPerSource,
		maxSources,
		type CardFeatures
	} from './config';
	import type { SourceChoice } from './connection-manager';

	type Props = {
		config: Record<string, unknown>;
		cameras: readonly SourceChoice[];
		message: string | null;
		entityIds?: readonly string[];
		version?: string;
		onchange: (config: Record<string, unknown>) => void;
		ondiscover: () => void;
	};

	let {
		config,
		cameras,
		message,
		entityIds = [],
		version = 'development',
		onchange,
		ondiscover
	}: Props = $props();

	let sources = $derived(
		(Array.isArray(config.sources) ? config.sources : []) as Record<string, unknown>[]
	);
	let features = $derived({
		...defaultFeatures,
		...(typeof config.features === 'object' && config.features !== null
			? (config.features as Partial<CardFeatures>)
			: {})
	});

	function patch(field: string, value: unknown) {
		onchange({ ...config, [field]: value });
	}
	function patchFeature(field: keyof CardFeatures, value: boolean) {
		patch('features', { ...features, [field]: value });
	}
	function stringValue(value: unknown): string {
		return typeof value === 'string' ? value : '';
	}
	function updateSource(index: number, field: string, value: unknown) {
		const remove = value === undefined || value === '';
		patch(
			'sources',
			sources.map((source, sourceIndex) => {
				if (sourceIndex !== index) return source;
				const next = { ...source };
				if (remove && field !== 'source_id') delete next[field];
				else next[field] = value;
				return next;
			})
		);
	}
	function replaceToken(event: Event) {
		const input = event.currentTarget as HTMLInputElement;
		if (input.value) patch('token', input.value);
		input.value = '';
	}
	function addAllDiscovered() {
		const existing = new Set(sources.map((item) => stringValue(item.source_id)));
		const added = cameras
			.filter((camera) => !existing.has(camera.source_id))
			.map((camera) => ({
				source_id: camera.source_id,
				title: camera.title,
				quality: 'auto'
			}));
		if (added.length > 0) patch('sources', [...sources, ...added].slice(0, maxSources));
	}
	function capabilityLabels(sourceId: string): string[] {
		const caps = cameras.find((camera) => camera.source_id === sourceId)?.capabilities;
		if (!caps) return [];
		const labels: string[] = [];
		if (caps.audio) labels.push('Audio');
		if (caps.twoWayAudio) labels.push('2-Way');
		if (caps.ptz.supported) labels.push('PTZ');
		if (caps.quickReplies.length > 0 || caps.chimes.length > 0) labels.push('Doorbell');
		if (caps.hasRecording) labels.push('Rec');
		return labels;
	}
	function sourceList(source: Record<string, unknown>, key: string): Record<string, unknown>[] {
		return Array.isArray(source[key]) ? (source[key] as Record<string, unknown>[]) : [];
	}
	function patchListItem(
		sourceIndex: number,
		key: 'badges' | 'actions',
		itemIndex: number,
		field: string,
		value: unknown
	) {
		const list = sourceList(sources[sourceIndex]!, key).map((item, idx) => {
			if (idx !== itemIndex) return item;
			const next = { ...item };
			if (value === undefined || value === '') delete next[field];
			else next[field] = value;
			return next;
		});
		updateSource(sourceIndex, key, list);
	}
	function removeListItem(sourceIndex: number, key: 'badges' | 'actions', itemIndex: number) {
		const next = sourceList(sources[sourceIndex]!, key).filter((_, idx) => idx !== itemIndex);
		updateSource(sourceIndex, key, next.length > 0 ? next : undefined);
	}
</script>

<div class="editor">
	<details open class="editor-section">
		<summary>Connection</summary>
		<label for="endpoint">KeepPeek endpoint</label>
		<input
			id="endpoint"
			type="url"
			maxlength="2048"
			autocomplete="off"
			value={stringValue(config.endpoint)}
			oninput={(event) => patch('endpoint', event.currentTarget.value)}
		/>
		<label for="access-key">Access key</label>
		<div class="input-action">
			<input
				id="access-key"
				type="password"
				maxlength="512"
				autocomplete="new-password"
				placeholder={config.token ? 'Configured (unchanged)' : 'Not configured'}
				onchange={replaceToken}
			/>
			<button
				type="button"
				class="icon-button"
				aria-label="Clear access key"
				title="Clear access key"
				onclick={() => patch('token', '')}><Trash2 size={18} /></button
			>
		</div>
		<label for="card-title">Card title</label>
		<input
			id="card-title"
			maxlength="160"
			value={stringValue(config.title)}
			oninput={(event) => patch('title', event.currentTarget.value || undefined)}
		/>
	</details>

	<details open class="editor-section">
		<summary>Layout &amp; Display</summary>
		<fieldset class="layout-options">
			<legend>Layout</legend>
			{#each [['grid', 'Grid'], ['single', 'Single camera'], ['hero', 'Hero + strip']] as [val, label] (val)}
				<label>
					<input
						type="radio"
						name="layout"
						checked={(config.layout ?? 'grid') === val}
						onchange={() => patch('layout', val)}
					/>{label}
				</label>
			{/each}
		</fieldset>
		<div class="form-grid">
			<label>
				Columns
				<select
					value={String(config.columns ?? 2)}
					onchange={(event) => patch('columns', Number(event.currentTarget.value))}
				>
					{#each [1, 2, 3, 4] as columns (columns)}
						<option value={String(columns)}>{columns}</option>
					{/each}
				</select>
			</label>
			<label>
				Aspect ratio
				<select
					value={String(config.aspect_ratio ?? '16:9')}
					onchange={(event) => patch('aspect_ratio', event.currentTarget.value)}
				>
					{#each ['16:9', '4:3', '1:1', 'auto'] as ratio (ratio)}
						<option value={ratio}>{ratio}</option>
					{/each}
				</select>
			</label>
			<label>
				Video fit
				<select
					value={String(config.fit ?? 'contain')}
					onchange={(event) => patch('fit', event.currentTarget.value)}
				>
					<option value="contain">Contain</option>
					<option value="cover">Cover</option>
				</select>
			</label>
			<label>
				Controls overlay
				<select
					value={String(config.controls_mode ?? 'auto')}
					onchange={(event) => patch('controls_mode', event.currentTarget.value)}
				>
					<option value="auto">Auto (hover/tap)</option>
					<option value="always">Always visible</option>
					<option value="never">Hidden</option>
				</select>
			</label>
			<label>
				Focus quality
				<select
					value={stringValue(config.focus_quality)}
					onchange={(event) => patch('focus_quality', event.currentTarget.value || undefined)}
				>
					<option value="">Same as grid</option>
					<option value="auto">Automatic</option>
					<option value="low">Low (substream)</option>
					<option value="high">High (main stream)</option>
				</select>
			</label>
			<label>
				Default view
				<select
					value={String(config.view ?? 'live')}
					onchange={(event) => patch('view', event.currentTarget.value)}
				>
					<option value="live">Live</option>
					<option value="timeline">Timeline</option>
					<option value="events">Events</option>
				</select>
			</label>
			<label>
				Auto-cycle (sec, 0=off)
				<input
					type="number"
					min="0"
					max="300"
					value={String(config.cycle_seconds ?? 0)}
					onchange={(event) => patch('cycle_seconds', Number(event.currentTarget.value) || 0)}
				/>
			</label>
		</div>
		<div class="checkbox-grid">
			<label class="checkbox">
				<input
					type="checkbox"
					checked={config.show_name !== false}
					onchange={(event) => patch('show_name', event.currentTarget.checked)}
				/>Show camera names
			</label>
			<label class="checkbox">
				<input
					type="checkbox"
					checked={config.show_status !== false}
					onchange={(event) => patch('show_status', event.currentTarget.checked)}
				/>Show live status
			</label>
			<label class="checkbox">
				<input
					type="checkbox"
					checked={config.show_stats === true}
					onchange={(event) => patch('show_stats', event.currentTarget.checked)}
				/>Show stream stats
			</label>
			<label class="checkbox">
				<input
					type="checkbox"
					checked={config.hide_header === true}
					onchange={(event) => patch('hide_header', event.currentTarget.checked)}
				/>Hide header (kiosk)
			</label>
			<label class="checkbox">
				<input
					type="checkbox"
					checked={config.keeppeek_link === true}
					onchange={(event) => patch('keeppeek_link', event.currentTarget.checked)}
				/>Link to KeepPeek
			</label>
		</div>
	</details>

	<details class="editor-section">
		<summary>Features</summary>
		<div class="checkbox-grid">
			{#each [['audio', 'Live audio'], ['talkback', 'Two-way talkback'], ['doorbell', 'Doorbell quick replies & chimes'], ['ptz', 'Hardware PTZ & presets'], ['digital_zoom', 'Digital pan & zoom'], ['snapshot', 'Snapshot download'], ['fullscreen', 'Fullscreen & PiP'], ['events', 'Live event strip'], ['timeline', 'Continuous timeline playback']] as [key, label] (key)}
				<label class="checkbox">
					<input
						type="checkbox"
						checked={features[key as keyof CardFeatures]}
						onchange={(event) =>
							patchFeature(key as keyof CardFeatures, event.currentTarget.checked)}
					/>{label}
				</label>
			{/each}
		</div>
	</details>

	<details open class="editor-section">
		<summary>Cameras ({sources.length})</summary>
		<div class="editor-heading">
			<button type="button" onclick={ondiscover}><RefreshCw size={16} />Load sources</button>
			{#if cameras.length > 0 && sources.length < maxSources}
				<button type="button" onclick={addAllDiscovered}>
					<Plus size={16} />Add all cameras
				</button>
			{/if}
		</div>
		{#if message}<p class="error" role="alert">{message}</p>{/if}
		<datalist id="source-choices">
			{#each cameras as camera (camera.source_id)}
				<option value={camera.source_id}>
					{camera.title}{camera.available ? '' : ' (offline)'}
				</option>
			{/each}
		</datalist>
		<datalist id="ha-entities">
			{#each entityIds as id (id)}
				<option value={id}></option>
			{/each}
		</datalist>
		{#each sources as source, index (index)}
			{const caps = $derived(capabilityLabels(stringValue(source.source_id)))}
			{const badges = $derived(sourceList(source, 'badges'))}
			{const actions = $derived(sourceList(source, 'actions'))}
			<fieldset class="source-editor">
				<legend>Camera {index + 1}</legend>
				<div class="input-action">
					<label>
						Source ID
						<input
							list="source-choices"
							maxlength="160"
							value={stringValue(source.source_id)}
							oninput={(event) => updateSource(index, 'source_id', event.currentTarget.value)}
						/>
					</label>
					<button
						type="button"
						class="icon-button"
						aria-label={`Remove camera ${index + 1}`}
						title="Remove camera"
						onclick={() =>
							patch(
								'sources',
								sources.filter((_, sourceIndex) => sourceIndex !== index)
							)}><Trash2 size={18} /></button
					>
				</div>
				{#if caps.length > 0}
					<div class="cap-row">
						{#each caps as cap (cap)}<span class="cap-pill">{cap}</span>{/each}
					</div>
				{/if}
				<div class="form-grid">
					<label>
						Camera title
						<input
							maxlength="160"
							value={stringValue(source.title)}
							oninput={(event) => updateSource(index, 'title', event.currentTarget.value)}
						/>
					</label>
					<label>
						Video quality
						<select
							value={String(source.quality ?? 'auto')}
							onchange={(event) => updateSource(index, 'quality', event.currentTarget.value)}
						>
							<option value="auto">Automatic</option>
							<option value="low">Low</option>
							<option value="high">High</option>
						</select>
					</label>
				</div>
				<details class="sub-section">
					<summary>Home Assistant triggers, privacy &amp; actions</summary>
					<div class="form-grid">
						<label>
							Trigger entity
							<input
								list="ha-entities"
								maxlength="120"
								placeholder="binary_sensor.door_ding"
								value={stringValue(source.trigger_entity)}
								oninput={(event) =>
									updateSource(index, 'trigger_entity', event.currentTarget.value)}
							/>
						</label>
						<label>
							Trigger state
							<input
								maxlength="64"
								placeholder="on"
								value={stringValue(source.trigger_state)}
								oninput={(event) => updateSource(index, 'trigger_state', event.currentTarget.value)}
							/>
						</label>
						<label>
							Untrigger (sec)
							<input
								type="number"
								min="5"
								max="300"
								value={String(source.untrigger_seconds ?? 30)}
								onchange={(event) =>
									updateSource(index, 'untrigger_seconds', Number(event.currentTarget.value) || 30)}
							/>
						</label>
						<label>
							Privacy entity
							<input
								list="ha-entities"
								maxlength="120"
								placeholder="input_boolean.privacy"
								value={stringValue(source.privacy_entity)}
								oninput={(event) =>
									updateSource(index, 'privacy_entity', event.currentTarget.value)}
							/>
						</label>
					</div>
					{#each badges as badge, badgeIndex (badgeIndex)}
						<div class="input-action">
							<label>
								Badge entity
								<input
									list="ha-entities"
									maxlength="120"
									value={stringValue(badge.entity)}
									oninput={(event) =>
										patchListItem(index, 'badges', badgeIndex, 'entity', event.currentTarget.value)}
								/>
							</label>
							<label>
								Label
								<input
									maxlength="40"
									value={stringValue(badge.label)}
									oninput={(event) =>
										patchListItem(index, 'badges', badgeIndex, 'label', event.currentTarget.value)}
								/>
							</label>
							<button
								type="button"
								class="icon-button"
								aria-label={`Remove badge ${badgeIndex + 1}`}
								onclick={() => removeListItem(index, 'badges', badgeIndex)}
								><Trash2 size={16} /></button
							>
						</div>
					{/each}
					<button
						type="button"
						disabled={badges.length >= maxBadgesPerSource}
						onclick={() => updateSource(index, 'badges', [...badges, { entity: '' }])}
						><Plus size={14} />Add badge</button
					>
					{#each actions as action, actionIndex (actionIndex)}
						<div class="action-editor">
							<div class="form-grid">
								<label>
									Action label
									<input
										maxlength="40"
										value={stringValue(action.label)}
										oninput={(event) =>
											patchListItem(
												index,
												'actions',
												actionIndex,
												'label',
												event.currentTarget.value
											)}
									/>
								</label>
								<label>
									Icon
									<select
										value={stringValue(action.icon ?? 'power')}
										onchange={(event) =>
											patchListItem(
												index,
												'actions',
												actionIndex,
												'icon',
												event.currentTarget.value
											)}
									>
										{#each cardActionIcons as icon (icon)}
											<option value={icon}>{icon}</option>
										{/each}
									</select>
								</label>
								<label>
									Action type
									<select
										value={String(action.action ?? 'call-service')}
										onchange={(event) =>
											patchListItem(
												index,
												'actions',
												actionIndex,
												'action',
												event.currentTarget.value
											)}
									>
										<option value="call-service">Call service</option>
										<option value="more-info">More info</option>
										<option value="navigate">Navigate</option>
									</select>
								</label>
								{#if action.action === 'navigate'}
									<label>
										Path
										<input
											maxlength="256"
											placeholder="/lovelace/0"
											value={stringValue(action.navigation_path)}
											oninput={(event) =>
												patchListItem(
													index,
													'actions',
													actionIndex,
													'navigation_path',
													event.currentTarget.value
												)}
										/>
									</label>
								{:else if action.action === 'more-info'}
									<label>
										Entity
										<input
											list="ha-entities"
											maxlength="120"
											value={stringValue(action.entity_id)}
											oninput={(event) =>
												patchListItem(
													index,
													'actions',
													actionIndex,
													'entity_id',
													event.currentTarget.value
												)}
										/>
									</label>
								{:else}
									<label>
										Service
										<input
											maxlength="80"
											placeholder="lock.unlock"
											value={stringValue(action.service)}
											oninput={(event) =>
												patchListItem(
													index,
													'actions',
													actionIndex,
													'service',
													event.currentTarget.value
												)}
										/>
									</label>
									<label>
										Entity
										<input
											list="ha-entities"
											maxlength="120"
											placeholder="lock.front_door"
											value={stringValue(action.entity_id)}
											oninput={(event) =>
												patchListItem(
													index,
													'actions',
													actionIndex,
													'entity_id',
													event.currentTarget.value
												)}
										/>
									</label>
								{/if}
							</div>
							<button
								type="button"
								class="icon-button"
								aria-label={`Remove action ${actionIndex + 1}`}
								onclick={() => removeListItem(index, 'actions', actionIndex)}
								><Trash2 size={16} /></button
							>
						</div>
					{/each}
					<button
						type="button"
						disabled={actions.length >= maxActionsPerSource}
						onclick={() =>
							updateSource(index, 'actions', [
								...actions,
								{ label: '', action: 'call-service', service: '' }
							])}><Plus size={14} />Add quick action</button
					>
				</details>
			</fieldset>
		{/each}
		<button
			type="button"
			disabled={sources.length >= maxSources}
			onclick={() => patch('sources', [...sources, { source_id: '', quality: 'auto' }])}
			><Plus size={16} />Add camera</button
		>
	</details>
	<p class="editor-version">KeepPeek card v{version}</p>
</div>
