import { describe, expect, it, vi } from 'vitest';
import profileData from '../../tools/hardwareProfiles.json';
import { recommendHardwareProfile } from '../../tools/autoTune.mjs';
import type { HardwareProfileRecommendation } from '../../tools/autoTuneCore.mjs';
import {
  AUTO_DETECT_REASON_LABELS,
  UPSCALER_QUALITY_OPTIONS,
  recommendForHost,
  type AutoDetectBias,
  type AutoDetectOptions,
  type AutoDetectProbe,
  type AutoDetectSettingId,
  type VrrAnswer,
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
/** DLSS needs NVIDIA's DLSS model, one of NVIDIA's files: without them, FSR upscales. */
function expectedUpscaler(t: HardwareProfileRecommendation, files = false): string {
  if (/^DLSS SR/.test(t.upscalerMode)) return files ? 'dlss_sr' : 'fsr';
  if (/^FSR/.test(t.upscalerMode)) return 'fsr';
  if (/^XeSS/.test(t.upscalerMode)) return 'fsr'; // no Runtime XeSS path: xess -> fsr
  if (/^Native/.test(t.upscalerMode)) return 'native';
  throw new Error(`unmapped tuner upscaler ${t.upscalerMode}`);
}
function expectedQuality(t: HardwareProfileRecommendation): string {
  if (/^Native|\bNative AA\b/.test(t.upscalerMode)) return 'Native AA';
  if (/\bQuality\b/.test(t.upscalerMode)) return 'Quality';
  if (/\bBalanced\b/.test(t.upscalerMode)) return 'Balanced';
  if (/\bPerformance\b/.test(t.upscalerMode)) return 'Performance';
  throw new Error(`unmapped tuner tier ${t.upscalerMode}`);
}
/** FSR generates one frame to each of the title's (2x). */
const FSR_MULTIPLIER = 2;
/**
 * The owner's rule: DLSS frame generation on RTX 40 and 50 cards once NVIDIA's files are there,
 * FSR's for everyone else; off on the safe profile, with the quality bias, or when the frame rate
 * before generation would be under the minimum.
 */
function expectedGenerator(t: HardwareProfileRecommendation, files = false): 'dlss' | 'fsr' | null {
  if (t.profileId.startsWith('fallback-') || t.bias === 'quality') return null;
  if (t.frameGenEnabled && files) return 'dlss';
  return Math.floor(t.outputFpsCap / FSR_MULTIPLIER) >= profileData.thresholds.frameGenMinBaseFps ? 'fsr' : null;
}
function expectedPresent(t: HardwareProfileRecommendation, files = false): string {
  const g = expectedGenerator(t, files);
  if (g === 'dlss') return 'frame_gen_dlss_g';
  if (g === 'fsr') return 'frame_gen_fsr';
  return t.presentMode === 'vrr-tearing-qpc' ? 'tearing_vrr' : 'vsync';
}
/** The title's own rate: before generation when frames are generated, else the cap. */
function expectedTargetFps(t: HardwareProfileRecommendation, files = false): number {
  const g = expectedGenerator(t, files);
  if (g === 'dlss') return t.targetFps;
  if (g === 'fsr') return Math.floor(t.outputFpsCap / FSR_MULTIPLIER);
  return t.outputFpsCap;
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
      // One rule for both: the Deck has no frame-rate override of its own, the safe fallback included.
      expect(app.profile.targetFps, tag).toBe(expectedTargetFps(t));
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
      expect(['frame_gen_dlss_g', 'frame_gen_fsr', 'tearing_vrr', 'vsync']).toContain(profile.presentMode);
      expect(UPSCALER_QUALITY_OPTIONS).toContain(overrides['upscaler-quality']);
      expect(Number.isInteger(profile.subrenderWorkers)).toBe(true);
      expect(profile.subrenderWorkers).toBeGreaterThanOrEqual(5);
      expect(profile.subrenderWorkers).toBeLessThanOrEqual(8);
    }
  });

  it('(3) never xess or dlss_rr; frame gen only with dlss_sr or fsr upscaling, DLSS frame gen only on NVIDIA', () => {
    let frameGenSeen = 0;
    let dlssSeen = 0;
    for (const c of MATRIX) {
      const r = runCase(c);
      const withFiles = recommendForHost(probe({ gpu: c.gpu, vramGb: c.vramGb, hz: c.hz, cores: c.cores }), {
        ramGb: c.ramGb,
        nvidiaFrameGenFiles: true,
      });
      expect(['xess', 'dlss_rr']).not.toContain(r.profile.upscalerMode);
      // Without NVIDIA's files there is no DLSS frame generation at all.
      expect(r.profile.presentMode).not.toBe('frame_gen_dlss_g');
      for (const x of [r, withFiles]) {
        if (x.profile.presentMode === 'frame_gen_dlss_g' || x.profile.presentMode === 'frame_gen_fsr') {
          frameGenSeen++;
          expect(['dlss_sr', 'fsr']).toContain(x.profile.upscalerMode);
        }
        if (x.profile.presentMode === 'frame_gen_dlss_g') {
          dlssSeen++;
          expect(x.vendor).toBe('nvidia-rtx');
        }
      }
      if (r.vendor !== 'nvidia-rtx') expect(r.profile.upscalerMode).not.toBe('dlss_sr');
      if (r.profile.upscalerMode === 'native') expect(r.overrides['upscaler-quality']).toBe('Native AA');
    }
    expect(frameGenSeen).toBeGreaterThan(0);
    expect(dlssSeen).toBeGreaterThan(0); // RTX 40/50 at 144/240 Hz with NVIDIA's files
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
      expect(['frame_gen_dlss_g', 'frame_gen_fsr'], tag).not.toContain(r.profile.presentMode);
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
      'NVIDIA Reflex',
      'Anisotropic filtering',
      'Texture detail',
      'Target FPS',
      'CPU core placement',
      'Compile workers',
      'Commit reserve',
      'Pipeline pre-warm',
      'Sub-render workers',
      'DRED',
    ]);
    for (const c of MATRIX.filter((_, i) => i % 7 === 0)) {
      const r = runCase(c);
      expect(r.reasons).toHaveLength(AUTO_DETECT_REASON_LABELS.length);
      r.reasons.forEach((line, i) => {
        expect(line.startsWith(`${AUTO_DETECT_REASON_LABELS[i]}: `)).toBe(true);
        expect(line.length).toBeGreaterThan(30);
      });
      expect(r.settings['target-fps'].reason).toContain(`${r.profile.targetFps} FPS`);
      expect(r.settings['compile-workers'].reason).toContain(`${r.profile.compileWorkersCap}`);
      expect(r.settings['commit-reserve'].reason).toContain(`${r.profile.commitReserveGb} GB`);
      expect(r.settings['prewarm-mode'].reason).toMatch(/^Pipeline pre-warm: Smart Pre-warm/);
      expect(r.settings['subrender-workers'].reason).toContain(`${r.profile.subrenderWorkers}`);
      expect(r.settings.dred.reason).toMatch(/^DRED: off/);
    }
  });

  it('lists tuner advice the Runtime cannot use yet (commit reserve is now wired)', () => {
    const r = recommendForHost(probe({ gpu: GPUS.rdna2, vramGb: 8, hz: 60 }), 16);
    const text = r.notWired.join(' ');
    expect(text).not.toMatch(/commit reserve/i);
    expect(text).toMatch(/VRAM Budget Shield/);
    expect(text).toMatch(/descriptor heap/i);
    for (const line of r.notWired) expect(line).not.toMatch(/DRED.*\bon\b/i);
  });

  it('reads system RAM from total_ram_mb when no ramGb is passed, and says so when it is missing', () => {
    const p32 = probe({ gpu: GPUS.rtx30, vramGb: 8, hz: 144, cores: 16, totalRamMb: 32 * 1024 - 300 });
    const withRam = recommendForHost(p32);
    expect(withRam.profile.compileWorkersCap).toBe(12); // not the low-RAM cap of 4
    expect(withRam.profile.commitReserveGb).toBe(4);
    expect(withRam.settings['commit-reserve'].certainty).toBe('certain');
    expect(withRam.hardwareSummary).toMatch(/32 GB RAM/);

    const p16 = probe({ gpu: GPUS.rtx30, vramGb: 8, hz: 144, cores: 16, totalRamMb: 16 * 1024 });
    const ram16 = recommendForHost(p16);
    expect(ram16.profile.commitReserveGb).toBe(6);
    expect(ram16.settings['commit-reserve'].certainty).toBe('certain');

    const noRam = recommendForHost(probe({ gpu: GPUS.rtx30, vramGb: 8, hz: 144, cores: 16 }));
    expect(noRam.profile.compileWorkersCap).toBe(4); // assumed 16 GB: low-RAM cap
    expect(noRam.profile.commitReserveGb).toBe(6);
    expect(noRam.settings['commit-reserve'].certainty).toBe('estimate');
    expect(noRam.hardwareSummary).toMatch(/RAM not detected/);
    expect(noRam.settings['compile-workers'].reason).toMatch(/RAM was not detected/);
    expect(noRam.settings['commit-reserve'].reason).toMatch(/RAM was not detected/);

    const override = recommendForHost(p32, 8);
    expect(override.profile.compileWorkersCap).toBe(4);
    expect(override.profile.commitReserveGb).toBe(6);
    expect(override.settings['commit-reserve'].certainty).toBe('certain');
  });

  it('parses the probe dxr_tier string for NVIDIA cards whose generation is not in the name', () => {
    const gpu = { adapter: 'NVIDIA Graphics Device', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' };
    expect(recommendForHost(probe({ gpu, vramGb: 12, dxr: '1.1' }), { ramGb: 32, nvidiaFrameGenFiles: true }).profile.upscalerMode).toBe('dlss_sr');
    expect(recommendForHost(probe({ gpu, vramGb: 12, dxr: 'None' }), 32).profile.upscalerMode).toBe('fsr');
  });

  it('summarises the detected hardware in one line', () => {
    const r = recommendForHost(probe({ gpu: GPUS.rtx40, vramGb: 12, hz: 144, cores: 16 }), {
      ramGb: 32,
      nvidiaFrameGenFiles: true,
    });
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

// ---------- Bias, VRR answer, certainty tags ----------

const EXAMPLE_4070: Gpu = { adapter: 'Example RTX 4070', vendorId: 0x10de, vendorProfile: 'nvidia-rtx' };
const example = (hz: number, options?: number | AutoDetectOptions, gpu = EXAMPLE_4070) =>
  recommendForHost(probe({ gpu, vramGb: 12, hz, cores: 16 }), options);
/** The same with NVIDIA's frame generation files in place. */
const exampleFiles = (hz: number, options: AutoDetectOptions = {}, gpu = EXAMPLE_4070) =>
  example(hz, { ...options, nvidiaFrameGenFiles: true }, gpu);

const BIASES: AutoDetectBias[] = ['performance', 'balanced', 'quality'];
const VRRS: VrrAnswer[] = ['yes', 'no', 'unsure'];
const SETTING_IDS: AutoDetectSettingId[] = [
  'upscaler',
  'upscaler-quality',
  'frame-generation',
  'reflex',
  'anisotropy',
  'texture-detail',
  'target-fps',
  'cores',
  'compile-workers',
  'commit-reserve',
  'prewarm-mode',
  'subrender-workers',
  'dred',
];

interface Choice {
  c: Case;
  bias: AutoDetectBias;
  vrr: VrrAnswer;
}

const CHOICES: Choice[] = [];
for (const [key, gpu] of Object.entries(GPUS))
  for (const vramGb of [8, 12])
    for (const ramGb of [16, 32])
      for (const hz of [59, 60, 120, 144, 240])
        for (const cores of [8, 16])
          for (const bias of BIASES)
            for (const vrr of VRRS) CHOICES.push({ c: { key, gpu, vramGb, ramGb, hz, cores }, bias, vrr });

const runChoice = ({ c, bias, vrr }: Choice, files = true) =>
  recommendForHost(probe({ gpu: c.gpu, vramGb: c.vramGb, hz: c.hz, cores: c.cores }), {
    ramGb: c.ramGb,
    bias,
    vrr,
    nvidiaFrameGenFiles: files,
  });

describe('Auto-Detect choices (bias and VRR)', () => {
  it('parity: Deck and core agree on every wired value for probes x bias x VRR', () => {
    expect(CHOICES.length).toBe(10 * 2 * 2 * 5 * 2 * 3 * 3);
    for (const choice of CHOICES) {
      const { c, bias, vrr } = choice;
      const app = runChoice(choice);
      const t = recommendHardwareProfile({
        vendor: c.gpu.vendorId, gpuName: c.gpu.adapter, vramGb: c.vramGb, ramGb: c.ramGb,
        logicalCores: c.cores, displayHz: c.hz, dxrTier: 1.1, bias, vrr,
      });
      const tag = JSON.stringify({ ...c, gpu: c.gpu.adapter, bias, vrr });
      const generator = expectedGenerator(t, true);
      expect(app.profile.presentMode === 'frame_gen_dlss_g', tag).toBe(generator === 'dlss');
      expect(app.profile.presentMode, tag).toBe(expectedPresent(t, true));
      expect(app.profile.targetFps, tag).toBe(expectedTargetFps(t, true));
      // Without NVIDIA's files the same PC gets FSR's frame generation wherever it would get DLSS's.
      const bare = runChoice(choice, false);
      expect(bare.profile.presentMode, tag).toBe(expectedPresent(t, false));
      expect(bare.profile.targetFps, tag).toBe(expectedTargetFps(t, false));
      expect(bare.profile.upscalerMode, tag).toBe(expectedUpscaler(t, false));
      expect(app.profile.compileWorkersCap, tag).toBe(t.compileWorkersCap);
      expect(app.profile.subrenderWorkers, tag).toBe(t.subrenderWorkers);
      expect(app.profile.upscalerMode, tag).toBe(expectedUpscaler(t, true));
      expect(app.overrides['upscaler-quality'], tag).toBe(expectedQuality(t));
      expect(app.overrides['shader-prewarm'], tag).toBe('Smart Pre-warm');
      expect(app.profile.commitReserveGb, tag).toBe(t.commitReserveGb);
      expect(Object.fromEntries(SETTING_IDS.map((id) => [id, app.settings[id].certainty])), tag).toEqual({
        upscaler: t.certainty.upscaler,
        'upscaler-quality': t.certainty.upscalerQuality,
        // Only the safe profile settles frame generation; otherwise the display and the aim decide.
        'frame-generation': t.profileId.startsWith('fallback-') ? 'certain' : 'estimate',
        reflex: t.certainty.reflex,
        anisotropy: t.certainty.anisotropy,
        'texture-detail': t.certainty.textureDetail,
        'target-fps': generator ? 'estimate' : t.certainty.targetFps,
        cores: t.certainty.cores,
        'compile-workers': t.certainty.compileWorkers,
        'commit-reserve': t.certainty.commitReserve,
        'prewarm-mode': t.certainty.prewarmMode,
        'subrender-workers': t.certainty.subrenderWorkers,
        dred: t.certainty.dred,
      });
      // Runtime limits hold for every choice.
      expect(app.profile.targetFps, tag).toBeGreaterThanOrEqual(1);
      expect(app.profile.targetFps, tag).toBeLessThanOrEqual(1000);
      expect(['native', 'dlss_sr', 'fsr'], tag).toContain(app.profile.upscalerMode);
      if (app.profile.presentMode === 'frame_gen_dlss_g') expect(app.vendor, tag).toBe('nvidia-rtx');
      if (generator) expect(app.profile.upscalerMode, tag).not.toBe('native');
    }
  });

  it('every setting has one plain sentence starting "<label>: <value>", listed in label order', () => {
    for (const choice of CHOICES.filter((_, i) => i % 11 === 0)) {
      const r = runChoice(choice);
      const tag = JSON.stringify({ ...choice.c, gpu: choice.c.gpu.adapter, bias: choice.bias, vrr: choice.vrr });
      expect(Object.keys(r.settings).sort(), tag).toEqual([...SETTING_IDS].sort());
      expect(r.reasons, tag).toEqual(SETTING_IDS.map((id) => r.settings[id].reason));
      r.reasons.forEach((line, i) => {
        expect(line.startsWith(`${AUTO_DETECT_REASON_LABELS[i]}: `), line).toBe(true);
        expect(line, tag).toMatch(/\.$/);
        expect(line, tag).not.toMatch(/[.!?]\s+[A-Z]/); // one sentence
        expect(line, tag).not.toMatch(/\bcertain|\bestimate/i); // the UI shows the tag
      });
      const fg = ({ frame_gen_dlss_g: 'DLSS', frame_gen_fsr: 'FSR' } as Record<string, string>)[r.profile.presentMode];
      const upscaler = { dlss_sr: 'DLSS Super Resolution', fsr: 'FSR', native: "Off (the title's own)" }[
        r.profile.upscalerMode as 'dlss_sr' | 'fsr' | 'native'
      ];
      const starts: Record<AutoDetectSettingId, string> = {
        upscaler: `Upscaler: ${upscaler}`,
        'upscaler-quality': `Upscaler quality: ${r.overrides['upscaler-quality']} (`,
        'frame-generation': fg ? `Frame generation: ${fg} Frame Generation 2x on` : 'Frame generation: off',
        reflex: `NVIDIA Reflex: ${r.overrides['nvidia-reflex']}`,
        anisotropy: `Anisotropic filtering: ${r.overrides.anisotropy}`,
        'texture-detail': `Texture detail: ${r.overrides['texture-detail']}`,
        'target-fps': `Target FPS: ${r.profile.targetFps} FPS (`,
        cores: `CPU core placement: ${r.overrides['cpu-cores']}`,
        'compile-workers': `Compile workers: ${r.profile.compileWorkersCap},`,
        'commit-reserve': `Commit reserve: ${r.profile.commitReserveGb} GB,`,
        'prewarm-mode': 'Pipeline pre-warm: Smart Pre-warm,',
        'subrender-workers': `Sub-render workers: ${r.profile.subrenderWorkers},`,
        dred: 'DRED: off',
      };
      for (const id of SETTING_IDS) expect(r.settings[id].reason.startsWith(starts[id]), `${r.settings[id].reason} :: ${tag}`).toBe(true);
    }
  });

  it('120 Hz with VRR yes or unsure: no Frame Generation, target 117', () => {
    for (const vrr of ['yes', 'unsure'] as const) {
      const r = exampleFiles(120, { ramGb: 32, vrr });
      expect(['frame_gen_dlss_g', 'frame_gen_fsr']).not.toContain(r.profile.presentMode);
      expect(r.profile.targetFps).toBe(117);
      expect(r.settings['frame-generation'].reason).toMatch(/58 FPS before generation, under the 60/);
      expect(r.settings['frame-generation'].certainty).toBe('estimate');
    }
  });

  it('120 Hz with VRR off: Frame Generation on, the game targets 60', () => {
    const r = exampleFiles(120, { ramGb: 32, vrr: 'no' });
    expect(r.profile.presentMode).toBe('frame_gen_dlss_g');
    expect(r.profile.targetFps).toBe(60);
    expect(r.settings['target-fps'].reason).toContain('the game runs at 60 and Frame Generation shows about 120 on the 120 Hz display');
    expect(r.settings['target-fps'].certainty).toBe('estimate');
    // NVIDIA Reflex is now wired directly as LARP_REFLEX (On + Boost with DLSS Frame Gen).
    expect(r.overrides['nvidia-reflex']).toBe('On + Boost');
    expect(r.notWired.join(' ')).not.toMatch(/Reflex|VRR/);
  });

  it('144 Hz with VRR unsure: Frame Generation on, the game targets 70', () => {
    const r = exampleFiles(144, { ramGb: 32 });
    expect(r.profile.presentMode).toBe('frame_gen_dlss_g');
    expect(r.profile.targetFps).toBe(70);
    expect(r.profile.targetFrameMs).toBe(14.29);
    expect(r.settings['target-fps'].reason).toContain('the game runs at 70 and Frame Generation shows about 140 on the 144 Hz display');
  });

  it('bias moves the upscaler quality and quality turns Frame Generation off', () => {
    const sharp = exampleFiles(144, { ramGb: 32, bias: 'quality' });
    expect(sharp.overrides['upscaler-quality']).toBe('Native AA');
    expect(sharp.profile.upscalerMode).toBe('dlss_sr'); // still on: anti-aliasing at full resolution
    expect(['frame_gen_dlss_g', 'frame_gen_fsr']).not.toContain(sharp.profile.presentMode);
    expect(sharp.profile.targetFps).toBe(141);
    expect(sharp.settings['upscaler-quality'].reason).toMatch(/you asked for quality/);
    expect(sharp.settings['frame-generation'].reason).toMatch(/you asked for quality/);
    const fast = example(144, { ramGb: 32, bias: 'performance' });
    expect(fast.overrides['upscaler-quality']).toBe('Balanced');
    expect(fast.settings['upscaler-quality'].reason).toMatch(/you asked for performance/);
  });

  it('a bare number still means RAM; unknown bias or VRR values fall back to the defaults', () => {
    expect(example(144, 8)).toEqual(example(144, { ramGb: 8 }));
    expect(example(144, 8).profile.compileWorkersCap).toBe(4);
    expect(example(144, 32).profile.compileWorkersCap).toBe(12);
    const junk = { ramGb: 32, bias: 'ultra', vrr: 'maybe' } as unknown as AutoDetectOptions;
    expect(example(144, junk)).toEqual(example(144, { ramGb: 32, bias: 'balanced', vrr: 'unsure' }));
    expect(recommendForHost(null, { bias: 'quality', vrr: 'no' }).profile.targetFps).toBe(60);
  });

  it('always turns DRED off', () => {
    for (const r of [example(144), recommendForHost(null)]) {
      expect(r.overrides['dred-mode']).toBe('Off');
      expect(r.settings.dred).toEqual({
        certainty: 'certain',
        reason: expect.stringMatching(/^DRED: off, .*few percent.*diagnosing GPU crashes\.$/),
      });
    }
  });

  it('treats probe_mode fallback or 0 Hz refresh as undetected so target-fps certainty is estimate', () => {
    const fallbackProbe: AutoDetectProbe = {
      adapter_name: 'Unknown GPU Adapter',
      vendor_id: 0,
      vendor_profile: 'unknown',
      dedicated_vram_mb: 0,
      dxr_tier: 'None',
      cpu_logical_cores: 8,
      display_refresh_hz: 60,
      probe_mode: 'fallback',
      total_ram_mb: 16384,
    };
    const r = recommendForHost(fallbackProbe, { vrr: 'no' });
    expect(r.profile.targetFps).toBe(60);
    expect(r.settings['target-fps'].certainty).toBe('estimate');
    // The Detected line says the rate was assumed, not read.
    expect(r.hardwareSummary).toContain('display rate not detected (60 Hz assumed)');
    expect(recommendForHost({ ...fallbackProbe, probe_mode: 'real_dxgi', display_refresh_hz: 0 }).hardwareSummary).toContain('not detected');
    expect(recommendForHost({ ...fallbackProbe, probe_mode: 'real_dxgi', display_refresh_hz: 144 }).hardwareSummary).toContain('144 Hz display');

    const nestedFallback: AutoDetectProbe = {
      ...fallbackProbe,
      probe_mode: undefined,
      hardware: { probe_mode: 'fallback', total_ram_mb: 16384 },
    };
    expect(recommendForHost(nestedFallback, { vrr: 'no' }).settings['target-fps'].certainty).toBe('estimate');

    const undetectedRefresh = probe({ gpu: EXAMPLE_4070, vramGb: 12, hz: 0, cores: 16 });
    const rNoHz = recommendForHost(undetectedRefresh, { ramGb: 32, vrr: 'no' });
    expect(rNoHz.profile.targetFps).toBe(60);
    expect(rNoHz.settings['target-fps'].certainty).toBe('estimate');
    expect(rNoHz.settings['target-fps'].reason).toContain('assumed 60 Hz');
  });

  it('gives the same 240 Hz VRR targetFps for 239.972 Hz and 240.000 Hz on an AMD probe', () => {
    const amdGpu: Gpu = {
      adapter: 'Example Radeon RX 7900 XT',
      vendorId: 0x1002,
      vendorProfile: 'amd-rdna',
    };
    const exact = recommendForHost(
      probe({ gpu: amdGpu, vramGb: 20, hz: 239.972, cores: 16, dxr: '1.1', totalRamMb: 32 * 1024 }),
      { vrr: 'yes' },
    );
    const whole = recommendForHost(
      probe({ gpu: amdGpu, vramGb: 20, hz: 240.0, cores: 16, dxr: '1.1', totalRamMb: 32 * 1024 }),
      { vrr: 'yes' },
    );
    // A 225 FPS cap; FSR Frame Generation is on, so the game itself runs at half of it.
    expect(exact.profile.presentMode).toBe('frame_gen_fsr');
    expect(exact.profile.targetFps).toBe(112);
    expect(exact.profile.targetFps).toBe(whole.profile.targetFps);
  });

  it('tags frame-generation as estimate on an NVIDIA card whose generation is not in the name', () => {
    const unknownGen: Gpu = {
      adapter: 'Example NVIDIA GeForce',
      vendorId: 0x10de,
      vendorProfile: 'nvidia-rtx',
    };
    for (const dxr of ['1.1', 'None']) {
      const r = recommendForHost(probe({ gpu: unknownGen, vramGb: 12, hz: 144, cores: 16, dxr }), 32);
      expect(r.settings.upscaler.certainty, `dxr ${dxr}`).toBe('estimate');
      expect(r.settings['frame-generation'].certainty, `dxr ${dxr}`).toBe('estimate');
    }
  });

  it('builds its reasons from the numbers in hardwareProfiles.json', async () => {
    const data = structuredClone(profileData) as typeof profileData;
    Object.assign(data.thresholds, {
      upscalerQualityMinVramGb: 14,
      vrrCapHeadroomFps: 7,
      frameGenMultiplier: 3,
      frameGenMinBaseFps: 40,
      compileWorkers: { coreFraction: 0.5, coresKeptFree: 4, min: 1, max: 20 },
      subrenderWorkers: [{ maxLogicalCores: 10, workers: 6 }, { workers: 7 }],
      upscalerQualityScalePercent: { 'Native AA': 100, Quality: 71, Balanced: 61, Performance: 51 },
    });
    Object.assign(data.dred, { costPercentMin: 7, costPercentMax: 9 });
    vi.resetModules();
    vi.doMock('../../tools/hardwareProfiles.json', () => ({ default: data }));
    try {
      const mocked = await import('../src/contracts/autoDetect');
      const r = mocked.recommendForHost(probe({ gpu: EXAMPLE_4070, vramGb: 12, hz: 144, cores: 16 }), {
        ramGb: 32,
        nvidiaFrameGenFiles: true,
      });
      expect(r.settings['upscaler-quality'].reason).toMatch(/61% scale.*under 14 GB/);
      expect(r.settings['frame-generation'].reason).toMatch(/3x on.*45 FPS.*at least 40/);
      expect(r.settings['target-fps'].reason).toContain('the game runs at 45 and Frame Generation shows about 135');
      expect(r.settings['compile-workers'].reason).toMatch(/^Compile workers: 8, .*50% of the 16 logical cores.*all but 4.*between 1 and 20/);
      expect(r.settings['subrender-workers'].reason).toMatch(/^Sub-render workers: 7, .*more than 10 logical cores/);
      expect(r.settings.dred.reason).toMatch(/7 to 9%/);
    } finally {
      vi.doUnmock('../../tools/hardwareProfiles.json');
      vi.resetModules();
    }
  });
});

// ---------- Which frame generator: DLSS on RTX 40/50 with NVIDIA's files, FSR for everyone else ----------

describe('Auto-Detect picks the frame generator', () => {
  it('RTX 40 with NVIDIA frame generation files: DLSS Frame Generation', () => {
    const r = exampleFiles(144, { ramGb: 32 });
    expect(r.profile.presentMode).toBe('frame_gen_dlss_g');
    expect(r.settings['frame-generation'].reason).toMatch(/^Frame generation: DLSS Frame Generation 2x on/);
  });

  it('RTX 40 without the files: FSR upscaler and FSR Frame Generation, and the reason names the download', () => {
    const r = example(144, 32);
    expect(r.profile.presentMode).toBe('frame_gen_fsr');
    // Without NVIDIA's files the Runtime has no DLSS model, so DLSS would leave the title's
    // own upscaler and frame generation would refuse to run: FSR upscales instead.
    expect(r.profile.upscalerMode).toBe('fsr');
    expect(r.settings.upscaler.reason).toMatch(/^Upscaler: FSR, because .*NVIDIA's DLSS files are not on this PC/);
    expect(r.profile.targetFps).toBe(70);
    expect(r.settings['frame-generation'].reason).toMatch(/^Frame generation: FSR Frame Generation 2x on, because/);
    expect(r.settings['frame-generation'].reason).toMatch(/Get NVIDIA frame generation files/);
    // Reflex is paired with DLSS's frame generation only.
    expect(r.notWired.join(' ')).not.toMatch(/Reflex/);
  });

  it('RTX 20 and 30 without NVIDIA files: FSR upscales; with them: DLSS Super Resolution', () => {
    for (const gpu of [GPUS.rtx20, GPUS.rtx30, GPUS.rtx40]) {
      const p = probe({ gpu, vramGb: 12, hz: 144, cores: 16 });
      const without = recommendForHost(p, { ramGb: 32 });
      expect(without.profile.upscalerMode, gpu.adapter).toBe('fsr');
      expect(without.settings.upscaler.reason, gpu.adapter).toMatch(/NVIDIA's DLSS files are not on this PC/);
      const withFiles = recommendForHost(p, { ramGb: 32, nvidiaFrameGenFiles: true });
      expect(withFiles.profile.upscalerMode, gpu.adapter).toBe('dlss_sr');
    }
  });

  it('says which NVIDIA cards can run DLSS Frame Generation', () => {
    const at = (gpu: Gpu) => recommendForHost(probe({ gpu, vramGb: 12, hz: 144, cores: 16 }), 32).dlssFrameGenCard;
    expect(at(GPUS.rtx40)).toBe(true);
    expect(at(GPUS.rtx30)).toBe(false);
    expect(at(GPUS.rtx20)).toBe(false);
    expect(at(GPUS.rdna3)).toBe(false);
    expect(recommendForHost(null, 32).dlssFrameGenCard).toBe(false);
  });

  it('AMD, Intel and RTX 30 cards get FSR Frame Generation when the display leaves room', () => {
    for (const gpu of [GPUS.rdna3, GPUS.arcB, GPUS.rtx30]) {
      const r = recommendForHost(probe({ gpu, vramGb: 12, hz: 144, cores: 16 }), { ramGb: 32, nvidiaFrameGenFiles: true });
      expect(r.profile.presentMode, gpu.adapter).toBe('frame_gen_fsr');
      expect(['fsr', 'dlss_sr'], gpu.adapter).toContain(r.profile.upscalerMode);
      expect(r.profile.targetFps, gpu.adapter).toBe(70);
      expect(r.settings['frame-generation'].reason, gpu.adapter).toMatch(/FSR Frame Generation 2x on/);
      expect(r.settings['target-fps'].reason, gpu.adapter).toContain('the game runs at 70 and Frame Generation shows about 140');
    }
  });

  it('frame generation stays off at 60 Hz, with the quality aim, and on the safe profile', () => {
    const amd60 = recommendForHost(probe({ gpu: GPUS.rdna3, vramGb: 16, hz: 60, cores: 16 }), 32);
    expect(['frame_gen_dlss_g', 'frame_gen_fsr']).not.toContain(amd60.profile.presentMode);
    expect(amd60.settings['frame-generation'].reason).toMatch(/^Frame generation: off, because .*under the 60/);
    const amdQuality = recommendForHost(probe({ gpu: GPUS.rdna3, vramGb: 16, hz: 144, cores: 16 }), { ramGb: 32, bias: 'quality' });
    expect(['frame_gen_dlss_g', 'frame_gen_fsr']).not.toContain(amdQuality.profile.presentMode);
    expect(amdQuality.settings['frame-generation'].reason).toMatch(/you asked for quality/);
    const safe = recommendForHost(null, { nvidiaFrameGenFiles: true });
    expect(['frame_gen_dlss_g', 'frame_gen_fsr']).not.toContain(safe.profile.presentMode);
    expect(safe.profile.upscalerMode).toBe('native');
  });
});
