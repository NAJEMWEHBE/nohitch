/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { ControlsTab } from '../src/components/ControlsTab';
import { DeviceBadge } from '../src/components/DeviceBadge';
import { createDefaultKeymapViewState } from '../src/contracts/controls';
import { describeDeviceBadge } from '../src/contracts/inputDevice';
import { OverlaySection } from '../src/components/OverlaySection';
import { PrewarmControl } from '../src/components/PrewarmControl';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { QuickGuidePanel } from '../src/components/QuickGuidePanel';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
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
          overlay: OVERLAY_DEFAULTS,
          onChangeOverlay: () => {},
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
    // Honest wired labels stay intact and zero dead placeholder rows remain in ProfilesPanel.
    expect(html).toContain('Sent to the Runtime at launch');
    expect(html).not.toContain('No Runtime support yet');
    expect(html).toContain('Reset Tab to Auto-Detect');
  });

  it('renders ProfilesPanel launch command placeholders bidi-safely in Arabic', () => {
    const html = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(ProfilesPanel, {
          activeProfile: { ...STOCK_PROFILES[1] },
          hardwareTier: 'nvidia-rtx',
          overrides: {},
          overlay: OVERLAY_DEFAULTS,
          onChangeOverlay: () => {},
          onChangeOverrides: () => {},
          onSelectHardwareTier: () => {},
          onChangeProfile: () => {},
          onRevertStock: () => {},
          onCacheReset: () => {},
          cacheResetMessage: null,
        })
      )
    );
    expect(html).toContain('dir="ltr"');
    // Launch placeholders inside <bdi dir="ltr"> must either be pure ASCII or wrap Arabic inside RLI..PDI (\u2067..\u2069).
    const cmd = LOCALE_DICTIONARIES.ar['launch.commandPlaceholder'];
    const stateDir = LOCALE_DICTIONARIES.ar['launch.stateDirPlaceholder'];
    expect(html).toContain(`<bdi dir="ltr">${cmd.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')}</bdi>`);
    expect(html).toContain(`<bdi dir="ltr">${stateDir.replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;')}</bdi>`);
    if (/[\u0600-\u06FF]/.test(cmd)) {
      expect(cmd).toMatch(/<\u2067[^\u2067\u2069]*\u2066\.exe\u2069[^\u2067\u2069]*\u2069>/);
    }
    if (/[\u0600-\u06FF]/.test(stateDir)) {
      expect(stateDir).toMatch(/<\u2067[^\u2067\u2069]+\u2069>/);
    }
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

  it('renders ControlsTab and DeviceBadge with localized Arabic labels, mouse keys, and logical RTL spacing', () => {
    const html = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(ControlsTab, {
          keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
          onSelectPromptProfile: () => {},
        })
      )
    );
    expect(html).toContain('dir="rtl"');
    expect(html).toContain('دليل التحكم وملف الأيقونات');
    expect(html).toContain('إطلاق / هجوم (الزناد الأيمن)');
    expect(html).toContain('النقر الأيسر');
    expect(html).not.toContain('margin-right:');

    const badgeHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(DeviceBadge, {
          badge: describeDeviceBadge(
            {},
            (key, params) => {
              const template = LOCALE_DICTIONARIES.ar[key];
              return params
                ? template.replace(/\{([a-zA-Z0-9_.-]+)\}/g, (_, k) => String(params[k] ?? ''))
                : template;
            }
          ),
          onOpenControls: () => {},
        })
      )
    );
    expect(badgeHtml).toContain('جهاز الإدخال');
    expect(badgeHtml).toContain('جارٍ البحث عن الأجهزة…');
    expect(badgeHtml).toContain('margin-inline-end:8px');
    expect(badgeHtml).not.toContain('margin-right:');
  });

  it('renders OverlaySection, PrewarmControl, and QuickGuidePanel in Arabic with bidi isolation and RTL hooks', () => {
    const overlayHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(OverlaySection, {
          choice: { ...OVERLAY_DEFAULTS, level: 'detailed' },
          targetFps: 60,
          onChange: () => {},
        })
      )
    );
    expect(overlayHtml).toMatch(/[\u0600-\u06FF]/);
    expect(overlayHtml).toContain('<bdi dir="ltr">LARP_OVERLAY=');
    expect(overlayHtml).toContain('kd-ov-panel');

    const prewarmHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(PrewarmControl, {
          variant: 'settings',
          status: {
            state: 'running',
            total: 100,
            warm: 10,
            remaining: 50,
            compute_remaining: 20,
            done: 40,
            rate_per_sec: 12,
            stage: 'compute',
            compiled: 40,
            failed: 0,
            elapsed_ms: 4200,
            message: null,
          },
          gameRunning: false,
          desktop: true,
          onStart: () => {},
          onStop: () => {},
        })
      )
    );
    expect(prewarmHtml).toMatch(/[\u0600-\u06FF]/);
    expect(prewarmHtml).toContain('<bdi dir="ltr">44%</bdi>');

    const guideHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(QuickGuidePanel, {
          variant: 'page',
          initialStep: 2,
          isLiveDesktop: false,
          paused: false,
          hostProbe: null,
          currentSettings: { profile: { ...STOCK_PROFILES[1] }, overrides: {} },
          touchedSettings: [],
          hardwareTier: 'nvidia-rtx',
          titleExe: 'D:\\Titles\\game.exe',
          preflightVerdict: 'READY',
          preflightChecks: [],
          onRunProbe: async () => null,
          onApplyAutoDetect: () => {},
          onPickTitle: async () => null,
          onRunPreflight: async () => null,
          onOpenPreflightTab: () => {},
          onOpenAllSettingsTab: () => {},
          onOpenControlsTab: () => {},
          onOpenCompactPlay: () => {},
          onOpenPitWall: () => {},
        })
      )
    );
    expect(guideHtml).toMatch(/[\u0600-\u06FF]/);
    expect(guideHtml).toContain('<bdi dir="ltr">D:\\Titles\\game.exe</bdi>');

    const guideGpuHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(QuickGuidePanel, {
          variant: 'page',
          initialStep: 1,
          isLiveDesktop: true,
          paused: false,
          hostProbe: {
            os: 'windows',
            arch: 'x86_64',
            cpu_logical_cores: 16,
            adapter_name: 'Example Radeon RX 7800 XT',
            vendor_id: 0x1002,
            vendor_profile: 'amd-rdna',
            dedicated_vram_mb: 16 * 1024,
            dxr_tier: '1.1',
            shader_model: '6.6',
            display_refresh_hz: 144,
            total_ram_mb: 32 * 1024,
            probe_mode: 'real_dxgi',
            state_dir: 'C:\\State',
            state_dir_writable: true,
            cache_dir: 'C:\\Cache',
            save_dir: 'C:\\Saves',
            cache_save_isolated: true,
            cache_save_isolation_reason: null,
            install_dir: 'C:\\Games\\NoHitch',
            install_dir_safe: true,
            install_dir_warning: null,
            runtime_exe_found: true,
            streamline_dlls_present: false,
            dlss_dll_present: false,
            fsr_dll_present: true,
            shader_replace_dir_count: 7,
          },
          currentSettings: { profile: { ...STOCK_PROFILES[1] }, overrides: {} },
          touchedSettings: [],
          hardwareTier: 'nvidia-rtx',
          titleExe: '',
          preflightVerdict: 'READY',
          preflightChecks: [],
          onRunProbe: async () => null,
          onApplyAutoDetect: () => {},
          onPickTitle: async () => null,
          onRunPreflight: async () => null,
          onOpenPreflightTab: () => {},
          onOpenAllSettingsTab: () => {},
          onOpenControlsTab: () => {},
          onOpenCompactPlay: () => {},
          onOpenPitWall: () => {},
        })
      )
    );
    expect(guideGpuHtml).toContain('kd-arrow-dir');

    const guideControlsHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(QuickGuidePanel, {
          variant: 'page',
          initialStep: 5,
          isLiveDesktop: false,
          paused: false,
          hostProbe: null,
          currentSettings: { profile: { ...STOCK_PROFILES[1] }, overrides: {} },
          touchedSettings: [],
          hardwareTier: 'nvidia-rtx',
          titleExe: '',
          preflightVerdict: 'READY',
          preflightChecks: [],
          onRunProbe: async () => null,
          onApplyAutoDetect: () => {},
          onPickTitle: async () => null,
          onRunPreflight: async () => null,
          onOpenPreflightTab: () => {},
          onOpenAllSettingsTab: () => {},
          onOpenControlsTab: () => {},
          onOpenCompactPlay: () => {},
          onOpenPitWall: () => {},
        })
      )
    );
    expect(guideControlsHtml).toContain(LOCALE_DICTIONARIES.ar['quickGuide.controls.cta']);
    expect(guideControlsHtml).toContain(LOCALE_DICTIONARIES.ar['quickGuide.controls.badge']);

    for (const meta of SUPPORTED_LOCALES) {
      const tabHtml = renderToStaticMarkup(
        createElement(
          I18nProvider,
          { initialLocale: meta.code, storage: null },
          createElement(ControlsTab, {
            keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'playstation' },
            onSelectPromptProfile: () => {},
          })
        )
      );
      expect(tabHtml, `${meta.code} ControlsTab dir`).toContain(`dir="${meta.dir}"`);
      expect(tabHtml, `${meta.code} ControlsTab title`).toContain(
        LOCALE_DICTIONARIES[meta.code]['controls.title'].replace(/&/g, '&amp;')
      );
      if (meta.code !== 'en') {
        expect(tabHtml, `${meta.code} leaked English Cross`).not.toContain('<span class="kd-controls-ps-name">Cross</span>');
      }
    }
  });

  it('defines locale font stacks in tokens.css and RTL/overflow rules in deck.css', () => {
    for (const lang of ['ar', 'ru', 'ja', 'ko', 'zh-CN']) {
      expect(tokensCss).toContain(`:root:lang(${lang})`);
    }
    expect(deckCss).toContain('border-inline-end');
    expect(deckCss).toContain('border-inline-start');
    expect(deckCss).toContain('padding-inline-start');
    expect(deckCss).toContain('[dir="rtl"] .kd-key');
    expect(deckCss).toContain('[dir="rtl"] .kd-rocker.is-on .kd-rocker-block');
    expect(deckCss).toContain('[dir="rtl"] .kd-arrow-dir');
    expect(deckCss).toContain('.kd-ov-panel');
    expect(deckCss).toContain('.qg-eyebrow');
    expect(deckCss).toContain(':lang(ar)');
    expect(deckCss).toContain('unicode-bidi: isolate');
    expect(deckCss).not.toMatch(/border-left:/);
    expect(deckCss).not.toMatch(/border-right:/);
    expect(deckCss).not.toMatch(/padding-left:/);
    expect(deckCss).not.toMatch(/margin-left:/);
    expect(deckCss).not.toMatch(/margin-right:/);
    expect(deckCss).not.toMatch(/text-align:\s*left/);
  });
});
