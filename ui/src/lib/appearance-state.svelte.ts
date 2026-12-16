import {
	COLOR_SCHEME_STORAGE_KEY,
	DISPLAY_TIMEZONE_STORAGE_KEY,
	normalizeColorScheme,
	normalizeDisplayTimeZonePreference,
	normalizeThemePreference,
	resolveDisplayTimeZone,
	resolveEffectiveTheme,
	type ColorScheme,
	type DisplayTimeZonePreference,
	type EffectiveTheme,
	type ResolvedDisplayTimeZone,
	type ThemePreference
} from '$lib/appearance-system';
import { detectBrowserTimeZone } from '$lib/display-timezone';

function readInitialTimeZonePreference(): DisplayTimeZonePreference {
	if (typeof window === 'undefined') return 'utc';
	try {
		return normalizeDisplayTimeZonePreference(localStorage.getItem(DISPLAY_TIMEZONE_STORAGE_KEY));
	} catch {
		return normalizeDisplayTimeZonePreference(
			document.documentElement.dataset.displayTimeZonePreference ?? null
		);
	}
}

export class AppearanceState {
	preference = $state<ThemePreference>('dark');
	effectiveTheme = $state<EffectiveTheme>('dark');
	colorScheme = $state<ColorScheme>('paper');
	timeZonePreference = $state<DisplayTimeZonePreference>(readInitialTimeZonePreference());
	serverTimeZoneName = $state<string | null>(null);
	serverTimeZoneOffsetSeconds = $state<number | null>(null);
	browserTimeZone = $state<string | null>(detectBrowserTimeZone());
	activeTimeZone = $derived<ResolvedDisplayTimeZone>(
		resolveDisplayTimeZone(this.timeZonePreference, this.serverTimeZoneName, this.browserTimeZone)
	);
	displayTimeZone = $derived<string>(this.activeTimeZone.timeZone);
	#media: MediaQueryList | null = null;

	initialize(): () => void {
		this.#media = window.matchMedia('(prefers-color-scheme: dark)');
		this.browserTimeZone = detectBrowserTimeZone();
		let storedPreference: string | null = null;
		let storedScheme: string | null = null;
		let storedTimeZone: string | null = null;
		try {
			storedPreference = localStorage.getItem('keeppeek-theme');
			storedScheme = localStorage.getItem(COLOR_SCHEME_STORAGE_KEY);
			storedTimeZone = localStorage.getItem(DISPLAY_TIMEZONE_STORAGE_KEY);
		} catch {
			storedPreference = document.documentElement.dataset.themePreference ?? null;
			storedScheme = document.documentElement.dataset.colorScheme ?? null;
			storedTimeZone = document.documentElement.dataset.displayTimeZonePreference ?? null;
		}
		this.#apply(normalizeThemePreference(storedPreference), false);
		this.#applyColorScheme(normalizeColorScheme(storedScheme), false);
		this.#applyTimeZonePreference(normalizeDisplayTimeZonePreference(storedTimeZone), false);

		const followSystem = () => {
			if (this.preference === 'system') this.#apply('system', false);
		};
		this.#media.addEventListener('change', followSystem);
		return () => {
			this.#media?.removeEventListener('change', followSystem);
			this.#media = null;
		};
	}

	setPreference(preference: ThemePreference): void {
		this.#apply(preference, true);
	}

	setColorScheme(scheme: ColorScheme): void {
		this.#applyColorScheme(scheme, true);
	}

	setTimeZonePreference(preference: DisplayTimeZonePreference): void {
		this.#applyTimeZonePreference(preference, true);
	}

	syncServerTimeZone(
		name: string | null | undefined,
		offsetSeconds?: number | null | undefined
	): void {
		const nextName = name?.trim() || null;
		const nextOffset =
			typeof offsetSeconds === 'number' && Number.isFinite(offsetSeconds) ? offsetSeconds : null;
		if (this.serverTimeZoneName !== nextName) this.serverTimeZoneName = nextName;
		if (this.serverTimeZoneOffsetSeconds !== nextOffset) {
			this.serverTimeZoneOffsetSeconds = nextOffset;
		}
	}

	toggleEffectiveTheme(): void {
		this.setPreference(this.effectiveTheme === 'dark' ? 'light' : 'dark');
	}

	#apply(preference: ThemePreference, persist: boolean): void {
		const effectiveTheme = resolveEffectiveTheme(
			preference,
			this.#media?.matches ?? document.documentElement.classList.contains('dark')
		);
		this.preference = preference;
		this.effectiveTheme = effectiveTheme;
		document.documentElement.classList.toggle('dark', effectiveTheme === 'dark');
		document.documentElement.dataset.theme = effectiveTheme;
		document.documentElement.dataset.themePreference = preference;
		if (!persist) return;
		try {
			localStorage.setItem('keeppeek-theme', preference);
		} catch {
			// The active theme still applies when storage is unavailable.
		}
	}

	#applyColorScheme(scheme: ColorScheme, persist: boolean): void {
		this.colorScheme = scheme;
		document.documentElement.dataset.colorScheme = scheme;
		if (!persist) return;
		try {
			localStorage.setItem(COLOR_SCHEME_STORAGE_KEY, scheme);
		} catch {
			// The active color scheme still applies when storage is unavailable.
		}
	}

	#applyTimeZonePreference(preference: DisplayTimeZonePreference, persist: boolean): void {
		this.timeZonePreference = preference;
		document.documentElement.dataset.displayTimeZonePreference = preference;
		if (!persist) return;
		try {
			localStorage.setItem(DISPLAY_TIMEZONE_STORAGE_KEY, preference);
		} catch {
			// The active display time zone still applies when storage is unavailable.
		}
	}
}
