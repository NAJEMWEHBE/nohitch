/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { recommendForHost, type AutoDetectProbe } from '../src/contracts/autoDetect';
import { buildSetupSheet } from '../src/contracts/setupSheet';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { I18nProvider } from '../src/i18n/context';
import { LOCALE_DICTIONARIES, SUPPORTED_LOCALES, translate } from '../src/i18n/index';
import { en } from '../src/i18n/locales/en';
import { OVERLAY_STRINGS } from '../src/strings/overlay';
import type { LocaleCode, TranslationKey } from '../src/i18n/types';
import deckCss from '../src/styles/deck.css?raw';

vi.stubGlobal('window', {
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  localStorage: { getItem: () => null, setItem() {} },
});

afterAll(() => {
  vi.unstubAllGlobals();
});

const EN_KEYS = Object.keys(en) as TranslationKey[];

function extractPlaceholders(template: string): string[] {
  const tokens: string[] = [];
  const regex = /\{([a-zA-Z0-9_.-]+)\}/g;
  let match: RegExpExecArray | null;
  while ((match = regex.exec(template)) !== null) {
    tokens.push(match[1]);
  }
  return tokens.sort();
}

const CORE_TRANSLATED_KEYS: readonly TranslationKey[] = [
  'language.label',
  'language.ariaLabel',
  'language.switcherHint',
  'topbar.modeCompact',
  'topbar.modePitwall',
  'nav.setup',
  'nav.preflight',
  'nav.profiles',
  'nav.stalls',
  'deck.launchRuntimeCleanly',
  'deck.compactTitle',
  'profiles.pageTitle',
  'preflight.pageTitle',
  'stalls.pageTitle',
  'controls.label',
  'controls.showAllKeys',
  'overlay.title',
  'prewarm.startButton',
  'quickGuide.pageTitle',
  'nvidiaFiles.buttonFg',
];

const SAMPLE_AMD_PROBE: AutoDetectProbe = {
  adapter_name: 'Example Radeon RX 7800 XT',
  vendor_id: 0x1002,
  vendor_profile: 'amd-rdna',
  dedicated_vram_mb: 16 * 1024,
  dxr_tier: '1.1',
  cpu_logical_cores: 16,
  display_refresh_hz: 144,
  total_ram_mb: 32 * 1024,
};

describe('i18n all 10 locales completeness, placeholders, RTL & render smoke', () => {
  it('registers 10 distinct locale dictionaries matching SUPPORTED_LOCALES', () => {
    expect(SUPPORTED_LOCALES).toHaveLength(10);
    expect(EN_KEYS.length).toBeGreaterThanOrEqual(900);
    for (const meta of SUPPORTED_LOCALES) {
      const dict = LOCALE_DICTIONARIES[meta.code];
      expect(dict, `missing dictionary for ${meta.code}`).toBeDefined();
      if (meta.code !== 'en') {
        expect(dict, `${meta.code} must not alias en`).not.toBe(en);
      }
    }
  });

  it('keeps English overlay.* keys in sync with strings/overlay.ts', () => {
    for (const [key, value] of Object.entries(OVERLAY_STRINGS)) {
      expect(en[key as TranslationKey], `mismatch on ${key}`).toBe(value);
    }
  });

  it('every locale has exact key parity matching en with 0 missing, 0 extra, and 0 empty', () => {
    const enKeySet = new Set<string>(EN_KEYS);
    for (const meta of SUPPORTED_LOCALES) {
      const dict = LOCALE_DICTIONARIES[meta.code];
      const keys = Object.keys(dict);
      const missing = EN_KEYS.filter((k) => !Object.hasOwn(dict, k));
      const extra = keys.filter((k) => !enKeySet.has(k));
      const empty = EN_KEYS.filter((k) => {
        const val = dict[k];
        return typeof val !== 'string' || val.trim().length === 0;
      });

      expect(missing, `${meta.code} missing keys`).toEqual([]);
      expect(extra, `${meta.code} extra keys`).toEqual([]);
      expect(empty, `${meta.code} empty keys`).toEqual([]);
      expect(keys.length, `${meta.code} key count`).toBe(EN_KEYS.length);
    }
  });

  it('every key in every locale preserves exact {placeholder} tokens from en', () => {
    for (const meta of SUPPORTED_LOCALES) {
      if (meta.code === 'en') continue;
      const dict = LOCALE_DICTIONARIES[meta.code];
      const mismatches: string[] = [];
      for (const key of EN_KEYS) {
        const expected = extractPlaceholders(en[key]);
        const actual = extractPlaceholders(dict[key]);
        if (expected.join(',') !== actual.join(',')) {
          mismatches.push(`${key}: expected [${expected.join(', ')}], got [${actual.join(', ')}]`);
        }
      }
      expect(mismatches, `${meta.code} placeholder mismatches`).toEqual([]);
    }
  });

  it('Arabic dictionary uses Western digits only (zero Arabic-Indic digits)', () => {
    const arDict = LOCALE_DICTIONARIES.ar;
    const offenders: string[] = [];
    for (const key of EN_KEYS) {
      if (/[\u0660-\u0669\u06F0-\u06F9]/.test(arDict[key])) {
        offenders.push(`${key}: ${arDict[key]}`);
      }
    }
    expect(offenders).toEqual([]);
  });

  it('every non-en locale genuinely translates core UI strings', () => {
    for (const meta of SUPPORTED_LOCALES) {
      if (meta.code === 'en') continue;
      const dict = LOCALE_DICTIONARIES[meta.code];
      const untranslated = CORE_TRANSLATED_KEYS.filter((key) => dict[key].trim() === en[key].trim());
      expect(untranslated, `${meta.code} left core keys in English`).toEqual([]);
    }
  });

  it('renders <App /> cleanly with renderToStaticMarkup for all 10 locales', () => {
    for (const meta of SUPPORTED_LOCALES) {
      let html = '';
      expect(() => {
        html = renderToStaticMarkup(
          createElement(I18nProvider, { initialLocale: meta.code, storage: null }, createElement(App))
        );
      }, `renderToStaticMarkup threw for ${meta.code}`).not.toThrow();

      expect(html, `${meta.code} missing lang attribute`).toContain(`lang="${meta.code}"`);
      expect(html, `${meta.code} missing dir attribute`).toContain(`dir="${meta.dir}"`);
      expect(html, `${meta.code} missing shortCode`).toContain(`>${meta.shortCode}<`);
      expect(html, `${meta.code} missing translated mode label`).toContain(
        translate(meta.code, 'topbar.modeCompact')
      );
    }
  });

  it('strips localized (not sent) suffixes from forced upscaler reasons across all 10 locales', () => {
    const start = { profile: { ...STOCK_PROFILES[1], upscalerMode: 'dlss_rr' as const }, overrides: {} };
    for (const meta of SUPPORTED_LOCALES) {
      const t = (key: TranslationKey, params?: Record<string, string | number>) =>
        translate(meta.code as LocaleCode, key, params);
      const rec = recommendForHost(SAMPLE_AMD_PROBE, { t });
      const rows = buildSetupSheet(start, rec, [], 'nvidia-rtx', t);
      const upscalerRow = rows.find((r) => r.id === 'upscaler')!;
      expect(upscalerRow.forced, `${meta.code} forced reason missing`).not.toBeNull();
      expect(upscalerRow.forced!, `${meta.code} leaked parenthetical suffix`).not.toMatch(/[()（）]/);
      if (meta.code === 'en') {
        expect(upscalerRow.forced).toBe(
          'This AMD card cannot run DLSS Ray Reconstruction, so Apply changes it either way.'
        );
      }
    }
  });

  it('formats {coresRange} without stray English words in non-en locales while keeping exact en text', () => {
    const coreCounts = [4, 12, 16, 32] as const;
    for (const cores of coreCounts) {
      const p: AutoDetectProbe = { ...SAMPLE_AMD_PROBE, cpu_logical_cores: cores };
      const enRec = recommendForHost(p);
      if (cores === 4) expect(enRec.settings['subrender-workers'].reason).toContain('8 or fewer');
      if (cores === 12) expect(enRec.settings['subrender-workers'].reason).toContain('9 to 12');
      if (cores === 16) expect(enRec.settings['subrender-workers'].reason).toContain('13 to 16');
      if (cores === 32) expect(enRec.settings['subrender-workers'].reason).toContain('more than 16');

      for (const meta of SUPPORTED_LOCALES) {
        if (meta.code === 'en') continue;
        const t = (key: TranslationKey, params?: Record<string, string | number>) =>
          translate(meta.code, key, params);
        const rec = recommendForHost(p, { t });
        const reason = rec.settings['subrender-workers'].reason;
        expect(reason, `${meta.code} (${cores} cores) leaked English coresRange`).not.toMatch(
          /\b(\d+ to \d+|\d+ or fewer|more than \d+)\b/
        );
        if (cores === 4) expect(reason).toContain('\u2066\u22648\u2069');
        if (cores === 12) expect(reason).toContain('\u20669\u201312\u2069');
        if (cores === 16) expect(reason).toContain('\u206613\u201316\u2069');
        if (cores === 32) expect(reason).toContain('\u2066>16\u2069');
      }
    }
  });

  it('flips external release arrow in RTL via .kd-arrow-ext', () => {
    expect(deckCss).toContain('[dir="rtl"] .kd-arrow-ext');
    expect(deckCss).toContain('scaleX(-1)');
  });
});
