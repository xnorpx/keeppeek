const REDACTED = '[REDACTED]';
const sensitiveKey =
	/password|passwd|secret|token|grant|authorization|credential|api[_-]?key|cookie|access[_-]?key|private[_-]?key|session[_-]?id/i;
const privateKey =
	/(^|_)(ip|host|hostname|host_name|serial_number|hardware_id|mac_address|mount_point|working_directory|executable|path|file|directory|url|uri|origin|uid)($|_)/i;
const urlPattern = /\b([a-z][a-z0-9+.-]*:\/\/)(?:[^@\s/]+@)?[^/\s?#]+/gi;
const secretAssignmentPattern =
	/\b(password|passwd|secret|token|grant|authorization|credential|api[_-]?key|cookie|access[_-]?key|private[_-]?key|session[_-]?id)\s*[:=]\s*(?:"[^"]*"|'[^']*'|[^\s,;&]+)/gi;
const authHeaderPattern = /\b(Bearer|Basic)\s+[A-Za-z0-9._~+/-]+=*/gi;
const jwtPattern = /\beyJ[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\b/g;
const uuidPattern = /\b[0-9a-f]{8}-[0-9a-f]{4}-[1-5][0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}\b/gi;
const emailPattern = /\b[A-Z0-9._%+-]+@[A-Z0-9.-]+\.[A-Z]{2,}\b/gi;
const macPattern = /\b(?:[0-9a-f]{2}[:-]){5}[0-9a-f]{2}\b/gi;
const ipv4Pattern = /\b(?:\d{1,3}\.){3}\d{1,3}\b/g;
const ipv6Pattern = /\b(?:[0-9a-f]{1,4}:){2,7}[0-9a-f]{0,4}\b/gi;
const localHostPattern = /\b[a-z0-9][a-z0-9.-]*\.local\b/gi;
const unixHomePattern = /\/(?:Users|home)\/[^/\s"'\\]+/g;
const windowsHomePattern = /[A-Za-z]:\\Users\\[^\\\s"'/]+/g;

export interface DiagnosticPrivateValue {
	value: string | null | undefined;
	replacement: string;
}

export interface DiagnosticRedactor {
	text: (value: string) => string;
	value: (value: unknown) => unknown;
}

type ReplacementEntry = { value: string; replacement: string };

export function createDiagnosticRedactor(
	privateValues: readonly DiagnosticPrivateValue[] = []
): DiagnosticRedactor {
	const replacements = normalizedReplacements(privateValues);
	const exactReplacements = new Map(replacements.map((entry) => [entry.value, entry.replacement]));
	const shortExactReplacements = new Map(
		replacements
			.filter((entry) => entry.value.length < 3)
			.map((entry) => [entry.value, entry.replacement])
	);
	const substringEntries = replacements.filter((entry) => entry.value.length >= 3);
	const substringReplacer = compileSubstringReplacer(substringEntries);

	function redactText(value: string): string {
		const shortExact = shortExactReplacements.get(value);
		if (shortExact !== undefined) return scrubBuiltInPatterns(shortExact);
		const redacted = substringReplacer ? substringReplacer(value) : value;
		return scrubBuiltInPatterns(redacted);
	}

	function redactValue(value: unknown, key = '', seen?: WeakSet<object>): unknown {
		if (key !== '' && sensitiveKey.test(key)) return REDACTED;
		if (typeof value === 'string') {
			const exact = exactReplacements.get(value);
			if (exact !== undefined) return exact;
			if (key !== '' && privateKey.test(key)) return privateReplacement(key);
			return redactText(value);
		}
		if (!value || typeof value !== 'object') return value;
		const visited = seen ?? new WeakSet<object>();
		if (visited.has(value)) return '[Circular]';
		visited.add(value);
		if (Array.isArray(value)) return value.map((item) => redactValue(item, '', visited));
		const source = value as Record<string, unknown>;
		const redacted: Record<string, unknown> = {};
		for (const name of Object.keys(source)) {
			redacted[name] = redactValue(source[name], name, visited);
		}
		return redacted;
	}

	return {
		text: redactText,
		value: (value) => redactValue(value)
	};
}

function scrubBuiltInPatterns(value: string): string {
	let redacted = value;
	// ponytail: skip regex engines unless their mandatory delimiter/prefix appears in the text.
	if (redacted.includes('://')) {
		redacted = redacted.replace(urlPattern, '$1[REDACTED_HOST]');
	}
	if (redacted.includes('=') || redacted.includes(':')) {
		redacted = redacted.replace(secretAssignmentPattern, '$1=[REDACTED]');
	}
	if (redacted.includes('b') || redacted.includes('B')) {
		redacted = redacted.replace(authHeaderPattern, '$1 [REDACTED]');
	}
	if (redacted.includes('eyJ')) {
		redacted = redacted.replace(jwtPattern, REDACTED);
	}
	if (redacted.includes('-')) {
		redacted = redacted.replace(uuidPattern, '[REDACTED_UUID]');
	}
	if (redacted.includes('@')) {
		redacted = redacted.replace(emailPattern, '[REDACTED_EMAIL]');
	}
	if (redacted.includes(':') || redacted.includes('-')) {
		redacted = redacted.replace(macPattern, '[REDACTED_MAC]');
	}
	if (redacted.includes('.')) {
		redacted = redacted.replace(ipv4Pattern, '[REDACTED_IP]');
	}
	if (redacted.includes(':')) {
		redacted = redacted.replace(ipv6Pattern, '[REDACTED_IP]');
	}
	if (redacted.includes('.')) {
		redacted = redacted.replace(localHostPattern, '[REDACTED_HOST]');
	}
	if (redacted.includes('/Users/') || redacted.includes('/home/')) {
		redacted = redacted.replace(unixHomePattern, '/[REDACTED_HOME]');
	}
	if (redacted.includes('\\Users\\')) {
		redacted = redacted.replace(windowsHomePattern, '[REDACTED_HOME]');
	}
	return redacted;
}

function compileSubstringReplacer(
	entries: readonly ReplacementEntry[]
): ((value: string) => string) | null {
	if (entries.length === 0) return null;
	// Fall back to sequential split/join only if a replacement could re-trigger a later entry.
	const hasNestedReplacement = entries.some((entry) =>
		entries.some((other) => other.value !== entry.value && entry.replacement.includes(other.value))
	);
	if (hasNestedReplacement) {
		return (value: string) => {
			let redacted = value;
			for (const entry of entries) {
				if (redacted.includes(entry.value)) {
					redacted = redacted.split(entry.value).join(entry.replacement);
				}
			}
			return redacted;
		};
	}
	const map = new Map(entries.map((entry) => [entry.value, entry.replacement]));
	const pattern = new RegExp(
		entries.map((entry) => entry.value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|'),
		'g'
	);
	return (value: string) => value.replace(pattern, (match) => map.get(match) ?? match);
}

function normalizedReplacements(values: readonly DiagnosticPrivateValue[]): ReplacementEntry[] {
	const replacements = new Map<string, string>();
	for (const candidate of values) {
		if (!candidate.value) continue;
		const value = candidate.value.trim();
		if (!value || value === candidate.replacement) continue;
		replacements.set(value, candidate.replacement);
	}
	return [...replacements.entries()]
		.map(([value, replacement]) => ({ value, replacement }))
		.sort((left, right) => right.value.length - left.value.length);
}

function privateReplacement(key: string): string {
	if (/path|mount_point|working_directory|executable|file|directory/i.test(key)) {
		return '[REDACTED_PATH]';
	}
	if (/serial|hardware|mac|uid/i.test(key)) return '[REDACTED_IDENTIFIER]';
	return '[REDACTED_ADDRESS]';
}
