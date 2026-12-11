import { createContext, useCallback, useContext, useEffect, useMemo, useState, type ReactNode } from 'react';
import { translateBackendMessage } from './backendMessages';
import {
  getLocaleMeta,
  isSupportedLocale,
  loadInitialLocale,
  saveLocale,
  translate,
  type LocaleCode,
  type LocaleMeta,
  type LocaleStorage,
  type TextDirection,
  type TranslationKey,
  type TranslationParams,
} from './index';

export interface I18nContextValue {
  locale: LocaleCode;
  meta: LocaleMeta;
  dir: TextDirection;
  setLocale: (locale: LocaleCode) => void;
  t: (key: TranslationKey, params?: TranslationParams) => string;
  tBackend: (rawMessage: string) => string;
}

const DEFAULT_META = getLocaleMeta('en');

const DEFAULT_CONTEXT_VALUE: I18nContextValue = {
  locale: 'en',
  meta: DEFAULT_META,
  dir: DEFAULT_META.dir,
  setLocale: () => {},
  t: (key, params) => translate('en', key, params),
  tBackend: (rawMessage) => translateBackendMessage('en', rawMessage),
};

const I18nContext = createContext<I18nContextValue>(DEFAULT_CONTEXT_VALUE);

export interface I18nProviderProps {
  initialLocale?: LocaleCode;
  storage?: LocaleStorage | null;
  navigatorLanguages?: readonly string[];
  children?: ReactNode;
}

export function I18nProvider({ initialLocale, storage, navigatorLanguages, children }: I18nProviderProps) {
  const [locale, setLocaleState] = useState<LocaleCode>(() => {
    if (initialLocale && isSupportedLocale(initialLocale)) return initialLocale;
    return loadInitialLocale(storage, navigatorLanguages);
  });

  const meta = useMemo(() => getLocaleMeta(locale), [locale]);

  const setLocale = useCallback(
    (next: LocaleCode) => {
      if (!isSupportedLocale(next)) return;
      setLocaleState(next);
      saveLocale(next, storage);
    },
    [storage]
  );

  useEffect(() => {
    if (typeof document === 'undefined' || !document.documentElement) return;
    document.documentElement.lang = meta.code;
    document.documentElement.dir = meta.dir;
  }, [meta.code, meta.dir]);

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      meta,
      dir: meta.dir,
      setLocale,
      t: (key, params) => translate(locale, key, params),
      tBackend: (rawMessage) => translateBackendMessage(locale, rawMessage),
    }),
    [locale, meta, setLocale]
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  return useContext(I18nContext);
}
