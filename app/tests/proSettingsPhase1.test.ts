/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { ProfilesPanel, resetSettingsTabToAutoDetect } from '../src/components/ProfilesPanel';
import { recommendForHost, type AutoDetectProbe } from '../src/contracts/autoDetect';
import { restoreDeckChoices } from '../src/contracts/deckChoices';
import {
  DECK_RUNTIME_VARS,
  launchSettingsFor,
  overlayKeysLaunchLines,
  planOverlayKeysEnv,
  planRuntimeEnv,
  validateOverlayKeys,
} from '../src/contracts/launch';
import { I18nProvider } from '../src/i18n/context';
import { OVERLAY_DEFAULTS, overlayPreviewOptions } from '../src/contracts/overlay';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import deckCss from '../src/styles/deck.css?raw';
import launcherRs from '../src-tauri/src/launcher.rs?raw';

function probe(overrides: Partial<AutoDetectProbe> = {}): AutoDetectProbe {
  return {
    adapter_name: 'NVIDIA GeForce RTX 4070',
    vendor_id: 0x10de,
    vendor_profile: 'nvidia-rtx',
    dedicated_vram_mb: 12 * 1024 - 60,
    dxr_tier: '1.1',
    cpu_logical_cores: 16,
    display_refresh_hz: 144,
    total_ram_mb: 32 * 1024,
    probe_mode: 'real_dxgi',
    ...overrides,
  };
}

describe('Pro-Tier Control Deck Settings — Phase 1', () => {
  it('wires all 15+ Runtime settings from overrides & profile into exact LARP_* env vars', () => {
    const profile = {
      ...STOCK_PROFILES[2],
      upscalerMode: 'dlss_sr' as const,
      presentMode: 'frame_gen_dlss_g' as const,
      targetFps: 120,
    };
    const overrides: Record<string, string> = {
      'window-mode': 'Windowed',
      'output-resolution': '2560x1440',
      'edge-dpi-aware': 'On',
      'edge-scaling': 'None',
      'upscaler-quality': 'Ultra Performance',
      'fg-multiplier': '4x',
      'nvidia-reflex': 'On + Boost',
      'upscaler-sharpening': '60%',
      anisotropy: '16x',
      'sampler-mip-bias': '-1.0',
      'texture-detail': '1 level down',
      'dlss-preset': 'K',
      'alias-share': '1',
      'shader-prewarm': 'Full Pre-warm',
      'cache-cap': '64 GB cap',
      'dstorage-cache': '8 GB',
      'cpu-cores': 'Fast Shared',
      'exp-async-submit': 'On',
      'exp-bind-cache': 'On',
      'exp-lockfree-views': 'On',
      'diag-frame-timeline': 'On',
      'diag-perf-overlay': 'On',
      'diag-stall-s': '45 s',
      'dred-mode': 'Always On (Diag)',
    };
    // Test canonical UI value 'On (1)' as well.
    overrides['alias-share'] = 'On (1)';

    const settings = launchSettingsFor(profile, true, overrides);
    const plan = planRuntimeEnv(settings);
    const env = Object.fromEntries(plan.set);

    expect(plan.warnings).toEqual([]);
    expect(env.LARP_BORDERLESS).toBe('windowed');
    expect(env.LARP_RESOLUTION).toBe('2560x1440');
    expect(env.LARP_EDGE_DPI_AWARE).toBe('on');
    expect(env.LARP_EDGE_SCALING).toBe('none');
    expect(env.LARP_UPSCALER).toBe('dlss');
    expect(env.LARP_UPSCALER_SCALE).toBe('0.3333');
    expect(env.LARP_FRAME_GENERATION).toBe('4x');
    expect(env.LARP_FRAME_GENERATOR).toBe('dlss');
    expect(env.LARP_REFLEX).toBe('boost');
    expect(env.LARP_SHARPENING).toBe('0.6');
    expect(env.LARP_ANISOTROPY).toBe('16');
    expect(env.LARP_SAMPLER_MIP_BIAS).toBe('-1.0');
    expect(env.LARP_TEXTURE_DETAIL).toBe('1');
    expect(env.LARP_DLSS_PRESET).toBe('K');
    expect(env.LARP_ALIAS_SHARE).toBe('1');
    expect(env.LARP_PREWARM_MODE).toBe('full');
    expect(env.LARP_PIPELINE_CACHE_CAP_GB).toBe('64');
    expect(env.LARP_DSTORAGE_CACHE_GB).toBe('8');
    expect(env.LARP_CORES).toBe('fast-shared');
    expect(env.LARP_ASYNC_SUBMIT).toBe('1');
    expect(env.LARP_BIND_CACHE).toBe('1');
    expect(env.LARP_LOCKFREE_VIEWS).toBe('1');
    expect(env.LARP_FRAME_TIMELINE).toBe('1');
    expect(env.LARP_PERF_OVERLAY).toBe('1');
    expect(env.LARP_STALL_S).toBe('45');
    expect(env.LARP_D3D12_DRED).toBe('1');

    // Overlay preview honours 4x multiplier.
    expect(overlayPreviewOptions(plan.set).frameGenMultiplier).toBe(4);
  });

  it('caps FSR Frame Generation at 2x even if 3x/4x multiplier is selected', () => {
    const profile = {
      ...STOCK_PROFILES[2],
      upscalerMode: 'fsr' as const,
      presentMode: 'frame_gen_fsr' as const,
    };
    const plan = planRuntimeEnv(launchSettingsFor(profile, true, { 'fg-multiplier': '3x' }));
    const env = Object.fromEntries(plan.set);
    expect(env.LARP_FRAME_GENERATION).toBe('2x');
    expect(env.LARP_FRAME_GENERATOR).toBe('fsr');
    expect(plan.warnings).toHaveLength(1);
    expect(plan.warnings[0]).toMatch(/FSR Frame Generation supports 2x only/);
  });

  it('validates and plans LARP_OVERLAY_KEYS cleanly without ever adding it to DECK_RUNTIME_VARS', () => {
    expect(DECK_RUNTIME_VARS).not.toContain('LARP_OVERLAY_KEYS');
    expect(DECK_RUNTIME_VARS).not.toContain('LARP_RESOLUTION');
    expect(validateOverlayKeys('')).toBeNull();
    expect(validateOverlayKeys('rshift+f12,rshift+f11')).toBeNull();
    expect(validateOverlayKeys('rctrl+f,rctrl+g')).toBeNull();
    expect(validateOverlayKeys('f8,f7')).toBeNull();
    expect(validateOverlayKeys('rctrl+\tf,rctrl+g')).not.toBeNull();
    expect(validateOverlayKeys('rshift+f12,\trshift+f11')).not.toBeNull();
    expect(validateOverlayKeys('rshift+f12')).not.toBeNull();
    expect(validateOverlayKeys('rshift+f12,rshift+f12')).not.toBeNull();
    expect(validateOverlayKeys('shift+f12,rshift+f11')).not.toBeNull();
    expect(validateOverlayKeys('f1,f2')).not.toBeNull();

    const ok = planOverlayKeysEnv('lalt+f8,lalt+f7');
    expect(ok.set).toEqual([['LARP_OVERLAY_KEYS', 'lalt+f8,lalt+f7']]);
    expect(ok.warnings).toEqual([]);
    expect(overlayKeysLaunchLines('lalt+f8,lalt+f7')).toEqual([
      'LARP_OVERLAY_KEYS=lalt+f8,lalt+f7 <unless you set LARP_OVERLAY_KEYS yourself>',
    ]);

    const overriddenByUser = planOverlayKeysEnv('lalt+f8,lalt+f7', (name) =>
      name === 'LARP_OVERLAY_KEYS' ? 'f6,f5' : undefined
    );
    expect(overriddenByUser.set).toEqual([]);
    expect(overriddenByUser.warnings[0]).toMatch(/already set on this PC/);
  });

  it('loads legacy saved v1 profiles cleanly without crashing and drops invalid legacy window-mode Fullscreen', () => {
    const restored = restoreDeckChoices({
      version: 1,
      hardwareTier: 'nvidia-rtx',
      profile: {
        id: '60-fps-locked',
        name: '60 FPS Locked',
        targetFps: 60,
        upscalerMode: 'dlss_sr',
        presentMode: 'vsync',
        commitReserveGb: 4,
        compileWorkersCap: 8,
        subrenderWorkers: 6,
      },
      overrides: {
        'window-mode': 'Fullscreen',
        'hdr-mode': 'Match Windows HDR',
        'dstorage-stream': 'Balanced (2x Queue)',
        'upscaler-quality': 'Ultra Performance',
        'cache-cap': '32 GB cap',
        'cpu-cores': 'Split',
      },
      touched: ['upscaler'],
      hardwareFingerprint: null,
    });
    expect(restored).not.toBeNull();
    expect(restored!.overrides['window-mode']).toBeUndefined();
    expect(restored!.overrides['upscaler-quality']).toBe('Ultra Performance');
    expect(restored!.overrides['cache-cap']).toBe('32 GB cap');
    // Legacy duplicate CPU placement 'Split' migrates cleanly to 'Fast'.
    expect(restored!.overrides['cpu-cores']).toBe('Fast');
    // Unwired legacy overrides remain harmlessly preserved in storage and never emit warnings on launch.
    const plan = planRuntimeEnv(launchSettingsFor(restored!.profile, true, restored!.overrides));
    expect(plan.warnings).toEqual([]);
    expect(Object.fromEntries(plan.set).LARP_CORES).toBe('fast');
    // Direct legacy 'Split' override or 'split' token also falls back to 'fast' with zero warnings.
    const splitFallbackPlan = planRuntimeEnv(launchSettingsFor(restored!.profile, true, { 'cpu-cores': 'Split' }));
    expect(splitFallbackPlan.warnings).toEqual([]);
    expect(Object.fromEntries(splitFallbackPlan.set).LARP_CORES).toBe('fast');
  });

  it('Auto-Detect recommends reflex, anisotropy, textureDetail, and cores accurately', () => {
    const nvidiaFg = recommendForHost(probe({ dedicated_vram_mb: 12 * 1024, display_refresh_hz: 144 }), {
      ramGb: 32,
      bias: 'balanced',
      nvidiaFrameGenFiles: true,
    });
    expect(nvidiaFg.overrides['nvidia-reflex']).toBe('On + Boost');
    expect(nvidiaFg.overrides.anisotropy).toBe('16x');
    expect(nvidiaFg.overrides['texture-detail']).toBe('Full');
    expect(nvidiaFg.overrides['cpu-cores']).toBe('Fast');

    const nvidiaNoFgPerf8Gb = recommendForHost(probe({ dedicated_vram_mb: 8 * 1024 - 60, display_refresh_hz: 60 }), {
      ramGb: 16,
      bias: 'performance',
    });
    expect(nvidiaNoFgPerf8Gb.overrides['nvidia-reflex']).toBe('On');
    expect(nvidiaNoFgPerf8Gb.overrides.anisotropy).toBe('8x');
    expect(nvidiaNoFgPerf8Gb.overrides['texture-detail']).toBe('1 level down');
    expect(nvidiaNoFgPerf8Gb.overrides['cpu-cores']).toBe('Fast');

    const amdFg = recommendForHost(
      probe({
        adapter_name: 'AMD Radeon RX 7800 XT',
        vendor_id: 0x1002,
        vendor_profile: 'amd-rdna',
        dedicated_vram_mb: 16 * 1024,
        display_refresh_hz: 144,
      }),
      { ramGb: 32, bias: 'balanced' }
    );
    expect(amdFg.overrides['nvidia-reflex']).toBe('On');
    expect(amdFg.overrides['texture-detail']).toBe('Full');
  });

  it('renders 4-tab Pro-Tier UI with progressive disclosure, timing & origin badges, calm post-FX note, and zero dead controls', () => {
    const html = renderToStaticMarkup(
      createElement(ProfilesPanel, {
        activeProfile: { ...STOCK_PROFILES[1] },
        hardwareTier: 'nvidia-rtx',
        overrides: { 'window-mode': 'Windowed', 'exp-async-submit': 'On' },
        overlay: OVERLAY_DEFAULTS,
        onChangeOverlay: () => {},
        onChangeOverrides: () => {},
        onSelectHardwareTier: () => {},
        onChangeProfile: () => {},
        onRevertStock: () => {},
        onCacheReset: () => {},
        cacheResetMessage: null,
      })
    );

    // 4 clean tabs
    expect(html).toContain('role="tablist"');
    expect(html).toContain('>Display<');
    expect(html).toContain('>Graphics &amp; Clarity<');
    expect(html).toContain('>Controls<');
    expect(html).toContain('>Performance<');
    expect(html).toContain('Reset Tab to Auto-Detect');

    // Progressive disclosure collapsible sections
    expect(html).toContain('Advanced Display');
    expect(html).toContain('Advanced Clarity');
    expect(html).toContain('Advanced Performance &amp; Experimental');
    expect(html).toContain('Diagnostics');

    // Honest apply-timing, origin, and experimental badges:
    // Every env-var setting uses Next Launch (never Frame Reset); only real live controls use Live.
    expect(html).toContain('>Live<');
    expect(html).not.toContain('>Frame Reset<');
    expect(html).toContain('>Next Launch<');
    expect(html).toContain('>Auto-Detect<');
    expect(html).toContain('>Custom<');
    expect(html).toContain('>Experimental<');
    expect(html).toContain('Sets upscaler sharpening at launch from Off (0%) to 100%.');
    expect(html).not.toContain('Adjusts live upscaler sharpness');
    // Only the 2 real live controls (Input Mode + Pause graphs while hidden) carry the Live timing badge.
    expect(html.match(/is-timing-live/g)?.length).toBe(2);
    // Dead duplicate CPU placement option 'Split' is removed from dropdown.
    expect(html).not.toContain('value="Split"');
    // Target FPS, compile workers, commit reserve, and subrender workers each have their own concise row description.
    expect(html).toContain('Caps the Runtime frame-rate target');
    expect(html).toContain('Caps background shader compile worker threads');
    expect(html).toContain('Sets the Windows virtual commit reserve');
    expect(html).toContain('Sets command-list recording threads');

    // Honest 1-line post-FX note
    expect(html).toContain(
      'Vignette, film grain, chromatic aberration, and depth of field are controlled inside the game&#x27;s own Display/Camera menu.'
    );

    // Zero dead placeholder controls rendered in main UI
    expect(html).not.toContain('HDR peak');
    expect(html).not.toContain('Ultrawide aspect');
    expect(html).not.toContain('Frame Generation base floor');
    expect(html).not.toContain('Ray Structure View quality');
    expect(html).not.toContain('Audio mixer');
    expect(html).not.toContain('Precision Guard strict');
    expect(html).not.toContain('VRAM Budget Shield');
    expect(html).not.toContain('DLSS Ray Reconstruction');
    expect(html).not.toContain('Intel XeSS');
    expect(html).not.toContain('Mailbox');
    expect(html).not.toContain('No Runtime support yet');
  });

  it('resetSettingsTabToAutoDetect resets only the chosen tab and preserves other tabs', () => {
    const rec = recommendForHost(probe({ dedicated_vram_mb: 12 * 1024, display_refresh_hz: 144 }), {
      ramGb: 32,
      nvidiaFrameGenFiles: true,
    });
    const currentProfile = {
      ...STOCK_PROFILES[1],
      targetFps: 90,
      compileWorkersCap: 16,
      upscalerMode: 'fsr' as const,
    };
    const currentOverrides: Record<string, string> = {
      'window-mode': 'Windowed',
      'output-resolution': '1920x1080',
      'upscaler-sharpening': '50%',
      'overlay-keys': 'f8,f7',
      'cache-cap': '64 GB cap',
      'exp-async-submit': 'On',
    };

    const afterDisplay = resetSettingsTabToAutoDetect(
      'display',
      currentProfile,
      currentOverrides,
      ['target-fps', 'upscaler', 'compile-workers'],
      rec,
      'nvidia-rtx'
    );
    expect(afterDisplay.profile.targetFps).toBe(rec.profile.targetFps);
    expect(afterDisplay.overrides['window-mode']).toBeUndefined();
    expect(afterDisplay.overrides['output-resolution']).toBeUndefined();
    // Other tabs untouched!
    expect(afterDisplay.profile.compileWorkersCap).toBe(16);
    expect(afterDisplay.overrides['upscaler-sharpening']).toBe('50%');
    expect(afterDisplay.overrides['overlay-keys']).toBe('f8,f7');
    expect(afterDisplay.overrides['cache-cap']).toBe('64 GB cap');
    expect(afterDisplay.touched).toEqual(['upscaler', 'compile-workers']);
    expect(afterDisplay.resetInputMode).toBe(false);

    const afterPerf = resetSettingsTabToAutoDetect(
      'performance',
      currentProfile,
      currentOverrides,
      ['target-fps', 'compile-workers'],
      rec,
      'nvidia-rtx'
    );
    expect(afterPerf.profile.compileWorkersCap).toBe(rec.profile.compileWorkersCap);
    expect(afterPerf.overrides['cache-cap']).toBeUndefined();
    expect(afterPerf.overrides['exp-async-submit']).toBeUndefined();
    expect(afterPerf.overrides['window-mode']).toBe('Windowed');
    expect(afterPerf.touched).toEqual(['target-fps']);
  });

  it('enforces Pro-Tier CSS design rules (no pill buttons, no cream backgrounds, no monospace UI labels)', () => {
    expect(deckCss).not.toMatch(/border-radius:\s*9999px/i);
    const proSection = deckCss.slice(deckCss.indexOf('/* Pro-Tier Settings Tabs'));
    expect(proSection).not.toMatch(/monospace/i);
    expect(proSection).not.toMatch(/#f[0-9a-f]{5}|#e[89a-f][0-9a-f]{4}|cream|ivory|beige/i);
    expect(proSection).not.toMatch(/border-(left|right):|padding-(left|right):|margin-(left|right):|text-align:\s*(left|right)/i);
  });

  it('keeps Rust launcher.rs DECK_RUNTIME_VARS in exact 1-to-1 sync with launch.ts', () => {
    const match = launcherRs.match(/pub const DECK_RUNTIME_VARS: \[&str; (\d+)\] = \[([\s\S]*?)\];/);
    expect(match).not.toBeNull();
    const count = Number(match![1]);
    const rustVars = Array.from(match![2].matchAll(/"(LARP_[A-Z0-9_]+)"/g)).map((m) => m[1]);
    expect(rustVars).toHaveLength(count);
    expect(rustVars).toEqual([...DECK_RUNTIME_VARS]);
    expect(launcherRs).toContain('pub fn overlay_keys_env(');
    expect(launcherRs).toContain('pub fn validate_overlay_keys(');
  });

  it('localizes invalid overlay hotkey errors in ProfilesPanel for Arabic instead of showing raw English', () => {
    const arHtml = renderToStaticMarkup(
      createElement(
        I18nProvider,
        { initialLocale: 'ar', storage: null },
        createElement(ProfilesPanel, {
          activeProfile: { ...STOCK_PROFILES[1] },
          hardwareTier: 'nvidia-rtx',
          overrides: { 'overlay-keys': 'shift+f12,rshift+f11' },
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
    expect(arHtml).not.toContain('Name the side of the modifier');
    expect(arHtml).not.toContain('Overlay hotkeys &quot;shift+f12,rshift+f11&quot; refused');
    expect(arHtml).toMatch(/[\u0600-\u06FF]/);
  });
});
