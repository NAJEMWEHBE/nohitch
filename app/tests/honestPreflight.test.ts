import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { NOT_WIRED_LABEL } from '../src/contracts/launch';
import { STOCK_PROFILES, clampProfileForHardware, type HardwareVendor } from '../src/contracts/telemetry';
import { evaluatePreflightChecks } from '../src/services/telemetryFeed';

// Words that claim a setting the Runtime does not read yet is in force.
const UNWIRED_CLAIMS = /QPC|Reflex|VRAM|commit reserve|Commit Budget|Precision Guard|heap|PSO queue|enforced/i;
const VENDORS: HardwareVendor[] = ['nvidia-rtx', 'amd-rdna', 'intel-arc'];

const check = (id: string, ...args: Parameters<typeof evaluatePreflightChecks>) =>
  evaluatePreflightChecks(...args).checks.find((c) => c.id === id)!;

describe('Preflight only lets settings the Runtime reads move the verdict', () => {
  it('a low commit reserve is labelled Not wired yet and does not lower the verdict', () => {
    const p = { ...STOCK_PROFILES[0], commitReserveGb: 2 };
    const out = evaluatePreflightChecks(85, 0, p, 'nvidia-rtx', false, null);
    expect(out.verdict).toBe('READY');
    const c = out.checks.find((x) => x.id === 'commit-headroom')!;
    expect(c.detail).toContain(NOT_WIRED_LABEL);
    expect(c.detail).not.toMatch(/enforced/i);
    expect(c.detail).toMatch(/LARP_PIPELINE_WORKERS/);
    expect(c.action).toBeUndefined();
  });

  it('turning Strict Precision Guard off is labelled Not wired yet and does not lower the verdict', () => {
    const p = { ...STOCK_PROFILES[1], precisionGuardStrict: false };
    const out = evaluatePreflightChecks(85, 0, p, 'nvidia-rtx', false, null);
    expect(out.verdict).toBe('READY');
    const c = out.checks.find((x) => x.id === 'shader-precision')!;
    expect(c.detail).toContain(NOT_WIRED_LABEL);
    expect(c.action).toBeUndefined();
  });

  it('a real fault in the bundled shader inventory still blocks', () => {
    expect(evaluatePreflightChecks(85, 1, STOCK_PROFILES[1], 'nvidia-rtx', false, null).verdict).toBe('BLOCKED');
  });

  it('XeSS and DLSS RR say they are not sent instead of "matches"', () => {
    for (const [mode, vendor] of [
      ['xess', 'intel-arc'],
      ['xess', 'nvidia-rtx'],
      ['dlss_rr', 'nvidia-rtx'],
    ] as const) {
      const p = { ...STOCK_PROFILES[1], upscalerMode: mode };
      const out = evaluatePreflightChecks(85, 0, p, vendor, false, null);
      const c = out.checks.find((x) => x.id === 'vendor-upscaler')!;
      expect(c.status, `${mode} on ${vendor}`).toBe('check');
      expect(c.detail).toMatch(/no Runtime support yet/i);
      expect(c.detail).toMatch(/LARP_UPSCALER not sent/);
      expect(c.detail).not.toMatch(/matches/i);
      expect(out.verdict).toBe('CHECK');
    }
  });

  it('advice for DLSS on AMD or Intel names only an upscaler the Runtime takes', () => {
    for (const vendor of ['amd-rdna', 'intel-arc'] as const) {
      const c = check('vendor-upscaler', 85, 0, STOCK_PROFILES[1], vendor, false, null);
      expect(c.status).toBe('blocked');
      expect(c.detail).toMatch(/FSR/);
      expect(c.detail).not.toMatch(/XeSS/);
    }
  });
});

describe('presets only describe what is sent at launch', () => {
  it('no stock or vendor-clamped preset description claims an unwired setting', () => {
    for (const vendor of VENDORS) {
      for (const stock of STOCK_PROFILES) {
        for (const p of [stock, clampProfileForHardware(stock, vendor), clampProfileForHardware(stock, vendor, true)]) {
          expect(p.description, `${p.id} on ${vendor}`).not.toMatch(UNWIRED_CLAIMS);
        }
      }
    }
  });

  it('Intel Arc presets switch to FSR, an upscaler the Runtime takes, not XeSS', () => {
    for (const stock of STOCK_PROFILES.filter((s) => s.upscalerMode !== 'native')) {
      const p = clampProfileForHardware(stock, 'intel-arc', true);
      expect(p.upscalerMode).toBe('fsr');
      expect(p.description).not.toMatch(/XeSS/);
    }
  });

  it('a description names the FPS target and the compile workers it sends', () => {
    for (const p of STOCK_PROFILES) {
      expect(p.description).toContain(`${p.targetFps} FPS`);
      expect(p.description).toContain(`${p.compileWorkersCap} compile workers`);
    }
  });

  it('the vendor label does not claim heap limits', () => {
    const html = renderToStaticMarkup(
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
    );
    expect(html).not.toMatch(/heap limits/i);
    expect(html).not.toMatch(/Armed on Stall/i);
  });
});
