import { create } from '@bufbuild/protobuf';
import {
	maximumWallDecorationPx,
	maximumWallStreams,
	type PeekWallPreferences
} from './peek-wall-preferences';
import {
	GetPeekLayoutsSchema,
	PeekLayoutAudienceSchema,
	PeekLayoutCommandSchema,
	PeekLayoutRegistrySchema,
	PeekLayoutSchema,
	PeekLayoutScope as ProtoPeekLayoutScope,
	PeekLayoutTileSchema,
	PeekWallDisplaySchema,
	PeekWallMediaFit,
	PeekWallStreamingMode,
	PeekWallTileShape,
	SavePeekLayoutsSchema,
	type Ok,
	type PeekLayout as ProtoPeekLayout,
	type PeekLayoutAudience as ProtoPeekLayoutAudience,
	type PeekLayoutResult,
	type PeekLayoutTile as ProtoPeekLayoutTile,
	type PeekWallDisplay,
	type Request
} from './proto/webrtc_pb';
import type {
	PeekLayout,
	PeekLayoutAudience,
	PeekLayoutItem,
	PeekLayoutRegistry,
	PeekLayoutScope
} from './peek-layout';

const maxLayouts = 32;
const maxTiles = 64;
const maxViewers = 128;

type SendRequest = (command: Request['command']) => Promise<Ok['result']>;

export class PeekLayoutControlClient {
	constructor(private readonly sendRequest: SendRequest) {}

	async get(): Promise<PeekLayoutRegistry> {
		const command = create(PeekLayoutCommandSchema, {
			action: { case: 'get', value: create(GetPeekLayoutsSchema, {}) }
		});
		return registryFromResult(await this.dispatch(command));
	}

	async save(registry: PeekLayoutRegistry): Promise<PeekLayoutRegistry> {
		const command = create(PeekLayoutCommandSchema, {
			action: {
				case: 'save',
				value: create(SavePeekLayoutsSchema, {
					expectedRevision: BigInt(registry.revision),
					registry: registryToProto(registry)
				})
			}
		});
		return registryFromResult(await this.dispatch(command));
	}

	private async dispatch(
		command: ReturnType<typeof create<typeof PeekLayoutCommandSchema>>
	): Promise<PeekLayoutResult> {
		const result = await this.sendRequest({ case: 'peekLayoutCommand', value: command });
		if (result.case !== 'peekLayoutResult') {
			throw new Error('Server returned an unexpected Peek layout response.');
		}
		return result.value;
	}
}

function registryFromResult(result: PeekLayoutResult): PeekLayoutRegistry {
	const value = result.registry;
	if (!value) throw new Error('Server returned an empty Peek layout registry.');
	if (value.schemaVersion !== 1) {
		throw new Error('Server returned an unsupported Peek layout schema.');
	}
	const activeLayoutId = boundedText(value.activeLayoutId, 'Active Peek layout ID', 128);
	if (value.layouts.length === 0 || value.layouts.length > maxLayouts) {
		throw new Error('Server returned an invalid Peek layout count.');
	}
	const layouts = value.layouts.map(layoutFromProto);
	const layoutIds = new Set(layouts.map((layout) => layout.id));
	if (layoutIds.size !== layouts.length || !layoutIds.has(activeLayoutId)) {
		throw new Error('Server returned invalid Peek layout identities.');
	}
	return {
		schemaVersion: 1,
		revision: result.revision.toString(),
		activeLayoutId,
		layouts
	};
}

function layoutFromProto(proto: ProtoPeekLayout): PeekLayout {
	const id = boundedText(proto.id, 'Peek layout ID', 128);
	const name = boundedText(proto.name, 'Peek layout name', 80);
	const scope = layoutScopeFromProto(proto.scope);
	const ownerId = boundedText(proto.ownerId, 'Peek layout owner', 128);
	const audience = layoutAudienceFromProto(proto.audience, scope, ownerId);
	if (proto.tiles.length > maxTiles) {
		throw new Error('Server returned too many Peek layout tiles.');
	}
	const items = proto.tiles.map(tileFromProto);
	const cameraIds = new Set(items.map((item) => item.cameraId));
	if (cameraIds.size !== items.length) {
		throw new Error('Server returned duplicate cameras in a Peek layout.');
	}
	for (const [index, item] of items.entries()) {
		if (items.slice(0, index).some((other) => overlaps(item, other))) {
			throw new Error('Server returned overlapping Peek layout tiles.');
		}
	}
	return {
		id,
		name,
		scope,
		ownerId,
		audience,
		activityFocus: proto.activityFocus,
		items,
		...(proto.display === undefined ? {} : { display: wallDisplayFromProto(proto.display) })
	};
}

function tileFromProto(proto: ProtoPeekLayoutTile): PeekLayoutItem {
	const item = {
		cameraId: boundedText(proto.cameraId, 'Peek layout camera ID', 256),
		column: wholeNumber(proto.column, 'Peek layout column'),
		row: wholeNumber(proto.row, 'Peek layout row'),
		columnSpan: wholeNumber(proto.columnSpan, 'Peek layout column span'),
		rowSpan: wholeNumber(proto.rowSpan, 'Peek layout row span'),
		pinned: proto.pinned
	};
	if (
		item.column < 1 ||
		item.row < 1 ||
		item.columnSpan < 1 ||
		item.rowSpan < 1 ||
		item.column + item.columnSpan > 13 ||
		item.row + item.rowSpan > 13
	) {
		throw new Error('Server returned a Peek layout tile outside the grid.');
	}
	return item;
}

function wallDisplayFromProto(proto: PeekWallDisplay): PeekWallPreferences {
	const tileShape =
		proto.tileShape === PeekWallTileShape.WIDESCREEN
			? '16:9'
			: proto.tileShape === PeekWallTileShape.STANDARD
				? '4:3'
				: proto.tileShape === PeekWallTileShape.NATIVE
					? 'native'
					: null;
	const mediaFit =
		proto.mediaFit === PeekWallMediaFit.CONTAIN
			? 'contain'
			: proto.mediaFit === PeekWallMediaFit.COVER
				? 'cover'
				: null;
	const streamingMode =
		proto.streamingMode === PeekWallStreamingMode.SMART
			? 'smart'
			: proto.streamingMode === PeekWallStreamingMode.CONTINUOUS
				? 'continuous'
				: null;
	if (
		proto.version !== 1 ||
		tileShape === null ||
		mediaFit === null ||
		streamingMode === null ||
		!Number.isInteger(proto.streamLimit) ||
		proto.streamLimit < 0 ||
		proto.streamLimit > maximumWallStreams ||
		proto.gapPx > maximumWallDecorationPx ||
		proto.cornerRadiusPx > maximumWallDecorationPx
	) {
		throw new Error('Dashboard display settings are invalid.');
	}
	return {
		version: 1,
		tileShape,
		mediaFit,
		streamingMode,
		streamLimit: proto.streamLimit === 0 ? null : proto.streamLimit,
		keepAwake: proto.keepAwake,
		gapPx: proto.gapPx,
		cornerRadiusPx: proto.cornerRadiusPx
	};
}

function registryToProto(registry: PeekLayoutRegistry) {
	return create(PeekLayoutRegistrySchema, {
		schemaVersion: registry.schemaVersion,
		activeLayoutId: registry.activeLayoutId,
		layouts: registry.layouts.map((layout) =>
			create(PeekLayoutSchema, {
				id: layout.id,
				name: layout.name,
				scope:
					layout.scope === 'shared' ? ProtoPeekLayoutScope.SHARED : ProtoPeekLayoutScope.PRIVATE,
				ownerId: layout.ownerId,
				audience: create(PeekLayoutAudienceSchema, {
					everyone: layout.audience.everyone,
					credentialIds: [...layout.audience.credentialIds]
				}),
				activityFocus: layout.activityFocus,
				...(layout.display === undefined ? {} : { display: wallDisplayToProto(layout.display) }),
				tiles: layout.items.map((item) =>
					create(PeekLayoutTileSchema, {
						cameraId: item.cameraId,
						column: item.column,
						row: item.row,
						columnSpan: item.columnSpan,
						rowSpan: item.rowSpan,
						pinned: item.pinned
					})
				)
			})
		)
	});
}

function wallDisplayToProto(preferences: PeekWallPreferences): PeekWallDisplay {
	return create(PeekWallDisplaySchema, {
		version: preferences.version,
		tileShape:
			preferences.tileShape === '16:9'
				? PeekWallTileShape.WIDESCREEN
				: preferences.tileShape === '4:3'
					? PeekWallTileShape.STANDARD
					: PeekWallTileShape.NATIVE,
		mediaFit:
			preferences.mediaFit === 'contain' ? PeekWallMediaFit.CONTAIN : PeekWallMediaFit.COVER,
		streamingMode:
			preferences.streamingMode === 'smart'
				? PeekWallStreamingMode.SMART
				: PeekWallStreamingMode.CONTINUOUS,
		streamLimit: preferences.streamLimit ?? 0,
		keepAwake: preferences.keepAwake,
		gapPx: preferences.gapPx,
		cornerRadiusPx: preferences.cornerRadiusPx
	});
}

function text(value: unknown, label: string): string {
	if (typeof value !== 'string' || value.trim().length === 0) {
		throw new Error(`Server returned an invalid ${label}.`);
	}
	return value;
}

function boundedText(value: unknown, label: string, maximum: number): string {
	const result = text(value, label);
	if ([...result].length > maximum) throw new Error(`Server returned an invalid ${label}.`);
	return result;
}

function wholeNumber(value: unknown, label: string): number {
	if (typeof value !== 'number' || !Number.isSafeInteger(value) || value < 0) {
		throw new Error(`Server returned an invalid ${label}.`);
	}
	return value;
}

function layoutScopeFromProto(scope: ProtoPeekLayoutScope): PeekLayoutScope {
	if (scope === ProtoPeekLayoutScope.PRIVATE) return 'private';
	if (scope === ProtoPeekLayoutScope.SHARED) return 'shared';
	throw new Error('Server returned an invalid Peek layout scope.');
}

function layoutAudienceFromProto(
	value: ProtoPeekLayoutAudience | undefined,
	scope: PeekLayoutScope,
	ownerId: string
): PeekLayoutAudience {
	if (!value) {
		return scope === 'shared'
			? { everyone: true, credentialIds: [] }
			: { everyone: false, credentialIds: [ownerId] };
	}
	const credentialIds = value.credentialIds.map((id) =>
		boundedText(id, 'Peek layout viewer identity', 128)
	);
	if (
		credentialIds.length > maxViewers ||
		(value.everyone && credentialIds.length > 0) ||
		new Set(credentialIds).size !== credentialIds.length
	) {
		throw new Error('Server returned an invalid Peek layout audience.');
	}
	return { everyone: value.everyone, credentialIds };
}

function overlaps(left: PeekLayoutItem, right: PeekLayoutItem): boolean {
	return (
		left.column < right.column + right.columnSpan &&
		left.column + left.columnSpan > right.column &&
		left.row < right.row + right.rowSpan &&
		left.row + left.rowSpan > right.row
	);
}
