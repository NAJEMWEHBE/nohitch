/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { ControlsList } from '../src/components/ControlsList';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { TelemetryOscilloscope } from '../src/components/TelemetryOscilloscope';
import { I18nProvider } from '../src/i18n/context';
import { LOCALE_DICTIONARIES, SUPPORTED_LOCALES } from '../src/i18n/index';
import { en } from '../src/i18n/locales/en';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { createInitialTelemetryState } from '../src/services/telemetryFeed';
import tokensCss from '../src/styles/tokens.css?raw';
import deckCss from '../src/styles/deck.css?raw';
import mainTsx from '../src/main.tsx?raw';
import oscilloscopeSrc from '../src/components/TelemetryOscilloscope.tsx?raw';

vi.stubGlobal('window', {
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  localStorage: { getItem: () => null, setItem() {} },
});

afterAll(() => {
  vi.unstubAllGlobals();
});

describe('i18n UI wiring & LanguageSwitcher', () => {
  it('wraps App in I18nProvider in main.tsx', () => {
    expect(mainTsx).toContain('I18nProvider');
  });

  it('renders App in English with top-bar LanguageSwitcher listing all 10 native names', () => {
    const html = renderToStaticMarkup(
      createElement(I18nProvider, { initialLocale: 'en', storage: null }, createElement(App))
    );
    expect(html).toContain('aria-haspopup="listbox"');
    expect(html).toContain('>EN<');
    for (const meta of SUPPORTED_LOCALES) {
      expect(html, `missing ${meta.nativeName} in top-bar switcher`).toContain(meta.nativeName);
    }
    expect(html).toContain('Compact Play Deck');
    expect(html).toContain('Not wired yet');
  });

  it('renders App in Arabic with RTL direction metadata and translated UI labels', () => {
    const originalAr = LOCALE_DICTIONARIES.ar;
    try {
      LOCALE_DICTIONARIES.ar = {
        ...en,
        'topbar.modeCompact': 'وضع اللعب المدمج',
        'topbar.modePitwall': 'منصة القياس',
        'deck.compactTitle': 'لوحة اللعب المدمجة',
        'profiles.stock.60-fps-locked.name': 'ثابت 60 إطار',
        'language.label': 'اللغة',
      };

      const html = renderToStaticMarkup(
        createElement(I18nProvider, { initialLocale: 'ar', storage: null }, createElement(App))
      );

      expect(html).toContain('dir="rtl"');
      expect(html).toContain('lang="ar"');
      expect(html).toContain('>AR<');
      expect(html).toContain('وضع اللعب المدمج');
      expect(html).toContain('لوحة اللعب المدمجة');
      expect(html).toContain('ثابت 60 إطار');
      for (const meta of SUPPORTED_LOCALES) {
        expect(html, `missing ${meta.nativeName} in Arabic top-bar switcher`).toContain(meta.nativeName);
      }
      // Stock profile IDs remain immutable even when localized names render.
      expect(STOCK_PROFILES[1].id).toBe('60-fps-locked');
      expect(STOCK_PROFILES[1].name).toBe('60 FPS Locked');
    } finally {
      LOCALE_DICTIONARIES.ar = originalAr;
    }
  });

  it('renders the Settings LanguageSwitcher card inside ProfilesPanel with all 10 native names', () => {
    const html = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'en', storage: null },
        createElement(ProfilesPanel, {
          activeProfile: { ...STOCK_PROFILES[1] },
          hardwareTier: 'nvidia-rtx',
          overrides: {},
          onChangeOverrides: () => {},
          onSelectHardwareTier: () => {},
          onChangeProfile: () => {},
          onRevertStock: () => {},
          onCacheReset: () => {},
          cacheResetMessage: null,
        })
      )
    );
    expect(html).toContain('Language');
    expect(html).toContain('Changes the Control Deck interface language immediately.');
    for (const meta of SUPPORTED_LOCALES) {
      expect(html, `missing ${meta.nativeName} in Settings switcher`).toContain(meta.nativeName);
    }
    // Honest wired / unwired labels stay intact.
    expect(html).toContain('Sent to the Runtime at launch');
    expect(html).toContain('No Runtime support yet');
  });

  it('keeps TelemetryOscilloscope canvas forced to LTR even under Arabic RTL', () => {
    const sim = createInitialTelemetryState(STOCK_PROFILES[1]);
    const html = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(TelemetryOscilloscope, {
          samples: sim.samples.slice(-60),
          targetFrameMs: 16.67,
          selectedFrameIndex: null,
          persistenceMode: false,
          onSelectFrameIndex: () => {},
          onSelectStall: () => {},
        })
      )
    );
    expect(html).toMatch(/<canvas[^>]*dir="ltr"/);
    expect(oscilloscopeSrc).toContain("ctx.direction = 'ltr'");
  });

  it('renders ControlsList with localized Arabic labels, mouse keys, and logical RTL spacing', () => {
    const html = renderToStaticMarkup(
      createElement(I18nProvider, { initialLocale: 'ar', storage: null }, createElement(ControlsList))
    );
    expect(html).toContain('أزرار التحكم');
    expect(html).toContain('عرض كل المفاتيح');
    expect(html).toContain('الزناد الأيمن (إطلاق النار)');
    expect(html).toContain('النقر الأيسر');
    expect(html).toContain('margin-inline-end:8px');
    expect(html).not.toContain('margin-right:');
  });

  it('defines locale font stacks in tokens.css and RTL/overflow rules in deck.css', () => {
    for (const lang of ['ar', 'ru', 'ja', 'ko', 'zh-CN']) {
      expect(tokensCss).toContain(`:root:lang(${lang})`);
    }
    expect(deckCss).toContain('border-inline-end');
    expect(deckCss).toContain('border-inline-start');
    expect(deckCss).toContain('[dir="rtl"] .kd-key');
    expect(deckCss).toContain('[dir="rtl"] .kd-rocker.is-on .kd-rocker-block');
    expect(deckCss).toContain(':lang(ar)');
    expect(deckCss).toContain('unicode-bidi: isolate');
    expect(deckCss).not.toMatch(/border-left:/);
    expect(deckCss).not.toMatch(/border-right:/);
    expect(deckCss).not.toMatch(/text-align:\s*left/);
  });
});
