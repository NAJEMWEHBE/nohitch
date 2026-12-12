import { describe, expect, it } from 'vitest';
import shaderInventory from '../src/data/shaderInventory.json';
// Made by tools/shader-audit.mjs from tests/fixtures/synthetic-shader-replace (a shader written
// for the tests, no title code); tools/shader-audit.test.mjs keeps it equal to a fresh audit.
import syntheticInventory from './fixtures/syntheticShaderInventory.json';
import hostProbeFixture from './fixtures/ipc/HostProbeReport.json';
import type { HostProbeReport } from '../src/services/tauriBridge';
import {
  STOCK_PROFILES,
  clampProfileForHardware,
  classifyStall,
  computeP95JitterMs,
  computePercentileLowFps,
  describeDxgiCode,
  getHardwareGroupLabel,
  type ShaderInventory,
} from '../src/contracts/telemetry';
import {
  createInitialTelemetryState,
  evaluatePreflightChecks,
  stepTelemetrySimulator,
} from '../src/services/telemetryFeed';

// A host probe that passes (with no probe, cache and save isolation is "Not checked").
const HEALTHY_HOST = {
  os: 'windows',
  arch: 'x86_64',
  cpu_logical_cores: 16,
  state_dir_writable: true,
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
};

describe('NoHitch Telemetry & Stall Diagnostic contracts', () => {
  it('computes exact CapFrameX integral 1% and 0.1% lows on multi-stall captures', () => {
    // 995 frames at 16.67 ms + 5 stalls (50, 60, 70, 80, 90 ms)
    const frames = [...Array(995).fill(16.67), 50, 60, 70, 80, 90];
    const low1 = computePercentileLowFps(frames, 0.99);
    const low01 = computePercentileLowFps(frames, 0.999);
    expect(low1).toBeCloseTo(12.5, 1); // cutoff lands in the 80 ms frame -> 1000 / 80 = 12.5 FPS
    expect(low01).toBeCloseTo(11.1, 1); // cutoff lands in the 90 ms frame -> 1000 / 90 = 11.1 FPS
  });

  it('computes P95 pacing jitter cleanly around target frametime', () => {
    // 20 frames: errors from target are 0.0 x2, 0.1 .. 1.7, then 5.0 (the max). The 95th
    // percentile is the 19th smallest error, 1.7, by this rule and by the Runtime's nearest
    // rank (ceil(0.95 x 20) = 19, larp-core telemetry.rs), so the max (5.0) is not it.
    const errs = [0, 0, 0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7, 0.8, 0.9, 1.0, 1.1, 1.2, 1.3, 1.4, 1.5, 1.6, 1.7, 5.0];
    const frames = errs.map((e, i) => (i % 2 === 0 ? 16.67 + e : 16.67 - e));
    expect(computeP95JitterMs(frames, 16.67)).toBe(1.7);
  });

  it('normalizes DXGI hex strings, whitespace, signed HRESULTs, and 64-bit sign-extended hex', () => {
    expect(describeDxgiCode('0x887A0001')).toContain('DXGI_ERROR_INVALID_CALL');
    expect(describeDxgiCode('887A0005')).toContain('DXGI_ERROR_DEVICE_REMOVED');
    expect(describeDxgiCode('  0x887a0005  ')).toContain('DXGI_ERROR_DEVICE_REMOVED');
    expect(describeDxgiCode(-2005270523)).toContain('DXGI_ERROR_DEVICE_REMOVED');
    expect(describeDxgiCode('-2005270523')).toContain('DXGI_ERROR_DEVICE_REMOVED');
    expect(describeDxgiCode('0xFFFFFFFF887A0006')).toContain('DXGI_ERROR_DEVICE_HUNG');
  });

  it('never invents DXGI error codes when none were reported by the Runtime', () => {
    const slowGpu = classifyStall({
      frameIndex: 20,
      timestampQpcUs: 5000,
      durationMs: 260,
      cpuMs: 8,
      gpuMs: 240,
      shaderQueueDepth: 0,
      commitUsedMb: 5000,
      commitBudgetMb: 20000,
    });
    expect(slowGpu.category).toBe('gpu_hang');
    expect(slowGpu.dxgi_code).toBeNull();

    const sleep = classifyStall({
      frameIndex: 21,
      timestampQpcUs: 6000,
      durationMs: 60,
      cpuMs: 2,
      gpuMs: 0,
      shaderQueueDepth: 0,
      commitUsedMb: 5000,
      commitBudgetMb: 20000,
      hwndOccluded: true,
    });
    expect(sleep.category).toBe('dead_hwnd_sleep');
    expect(sleep.dxgi_code).toBeNull();
  });

  it('clamps NVIDIA-only DLSS upscalers AND DLSS Frame Gen on AMD and Intel hardware', () => {
    const rtxProfile = STOCK_PROFILES[1]; // dlss_sr
    const fgProfile = STOCK_PROFILES[2]; // dlss_sr + frame_gen_dlss_g
    const amdSafe = clampProfileForHardware(fgProfile, 'amd-rdna');
    const intelSafe = clampProfileForHardware(fgProfile, 'intel-arc');
    expect(amdSafe.upscalerMode).toBe('fsr');
    expect(amdSafe.presentMode).toBe('tearing_vrr');
    expect(amdSafe.name).not.toMatch(/DLSS|RTX|Reflex|Streamline/i);
    expect(amdSafe.description).not.toMatch(/DLSS|RTX|Reflex|Streamline/i);
    // Intel gets FSR: XeSS has no Runtime support yet, so it would send nothing.
    expect(intelSafe.upscalerMode).toBe('fsr');
    expect(intelSafe.presentMode).toBe('tearing_vrr');
    expect(intelSafe.name).not.toMatch(/DLSS|RTX|Reflex|Streamline/i);
    expect(intelSafe.description).not.toMatch(/DLSS|RTX|Reflex|Streamline/i);

    // Switching AMD -> Intel -> NVIDIA updates upscaler and copy to match the newly chosen vendor
    const amdThenIntel = clampProfileForHardware(amdSafe, 'intel-arc', true);
    expect(amdThenIntel.upscalerMode).toBe('fsr');
    expect(amdThenIntel.description).toContain('FSR');
    expect(amdThenIntel.description).not.toContain('XeSS');
    const intelThenNvidia = clampProfileForHardware(amdThenIntel, 'nvidia-rtx', true);
    expect(intelThenNvidia.upscalerMode).toBe('dlss_sr');
    expect(intelThenNvidia.description).toContain('DLSS Super Resolution');
    expect(intelThenNvidia.description).not.toContain('FSR');

    const badUpscaler = evaluatePreflightChecks(85, 0, rtxProfile, 'amd-rdna', false, null);
    expect(badUpscaler.verdict).toBe('BLOCKED');

    const badFg = evaluatePreflightChecks(
      85,
      0,
      { ...fgProfile, upscalerMode: 'fsr' },
      'amd-rdna',
      false,
      null
    );
    expect(badFg.verdict).toBe('BLOCKED');
  });

  it('adapts the Upscaling & Frame Generation group label to Upscaling & Pacing on AMD and Intel', () => {
    expect(getHardwareGroupLabel('Upscaling & Frame Generation', 'nvidia-rtx')).toBe(
      'Upscaling & Frame Generation'
    );
    expect(getHardwareGroupLabel('Upscaling & Frame Generation', 'amd-rdna')).toBe(
      'Upscaling & Pacing'
    );
    expect(getHardwareGroupLabel('Upscaling & Frame Generation', 'intel-arc')).toBe(
      'Upscaling & Pacing'
    );
    expect(getHardwareGroupLabel('Upscaling & Frame Generation', 'amd-rdna')).not.toMatch(
      /Frame Gen/i
    );
    expect(getHardwareGroupLabel('Upscaling & Frame Generation', 'intel-arc')).not.toMatch(
      /Frame Gen/i
    );
    expect(getHardwareGroupLabel('Display & Ultrawide/HDR', 'amd-rdna')).toBe(
      'Display & Ultrawide/HDR'
    );
    expect(getHardwareGroupLabel('All', 'intel-arc')).toBe('All');
  });

  it('keeps every Preflight check label and detail free of NVIDIA/FG copy on healthy AMD and Intel clamped profiles', () => {
    const forbidden = /\b(FG|Frame Gen|DLSS|Reflex|RTX)\b/i;
    for (const vendor of ['amd-rdna', 'intel-arc'] as const) {
      for (const stock of STOCK_PROFILES) {
        const clamped = clampProfileForHardware(stock, vendor, true);
        const preflight = evaluatePreflightChecks(85, 0, clamped, vendor, false, HEALTHY_HOST);
        expect(preflight.verdict).toBe('READY');
        for (const check of preflight.checks) {
          expect(check.label).not.toMatch(forbidden);
          expect(check.detail).not.toMatch(forbidden);
        }
      }
      const vendorCheck = evaluatePreflightChecks(
        85,
        0,
        clampProfileForHardware(STOCK_PROFILES[1], vendor, true),
        vendor,
        false,
        null
      ).checks.find((c) => c.id === 'vendor-upscaler');
      expect(vendorCheck?.label).toBe('GPU Vendor & Upscaler/Pacing Match');
    }

    const nvCheck = evaluatePreflightChecks(
      85,
      0,
      STOCK_PROFILES[1],
      'nvidia-rtx',
      false,
      null
    ).checks.find((c) => c.id === 'vendor-upscaler');
    expect(nvCheck?.label).toBe('GPU Vendor & Upscaler/FG Match');
  });

  it('seeds a 1,000-frame capture whose 1% and 0.1% lows match the single visible stall spike', () => {
    const state = createInitialTelemetryState(STOCK_PROFILES[1]);
    expect(state.historyMs.length).toBe(1000);
    expect(state.stalls.length).toBe(1);
    const low1 = computePercentileLowFps(state.historyMs, 0.99);
    const low01 = computePercentileLowFps(state.historyMs, 0.999);
    expect(low1).toBeGreaterThanOrEqual(50);
    expect(low01).toBeLessThan(25);
  });

  it('seeds exact percentile lows and P95 jitter quickly enough for multi-locale App renders', () => {
    const profile = STOCK_PROFILES[1];
    const state = createInitialTelemetryState(profile);
    expect(state.samples.length).toBe(600);
    const last = state.samples[state.samples.length - 1].frame;
    expect(last.fps_1pct_low).toBe(computePercentileLowFps(state.historyMs, 0.99));
    expect(last.fps_01pct_low).toBe(computePercentileLowFps(state.historyMs, 0.999));
    expect(last.pacing_jitter_ms).toBe(computeP95JitterMs(state.historyMs, profile.targetFrameMs));

    // Spot-check the first kept sample (frame 400 of 1000) and the 54.8 ms stall sample (frame 861 of 1000).
    for (const sampleIdx of [0, 460, 599]) {
      const prefixLen = 1000 - state.samples.length + sampleIdx + 1;
      const prefix = state.historyMs.slice(0, prefixLen);
      const frame = state.samples[sampleIdx].frame;
      expect(frame.fps_1pct_low).toBe(computePercentileLowFps(prefix, 0.99));
      expect(frame.fps_01pct_low).toBe(computePercentileLowFps(prefix, 0.999));
      expect(frame.pacing_jitter_ms).toBe(computeP95JitterMs(prefix, profile.targetFrameMs));
    }

    const start = performance.now();
    for (let i = 0; i < 10; i += 1) {
      createInitialTelemetryState(profile);
    }
    const elapsedMs = performance.now() - start;
    expect(elapsedMs).toBeLessThan(500);
  });

  it('shader burst reaches shader_compile_saturation and coalesces consecutive stall frames', () => {
    const state = createInitialTelemetryState(STOCK_PROFILES[1]);
    const before = state.stalls.length;
    state.pendingBurstFrames = 14;
    for (let i = 0; i < 14; i += 1) {
      stepTelemetrySimulator(state, STOCK_PROFILES[1]);
    }
    expect(state.stalls.some((s) => s.category === 'shader_compile_saturation')).toBe(true);
    expect(state.stalls.length).toBeLessThanOrEqual(before + 1);
  });

  it('coalesces two consecutive qualifying shader stall frames into one incident that records both', () => {
    const state = createInitialTelemetryState(STOCK_PROFILES[1]);
    const before = state.stalls.length;
    // A burst's peak frame (53.6 ms) crosses the 50 ms stall line; start two peaks back to back.
    const peaks = [0, 1].map(() => {
      state.pendingBurstFrames = 8;
      return stepTelemetrySimulator(state, STOCK_PROFILES[1]);
    });
    expect(peaks.map((p) => p.frame.frame_time_ms)).toEqual([53.6, 53.6]);
    expect(state.stalls.length).toBe(before + 1);
    const incident = state.stalls[0];
    expect(incident.category).toBe('shader_compile_saturation');
    expect(incident.frame_index).toBe(peaks[0].frame.frame_index);
    expect(incident.burst_frames).toBe(2);
    expect(incident.burst_total_ms).toBeCloseTo(107.2, 1);
  });

  it('tracks multi-frame burst count and total ms when Display Sleep coalesces 4 consecutive 62 ms frames', () => {
    const state = createInitialTelemetryState(STOCK_PROFILES[1]);
    state.pendingSleepFrames = 4;
    for (let i = 0; i < 4; i += 1) {
      stepTelemetrySimulator(state, STOCK_PROFILES[1]);
    }
    const sleep = state.stalls.find((s) => s.category === 'dead_hwnd_sleep');
    expect(sleep).toBeDefined();
    expect(sleep?.burst_frames).toBe(4);
    expect(sleep?.burst_total_ms).toBeGreaterThanOrEqual(240);
    // 4 x 62 ms = 248 ms > 1% of the 1,000-frame ~16.8 s capture window, so 1% low legitimately lands on 16.1 FPS
    expect(computePercentileLowFps(state.historyMs, 0.99)).toBeCloseTo(16.1, 1);
  });

  it('keeps Preflight READY when the unwired Strict Precision Guard switch is turned off', () => {
    // The Runtime does not read this switch yet (see honestPreflight.test.ts), so it cannot move the verdict.
    const relaxed = { ...STOCK_PROFILES[1], precisionGuardStrict: false };
    const check = evaluatePreflightChecks(85, 0, relaxed, 'nvidia-rtx', false, HEALTHY_HOST);
    expect(check.verdict).toBe('READY');
  });

  it('the bundled shader inventory is empty: no replacement shaders ship', () => {
    expect(shaderInventory.totalShaders).toBe(0);
    expect(shaderInventory.items).toEqual([]);
    expect(shaderInventory.byStage).toEqual({});
    expect(shaderInventory.precisionFaults).toBe(0);
    expect(shaderInventory.totalPreciseQualifiers).toBe(0);
    expect(shaderInventory.ok).toBe(true);
    const check = evaluatePreflightChecks(
      shaderInventory.totalShaders,
      shaderInventory.precisionFaults,
      STOCK_PROFILES[1],
      'nvidia-rtx',
      false,
      HEALTHY_HOST
    ).checks.find((c) => c.id === 'shader-precision')!;
    expect(check.status).toBe('pass');
  });

  it('smoke: an inventory the audit tool makes of a synthetic replacement reads by hash, with its precise qualifiers', () => {
    // Stands in for the old check on a shipped replacement: the same tool, the same fields,
    // on a shader written for the tests (no title code).
    const synthetic: ShaderInventory = syntheticInventory as ShaderInventory;
    expect(synthetic.totalShaders).toBe(1);
    expect(synthetic.byStage).toEqual({ compute: 1 });
    expect(synthetic.precisionFaults).toBe(0);
    expect(synthetic.totalPreciseQualifiers).toBe(3);
    const smoke = synthetic.items.find((i) => i.hash === 'f00000000000c0de');
    expect(smoke).toBeDefined();
    expect(smoke?.preciseCount).toBe(3);
    expect(smoke?.precisionGuardStatus).toBe('guarded');
    const check = evaluatePreflightChecks(
      synthetic.totalShaders,
      synthetic.precisionFaults,
      STOCK_PROFILES[1],
      'nvidia-rtx',
      false,
      HEALTHY_HOST,
      { shaderBreakdown: { verified: 0, guarded: 1, standard: 0 } }
    ).checks.find((c) => c.id === 'shader-precision')!;
    expect(check.status).toBe('pass');
    expect(check.detail).toContain('Bundled shader manifest (1 shaders: 0 RGB9E5-verified, 1 guarded, 0 standard)');
  });
});

describe('Preflight with the real backend host probe', () => {
  // The exact JSON shape probe_host_environment returns (written by src-tauri/tests/ipc_fixtures.rs).
  const probe: HostProbeReport = {
    ...hostProbeFixture,
    state_dir_writable: true,
    cache_save_isolated: true,
    cache_save_isolation_reason: null,
  };
  const byId = (p: HostProbeReport, id: string) =>
    evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, p).checks.find((c) => c.id === id)!;

  it('passes the host and folder checks when the state folder is writable and cache and saves are apart', () => {
    expect(byId(probe, 'd3d12-agility').status).toBe('pass');
    expect(byId(probe, 'clean-paths').status).toBe('pass');
    expect(byId(probe, 'd3d12-agility').detail).toContain(`${hostProbeFixture.cpu_logical_cores} logical cores`);
    expect(byId(probe, 'd3d12-agility').detail).not.toContain('undefined');
  });

  it('blocks on a read-only state folder and says which folder', () => {
    const check = byId({ ...probe, state_dir_writable: false }, 'd3d12-agility');
    expect(check.status).toBe('blocked');
    expect(check.detail).toContain('state folder');
    expect(check.action).toBeDefined();
  });

  it('blocks cache and save isolation when the backend reports them overlapping, with its reason', () => {
    const reason = 'refusing operation: cache_dir and save_dir point to the same directory';
    const check = byId({ ...probe, cache_save_isolated: false, cache_save_isolation_reason: reason }, 'clean-paths');
    expect(check.status).toBe('blocked');
    expect(check.detail).toContain(reason);
    expect(check.action).toBeDefined();
  });
});
