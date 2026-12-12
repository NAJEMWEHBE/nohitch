/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { translateBackendMessage } from '../src/i18n/backendMessages';
import { I18nProvider, useI18n } from '../src/i18n/context';
import i18nContextSource from '../src/i18n/context.tsx?raw';
import {
  LOCALE_DICTIONARIES,
  LOCALE_STORAGE_KEY,
  SUPPORTED_LOCALES,
  formatMessage,
  getLocaleMeta,
  isSupportedLocale,
  loadInitialLocale,
  resolveBrowserLocale,
  saveLocale,
  translate,
  type LocaleStorage,
} from '../src/i18n/index';
import { en } from '../src/i18n/locales/en';
import type { LocaleCode, TranslationKey } from '../src/i18n/types';

function memoryStorage(seed: Record<string, string> = {}): LocaleStorage & { data: Map<string, string> } {
  const data = new Map(Object.entries(seed));
  return {
    getItem: (k: string) => data.get(k) ?? null,
    setItem: (k: string, v: string) => {
      data.set(k, v);
    },
    data,
  };
}

describe('i18n metadata & dictionary', () => {
  it('lists all 10 supported locales in the exact required order', () => {
    expect(SUPPORTED_LOCALES.map((l) => l.code)).toEqual([
      'en',
      'ar',
      'es',
      'fr',
      'de',
      'pt-BR',
      'ru',
      'ja',
      'ko',
      'zh-CN',
    ]);
    expect(SUPPORTED_LOCALES.map((l) => l.shortCode)).toEqual([
      'EN',
      'AR',
      'ES',
      'FR',
      'DE',
      'PT',
      'RU',
      'JA',
      'KO',
      'ZH',
    ]);
    expect(getLocaleMeta('ar')).toEqual({
      code: 'ar',
      nativeName: 'العربية',
      shortCode: 'AR',
      dir: 'rtl',
      englishName: 'Arabic',
    });
    for (const meta of SUPPORTED_LOCALES) {
      expect(meta.dir).toBe(meta.code === 'ar' ? 'rtl' : 'ltr');
      expect(isSupportedLocale(meta.code)).toBe(true);
    }
    expect(isSupportedLocale('xx')).toBe(false);
    expect(isSupportedLocale(null)).toBe(false);
  });

  it('has non-empty values for every English key and covers all namespaces', () => {
    const keys = Object.keys(en) as TranslationKey[];
    expect(keys.length).toBeGreaterThan(200);
    const namespaces = new Set(keys.map((k) => k.split('.')[0]));
    for (const ns of [
      'topbar',
      'nav',
      'deck',
      'launch',
      'preflight',
      'profiles',
      'autoDetect',
      'setup',
      'shaders',
      'stalls',
      'oscilloscope',
      'settings',
      'controls',
      'overlay',
      'prewarm',
      'quickGuide',
      'nvidiaFiles',
      'backend',
      'language',
    ]) {
      expect(namespaces.has(ns), `missing namespace ${ns}`).toBe(true);
    }
    for (const key of keys) {
      expect(en[key].trim().length, `empty value for ${key}`).toBeGreaterThan(0);
    }
  });
});

describe('locale resolution & storage', () => {
  it('resolves browser locales with exact, region, script, and fallback matching', () => {
    expect(resolveBrowserLocale(['ar-KW', 'en-US'])).toBe('ar');
    expect(resolveBrowserLocale(['pt_BR'])).toBe('pt-BR');
    expect(resolveBrowserLocale(['pt-PT'])).toBe('pt-BR');
    expect(resolveBrowserLocale(['zh-Hans-CN'])).toBe('zh-CN');
    expect(resolveBrowserLocale(['zh-SG'])).toBe('zh-CN');
    expect(resolveBrowserLocale(['es-419'])).toBe('es');
    expect(resolveBrowserLocale(['fr-CA'])).toBe('fr');
    expect(resolveBrowserLocale(['de-AT'])).toBe('de');
    expect(resolveBrowserLocale(['ru-RU'])).toBe('ru');
    expect(resolveBrowserLocale(['ja-JP'])).toBe('ja');
    expect(resolveBrowserLocale(['ko-KR'])).toBe('ko');
    expect(resolveBrowserLocale(['sv-SE', 'nl-NL'])).toBe('en');
    expect(resolveBrowserLocale([])).toBe('en');
  });

  it('prefers saved valid locale over browser locale, and falls back safely', () => {
    const store = memoryStorage({ [LOCALE_STORAGE_KEY]: 'ja' });
    expect(loadInitialLocale(store, ['ar-KW'])).toBe('ja');

    const badStore = memoryStorage({ [LOCALE_STORAGE_KEY]: 'invalid-locale' });
    expect(loadInitialLocale(badStore, ['de-DE'])).toBe('de');
    expect(loadInitialLocale(memoryStorage(), ['fr-FR'])).toBe('fr');
    expect(loadInitialLocale(null, ['xx-XX'])).toBe('en');

    const throwingStore: LocaleStorage = {
      getItem: () => {
        throw new Error('blocked');
      },
      setItem: () => {
        throw new Error('full');
      },
    };
    expect(loadInitialLocale(throwingStore, ['ko-KR'])).toBe('ko');
    expect(() => saveLocale('ar', throwingStore)).not.toThrow();

    const writable = memoryStorage();
    saveLocale('ar', writable);
    expect(writable.data.get(LOCALE_STORAGE_KEY)).toBe('ar');
  });
});

describe('formatting & fallback translation', () => {
  it('interpolates {param} placeholders in a single pass and keeps unknown tokens', () => {
    expect(formatMessage('Applied {applied} of {total}.', { applied: 2, total: 7 })).toBe('Applied 2 of 7.');
    expect(formatMessage('Hello {a} and {b}', { a: '{b}', b: 'world' })).toBe('Hello {b} and world');
    expect(formatMessage('Keep {missing} intact', {})).toBe('Keep {missing} intact');
  });

  it('falls back to English when a locale entry is blank', () => {
    const original = LOCALE_DICTIONARIES.es;
    try {
      LOCALE_DICTIONARIES.es = { ...en, 'topbar.modeCompact': '   ' };
      expect(translate('es', 'topbar.modeCompact')).toBe(en['topbar.modeCompact']);
    } finally {
      LOCALE_DICTIONARIES.es = original;
    }
  });
});

describe('backend message translation', () => {
  it('recognizes known Rust/Tauri alerts, warnings, and cache summaries and preserves unknown errors', () => {
    const knownSamples = [
      'Use the full path to the title .exe.',
      'The title must be a .exe file.',
      'Title not found: D:\\Games\\missing.exe',
      'nohitch-runtime.exe not found next to the Control Deck (C:\\Deck\\nohitch-runtime.exe).',
      'The Runtime is already running (process 4242).',
      'Present mode turbo_sync is not one the Deck knows; nothing sent for it.',
      'Compile workers 99: the Runtime takes 1 to 24, held to 24.',
      'Compile workers 2.5 is not a whole number; LARP_PIPELINE_WORKERS not sent.',
      'Target FPS 5000 is not a whole number from 1 to 1000; LARP_FRAME_RATE not sent.',
      'Upscaler mode magic is not one the Runtime takes (native, DLSS or FSR); LARP_UPSCALER not sent.',
      'Upscaler quality ultra is not valid', // unknown -> verbatim
      'Upscaler quality ultra has no Runtime scale; LARP_UPSCALER_SCALE not sent.',
      'DLSS Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.',
      'FSR Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.',
      'Pre-warm mode turbo is not one the Runtime takes (smart, full or on_demand); LARP_PREWARM_MODE not sent.',
      'Commit reserve 99 GiB: the Runtime takes 1 to 16 GiB, held to 16.',
      'Commit reserve 2.5 is not a whole number; LARP_COMMIT_RESERVE_GB not sent.',
      "Sub-render workers 2: the Runtime takes 5 (the title's own, async compute on) or 6 to 8 (async compute off); LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off (set LARP_ASYNC_COMPUTE=1 to opt into async compute).",
      'Launching works only in the NoHitch Control Deck desktop app.',
      'Launching works only in the NoHitch Control Deck desktop app (this is the web preview).',
      'The shader cache had nothing to clear (X:\\cache\\shaders). Save data was not touched.',
      'The shader cache had nothing to clear (X:\\cache\\shaders). 1 other file left alone. Save data was not touched.',
      'Removed 3 shader cache files (5.0 MB) from X:\\cache\\shaders. 1 other file left alone. Save data was not touched; the Runtime rebuilds shaders on the next launch.',
      'Cache clear refused: refusing operation: save_dir is nested inside cache_dir',
      "Cache clear refused: refusing operation: cache_dir and save_dir point to the same directory (the Runtime's data folder, LARP_DATA_DIR)",
    ];

    for (const sample of knownSamples) {
      expect(translateBackendMessage('en', sample)).toBe(sample);
    }

    const unknownOsError = 'OS error 0x00000005: Access is denied while opening custom handle';
    expect(translateBackendMessage('ar', unknownOsError)).toBe(unknownOsError);

    for (const newWarning of [
      'FSR Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.',
      'Pre-warm mode turbo is not one the Runtime takes (smart, full or on_demand); LARP_PREWARM_MODE not sent.',
      'Commit reserve 99 GiB: the Runtime takes 1 to 16 GiB, held to 16.',
      'Commit reserve 2.5 is not a whole number; LARP_COMMIT_RESERVE_GB not sent.',
      'NoHitch is running inside a OneDrive folder. Cloud sync can lock shader cache files and interrupt writes — move the folder to a plain local path like C:\\Games\\NoHitch.',
      'NoHitch is inside Program Files, where Windows restricts write access. Move the folder to a plain local path like C:\\Games\\NoHitch.',
      'NoHitch is inside a protected Windows system folder. Move the folder to a plain local path like C:\\Games\\NoHitch.',
    ]) {
      expect(translateBackendMessage('en', newWarning)).toBe(newWarning);
      for (const meta of SUPPORTED_LOCALES) {
        if (meta.code === 'en') continue;
        const localized = translateBackendMessage(meta.code, newWarning);
        expect(localized, `${meta.code} backend translation missing for ${newWarning}`).not.toBe(newWarning);
      }
      const ar = translateBackendMessage('ar', newWarning);
      expect(ar).toMatch(/[\u0600-\u06FF]/);
    }

    const subrenderWarning =
      "Sub-render workers 2: the Runtime takes 5 (the title's own, async compute on) or 6 to 8 (async compute off); LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off (set LARP_ASYNC_COMPUTE=1 to opt into async compute).";
    for (const meta of SUPPORTED_LOCALES) {
      const localized = translateBackendMessage(meta.code, subrenderWarning);
      expect(localized, `${meta.code} must mention LARP_ASYNC_COMPUTE=1`).toContain('LARP_ASYNC_COMPUTE=1');
      expect(localized, `${meta.code} must mention LARP_SUBRENDER_WORKERS`).toContain('LARP_SUBRENDER_WORKERS');
      if (meta.code !== 'en') {
        expect(localized, `${meta.code} must be translated`).not.toBe(subrenderWarning);
      }
    }

    const phase1WarningsAndErrors = [
      'FSR Frame Generation supports 2x only (3x needs DLSS); LARP_FRAME_GENERATION held to 2x.',
      'Frame generation multiplier 8x is not one the Runtime takes (2x, 3x or 4x); LARP_FRAME_GENERATION held to 2x.',
      'Window mode fullscreen is not one the Runtime takes (borderless or windowed); LARP_BORDERLESS not sent.',
      'Output resolution 800x600 is not one the Runtime takes (auto, 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160); LARP_RESOLUTION not sent.',
      'DPI awareness maybe is not one the Runtime takes (off or on); LARP_EDGE_DPI_AWARE not sent.',
      'Edge scaling fit is not one the Runtime takes (stretch or none); LARP_EDGE_SCALING not sent.',
      'NVIDIA Reflex ultra is not one the Runtime takes (off, on or boost); LARP_REFLEX not sent.',
      'Upscaler sharpening 2.0 is not one the Runtime takes (off or 0.1 to 1.0); LARP_SHARPENING not sent.',
      'Anisotropic filtering 32 is not one the Runtime takes (auto, 4, 8 or 16); LARP_ANISOTROPY not sent.',
      'Sampler mip bias -5.0 is not one the Runtime takes (auto, off, -0.5, -1.0 or -1.5); LARP_SAMPLER_MIP_BIAS not sent.',
      'Texture detail 3 is not one the Runtime takes (full, 0, 1 or 2); LARP_TEXTURE_DETAIL not sent.',
      'DLSS preset Z is not one the Runtime takes (auto, E, F, J, K, L or M); LARP_DLSS_PRESET not sent.',
      'VRAM alias sharing 2 is not one the Runtime takes (auto, 1 or 0); LARP_ALIAS_SHARE not sent.',
      'Pipeline cache cap 128 GiB: the Runtime takes 1 to 64 GiB, held to 64.',
      'Pipeline cache cap 1.5 is not a whole number; LARP_PIPELINE_CACHE_CAP_GB not sent.',
      'DirectStorage cache 64 is not one the Runtime takes (auto, 2, 4, 8 or 16); LARP_DSTORAGE_CACHE_GB not sent.',
      'CPU core placement turbo is not one the Runtime takes (fast, fast-shared, title or free); LARP_CORES not sent.',
      'Stall timeout -5 is not a whole number from 0 to 300; LARP_STALL_S not sent.',
      "LARP_OVERLAY_KEYS is already set on this PC, so the Runtime uses that value; the Deck's choice (rctrl+f,rctrl+g) is not sent.",
      'Overlay hotkeys "shift+f12,rshift+f11" refused (Name the side of the modifier (rshift, lshift, rctrl, lctrl, ralt, lalt).); LARP_OVERLAY_KEYS not sent.',
      'Overlay hotkeys "rctrl+\tf,rctrl+g" refused (Overlay hotkeys cannot contain tabs or control characters.); LARP_OVERLAY_KEYS not sent.',
      'Overlay hotkeys cannot contain tabs or control characters.',
      'Enter two keys split by a comma (toggle,cycle), for example rshift+f12,rshift+f11.',
      'Enter two keys split by a comma (for example rshift+f12,rshift+f11).',
      'Name the side of the modifier (rshift, lshift, rctrl, lctrl, ralt, lalt).',
      'The toggle key and cycle key cannot be the same.',
      '"super" is not a valid modifier.',
      '"f25" is not a recognised key.',
      'F10 is reserved for NoHitch (F1, F9, F10).',
    ];
    for (const msg of phase1WarningsAndErrors) {
      expect(translateBackendMessage('en', msg)).toBe(msg);
      for (const meta of SUPPORTED_LOCALES) {
        if (meta.code === 'en') continue;
        const localized = translateBackendMessage(meta.code, msg);
        expect(localized, `${meta.code} backend translation missing for: ${msg}`).not.toBe(msg);
      }
      const ar = translateBackendMessage('ar', msg);
      expect(ar, `ar translation missing Arabic text for: ${msg}`).toMatch(/[\u0600-\u06FF]/);
    }
  });

  it('actually translates matched backend templates when a non-English dictionary provides them', () => {
    const original = LOCALE_DICTIONARIES.fr;
    try {
      LOCALE_DICTIONARIES.fr = {
        ...en,
        'backend.titleNotFound': 'Titre introuvable : {path}',
        'backend.runtimeAlreadyRunning': 'Le Runtime tourne déjà (processus {pid}).',
        'backend.warnUnknownPresentMode': 'Mode de présentation {mode} inconnu ; rien envoyé.',
        'backend.launchWebPreviewDetail': 'Lancement uniquement dans NoHitch desktop (aperçu web).',
        'backend.cacheClearFilePlural': '{count} fichiers de cache',
        'backend.cacheClearSkippedSingular': '{count} autre fichier ignoré.',
        'backend.cacheClearRemovedWithSkipped':
          'Supprimé {removedText} ({size}) de {cacheDir}. {skippedText}',
      };
      expect(translateBackendMessage('fr', 'Title not found: D:\\Game\\game.exe')).toBe(
        'Titre introuvable : D:\\Game\\game.exe'
      );
      expect(translateBackendMessage('fr', 'The Runtime is already running (process 9911).')).toBe(
        'Le Runtime tourne déjà (processus 9911).'
      );
      expect(
        translateBackendMessage('fr', 'Present mode weird_mode is not one the Deck knows; nothing sent for it.')
      ).toBe('Mode de présentation weird_mode inconnu ; rien envoyé.');
      expect(
        translateBackendMessage(
          'fr',
          'Launching works only in the NoHitch Control Deck desktop app (this is the web preview).'
        )
      ).toBe('Lancement uniquement dans NoHitch desktop (aperçu web).');
      expect(
        translateBackendMessage(
          'fr',
          'Removed 4 shader cache files (2.5 MB) from X:\\c. 1 other file left alone. Save data was not touched; the Runtime rebuilds shaders on the next launch.'
        )
      ).toBe('Supprimé 4 fichiers de cache (2.5 MB) de X:\\c. 1 autre fichier ignoré.');
    } finally {
      LOCALE_DICTIONARIES.fr = original;
    }
  });
});

describe('I18nProvider & useI18n SSR safety', () => {
  function Probe() {
    const { locale, dir, meta, t, tBackend } = useI18n();
    return createElement(
      'div',
      { 'data-locale': locale, 'data-dir': dir, 'data-native': meta.nativeName },
      `${t('topbar.appTitle')}|${tBackend('Title not found: C:\\game.exe')}`
    );
  }

  it('renders cleanly via renderToStaticMarkup with or without I18nProvider', () => {
    const standalone = renderToStaticMarkup(createElement(Probe));
    expect(standalone).toContain('data-locale="en"');
    expect(standalone).toContain('data-dir="ltr"');
    expect(standalone).toContain('NoHitch Control Deck');

    const arabic = renderToStaticMarkup(
      createElement(I18nProvider, { initialLocale: 'ar' as LocaleCode, storage: null }, createElement(Probe))
    );
    expect(arabic).toContain('data-locale="ar"');
    expect(arabic).toContain('data-dir="rtl"');
    expect(arabic).toContain('data-native="العربية"');
  });

  it('throws when useI18n is called outside a React component render and avoids React private internals', () => {
    expect(() => useI18n()).toThrow();
    expect(i18nContextSource).not.toContain('__CLIENT_INTERNALS');
    expect(i18nContextSource).not.toContain('__SERVER_INTERNALS');
  });
});
