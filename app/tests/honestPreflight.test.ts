import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { NOT_WIRED_LABEL } from '../src/contracts/launch';
import { STOCK_PROFILES, clampProfileForHardware, classifyStall, type HardwareVendor } from '../src/contracts/telemetry';
import { evaluatePreflightChecks } from '../src/services/telemetryFeed';

// Words that claim a setting the Runtime does not read yet is in force.
const UNWIRED_CLAIMS = /QPC|Reflex|VRAM|Commit Budget|Precision Guard|heap|PSO queue|enforced/i;
const VENDORS: HardwareVendor[] = ['nvidia-rtx', 'amd-rdna', 'intel-arc'];

const check = (id: string, ...args: Parameters<typeof evaluatePreflightChecks>) =>
  evaluatePreflightChecks(...args).checks.find((c) => c.id === id)!;

// A host probe that passes, so only the setting under test can move the verdict
// (with no probe, cache and save isolation is "Not checked").
const HEALTHY_HOST = {
  os: 'windows',
  arch: 'x86_64',
  cpu_logical_cores: 16,
  state_dir_writable: true,
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
};

describe('Preflight only lets settings the Runtime reads move the verdict', () => {
  it('commit reserve and compile workers report their wired Runtime variables', () => {
    const p = { ...STOCK_PROFILES[0], commitReserveGb: 2 };
    const out = evaluatePreflightChecks(85, 0, p, 'nvidia-rtx', false, HEALTHY_HOST);
    expect(out.verdict).toBe('READY');
    const c = out.checks.find((x) => x.id === 'commit-headroom')!;
    expect(c.detail).not.toContain(NOT_WIRED_LABEL);
    expect(c.detail).not.toMatch(/enforced/i);
    expect(c.detail).toMatch(/LARP_COMMIT_RESERVE_GB/);
    expect(c.detail).toMatch(/LARP_PIPELINE_WORKERS/);
    expect(c.action).toBeUndefined();
  });

  it('turning Strict Precision Guard off is labelled Not wired yet and does not lower the verdict', () => {
    const p = { ...STOCK_PROFILES[1], precisionGuardStrict: false };
    const out = evaluatePreflightChecks(85, 0, p, 'nvidia-rtx', false, HEALTHY_HOST);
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

  it('surfaces an unsafe install folder (e.g., OneDrive) in Preflight so verdict is CHECK, not READY', () => {
    const baseProbe = {
      os: 'windows',
      arch: 'x86_64',
      cpu_logical_cores: 16,
      state_dir_writable: true,
      cache_save_isolated: true,
      cache_save_isolation_reason: null,
    };

    const unsafeOut = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, {
      ...baseProbe,
      install_dir: 'C:\\Users\\%USERNAME%\\OneDrive\\NoHitch',
      install_dir_safe: false,
      install_dir_warning:
        'NoHitch is running inside a OneDrive folder. Cloud sync can lock shader cache files and interrupt writes — move the folder to a plain local path like C:\\Games\\NoHitch.',
    });
    expect(unsafeOut.verdict).toBe('CHECK');
    expect(unsafeOut.verdict).not.toBe('READY');
    const unsafeRow = unsafeOut.checks.find((c) => c.id === 'install-folder');
    expect(unsafeRow).toBeDefined();
    expect(unsafeRow?.label).toBe('Install Folder Safety');
    expect(unsafeRow?.status).toBe('check');
    expect(unsafeRow?.detail).toContain('OneDrive');

    const safeOut = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, {
      ...baseProbe,
      install_dir: 'C:\\Games\\NoHitch',
      install_dir_safe: true,
      install_dir_warning: null,
    });
    expect(safeOut.verdict).toBe('READY');
    const safeRow = safeOut.checks.find((c) => c.id === 'install-folder');
    expect(safeRow).toBeDefined();
    expect(safeRow?.status).toBe('pass');
    expect(safeRow?.detail).toContain('C:\\Games\\NoHitch');

    const previewOut = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, null);
    const previewRow = previewOut.checks.find((c) => c.id === 'install-folder');
    expect(previewRow).toBeDefined();
    expect(previewRow?.status).toBe('unchecked');
    expect(previewRow?.status).not.toBe('pass');
    expect(previewRow?.detail).toMatch(/Not checked yet/i);
    expect(previewOut.checks.filter((c) => c.status === 'pass').length).toBeLessThan(previewOut.checks.length);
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

  it('no preset claims to be the Runtime defaults, and "off" says the title keeps its own upscaler', () => {
    // LARP_UPSCALER=off leaves the title's own upscaler on (crates/larp-gpu/src/dlss.rs), and every
    // preset sends its own worker counts, so none of them is "the Runtime defaults".
    for (const p of STOCK_PROFILES) expect(p.description).not.toMatch(/Runtime defaults/i);
    const native = STOCK_PROFILES.find((p) => p.upscalerMode === 'native')!;
    expect(native.description).toMatch(/title's own upscaler/i);
    expect(native.description).not.toMatch(/upscaling off/i);
  });

  it('a simulated commit stall does not advise the unwired commit reserve', () => {
    const s = classifyStall({
      frameIndex: 1,
      timestampQpcUs: 1,
      durationMs: 80,
      cpuMs: 10,
      gpuMs: 60,
      shaderQueueDepth: 2,
      commitUsedMb: 9500,
      commitBudgetMb: 10000,
    });
    expect(s.category).toBe('commit_budget_exhaustion');
    expect(s.remediation).not.toMatch(/commit reserve/i);
  });

  it('the vendor label does not claim heap limits', () => {
    const html = renderToStaticMarkup(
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
    );
    expect(html).not.toMatch(/heap limits/i);
    expect(html).not.toMatch(/Armed on Stall/i);
  });
});
