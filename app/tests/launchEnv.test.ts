import { afterEach, describe, expect, it, vi } from 'vitest';
import cases from './fixtures/launch-env-cases.json';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import * as telemetry from '../src/contracts/telemetry';
import {
  DECK_RUNTIME_VARS,
  RUNTIME_WIRED_CATALOG_IDS,
  RUNTIME_WIRED_PROFILE_FIELDS,
  buildRuntimeLaunchRequest,
  listUnwiredCatalogIds,
  listUnwiredProfileFields,
  planOverlayKeysEnv,
  planRuntimeEnv,
  validateOverlayKeys,
  type RuntimeLaunchSettings,
} from '../src/contracts/launch';
import { launchRuntime } from '../src/services/tauriBridge';

const TITLE = 'D:\\Titles\\title.exe';

describe('launch settings -> Runtime environment (shared cases with the Rust launcher)', () => {
  for (const c of cases.cases) {
    it(c.name, () => {
      const plan = planRuntimeEnv(c.settings as RuntimeLaunchSettings);
      expect(plan.set).toEqual(c.env);
      expect([...plan.unset].sort()).toEqual([...c.unset].sort());
      expect(plan.warnings).toHaveLength(c.warnings.length);
      for (const w of c.warnings) {
        expect(plan.warnings.filter((x) => x.includes(w)), `${w} in ${plan.warnings.join(' | ')}`).toHaveLength(1);
      }
    });
  }

  it('owns exactly the Runtime variables it can set: each one is either sent or removed (except user-inheritable LARP_RESOLUTION)', () => {
    expect(DECK_RUNTIME_VARS).not.toContain('LARP_RESOLUTION');
    for (const c of cases.cases) {
      const plan = planRuntimeEnv(c.settings as RuntimeLaunchSettings);
      expect(plan.unset, c.name).not.toContain('LARP_RESOLUTION');
      const larpSet = plan.set
        .map(([k]) => k)
        .filter((k) => k.startsWith('LARP_') && k !== 'LARP_RESOLUTION');
      expect([...larpSet, ...plan.unset].sort()).toEqual([...DECK_RUNTIME_VARS].sort());
    }
  });

  describe('overlay hotkeys (shared cases with the Rust launcher)', () => {
    for (const c of cases.overlayKeysCases) {
      it(c.name, () => {
        const err = validateOverlayKeys(c.overlayKeys);
        expect(err === null, `validateOverlayKeys(${JSON.stringify(c.overlayKeys)}) -> ${err}`).toBe(c.valid);
        const plan = planOverlayKeysEnv(c.overlayKeys, (name) =>
          name === 'LARP_OVERLAY_KEYS' && c.userSet !== null ? c.userSet : undefined
        );
        expect(plan.set).toEqual(c.env);
        expect(plan.warnings).toHaveLength(c.warnings.length);
        for (const w of c.warnings) {
          expect(plan.warnings.filter((x) => x.includes(w)), `${w} in ${plan.warnings.join(' | ')}`).toHaveLength(1);
        }
      });
    }
  });

  it('warns with the async compute trade-off and opt-in wording when subrenderWorkers is out of range', () => {
    const out = planRuntimeEnv({ telemetry: true, subrenderWorkers: 4 });
    expect(out.warnings).toEqual([
      "Sub-render workers 4: the Runtime takes 5 (the title's own, async compute on) or 6 to 8 (async compute off); " +
        'LARP_SUBRENDER_WORKERS not sent, so the Runtime defaults to maximum recording threads with async compute off ' +
        '(set LARP_ASYNC_COMPUTE=1 to opt into async compute).',
    ]);
  });

  it('never sends LARP_D3D12_DRED unless DRED is always on (the Runtime turns it on for any value, even 0)', () => {
    const off = planRuntimeEnv({ telemetry: true, dredAlwaysOn: false });
    expect(off.set.some(([k]) => k === 'LARP_D3D12_DRED')).toBe(false);
    expect(off.unset).toContain('LARP_D3D12_DRED');
    const on = planRuntimeEnv({ telemetry: true, dredAlwaysOn: true });
    expect(on.set).toContainEqual(['LARP_D3D12_DRED', '1']);
  });
});

describe('building the launch request from the profile and the settings catalog', () => {
  it('carries the profile and the three wired catalog choices', () => {
    const p = STOCK_PROFILES.find((x) => x.id === '120-fps-high-refresh')!;
    const req = buildRuntimeLaunchRequest(p, TITLE, true, {
      'upscaler-quality': 'Performance',
      'shader-prewarm': 'Full Pre-warm',
      'dred-mode': 'Always On (Diag)',
      'hdr-mode': 'SDR Reference',
    });
    expect(req).toEqual({
      titleExe: TITLE,
      settings: {
        telemetry: true,
        pipelineWorkers: p.compileWorkersCap,
        targetFps: 120,
        upscalerMode: 'dlss_sr',
        upscalerQuality: 'performance',
        presentMode: 'frame_gen_dlss_g',
        subrenderWorkers: p.subrenderWorkers,
        dredAlwaysOn: true,
        prewarmMode: 'full',
        commitReserveGb: p.commitReserveGb,
      },
    });
  });

  it('uses the catalog defaults when nothing is overridden: Quality, Smart Pre-warm, DRED off', () => {
    const req = buildRuntimeLaunchRequest(STOCK_PROFILES[0], TITLE, false);
    expect(req.settings.upscalerQuality).toBe('quality');
    expect(req.settings.prewarmMode).toBe('smart');
    expect(req.settings.commitReserveGb).toBe(STOCK_PROFILES[0].commitReserveGb);
    expect(req.settings.dredAlwaysOn).toBe(false);
    expect(req.settings.telemetry).toBe(false);
  });

  it('maps every pre-warm mode option of the catalog', () => {
    const mode = (m: string) =>
      buildRuntimeLaunchRequest(STOCK_PROFILES[1], TITLE, true, { 'shader-prewarm': m }).settings.prewarmMode;
    expect(mode('Smart Pre-warm')).toBe('smart');
    expect(mode('Full Pre-warm')).toBe('full');
    expect(mode('On-Demand')).toBe('on_demand');
  });

  it('maps every upscaler quality tier of the catalog', () => {
    const tier = (t: string) =>
      buildRuntimeLaunchRequest(STOCK_PROFILES[1], TITLE, true, { 'upscaler-quality': t }).settings.upscalerQuality;
    expect(tier('Native AA')).toBe('native_aa');
    expect(tier('Quality')).toBe('quality');
    expect(tier('Balanced')).toBe('balanced');
    expect(tier('Performance')).toBe('performance');
  });

  it('refuses an invalid title path', () => {
    expect(() => buildRuntimeLaunchRequest(STOCK_PROFILES[1], 'notes.txt', true)).toThrow();
  });

  it('every stock profile launches without a refused value on an NVIDIA card', () => {
    for (const p of STOCK_PROFILES) {
      const req = buildRuntimeLaunchRequest(p, TITLE, true);
      expect(planRuntimeEnv(req.settings).warnings, p.id).toEqual([]);
    }
  });
});

describe('wired and unwired labels', () => {
  it('lists as wired only the profile fields that reach a Runtime variable', () => {
    expect([...RUNTIME_WIRED_PROFILE_FIELDS].sort()).toEqual(
      ['commitReserveGb', 'compileWorkersCap', 'presentMode', 'subrenderWorkers', 'targetFps', 'upscalerMode'].sort()
    );
    const unwired = listUnwiredProfileFields().map((f) => f.field);
    expect(unwired.sort()).toEqual(
      ['precisionGuardStrict', 'telemetryPauseWhenHidden', 'vramShieldEnabled'].sort()
    );
  });

  it('lists as wired only the catalog rows that reach the Runtime', () => {
    expect([...RUNTIME_WIRED_CATALOG_IDS].sort()).toEqual([
      'alias-share',
      'anisotropy',
      'cache-cap',
      'cpu-cores',
      'diag-frame-timeline',
      'diag-perf-overlay',
      'diag-stall-s',
      'dlss-preset',
      'dred-mode',
      'dstorage-cache',
      'edge-dpi-aware',
      'edge-scaling',
      'exp-async-submit',
      'exp-bind-cache',
      'exp-lockfree-views',
      'fg-multiplier',
      'input-mode',
      'nvidia-reflex',
      'output-resolution',
      'overlay-keys',
      'sampler-mip-bias',
      'shader-prewarm',
      'texture-detail',
      'upscaler-quality',
      'upscaler-sharpening',
      'window-mode',
    ]);
    const unwired = listUnwiredCatalogIds([
      'window-mode',
      'upscaler-quality',
      'fg-floor',
      'hdr-mode',
      'rt-quality',
      'shader-prewarm',
      'dred-mode',
      'cache-cap',
    ]);
    expect(unwired).toEqual(['fg-floor', 'hdr-mode', 'rt-quality']);
  });

  it('no longer offers the old NOHITCH_* launch-args builder the Runtime never read', () => {
    expect('buildRuntimeLaunchArgs' in telemetry).toBe(false);
  });
});

describe('the desktop bridge', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('sends the title and the settings object to launch_runtime and returns the warnings', async () => {
    const invoke = vi.fn().mockResolvedValue({
      running: true,
      pid: 7,
      exit_code: null,
      log_tail: [],
      log_path: 'x',
      warnings: ['XeSS has no Runtime support yet'],
      sent_env: [['NOHITCH_TELEMETRY', '1']],
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    const req = buildRuntimeLaunchRequest(STOCK_PROFILES[1], TITLE, true);
    const out = await launchRuntime(req);
    expect(invoke).toHaveBeenCalledWith('launch_runtime', { titleExe: TITLE, settings: req.settings });
    expect(out.warnings).toEqual(['XeSS has no Runtime support yet']);
    expect(out.sent_env).toEqual([['NOHITCH_TELEMETRY', '1']]);
    expect(out.pid).toBe(7);
  });

  it('treats a backend that sends no warnings as none', async () => {
    const invoke = vi.fn().mockResolvedValue({ running: false, pid: 7, exit_code: 2, log_tail: [], log_path: 'x' });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    const out = await launchRuntime(buildRuntimeLaunchRequest(STOCK_PROFILES[1], TITLE, true));
    expect(out.warnings).toEqual([]);
    expect(out.sent_env).toEqual([]);
  });
});
