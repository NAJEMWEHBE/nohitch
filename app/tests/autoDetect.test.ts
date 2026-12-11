import { describe, expect, it } from 'vitest';
import { recommendHardwareProfile } from '../../tools/autoTune.mjs';
import type { HardwareProfileRecommendation } from '../../tools/autoTuneCore.mjs';
import {
  AUTO_DETECT_REASON_LABELS,
  UPSCALER_QUALITY_OPTIONS,
  recommendForHost,
  type AutoDetectProbe,
} from '../src/contracts/autoDetect';

// ---------- HostProbeReport-shaped fixtures (generic GPU model names only) ----------

interface Gpu {
  adapter: string;
  vendorId: number;
  vendorProfile: string;
}

const GPUS: Record<string, Gpu> = {
  rtx50: { adapter: 'NVIDIA GeForce RTX 5080', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' },
  rtx40: { adapter: 'NVIDIA GeForce RTX 4070 SUPER', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' },
  rtx30: { adapter: 'NVIDIA GeForce RTX 3060 Ti', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' },
  rtx20: { adapter: 'NVIDIA GeForce RTX 2080 SUPER', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' },
  rdna4: { adapter: 'AMD Radeon RX 9070 XT', vendorId: 0x1002, vendorProfile: 'amd-rdna' },
  rdna3: { adapter: 'AMD Radeon RX 7800 XT', vendorId: 0x1002, vendorProfile: 'amd-rdna' },
  rdna2: { adapter: 'AMD Radeon RX 6600', vendorId: 0x1002, vendorProfile: 'amd-rdna' },
  arcB: { adapter: 'Intel(R) Arc(TM) B580 Graphics', vendorId: 0x8086, vendorProfile: 'intel-arc' },
  arcA: { adapter: 'Intel(R) Arc(TM) A770 Graphics', vendorId: 0x8086, vendorProfile: 'intel-arc' },
  unknown: { adapter: 'Microsoft Basic Render Driver', vendorId: 0x1414, vendorProfile: 'unknown' },
};

interface ProbeOpts {
  gpu: Gpu;
  vramGb: number;
  hz?: number;
  cores?: number;
  dxr?: string;
  totalRamMb?: number;
}

/** DXGI reports a little under the marketed size (WDDM reservation): 8 GB -> 8132 MB. */
const dxgiVramMb = (gb: number) => (gb > 0 ? gb * 1024 - 60 : 0);

function probe({ gpu, vramGb, hz = 60, cores = 8, dxr = '1.1', totalRamMb = 0 }: ProbeOpts): AutoDetectProbe {
  const vramMb = dxgiVramMb(vramGb);
  const hardware = {
    adapter_name: gpu.adapter,
    vendor_id: gpu.vendorId,
    vendor_profile: gpu.vendorProfile,
    dedicated_vram_mb: vramMb,
    vram_tier: 'mid',
    d3d12_resource_binding_tier: 3,
    dxr_tier: dxr,
    shader_model: '6.6',
    display_refresh_hz: hz,
    free_disk_gb: 250.5,
    disk_space_status: 'sufficient',
    state_dir: 'NoHitch',
    probe_mode: 'real_dxgi',
    total_ram_mb: totalRamMb,
  };
  return {
    schema: 'nohitch.host_probe.v1',
    os: 'windows',
    arch: 'x86_64',
    cpu_logical_cores: cores,
    state_dir: 'NoHitch',
    state_dir_writable: true,
    cache_dir: 'NoHitch/shader-cache',
    save_dir: 'NoHitch/saves',
    cache_save_isolated: true,
    cache_save_isolation_reason: null,
    adapter_name: gpu.adapter,
    vendor_id: gpu.vendorId,
    vendor_tier: gpu.vendorProfile,
    vendor_profile: gpu.vendorProfile,
    dedicated_vram_mb: vramMb,
    vram_tier: 'mid',
    d3d12_resource_binding_tier: 3,
    dxr_tier: dxr,
    shader_model: '6.6',
    display_refresh_hz: hz,
    free_disk_gb: 250.5,
    disk_space_status: 'sufficient',
    probe_mode: 'real_dxgi',
    total_ram_mb: totalRamMb,
    hardware,
  };
}

const VRAMS = [8, 12, 16, 24];
const RAMS = [8, 16, 32];
const HZS = [60, 144, 240];
const CORES = [4, 8, 16, 32];

interface Case {
  key: string;
  gpu: Gpu;
  vramGb: number;
  ramGb: number;
  hz: number;
  cores: number;
}

const MATRIX: Case[] = [];
for (const [key, gpu] of Object.entries(GPUS))
  for (const vramGb of VRAMS)
    for (const ramGb of RAMS)
      for (const hz of HZS)
        for (const cores of CORES) MATRIX.push({ key, gpu, vramGb, ramGb, hz, cores });

const runCase = (c: Case) => recommendForHost(probe({ gpu: c.gpu, vramGb: c.vramGb, hz: c.hz, cores: c.cores }), c.ramGb);
const runTuner = (c: Case): HardwareProfileRecommendation =>
  recommendHardwareProfile({
    vendor: c.gpu.vendorId,
    gpuName: c.gpu.adapter,
    vramGb: c.vramGb,
    ramGb: c.ramGb,
    logicalCores: c.cores,
    displayHz: c.hz,
    dxrTier: 1.1,
  });

// Independent statement of the wiring rules from the Runtime contract.
function expectedUpscaler(t: HardwareProfileRecommendation): string {
  if (/^DLSS SR/.test(t.upscalerMode)) return 'dlss_sr';
  if (/^FSR/.test(t.upscalerMode)) return 'fsr';
  if (/^XeSS/.test(t.upscalerMode)) return 'fsr'; // no Runtime XeSS path: xess -> fsr
  if (/^Native/.test(t.upscalerMode)) return 'native';
  throw new Error(`unmapped tuner upscaler ${t.upscalerMode}`);
}
function expectedQuality(t: HardwareProfileRecommendation): string {
  if (/^Native/.test(t.upscalerMode)) return 'Native AA';
  if (/\bQuality\b/.test(t.upscalerMode)) return 'Quality';
  if (/\bBalanced\b/.test(t.upscalerMode)) return 'Balanced';
  if (/\bPerformance\b/.test(t.upscalerMode)) return 'Performance';
  throw new Error(`unmapped tuner tier ${t.upscalerMode}`);
}
function expectedPresent(t: HardwareProfileRecommendation): string {
  if (t.frameGenEnabled) return 'frame_gen_dlss_g';
  return t.presentMode === 'vrr-tearing-qpc' ? 'tearing_vrr' : 'vsync';
}

describe('Auto-Detect engine (recommendForHost)', () => {
  it('matrix covers every GPU family x VRAM x RAM x refresh x cores', () => {
    expect(MATRIX.length).toBe(10 * 4 * 3 * 3 * 4);
  });

  it('(1) parity: agrees with tools/autoTune.mjs on every shared wired field', () => {
    for (const c of MATRIX) {
      const app = runCase(c);
      const t = runTuner(c);
      const tag = JSON.stringify({ ...c, gpu: c.gpu.adapter });
      const fallback = t.profileId.startsWith('fallback-');
      expect(app.profile.upscalerMode, tag).toBe(expectedUpscaler(t));
      expect(app.overrides['upscaler-quality'], tag).toBe(expectedQuality(t));
      expect(app.profile.presentMode, tag).toBe(expectedPresent(t));
      expect(app.profile.compileWorkersCap, tag).toBe(t.compileWorkersCap);
      expect(app.profile.subrenderWorkers, tag).toBe(t.subrenderWorkers);
      expect(app.profile.commitReserveGb, tag).toBe(t.commitReserveGb);
      expect(app.profile.vramShieldEnabled, tag).toBe(t.vramShieldEnabled);
      // The safe profile deliberately runs at 60 fps (or the display rate if lower), not the tuner's 30.
      expect(app.profile.targetFps, tag).toBe(fallback ? Math.min(60, c.hz) : t.targetFps);
      expect(app.vendor, tag).toBe(fallback ? 'unknown' : c.gpu.vendorProfile);
    }
  });

  it('(2) every recommended value is inside the Runtime ranges', () => {
    for (const c of MATRIX) {
      const { profile, overrides } = runCase(c);
      expect(profile.id).toBe('auto-detected');
      expect(profile.name).toBe('Auto-Detected');
      expect(Number.isInteger(profile.compileWorkersCap)).toBe(true);
      expect(profile.compileWorkersCap).toBeGreaterThanOrEqual(1);
      expect(profile.compileWorkersCap).toBeLessThanOrEqual(24);
      expect(Number.isInteger(profile.targetFps)).toBe(true);
      expect(profile.targetFps).toBeGreaterThanOrEqual(1);
      expect(profile.targetFps).toBeLessThanOrEqual(1000);
      expect(profile.targetFrameMs).toBe(Math.round((1000 / profile.targetFps) * 100) / 100);
      expect(['native', 'dlss_sr', 'fsr']).toContain(profile.upscalerMode);
      expect(['frame_gen_dlss_g', 'tearing_vrr', 'vsync']).toContain(profile.presentMode);
      expect(UPSCALER_QUALITY_OPTIONS).toContain(overrides['upscaler-quality']);
      expect(Number.isInteger(profile.subrenderWorkers)).toBe(true);
      expect(profile.subrenderWorkers).toBeGreaterThanOrEqual(5);
      expect(profile.subrenderWorkers).toBeLessThanOrEqual(8);
    }
  });

  it('(3) never xess or dlss_rr; frame gen only on NVIDIA with dlss_sr or fsr upscaling', () => {
    let frameGenSeen = 0;
    for (const c of MATRIX) {
      const r = runCase(c);
      expect(['xess', 'dlss_rr']).not.toContain(r.profile.upscalerMode);
      if (r.profile.presentMode === 'frame_gen_dlss_g') {
        frameGenSeen++;
        expect(r.vendor).toBe('nvidia-rtx');
        expect(['dlss_sr', 'fsr']).toContain(r.profile.upscalerMode);
      }
      if (r.vendor !== 'nvidia-rtx') expect(r.profile.upscalerMode).not.toBe('dlss_sr');
      if (r.profile.upscalerMode === 'native') expect(r.overrides['upscaler-quality']).toBe('Native AA');
    }
    expect(frameGenSeen).toBeGreaterThan(0); // RTX 40/50 at 144/240 Hz
    const arc = recommendForHost(probe({ gpu: GPUS.arcB, vramGb: 12, hz: 144 }), 32);
    expect(arc.profile.upscalerMode).toBe('fsr');
    expect(arc.notWired.join(' ')).toMatch(/XeSS/);
  });

  it('(4) unknown, integrated or missing GPU gives the safe profile and says detection failed', () => {
    const fallbackProbe = probe({ gpu: { adapter: 'Unknown GPU Adapter', vendorId: 0, vendorProfile: 'unknown' }, vramGb: 0 });
    fallbackProbe.probe_mode = 'fallback';
    const cases: Array<[AutoDetectProbe | null | undefined, number]> = [
      [probe({ gpu: GPUS.unknown, vramGb: 0, hz: 144, cores: 16 }), 60],
      [probe({ gpu: { adapter: 'Intel(R) UHD Graphics 770', vendorId: 0x8086, vendorProfile: 'intel-arc' }, vramGb: 0, hz: 50 }), 50],
      [probe({ gpu: { adapter: 'AMD Radeon(TM) 780M Graphics', vendorId: 0x1002, vendorProfile: 'amd-rdna' }, vramGb: 0.5, hz: 120 }), 60],
      [fallbackProbe, 60],
      [null, 60],
      [undefined, 60],
    ];
    for (const [p, fps] of cases) {
      const r = recommendForHost(p, 16);
      const tag = p ? p.adapter_name : String(p);
      expect(r.vendor, tag).toBe('unknown');
      expect(r.profile.upscalerMode, tag).toBe('native');
      expect(r.overrides['upscaler-quality'], tag).toBe('Native AA');
      expect(r.profile.presentMode, tag).not.toBe('frame_gen_dlss_g');
      expect(r.profile.targetFps, tag).toBe(fps);
      expect(r.profile.compileWorkersCap, tag).toBeLessThanOrEqual(4);
      expect(r.profile.subrenderWorkers, tag).toBeGreaterThanOrEqual(5);
      expect(r.profile.subrenderWorkers, tag).toBeLessThanOrEqual(8);
      expect(r.reasons[0], tag).toMatch(/detection failed/i);
      expect(r.hardwareSummary, tag).toMatch(/not detected|integrated|unknown/i);
    }
  });

  it('(5) one plain-English reason per wired setting, in a fixed order', () => {
    expect(AUTO_DETECT_REASON_LABELS).toEqual([
      'Upscaler',
      'Upscaler quality',
      'Frame generation',
      'Target FPS',
      'Compile workers',
      'Sub-render workers',
    ]);
    for (const c of MATRIX.filter((_, i) => i % 7 === 0)) {
      const r = runCase(c);
      expect(r.reasons).toHaveLength(AUTO_DETECT_REASON_LABELS.length);
      r.reasons.forEach((line, i) => {
        expect(line.startsWith(`${AUTO_DETECT_REASON_LABELS[i]}: `)).toBe(true);
        expect(line.length).toBeGreaterThan(30);
      });
      expect(r.reasons[3]).toContain(`${r.profile.targetFps} FPS`);
      expect(r.reasons[4]).toContain(`${r.profile.compileWorkersCap}`);
      expect(r.reasons[5]).toContain(`${r.profile.subrenderWorkers}`);
    }
  });

  it('lists tuner advice the Runtime cannot use yet', () => {
    const r = recommendForHost(probe({ gpu: GPUS.rdna2, vramGb: 8, hz: 60 }), 16);
    const text = r.notWired.join(' ');
    expect(text).toMatch(/commit reserve/i);
    expect(text).toMatch(/VRAM Budget Shield/);
    expect(text).toMatch(/descriptor heap/i);
    for (const line of r.notWired) expect(line).not.toMatch(/DRED.*\bon\b/i);
  });

  it('reads system RAM from total_ram_mb when no ramGb is passed, and says so when it is missing', () => {
    const p32 = probe({ gpu: GPUS.rtx30, vramGb: 8, hz: 144, cores: 16, totalRamMb: 32 * 1024 - 300 });
    const withRam = recommendForHost(p32);
    expect(withRam.profile.compileWorkersCap).toBe(8); // not the low-RAM cap of 4
    expect(withRam.hardwareSummary).toMatch(/32 GB RAM/);

    const noRam = recommendForHost(probe({ gpu: GPUS.rtx30, vramGb: 8, hz: 144, cores: 16 }));
    expect(noRam.profile.compileWorkersCap).toBe(4); // assumed 16 GB: low-RAM cap
    expect(noRam.hardwareSummary).toMatch(/RAM not detected/);
    expect(noRam.reasons[4]).toMatch(/RAM was not detected/);

    const override = recommendForHost(p32, 8);
    expect(override.profile.compileWorkersCap).toBe(4);
  });

  it('parses the probe dxr_tier string for NVIDIA cards whose generation is not in the name', () => {
    const gpu = { adapter: 'NVIDIA Graphics Device', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' };
    expect(recommendForHost(probe({ gpu, vramGb: 12, dxr: '1.1' }), 32).profile.upscalerMode).toBe('dlss_sr');
    expect(recommendForHost(probe({ gpu, vramGb: 12, dxr: 'None' }), 32).profile.upscalerMode).toBe('fsr');
  });

  it('summarises the detected hardware in one line', () => {
    const r = recommendForHost(probe({ gpu: GPUS.rtx40, vramGb: 12, hz: 144, cores: 16 }), 32);
    expect(r.vendor).toBe('nvidia-rtx');
    expect(r.hardwareSummary).toContain('NVIDIA GeForce RTX 4070 SUPER');
    expect(r.hardwareSummary).toMatch(/12 GB VRAM/);
    expect(r.hardwareSummary).toMatch(/16 logical cores/);
    expect(r.hardwareSummary).toMatch(/144 Hz/);
    expect(r.profile.presentMode).toBe('frame_gen_dlss_g');
    expect(r.profile.upscalerMode).toBe('dlss_sr');
    expect(r.overrides['upscaler-quality']).toBe('Quality');
  });

  it('is pure: same probe gives the same result and the probe is not changed', () => {
    const p = probe({ gpu: GPUS.rdna3, vramGb: 16, hz: 144, cores: 16 });
    const copy = structuredClone(p);
    expect(recommendForHost(p, 32)).toEqual(recommendForHost(p, 32));
    expect(p).toEqual(copy);
  });
});
