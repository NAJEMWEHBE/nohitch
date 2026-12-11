// Auto-Detect engine: turns the backend host probe into a Runtime-safe TuningProfile.
// The decisions come from the shared tuner core in tools/ (the same code and the same
// tools/hardwareProfiles.json the Node CLI uses); this file only maps the tuner's advice
// onto the settings the Runtime accepts today and explains each one in plain English.
// Every number in a reason comes from that JSON file or from the result built on it.
import profileData from '../../../tools/hardwareProfiles.json';
import { createAutoTuner, type HardwareProfileRecommendation } from '../../../tools/autoTuneCore.mjs';
import type { HardwareVendor, TuningProfile } from './telemetry';

const tuner = createAutoTuner(profileData);

/** Shape of the backend `probe_host_environment` report (Rust `HostProbeReport`) that Auto-Detect reads. */
export interface AutoDetectProbe {
  schema?: string;
  os?: string;
  arch?: string;
  cpu_logical_cores: number;
  state_dir?: string;
  state_dir_writable?: boolean;
  cache_dir?: string;
  save_dir?: string;
  cache_save_isolated?: boolean;
  cache_save_isolation_reason?: string | null;
  adapter_name: string;
  vendor_id: number;
  vendor_tier?: string;
  vendor_profile: string;
  dedicated_vram_mb: number;
  vram_tier?: string;
  d3d12_resource_binding_tier?: number;
  /** "None" | "1.0" | "1.1" */
  dxr_tier: string;
  shader_model?: string;
  display_refresh_hz: number;
  free_disk_gb?: number;
  disk_space_status?: string;
  probe_mode?: string;
  /** Physical system RAM in MB (GlobalMemoryStatusEx); 0 or absent when unknown. */
  total_ram_mb?: number;
  hardware?: { total_ram_mb?: number; [key: string]: unknown };
}

export type AutoDetectVendor = HardwareVendor | 'unknown';

export const UPSCALER_QUALITY_OPTIONS = ['Native AA', 'Quality', 'Balanced', 'Performance'] as const;
export type UpscalerQuality = (typeof UPSCALER_QUALITY_OPTIONS)[number];
export const PREWARM_MODE_OPTIONS = ['Smart Pre-warm', 'Full Pre-warm', 'On-Demand'] as const;
export type PrewarmModeOption = (typeof PREWARM_MODE_OPTIONS)[number];

export type AutoDetectBias = 'performance' | 'balanced' | 'quality';
export type VrrAnswer = 'yes' | 'no' | 'unsure';
export type AutoDetectSettingId =
  | 'compile-workers'
  | 'commit-reserve'
  | 'prewarm-mode'
  | 'target-fps'
  | 'upscaler'
  | 'upscaler-quality'
  | 'frame-generation'
  | 'subrender-workers'
  | 'dred';
export type Certainty = 'certain' | 'estimate';

export interface AutoDetectOptions {
  ramGb?: number;
  bias?: AutoDetectBias;
  vrr?: VrrAnswer;
  /**
   * NVIDIA's frame generation files are in place (the backend's `nvidia_frame_gen_status`).
   * Without them an RTX card gets the FSR upscaler instead of DLSS (the DLSS model is one of
   * the files), and an RTX 40 or 50 card FSR's frame generation instead of DLSS's.
   */
  nvidiaFrameGenFiles?: boolean;
}

/** FSR generates one picture to each of the title's frames (2x). */
const FSR_MULTIPLIER = 2;

/** One reason line per setting, always in this order, each starting "<label>: ". */
export const AUTO_DETECT_REASON_LABELS = [
  'Upscaler',
  'Upscaler quality',
  'Frame generation',
  'Target FPS',
  'Compile workers',
  'Commit reserve',
  'Pipeline pre-warm',
  'Sub-render workers',
  'DRED',
] as const;

/** The setting behind each label above, in the same order. */
const REASON_ORDER: readonly AutoDetectSettingId[] = [
  'upscaler',
  'upscaler-quality',
  'frame-generation',
  'target-fps',
  'compile-workers',
  'commit-reserve',
  'prewarm-mode',
  'subrender-workers',
  'dred',
];

export interface AutoDetectResult {
  vendor: AutoDetectVendor;
  /**
   * The card can run DLSS Frame Generation (an NVIDIA RTX 40 or 50). NVIDIA's files bring
   * it DLSS frame generation and the DLSS upscaler; an older RTX card gains the upscaler only.
   */
  dlssFrameGenCard: boolean;
  hardwareSummary: string;
  profile: TuningProfile;
  overrides: { 'upscaler-quality': UpscalerQuality; 'shader-prewarm': PrewarmModeOption; 'dred-mode': 'Off' };
  settings: Record<AutoDetectSettingId, { reason: string; certainty: Certainty }>;
  /** The settings' reasons, in AUTO_DETECT_REASON_LABELS order. */
  reasons: string[];
  notWired: string[];
}

/** Settings ranges the Runtime accepts. */
export const RUNTIME_RANGES = {
  compileWorkers: { min: 1, max: 24 },
  commitReserveGb: { min: 1, max: 32 },
  targetFps: { min: 1, max: 1000 },
  subrenderWorkers: { min: 5, max: 8 },
} as const;

const VENDOR_KEY: Record<string, HardwareVendor> = {
  nvidia: 'nvidia-rtx',
  amd: 'amd-rdna',
  intel: 'intel-arc',
};

const T = tuner.PROFILE_DATA.thresholds as {
  upscalerQualityMinVramGb: number;
  upscalerQualityScalePercent: Record<UpscalerQuality, number>;
  dxrTierRtClass: number;
  frameGenMultiplier: number;
  frameGenMinBaseFps: number;
  lowRamMaxGb: number;
  lowRamCompileWorkersMax: number;
  compileWorkers: { coreFraction: number; coresKeptFree: number; min: number; max: number };
};
const FALLBACK = tuner.PROFILE_DATA.fallback as { targetFps: number };
const DRED = tuner.PROFILE_DATA.dred as { costPercentMin: number; costPercentMax: number };
const DEFAULTS = tuner.PROFILE_DATA.defaults;

const clampInt = (v: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, Math.round(v)));
const finitePos = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v > 0;
const fmtGb = (gb: number, snap = 0.25) => {
  const whole = Math.round(gb);
  return `${whole > 0 && Math.abs(gb - whole) <= snap ? whole : Number(gb.toFixed(1))} GB`;
};
// Windows reports physical RAM a little under the installed size (firmware and hardware
// reservations): 32 GB shows as about 31.7 GB, so RAM text rounds to the whole GB.
const fmtRam = (gb: number) => fmtGb(gb, 0.5);

function parseDxrTier(raw: unknown): number {
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw;
  if (typeof raw !== 'string') return 0;
  const n = Number.parseFloat(raw);
  return Number.isFinite(n) ? n : 0;
}

function resolveRamGb(probe: AutoDetectProbe | null | undefined, ramGb: number | undefined): number | undefined {
  if (finitePos(ramGb)) return ramGb;
  const mb = probe?.total_ram_mb ?? probe?.hardware?.total_ram_mb;
  return finitePos(mb) ? Math.round((mb / 1024) * 100) / 100 : undefined;
}

function mapUpscaler(t: HardwareProfileRecommendation): TuningProfile['upscalerMode'] {
  if (/^DLSS SR/.test(t.upscalerMode)) return 'dlss_sr';
  if (/^(FSR|XeSS)/.test(t.upscalerMode)) return 'fsr'; // the Runtime has no XeSS path: use FSR
  return 'native';
}

/**
 * Recommend Runtime settings for this PC from the backend host probe.
 * @param probe the `probe_host_environment` report, or null/undefined when it is not available
 * @param options system RAM in GB, the user's bias and their VRR answer; a bare number is the
 *   RAM. Without `ramGb`, the probe's `total_ram_mb` is used.
 */
export function recommendForHost(
  probe: AutoDetectProbe | null | undefined,
  options?: number | AutoDetectOptions,
): AutoDetectResult {
  const opts: AutoDetectOptions = typeof options === 'number' ? { ramGb: options } : (options ?? {});
  const ram = resolveRamGb(probe, opts.ramGb);
  const cores = probe && finitePos(probe.cpu_logical_cores) ? Math.floor(probe.cpu_logical_cores) : undefined;
  const probeMode = probe?.probe_mode ?? (typeof probe?.hardware?.probe_mode === 'string' ? probe.hardware.probe_mode : undefined);
  const rawHz = probeMode !== 'fallback' && probe && finitePos(probe.display_refresh_hz)
    ? probe.display_refresh_hz
    : undefined;
  const vramGb = probe && typeof probe.dedicated_vram_mb === 'number' && probe.dedicated_vram_mb >= 0
    ? probe.dedicated_vram_mb / 1024
    : undefined;
  const adapter = probe && typeof probe.adapter_name === 'string' ? probe.adapter_name.trim() : '';
  const choices = { bias: opts.bias, vrr: opts.vrr }; // the core replaces unknown values

  const t = tuner.recommendHardwareProfile(probe
    ? {
        vendor: probe.vendor_id,
        gpuName: adapter,
        vramGb,
        ramGb: ram,
        logicalCores: cores,
        displayHz: rawHz,
        dxrTier: parseDxrTier(probe.dxr_tier),
        ...choices,
      }
    : { ramGb: ram, ...choices });

  const fallback = t.profileId.startsWith('fallback-');
  const hz = t.displayHz;
  const coresUsed = cores ?? DEFAULTS.logicalCores;
  const ramText = ram !== undefined ? `${fmtRam(ram)} RAM` : 'RAM not detected';

  // ---- Wired settings ----
  const vendor: AutoDetectVendor = fallback ? 'unknown' : (VENDOR_KEY[t.vendor] ?? 'unknown');
  const nvidiaFiles = opts.nvidiaFrameGenFiles === true;
  const tunedUpscaler = fallback ? 'native' : mapUpscaler(t);
  // DLSS needs NVIDIA's DLSS model, which comes with NVIDIA's files. Without it the Runtime
  // keeps the title's own upscaler, and frame generation needs the layer's upscaler on: FSR.
  const dlssWithoutFiles = tunedUpscaler === 'dlss_sr' && !nvidiaFiles;
  const upscalerMode: TuningProfile['upscalerMode'] = dlssWithoutFiles ? 'fsr' : tunedUpscaler;
  const quality: UpscalerQuality = upscalerMode === 'native' ? 'Native AA' : t.upscalerQuality;
  // Frame generation: DLSS's on an RTX 40 or 50 card once NVIDIA's files are here, FSR's
  // everywhere else; both need an upscaler on, no quality aim, and a frame rate before
  // generation of at least the minimum. The tuner's own verdict is for DLSS's.
  const dlssCard = t.frameGenEnabled && vendor === 'nvidia-rtx';
  // The card itself can run DLSS Frame Generation (an RTX 40 or 50), whatever the display.
  const dlssFrameGenCard = !fallback && vendor === 'nvidia-rtx'
    && !['vendor', 'no-dlss', 'arch'].includes(t.frameGenBlock ?? '');
  const fsrBase = Math.floor(t.outputFpsCap / FSR_MULTIPLIER);
  let generator: 'dlss' | 'fsr' | null = null;
  if (!fallback && upscalerMode !== 'native' && t.bias !== 'quality') {
    if (dlssCard && nvidiaFiles) generator = 'dlss';
    else if (fsrBase >= T.frameGenMinBaseFps) generator = 'fsr';
  }
  const frameGen = generator !== null;
  const presentMode: TuningProfile['presentMode'] = generator === 'dlss'
    ? 'frame_gen_dlss_g'
    : generator === 'fsr'
      ? 'frame_gen_fsr'
      : !fallback && t.presentMode === 'vrr-tearing-qpc' ? 'tearing_vrr' : 'vsync';
  // The title's own rate: before generation when frames are generated, else the cap.
  const tunedFps = generator === 'dlss' ? t.targetFps : generator === 'fsr' ? fsrBase : t.outputFpsCap;
  const targetFps = clampInt(tunedFps, RUNTIME_RANGES.targetFps.min, RUNTIME_RANGES.targetFps.max);
  const targetFrameMs = Math.round((1000 / targetFps) * 100) / 100;
  const compileWorkersCap = clampInt(t.compileWorkersCap, RUNTIME_RANGES.compileWorkers.min, RUNTIME_RANGES.compileWorkers.max);
  const commitReserveGb = clampInt(t.commitReserveGb, RUNTIME_RANGES.commitReserveGb.min, RUNTIME_RANGES.commitReserveGb.max);
  const subrenderWorkers = clampInt(t.subrenderWorkers, RUNTIME_RANGES.subrenderWorkers.min, RUNTIME_RANGES.subrenderWorkers.max);

  // ---- Summary ----
  const vramText = vramGb !== undefined ? `${fmtGb(vramGb)} VRAM` : 'VRAM not detected';
  const hzText = rawHz !== undefined ? `${hz} Hz display` : `display rate not detected (${hz} Hz assumed)`;
  const rest = `${ramText}, ${coresUsed} logical cores, ${hzText}`;
  let hardwareSummary: string;
  let failure = '';
  if (!probe) {
    failure = 'no hardware probe report was available';
    hardwareSummary = `Hardware not detected (no probe report); ${rest} assumed`;
  } else if (fallback) {
    failure = t.reason.split(': safe fallback profile.')[0] || 'the GPU could not be confirmed';
    hardwareSummary = `GPU not confirmed (unknown or integrated): ${adapter || 'unnamed adapter'}, ${vramText}, ${rest}`;
  } else {
    hardwareSummary = `${adapter || t.archLabel} (${t.archLabel}), ${vramText}, ${rest}`;
  }

  // ---- Reasons: one sentence per setting ----
  const gpuName = adapter || 'the GPU';

  let upscalerReason: string;
  if (fallback) {
    upscalerReason = `Upscaler: Native (off), because GPU detection failed (${failure}), so no vendor upscaler is used on hardware we cannot confirm.`;
  } else if (dlssWithoutFiles) {
    upscalerReason = `Upscaler: FSR, because ${gpuName} (${t.archLabel}) can run DLSS Super Resolution but NVIDIA's DLSS files are not on this PC yet (getting NVIDIA's files switches it to DLSS), and FSR runs on any modern GPU.`;
  } else if (upscalerMode === 'dlss_sr' && t.arch === 'rtx-unknown') {
    upscalerReason = `Upscaler: DLSS Super Resolution, because ${gpuName} reports ray tracing tier ${T.dxrTierRtClass} or higher, which points to a GeForce RTX card although its generation is not in the name.`;
  } else if (upscalerMode === 'dlss_sr') {
    upscalerReason = `Upscaler: DLSS Super Resolution, because ${gpuName} is an NVIDIA ${t.archLabel} card with tensor cores.`;
  } else if (t.vendor === 'nvidia') {
    upscalerReason = `Upscaler: FSR, because ${gpuName} (${t.archLabel}) has no confirmed tensor cores, so DLSS stays off.`;
  } else if (t.vendor === 'intel') {
    upscalerReason = `Upscaler: FSR, because the tuner's pick for ${gpuName}, Intel XeSS, has no Runtime support yet and FSR runs on any modern GPU.`;
  } else {
    upscalerReason = `Upscaler: FSR, because it is AMD's own upscaler and ${gpuName} (${t.archLabel}) is an AMD card.`;
  }

  const scale = `renders at ${T.upscalerQualityScalePercent[quality]}% scale`;
  const minVram = T.upscalerQualityMinVramGb;
  let qualityReason: string;
  if (upscalerMode === 'native') {
    qualityReason = `Upscaler quality: ${quality} (${scale}), because no upscaler is used.`;
  } else if (quality !== t.baseUpscalerQuality) {
    const kept = quality === 'Native AA' ? ', with the upscaler kept on for anti-aliasing' : '';
    const step = t.bias === 'quality' ? 'sharper' : 'lighter';
    qualityReason = `Upscaler quality: ${quality} (${scale}${kept}), because you asked for ${t.bias}, one step ${step} than the ${t.baseUpscalerQuality} mode picked for ${vramText} (${minVram} GB or more gets Quality).`;
  } else if (quality === 'Quality') {
    qualityReason = `Upscaler quality: ${quality} (${scale}), because ${vramText} is ${minVram} GB or more, so the sharper mode fits.`;
  } else {
    qualityReason = `Upscaler quality: ${quality} (${scale}), because ${vramText} is under ${minVram} GB, so a lower internal resolution saves memory.`;
  }

  const multiplier = generator === 'dlss' ? T.frameGenMultiplier : FSR_MULTIPLIER;
  const minBase = T.frameGenMinBaseFps;
  const presentText = presentMode === 'tearing_vrr'
    ? 'frames are presented with VRR and tearing allowed'
    : 'frames are locked to vsync';
  // Why frame generation is off.
  let frameGenWhy: string;
  if (fallback) {
    frameGenWhy = 'the GPU is not confirmed';
  } else if (upscalerMode === 'native') {
    frameGenWhy = 'no upscaler is used and the Runtime generates frames only with one';
  } else if (t.bias === 'quality') {
    frameGenWhy = 'you asked for quality, so every frame on screen is a fully rendered one';
  } else {
    frameGenWhy = `the ${hz} Hz display allows a ${t.outputFpsCap} FPS cap, which would leave the game ${fsrBase} FPS before generation, under the ${minBase} it needs`;
  }
  // Why FSR's frame generation rather than DLSS's.
  let notDlssWhy: string;
  if (dlssCard) {
    notDlssWhy = `NVIDIA's DLSS frame generation files are not on this PC yet (Get NVIDIA frame generation files switches it to DLSS)`;
  } else {
    switch (t.frameGenBlock) {
      case 'vendor':
        notDlssWhy = "DLSS Frame Generation is NVIDIA-only while FSR's runs on any card";
        break;
      case 'no-dlss':
        notDlssWhy = `${t.archLabel} cannot run DLSS`;
        break;
      case 'arch':
        notDlssWhy = t.arch === 'rtx-unknown'
          ? 'the GPU generation is not in its name and only confirmed RTX 40 or RTX 50 cards get DLSS Frame Generation'
          : `${t.archLabel} is not RTX 40 or RTX 50 (DLSS Frame Generation needs Ada or Blackwell)`;
        break;
      default:
        notDlssWhy = `DLSS Frame Generation at ${T.frameGenMultiplier}x leaves too few frames before generation on this display`;
    }
  }
  const roomText = `the display leaves room for ${targetFps} FPS before generation (at least ${minBase} is needed)`;
  let frameGenReason: string;
  if (generator === 'dlss') {
    frameGenReason = `Frame generation: DLSS Frame Generation ${multiplier}x on, because ${t.archLabel} supports it and ${roomText}.`;
  } else if (generator === 'fsr') {
    frameGenReason = `Frame generation: FSR Frame Generation ${multiplier}x on, because ${notDlssWhy}, and ${roomText}.`;
  } else {
    frameGenReason = `Frame generation: off, because ${frameGenWhy}; ${presentText}.`;
  }

  const display = rawHz !== undefined && Math.round(rawHz) === hz ? `${hz} Hz` : `assumed ${hz} Hz`;
  const fpsHead = `Target FPS: ${targetFps} FPS (${targetFrameMs} ms per frame)`;
  let fpsReason: string;
  if (frameGen) {
    fpsReason = `${fpsHead}, because Frame Generation shows ${multiplier} frames for each one rendered: the game runs at ${targetFps} and Frame Generation shows about ${targetFps * multiplier} on the ${display} display.`;
  } else if (fallback) {
    fpsReason = `${fpsHead}, the safe rate while the GPU is not confirmed (${FALLBACK.targetFps}, or the display rate if lower).`;
  } else if (t.vrr === 'no') {
    fpsReason = `${fpsHead}, matching the ${display} display, which has no variable refresh rate.`;
  } else if (t.vrr === 'yes') {
    fpsReason = `${fpsHead}, ${hz - targetFps} under the ${display} refresh so variable refresh rate stays active without tearing.`;
  } else {
    fpsReason = `${fpsHead}, ${hz - targetFps} under the ${display} refresh so a variable refresh display stays in range (answer "no" to VRR if yours has none).`;
  }

  const C = T.compileWorkers;
  const coreCount = cores !== undefined ? `${coresUsed} logical cores` : `${coresUsed} logical cores assumed (not detected)`;
  const coreRule = `the smaller of ${Math.round(C.coreFraction * 100)}% of the ${coreCount} and all but ${C.coresKeptFree} of them, kept between ${C.min} and ${C.max}`;
  let compileReason: string;
  if (t.lowCommitSafeCompile) {
    const ramWhy = ram !== undefined
      ? `${fmtRam(ram)} RAM is ${T.lowRamMaxGb} GB or less`
      : `RAM was not detected, so ${DEFAULTS.ramGb} GB (the low-RAM case) is assumed`;
    compileReason = t.compileWorkersByCores > T.lowRamCompileWorkersMax
      ? `Compile workers: ${compileWorkersCap}, capped at ${T.lowRamCompileWorkersMax} because ${ramWhy}, so shader compiles cannot run the PC out of memory.`
      : `Compile workers: ${compileWorkersCap}, ${coreRule}, which is within the cap of ${T.lowRamCompileWorkersMax} that applies because ${ramWhy}.`;
  } else {
    compileReason = `Compile workers: ${compileWorkersCap}, ${coreRule}, with ${fmtRam(ram ?? DEFAULTS.ramGb)} RAM leaving room for parallel compiles.`;
  }

  let commitReserveReason: string;
  if (t.lowCommitSafeCompile) {
    const ramWhy = ram !== undefined
      ? `${fmtRam(ram)} RAM is ${T.lowRamMaxGb} GB or less`
      : `RAM was not detected, so ${DEFAULTS.ramGb} GB (the low-RAM case) is assumed`;
    commitReserveReason = `Commit reserve: ${commitReserveGb} GB, because ${ramWhy}, keeping extra Windows virtual memory free so parallel shader compiles never exhaust the page file.`;
  } else {
    commitReserveReason = `Commit reserve: ${commitReserveGb} GB, because ${fmtRam(ram ?? DEFAULTS.ramGb)} RAM is above ${T.lowRamMaxGb} GB, leaving ample virtual memory headroom while keeping Windows responsive.`;
  }

  const prewarmReason =
    'Pipeline pre-warm: Smart Pre-warm, because it pre-compiles Played Set pipelines (graphics and compute) and drawn quad-mask variants up front for fast startup and builds unused permutations gently in the background.';

  const subrenderReason = `Sub-render workers: ${subrenderWorkers}, the setting for processors with ${t.subrenderCoresText} logical cores (${cores !== undefined ? `this one has ${coresUsed}` : `${coresUsed} assumed`}).`;

  const dredReason = `DRED: off, because its GPU crash breadcrumbs cost a few percent of performance (about ${DRED.costPercentMin} to ${DRED.costPercentMax}%) and are only for diagnosing GPU crashes.`;

  const settings: AutoDetectResult['settings'] = {
    upscaler: { reason: upscalerReason, certainty: t.certainty.upscaler },
    'upscaler-quality': { reason: qualityReason, certainty: t.certainty.upscalerQuality },
    // Only the safe profile settles frame generation; otherwise the display and the aim decide.
    'frame-generation': { reason: frameGenReason, certainty: fallback ? 'certain' : 'estimate' },
    'target-fps': { reason: fpsReason, certainty: frameGen ? 'estimate' : t.certainty.targetFps },
    'compile-workers': { reason: compileReason, certainty: t.certainty.compileWorkers },
    'commit-reserve': { reason: commitReserveReason, certainty: t.certainty.commitReserve },
    'prewarm-mode': { reason: prewarmReason, certainty: t.certainty.prewarmMode },
    'subrender-workers': { reason: subrenderReason, certainty: t.certainty.subrenderWorkers },
    dred: { reason: dredReason, certainty: t.certainty.dred },
  };

  // ---- Tuner advice the Runtime cannot use yet ----
  const notWired: string[] = [
    t.vramShieldEnabled
      ? `VRAM Budget Shield: on, ${t.vramShieldMiB} MiB of video memory kept free (not wired to the Runtime yet).`
      : 'VRAM Budget Shield: off, enough video memory (not wired to the Runtime yet).',
  ];
  if (t.lowCommitSafeCompile || t.sparseUmaEnabled) {
    notWired.push('Low-Commit Safe Compile with sparse tiled-UMA eviction: on for low system RAM (not wired to the Runtime yet).');
  }
  notWired.push(`Descriptor heap: ${t.descriptorHeapMode} (not wired to the Runtime yet).`);
  if (generator === 'dlss') {
    notWired.push(`NVIDIA Reflex low-latency mode${t.vrr === 'no' ? '' : ' with VRR'}: paired with Frame Generation by the tuner (not wired to the Runtime yet).`);
  }
  if (!fallback && t.vendor === 'intel') {
    notWired.push(`Intel XeSS ${quality}: the tuner's pick, but the Runtime has no XeSS path yet, so FSR is used instead.`);
  }

  const profile: TuningProfile = {
    id: 'auto-detected',
    name: 'Auto-Detected',
    description: `Recommended for this PC: ${hardwareSummary}.`,
    targetFps,
    targetFrameMs,
    upscalerMode,
    presentMode,
    commitReserveGb,
    compileWorkersCap,
    subrenderWorkers,
    precisionGuardStrict: true,
    vramShieldEnabled: t.vramShieldEnabled,
    telemetryPauseWhenHidden: true,
  };

  return {
    vendor,
    dlssFrameGenCard,
    hardwareSummary,
    profile,
    overrides: { 'upscaler-quality': quality, 'shader-prewarm': 'Smart Pre-warm', 'dred-mode': 'Off' },
    settings,
    reasons: REASON_ORDER.map((id) => settings[id].reason),
    notWired,
  };
}
