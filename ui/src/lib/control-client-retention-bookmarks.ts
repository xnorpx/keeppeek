import { create } from '@bufbuild/protobuf';
import {
	CreateRetentionBookmarkSchema,
	DeleteRetentionBookmarkSchema,
	ListRetentionBookmarksSchema,
	RetentionBookmarkCommandSchema,
	type Ok,
	type Request,
	type RetentionBookmark as ProtoRetentionBookmark,
	type RetentionBookmarkResult
} from './proto/webrtc_pb';

export const RETENTION_BOOKMARKS_CAPABILITY = 'keeppeek.bookmarks.v1';
export const RETENTION_BOOKMARK_MAX_LABEL_BYTES = 256;
export const RETENTION_BOOKMARK_MAX_NOTE_BYTES = 1_024;
export const RETENTION_BOOKMARK_MAX_SPAN_MS = 366 * 86_400_000;
const MAX_ID_BYTES = 128;
const MAX_SOURCE_ID_BYTES = 256;
const MAX_SOURCE_FILTER_COUNT = 128;
const MAX_PAGE_SIZE = 64;
const DEFAULT_PAGE_SIZE = 16;
const MAX_PAGE_TOKEN_BYTES = 4_096;

export type RetentionBookmark = {
	id: string;
	sourceId: string;
	streamId: string | null;
	startMs: number;
	endMs: number;
	eventId: string | null;
	label: string;
	note: string;
	createdBy: string;
	createdAtMs: number;
	protectedFiles: number;
};

export type CreateRetentionBookmarkInput = {
	sourceId: string;
	streamId?: string | null;
	startMs: number;
	endMs: number;
	eventId?: string | null;
	label?: string;
	note?: string;
};

export type RetentionBookmarkQuery = {
	sourceIds?: readonly string[];
	startMs?: number;
	endMs?: number;
	pageSize?: number;
	pageToken?: string;
};

export type RetentionBookmarkPage = {
	bookmarks: RetentionBookmark[];
	total: number;
	nextPageToken: string;
	catalogProtectedFiles: number;
};

export type DeleteRetentionBookmarkResult = {
	bookmarkId: string;
	deleted: boolean;
	catalogProtectedFiles: number;
};

type SendRequest = (command: Request['command']) => Promise<Ok['result']>;

export class RetentionBookmarkControlClient {
	constructor(private readonly sendRequest: SendRequest) {}

	async create(input: CreateRetentionBookmarkInput): Promise<RetentionBookmark> {
		const encoder = new TextEncoder();
		if (!input.sourceId || encoder.encode(input.sourceId).byteLength > MAX_SOURCE_ID_BYTES) {
			throw new Error('Retention pin requires a bounded camera source ID.');
		}
		if (
			!Number.isSafeInteger(input.startMs) ||
			!Number.isSafeInteger(input.endMs) ||
			input.startMs < 0 ||
			input.startMs > input.endMs ||
			input.endMs - input.startMs > RETENTION_BOOKMARK_MAX_SPAN_MS
		) {
			throw new Error('Retention pin span must be non-negative with start <= end.');
		}
		const label = input.label ?? '';
		const note = input.note ?? '';
		if (encoder.encode(label).byteLength > RETENTION_BOOKMARK_MAX_LABEL_BYTES) {
			throw new Error('Retention pin label exceeds 256 UTF-8 bytes.');
		}
		if (encoder.encode(note).byteLength > RETENTION_BOOKMARK_MAX_NOTE_BYTES) {
			throw new Error('Retention pin note exceeds 1,024 UTF-8 bytes.');
		}
		const result = await this.dispatch({
			case: 'create',
			value: create(CreateRetentionBookmarkSchema, {
				sourceId: input.sourceId,
				streamId: input.streamId ?? undefined,
				startMs: BigInt(input.startMs),
				endMs: BigInt(input.endMs),
				eventId: input.eventId ?? undefined,
				label,
				note
			})
		});
		if (result.result.case !== 'bookmark') {
			throw new Error('Server returned an unexpected retention pin create response.');
		}
		return fromProto(result.result.value);
	}

	async list(query: RetentionBookmarkQuery = {}): Promise<RetentionBookmarkPage> {
		const sourceIds = [...(query.sourceIds ?? [])];
		if (sourceIds.length > MAX_SOURCE_FILTER_COUNT) {
			throw new Error('Retention pin query exceeds camera filter limit.');
		}
		if (
			(query.startMs !== undefined &&
				(!Number.isSafeInteger(query.startMs) || query.startMs < 0)) ||
			(query.endMs !== undefined && (!Number.isSafeInteger(query.endMs) || query.endMs < 0)) ||
			(query.startMs !== undefined && query.endMs !== undefined && query.startMs > query.endMs)
		) {
			throw new Error('Retention pin query range is invalid.');
		}
		const pageSize = query.pageSize ?? DEFAULT_PAGE_SIZE;
		if (!Number.isInteger(pageSize) || pageSize < 1 || pageSize > MAX_PAGE_SIZE) {
			throw new Error('Retention pin page size must be between 1 and 64.');
		}
		const pageToken = query.pageToken ?? '';
		if (pageToken.length > MAX_PAGE_TOKEN_BYTES) {
			throw new Error('Retention pin page token exceeds its limit.');
		}
		const result = await this.dispatch({
			case: 'list',
			value: create(ListRetentionBookmarksSchema, {
				sourceIds,
				startMs: query.startMs !== undefined ? BigInt(query.startMs) : undefined,
				endMs: query.endMs !== undefined ? BigInt(query.endMs) : undefined,
				pageSize,
				pageToken
			})
		});
		if (result.result.case !== 'list') {
			throw new Error('Server returned an unexpected retention pin list response.');
		}
		const page = result.result.value;
		if (page.bookmarks.length > MAX_PAGE_SIZE) {
			throw new Error('Server returned too many retention pins.');
		}
		return {
			bookmarks: page.bookmarks.map(fromProto),
			total: safeInteger(page.total),
			nextPageToken: page.nextPageToken,
			catalogProtectedFiles: safeInteger(page.catalogProtectedFiles)
		};
	}

	async delete(bookmarkId: string): Promise<DeleteRetentionBookmarkResult> {
		if (!bookmarkId || new TextEncoder().encode(bookmarkId).byteLength > MAX_ID_BYTES) {
			throw new Error('Retention pin ID is invalid.');
		}
		const result = await this.dispatch({
			case: 'delete',
			value: create(DeleteRetentionBookmarkSchema, { bookmarkId })
		});
		if (result.result.case !== 'deleteResult') {
			throw new Error('Server returned an unexpected retention pin delete response.');
		}
		return {
			bookmarkId: result.result.value.bookmarkId,
			deleted: result.result.value.deleted,
			catalogProtectedFiles: safeInteger(result.result.value.catalogProtectedFiles)
		};
	}

	private async dispatch(
		action: ReturnType<typeof create<typeof RetentionBookmarkCommandSchema>>['action']
	): Promise<RetentionBookmarkResult> {
		const command = create(RetentionBookmarkCommandSchema, { action });
		const response = await this.sendRequest({ case: 'retentionBookmarkCommand', value: command });
		if (response.case !== 'retentionBookmarkResult') {
			throw new Error('Server returned an unexpected retention pin response.');
		}
		return response.value;
	}
}

function fromProto(item: ProtoRetentionBookmark): RetentionBookmark {
	if (!item.id || !item.sourceId) {
		throw new Error('Server returned an incomplete retention pin.');
	}
	return {
		id: item.id,
		sourceId: item.sourceId,
		streamId: item.streamId ?? null,
		startMs: safeInteger(item.startMs),
		endMs: safeInteger(item.endMs),
		eventId: item.eventId ?? null,
		label: item.label,
		note: item.note,
		createdBy: item.createdBy,
		createdAtMs: safeInteger(item.createdAtMs),
		protectedFiles: safeInteger(item.protectedFiles)
	};
}

function safeInteger(value: bigint): number {
	const result = Number(value);
	if (!Number.isSafeInteger(result)) {
		throw new Error('Server returned an invalid retention pin integer.');
	}
	return result;
}
