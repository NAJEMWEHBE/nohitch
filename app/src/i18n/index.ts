import { ar } from './locales/ar';
import { de } from './locales/de';
import { en } from './locales/en';
import { es } from './locales/es';
import { fr } from './locales/fr';
import { ja } from './locales/ja';
import { ko } from './locales/ko';
import { ptBR } from './locales/pt-BR';
import { ru } from './locales/ru';
import { zhCN } from './locales/zh-CN';
import {
  SUPPORTED_LOCALES,
  type LocaleCode,
  type LocaleMeta,
  type TextDirection,
  type TranslationDictionary,
  type TranslationKey,
  type TranslationParams,
} from './types';

export { SUPPORTED_LOCALES };
export type {
  LocaleCode,
  LocaleMeta,
  TextDirection,
  TranslationDictionary,
  TranslationKey,
  TranslationParams,
};

export const LOCALE_STORAGE_KEY = 'nohitch.locale.v1';

/** Minimal storage contract (matches `window.localStorage` and in-memory test doubles). */
export interface LocaleStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

/** Dictionary registry for all 10 supported locales. */
export const LOCALE_DICTIONARIES: Record<LocaleCode, TranslationDictionary> = {
  en,
  ar,
  es,
  fr,
  de,
  'pt-BR': ptBR,
  ru,
  ja,
  ko,
  'zh-CN': zhCN,
};

const LOCALE_META_BY_CODE: Readonly<Record<LocaleCode, LocaleMeta>> = Object.fromEntries(
  SUPPORTED_LOCALES.map((meta) => [meta.code, meta])
) as Record<LocaleCode, LocaleMeta>;

const LOWER_TO_LOCALE: Readonly<Record<string, LocaleCode>> = Object.fromEntries(
  SUPPORTED_LOCALES.map((meta) => [meta.code.toLowerCase(), meta.code])
) as Record<string, LocaleCode>;

const PRIMARY_SUBTAG_TO_LOCALE: Readonly<Record<string, LocaleCode>> = {
  en: 'en',
  ar: 'ar',
  es: 'es',
  fr: 'fr',
  de: 'de',
  pt: 'pt-BR',
  ru: 'ru',
  ja: 'ja',
  ko: 'ko',
  zh: 'zh-CN',
};

export function isSupportedLocale(value: unknown): value is LocaleCode {
  return typeof value === 'string' && Object.hasOwn(LOCALE_META_BY_CODE, value);
}

function getDefaultStorage(): LocaleStorage | null {
  try {
    if (typeof window !== 'undefined' && window.localStorage) {
      return window.localStorage;
    }
  } catch {
    // Sandboxed or SSR environment without localStorage.
  }
  return null;
}

function getDefaultNavigatorLanguages(): readonly string[] {
  try {
    if (typeof navigator === 'undefined') return [];
    if (Array.isArray(navigator.languages) && navigator.languages.length > 0) {
      return navigator.languages;
    }
    if (typeof navigator.language === 'string' && navigator.language.trim().length > 0) {
      return [navigator.language];
    }
  } catch {
    // Non-browser environment.
  }
  return [];
}

/**
 * Maps a BCP-47 language preference list (such as `navigator.languages`) to the
 * closest supported locale, defaulting to `'en'`.
 */
export function resolveBrowserLocale(languages?: readonly string[]): LocaleCode {
  const candidates = languages ?? getDefaultNavigatorLanguages();
  for (const raw of candidates) {
    if (typeof raw !== 'string') continue;
    const normalized = raw.trim().replace(/_/g, '-').toLowerCase();
    if (!normalized) continue;

    if (Object.hasOwn(LOWER_TO_LOCALE, normalized)) {
      return LOWER_TO_LOCALE[normalized];
    }

    const primary = normalized.split('-')[0];
    if (primary && Object.hasOwn(PRIMARY_SUBTAG_TO_LOCALE, primary)) {
      return PRIMARY_SUBTAG_TO_LOCALE[primary];
    }
  }
  return 'en';
}

/**
 * Resolves the initial locale with precedence:
 * saved valid locale > browser locale > `'en'`.
 */
export function loadInitialLocale(
  storage?: LocaleStorage | null,
  navigatorLanguages?: readonly string[]
): LocaleCode {
  const store = storage === undefined ? getDefaultStorage() : storage;
  if (store) {
    try {
      const saved = store.getItem(LOCALE_STORAGE_KEY);
      if (isSupportedLocale(saved)) {
        return saved;
      }
    } catch {
      // Storage blocked or unavailable: fall through to browser locale.
    }
  }
  return resolveBrowserLocale(navigatorLanguages);
}

/** Persists the chosen locale safely; never throws when storage is unavailable or full. */
export function saveLocale(locale: LocaleCode, storage?: LocaleStorage | null): void {
  const store = storage === undefined ? getDefaultStorage() : storage;
  if (!store) return;
  try {
    store.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // Storage unavailable or quota exceeded: locale still applies to the active session.
  }
}

export function getLocaleMeta(locale: LocaleCode): LocaleMeta {
  return Object.hasOwn(LOCALE_META_BY_CODE, locale) ? LOCALE_META_BY_CODE[locale] : SUPPORTED_LOCALES[0];
}

/**
 * Interpolates `{param}` tokens in a single pass so replacement values containing
 * braces are never re-expanded. Unknown tokens stay intact.
 */
export function formatMessage(template: string, params?: TranslationParams): string {
  if (!params) return template;
  return template.replace(/\{([a-zA-Z0-9_.-]+)\}/g, (match, name: string) => {
    if (!Object.hasOwn(params, name)) return match;
    const value = params[name];
    return value === undefined ? match : String(value);
  });
}

/**
 * Translates a key for `locale`, automatically falling back to `en[key]` whenever
 * the locale entry is missing or blank.
 */
export function translate(locale: LocaleCode, key: TranslationKey, params?: TranslationParams): string {
  const dict = Object.hasOwn(LOCALE_DICTIONARIES, locale) ? LOCALE_DICTIONARIES[locale] : en;
  const candidate = Object.hasOwn(dict, key) ? dict[key] : undefined;
  const template = typeof candidate === 'string' && candidate.trim().length > 0 ? candidate : en[key];
  return formatMessage(template, params);
}
