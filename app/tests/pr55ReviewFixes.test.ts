/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { PreflightPanel } from '../src/components/PreflightPanel';
import { ShaderInspectorPanel } from '../src/components/ShaderInspectorPanel';
import { TelemetryOscilloscope } from '../src/components/TelemetryOscilloscope';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import rawShaderInventory from '../src/data/shaderInventory.json';
import { I18nProvider } from '../src/i18n/context';
import { LOCALE_DICTIONARIES, SUPPORTED_LOCALES, translate } from '../src/i18n/index';
import type { TranslationKey } from '../src/i18n/types';
import { describeConnectionBadge, evaluatePreflightChecks } from '../src/services/telemetryFeed';
import type { HostProbeReport } from '../src/services/tauriBridge';
import deckCssSource from '../src/styles/deck.css?raw';
import hostProbeFixture from './fixtures/ipc/HostProbeReport.json';

function stubWindow(desktop: boolean) {
  const win: Record<string, unknown> = {
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    localStorage: { getItem: () => null, setItem() {} },
  };
  if (desktop) {
    win.__TAURI_INTERNALS__ = { invoke: vi.fn(async () => null) };
  }
  vi.stubGlobal('window', win);
}

afterEach(() => {
  vi.unstubAllGlobals();
});

const baseProbe: HostProbeReport = {
  ...hostProbeFixture,
  state_dir_writable: true,
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
  adapter_name: 'Example Discrete GPU 12G',
  vendor_profile: 'nvidia-rtx',
  dedicated_vram_mb: 12_288,
  dxr_tier: '1.1',
  probe_mode: 'real_dxgi',
  runtime_exe_found: true,
  streamline_dlls_present: true,
  dlss_dll_present: true,
  fsr_dll_present: true,
  shader_replace_dir_count: 85,
};

describe('Item 2: Preflight action buttons match their actual click behavior', () => {
  it('renders advice-only rows without actionKind (install-folder) as static text, never a clickable button', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, {
      ...baseProbe,
      install_dir: 'C:\\Users\\%USERNAME%\\OneDrive\\NoHitch',
      install_dir_safe: false,
      install_dir_warning:
        'NoHitch is running inside a OneDrive folder. Cloud sync can lock shader cache files and interrupt writes — move the folder to a plain local path like C:\\Games\\NoHitch.',
    });
    const installCheck = out.checks.find((c) => c.id === 'install-folder')!;
    expect(installCheck.status).toBe('check');
    expect(installCheck.actionKind).toBeUndefined();

    const html = renderToStaticMarkup(
      createElement(PreflightPanel, {
        verdict: out.verdict,
        checks: out.checks,
        simulateFault: false,
        onRerunPreflight: () => {},
        onAction: () => {},
        lastCheckedLabel: 'Just now',
      })
    );
    expect(html).toContain('Move NoHitch to C:\\Games\\NoHitch');
    expect(html).not.toMatch(/<button[^>]*>Move NoHitch to C:\\Games\\NoHitch<\/button>/);
  });

  it('clean-paths shows Re-check folders as the rerun-probe button label and advice as static text', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, {
      ...baseProbe,
      cache_save_isolated: false,
      cache_save_isolation_reason: 'refusing operation: cache_dir and save_dir point to the same directory',
    });
    const cleanPaths = out.checks.find((c) => c.id === 'clean-paths')!;
    expect(cleanPaths.status).toBe('blocked');
    expect(cleanPaths.actionKind).toBe('rerun-probe');
    expect(cleanPaths.action).toBe('Re-check folders');

    const html = renderToStaticMarkup(
      createElement(PreflightPanel, {
        verdict: out.verdict,
        checks: out.checks,
        simulateFault: false,
        onRerunPreflight: () => {},
        onAction: () => {},
        lastCheckedLabel: 'Just now',
      })
    );
    expect(html).toMatch(/<button[^>]*type="button"[^>]*>Re-check folders<\/button>/);
    expect(html).toContain('Keep the shader cache and save folders apart');
    expect(html).not.toMatch(/<button[^>]*>Keep the shader cache and save folders apart<\/button>/);
  });
});

describe('Item 5: i18n regressions, honest shader/stall copy, and non-English key wrapping', () => {
  it('5(a): all 9 non-English locales translate the honest bundled shader manifest wording (no Live audit / real base inventory)', () => {
    const oldSubtitles: Record<string, RegExp> = {
      ar: /تدقيق حي/,
      de: /Live-Audit/i,
      es: /Auditoría en vivo/i,
      fr: /Audit en direct/i,
      ja: /ライブで監査/,
      ko: /실시간으로 감사/,
      'pt-BR': /Auditoria ao vivo/i,
      ru: /Живой аудит/i,
      'zh-CN': /实时审核/,
    };
    const oldHeroLabels: Record<string, RegExp> = {
      ar: /مخزون الأساس الحقيقي/,
      de: /echtes Basisinventar/i,
      es: /inventario base real/i,
      fr: /inventaire réel/i,
      ja: /実際のベース一覧/,
      ko: /실제 기준 목록/,
      'pt-BR': /inventário base real/i,
      ru: /реальный базовый инвентарь/i,
      'zh-CN': /真实基础清单/,
    };
    for (const meta of SUPPORTED_LOCALES) {
      if (meta.code === 'en') continue;
      const dict = LOCALE_DICTIONARIES[meta.code];
      expect(dict['shaders.pageSubtitle'], `${meta.code} shaders.pageSubtitle`).not.toMatch(oldSubtitles[meta.code]);
      expect(dict['shaders.heroTotalLabel'], `${meta.code} shaders.heroTotalLabel`).not.toMatch(oldHeroLabels[meta.code]);
    }
  });

  it('5(b): App, PreflightPanel, TelemetryOscilloscope, ShaderInspectorPanel, and telemetryFeed localize all restored strings in Arabic', () => {
    const arT = (k: TranslationKey, p?: Record<string, string | number>) => translate('ar', k, p);

    // Desktop App render in Arabic must not leak hardcoded English badges, pending verdict, or waiting text.
    stubWindow(true);
    const desktopHtml = renderToStaticMarkup(
      createElement(I18nProvider, { initialLocale: 'ar', storage: null }, createElement(App))
    );
    expect(desktopHtml).not.toContain('Desktop Ready · Runtime idle');
    expect(desktopHtml).not.toContain('Waiting for game runtime');
    expect(desktopHtml).not.toContain('CHECKING');
    expect(desktopHtml).not.toContain('Checking host environment');
    expect(desktopHtml).not.toContain('0 frames captured');
    expect(desktopHtml).not.toContain('Launch Runtime');

    // Browser preview App render in Arabic must not leak hardcoded English preview badge or bundled shaders foot.
    stubWindow(false);
    const previewHtml = renderToStaticMarkup(
      createElement(I18nProvider, { initialLocale: 'ar', storage: null }, createElement(App))
    );
    expect(previewHtml).not.toContain('Browser Preview (Simulated)');
    expect(previewHtml).not.toContain('bundled shaders');
    expect(previewHtml).not.toContain('Browser preview (simulated)');

    // PreflightPanel pending state in Arabic.
    const preflightHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(PreflightPanel, {
          verdict: 'CHECK',
          checks: [],
          simulateFault: false,
          onRerunPreflight: () => {},
          probePending: true,
          lastCheckedLabel: 'الآن',
        })
      )
    );
    expect(preflightHtml).not.toContain('CHECKING');
    expect(preflightHtml).not.toContain('Checking host environment');
    expect(preflightHtml).not.toContain('Checking host…');

    // TelemetryOscilloscope empty state in Arabic.
    const scopeEmptyHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(TelemetryOscilloscope, {
          samples: [],
          targetFrameMs: 16.67,
          selectedFrameIndex: null,
          onSelectStall: () => {},
          onSelectFrameIndex: () => {},
          persistenceMode: false,
        })
      )
    );
    expect(scopeEmptyHtml).not.toContain('Waiting for game runtime');

    // ShaderInspectorPanel breakdown foot in Arabic.
    const shaderHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(ShaderInspectorPanel, { inventory: rawShaderInventory as never })
      )
    );
    expect(shaderHtml).not.toContain('RGB9E5-verified ·');

    // describeConnectionBadge with Arabic translator.
    expect(
      describeConnectionBadge(
        { isDesktop: true, liveRuntimeConnected: false, runtimeRunning: false, launchState: 'standby' },
        arT
      )
    ).not.toBe('Desktop Ready · Runtime idle');

    // evaluatePreflightChecks with Arabic translator covers hostProbe, shader-precision, vendor-upscaler, commit-headroom, flip-isolation, clean-paths.
    const arEval = evaluatePreflightChecks(
      85,
      0,
      { ...STOCK_PROFILES[1], telemetryPauseWhenHidden: false },
      'nvidia-rtx',
      false,
      { ...baseProbe, cache_save_isolated: false },
      { isDesktop: true, shaderBreakdown: { verified: 7, guarded: 77, standard: 1 }, t: arT }
    );
    const allDetailsAndActions = arEval.checks.flatMap((c) => [c.detail, c.action ?? '']).join('\n');
    expect(allDetailsAndActions).not.toContain('logical cores');
    expect(allDetailsAndActions).not.toContain('Bundled shader manifest');
    expect(allDetailsAndActions).not.toContain('Configured target:');
    expect(allDetailsAndActions).not.toContain('Configured Deck setting:');
    expect(allDetailsAndActions).not.toContain('Open Settings');
    expect(allDetailsAndActions).not.toContain('Re-check folders');
    expect(allDetailsAndActions).not.toContain('Active mode ');

    // Missing Streamline / FSR / probeError in Arabic.
    const arMissingSl = evaluatePreflightChecks(
      85,
      0,
      STOCK_PROFILES[2],
      'nvidia-rtx',
      false,
      { ...baseProbe, streamline_dlls_present: false },
      { isDesktop: true, t: arT }
    ).checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(arMissingSl.detail).not.toContain('not found in');
    expect(arMissingSl.action).not.toBe('Review Settings');

    const arProbeErr = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, null, {
      isDesktop: true,
      probeError: 'timeout',
      t: arT,
    }).checks.find((c) => c.id === 'd3d12-agility')!;
    expect(arProbeErr.detail).not.toContain('Host probe failed:');
    expect(arProbeErr.action).not.toBe('Retry host probe');
  });

  it('5(c): deck.css allows .kd-key wrapping for non-English locales while preserving default .kd-key rules', () => {
    expect(deckCssSource).toMatch(/\[lang\]:not\(\[lang="en"\]\)\s+\.kd-key\s*\{[^}]*white-space:\s*normal;/);
  });

  it('5(d): stalls.injectTitle uses browser dev preview wording across all 10 locales', () => {
    expect(LOCALE_DICTIONARIES.en['stalls.injectTitle']).toBe('Inject diagnostic scenario (browser dev preview)');
    for (const meta of SUPPORTED_LOCALES) {
      const val = LOCALE_DICTIONARIES[meta.code]['stalls.injectTitle'];
      expect(val, `${meta.code} stalls.injectTitle`).not.toMatch(
        /verifies classifier live|لاختبار المصنّف مباشرة|prüft Klassifizierer live|verifica el clasificador en vivo|vérifie le classificateur en direct|分類器の動作をその場で確認|분류기를 즉석에서 검증|verifica o classificador ao vivo|проверяет классификатор на лету|现场验证分类器/i
      );
    }
  });
});
