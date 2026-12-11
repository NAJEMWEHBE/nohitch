import type { en } from './locales/en';

export type LocaleCode =
  | 'en'
  | 'ar'
  | 'es'
  | 'fr'
  | 'de'
  | 'pt-BR'
  | 'ru'
  | 'ja'
  | 'ko'
  | 'zh-CN';

export type TextDirection = 'ltr' | 'rtl';

export interface LocaleMeta {
  readonly code: LocaleCode;
  readonly nativeName: string;
  readonly shortCode: string;
  readonly dir: TextDirection;
  readonly englishName: string;
}

export const SUPPORTED_LOCALES: readonly LocaleMeta[] = [
  { code: 'en', nativeName: 'English', shortCode: 'EN', dir: 'ltr', englishName: 'English' },
  { code: 'ar', nativeName: 'العربية', shortCode: 'AR', dir: 'rtl', englishName: 'Arabic' },
  { code: 'es', nativeName: 'Español', shortCode: 'ES', dir: 'ltr', englishName: 'Spanish' },
  { code: 'fr', nativeName: 'Français', shortCode: 'FR', dir: 'ltr', englishName: 'French' },
  { code: 'de', nativeName: 'Deutsch', shortCode: 'DE', dir: 'ltr', englishName: 'German' },
  { code: 'pt-BR', nativeName: 'Português (Brasil)', shortCode: 'PT', dir: 'ltr', englishName: 'Portuguese (Brazil)' },
  { code: 'ru', nativeName: 'Русский', shortCode: 'RU', dir: 'ltr', englishName: 'Russian' },
  { code: 'ja', nativeName: '日本語', shortCode: 'JA', dir: 'ltr', englishName: 'Japanese' },
  { code: 'ko', nativeName: '한국어', shortCode: 'KO', dir: 'ltr', englishName: 'Korean' },
  { code: 'zh-CN', nativeName: '简体中文', shortCode: 'ZH', dir: 'ltr', englishName: 'Chinese (Simplified)' },
] as const;

export type TranslationKey = keyof typeof en;
export type TranslationDictionary = Record<TranslationKey, string>;
export type TranslationParams = Record<string, string | number>;
