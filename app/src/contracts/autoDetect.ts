// Auto-Detect engine: turns the backend host probe into a Runtime-safe TuningProfile.
// The decisions come from the shared tuner core in tools/ (the same code and the same
// tools/hardwareProfiles.json the Node CLI uses); this file only maps the tuner's advice
// onto the settings the Runtime accepts today and explains each one in plain English.
// Every number in a reason comes from that JSON file or from the result built on it.
import profileData from '../../../tools/hardwareProfiles.json';
import { createAutoTuner, type HardwareProfileRecommendation } from '../../../tools/autoTuneCore.mjs';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';
import type { TranslationKey } from '../i18n/types';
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

export const UPSCALER_QUALITY_OPTIONS = [
  'Native AA',
  'Quality',
  'Balanced',
  'Performance',
  'Ultra Performance',
] as const;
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
  | 'reflex'
  | 'anisotropy'
  | 'texture-detail'
  | 'cores'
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
  t?: TranslateFn;
}

/** FSR generates one picture to each of the title's frames (2x). */
const FSR_MULTIPLIER = 2;

/** One reason line per setting, always in this order, each starting "<label>: ". */
export const AUTO_DETECT_REASON_LABELS = [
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
] as const;

/** The setting behind each label above, in the same order. */
const REASON_ORDER: readonly AutoDetectSettingId[] = [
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

export interface AutoDetectResult {
  vendor: AutoDetectVendor;
  /**
   * The card can run DLSS Frame Generation (an NVIDIA RTX 40 or 50). NVIDIA's files bring
   * it DLSS frame generation and the DLSS upscaler; an older RTX card gains the upscaler only.
   */
  dlssFrameGenCard: boolean;
  hardwareSummary: string;
  profile: TuningProfile;
  overrides: {
    'upscaler-quality': UpscalerQuality;
    'shader-prewarm': PrewarmModeOption;
    'dred-mode': 'Off';
    'nvidia-reflex': 'On' | 'On + Boost';
    anisotropy: '8x' | '16x';
    'texture-detail': 'Full' | '1 level down';
    'cpu-cores': 'Fast';
  };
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

const QUALITY_LABEL_KEYS: Readonly<Record<UpscalerQuality, TranslationKey>> = {
  'Native AA': 'settings.item.upscaler-quality.opt.nativeAa',
  Quality: 'settings.item.upscaler-quality.opt.quality',
  Balanced: 'settings.item.upscaler-quality.opt.balanced',
  Performance: 'settings.item.upscaler-quality.opt.performance',
  'Ultra Performance': 'settings.item.upscaler-quality.opt.ultraPerformance',
};

const BIAS_WORD_KEYS: Readonly<Record<AutoDetectBias, TranslationKey>> = {
  performance: 'autoDetect.biasWord.performance',
  balanced: 'autoDetect.biasWord.balanced',
  quality: 'autoDetect.biasWord.quality',
};

const DESCRIPTOR_HEAP_KEYS: Readonly<Record<string, TranslationKey>> = {
  'standard-1M': 'autoDetect.descriptorHeap.standard1M',
  'unified-2M': 'autoDetect.descriptorHeap.unified2M',
};

const ARCH_LABEL_KEYS: Readonly<Record<string, TranslationKey>> = {
  'GeForce GTX (no tensor cores)': 'autoDetect.arch.gtx',
  'GeForce RTX (generation not given)': 'autoDetect.arch.rtxUnknown',
  'GeForce (no DXR 1.1, generation not given)': 'autoDetect.arch.nvidiaUnknown',
  'Radeon RX (generation not given)': 'autoDetect.arch.rdnaUnknown',
  'Arc (series not given)': 'autoDetect.arch.arcUnknown',
  'Unknown or integrated GPU': 'autoDetect.arch.unknown',
};

function localizeFallbackFailure(rawFailure: string, tr: TranslateFn): string {
  const trimmed = rawFailure.trim();
  if (!trimmed) return tr('autoDetect.summary.gpuUnconfirmedFailure');
  if (trimmed === 'GPU vendor not recognised as NVIDIA, AMD or Intel') {
    return tr('autoDetect.failure.unknownVendor');
  }
  const byName = trimmed.match(
    /^(NVIDIA|AMD|Intel) GPU "(.*)" is an integrated chip by name \(its (.+?) is shared system memory\)$/
  );
  if (byName) {
    return tr('autoDetect.failure.integratedByName', {
      vendor: byName[1],
      gpu: byName[2],
      vram: byName[3],
    });
  }
  const noVram = trimmed.match(/^(NVIDIA|AMD|Intel) GPU with VRAM not given, so it is treated as integrated$/);
  if (noVram) {
    return tr('autoDetect.failure.vramNotGiven', { vendor: noVram[1] });
  }
  const lowVram = trimmed.match(
    /^(NVIDIA|AMD|Intel) GPU looks integrated \((.+?) dedicated VRAM, under (.+?) GB\)$/
  );
  if (lowVram) {
    return tr('autoDetect.failure.lowVramIntegrated', {
      vendor: lowVram[1],
      vram: lowVram[2],
      minGb: lowVram[3],
    });
  }
  return tr('autoDetect.summary.gpuUnconfirmedFailure');
}

function localizeArchLabel(rawArchLabel: string, tr: TranslateFn): string {
  if (Object.hasOwn(ARCH_LABEL_KEYS, rawArchLabel)) {
    return tr(ARCH_LABEL_KEYS[rawArchLabel]);
  }
  return tr('common.ltrIsolate', { value: rawArchLabel });
}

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
  const tr: TranslateFn = opts.t ?? defaultTranslate;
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
  const ramText = ram !== undefined ? tr('autoDetect.summary.ramDetected', { ram: fmtRam(ram) }) : tr('autoDetect.summary.ramUnknown');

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
  const listSep = tr('common.listSeparator');
  const vramText = vramGb !== undefined ? tr('autoDetect.summary.vramDetected', { vram: fmtGb(vramGb) }) : tr('autoDetect.summary.vramUnknown');
  const hzText = rawHz !== undefined ? tr('autoDetect.summary.hzDetected', { hz }) : tr('autoDetect.summary.hzUnknown', { hz });
  const rest = [ramText, tr('autoDetect.summary.cores', { cores: coresUsed }), hzText].join(listSep);
  const archText = localizeArchLabel(t.archLabel, tr);
  const adapterDisplay = adapter ? tr('common.ltrIsolate', { value: adapter }) : '';
  let hardwareSummary: string;
  let failure = '';
  if (!probe) {
    failure = tr('autoDetect.summary.noProbeFailure');
    hardwareSummary = tr('autoDetect.summary.noProbe', { rest });
  } else if (fallback) {
    failure = localizeFallbackFailure(t.reason.split(': safe fallback profile.')[0] ?? '', tr);
    hardwareSummary = tr('autoDetect.summary.unconfirmedGpu', {
      adapter: adapterDisplay || tr('autoDetect.summary.unnamedAdapter'),
      vram: vramText,
      rest,
    });
  } else {
    hardwareSummary = tr('autoDetect.summary.confirmedGpu', {
      adapter: adapterDisplay || archText,
      arch: archText,
      vram: vramText,
      rest,
    });
  }

  // ---- Reasons: one sentence per setting ----
  const gpuName = adapterDisplay || tr('autoDetect.summary.genericGpu');

  let upscalerReason: string;
  if (fallback) {
    upscalerReason = tr('autoDetect.reason.upscalerFallback', { failure });
  } else if (dlssWithoutFiles) {
    upscalerReason = tr('autoDetect.reason.upscalerDlssWithoutFiles', { gpu: gpuName, arch: archText });
  } else if (upscalerMode === 'dlss_sr' && t.arch === 'rtx-unknown') {
    upscalerReason = tr('autoDetect.reason.upscalerRtxUnknown', { gpu: gpuName, dxrTier: T.dxrTierRtClass });
  } else if (upscalerMode === 'dlss_sr') {
    upscalerReason = tr('autoDetect.reason.upscalerDlss', { gpu: gpuName, arch: archText });
  } else if (t.vendor === 'nvidia') {
    upscalerReason = tr('autoDetect.reason.upscalerNvidiaNoTensor', { gpu: gpuName, arch: archText });
  } else if (t.vendor === 'intel') {
    upscalerReason = tr('autoDetect.reason.upscalerIntel', { gpu: gpuName });
  } else {
    upscalerReason = tr('autoDetect.reason.upscalerAmd', { gpu: gpuName, arch: archText });
  }

  const scalePct = T.upscalerQualityScalePercent[quality];
  const minVram = T.upscalerQualityMinVramGb;
  const qualityLabel = tr(QUALITY_LABEL_KEYS[quality]);
  const baseQualityLabel = tr(QUALITY_LABEL_KEYS[t.baseUpscalerQuality as UpscalerQuality]);
  const biasWord = tr(BIAS_WORD_KEYS[t.bias as AutoDetectBias]);
  let qualityReason: string;
  if (upscalerMode === 'native') {
    // LARP_UPSCALER=off keeps the title's own upscaler, which sets its own render size.
    qualityReason = tr('autoDetect.reason.qualityNative', { quality: qualityLabel, scale: scalePct });
  } else if (quality !== t.baseUpscalerQuality) {
    const kept = quality === 'Native AA' ? tr('autoDetect.reason.qualityKeptAa') : '';
    const step = t.bias === 'quality' ? tr('autoDetect.reason.qualityStepSharper') : tr('autoDetect.reason.qualityStepLighter');
    qualityReason = tr('autoDetect.reason.qualityBiasShifted', {
      quality: qualityLabel,
      scale: scalePct,
      kept,
      bias: biasWord,
      step,
      baseQuality: baseQualityLabel,
      vram: vramText,
      minVram,
    });
  } else if (quality === 'Quality') {
    qualityReason = tr('autoDetect.reason.qualityHighVram', { quality: qualityLabel, scale: scalePct, vram: vramText, minVram });
  } else {
    qualityReason = tr('autoDetect.reason.qualityLowVram', { quality: qualityLabel, scale: scalePct, vram: vramText, minVram });
  }

  const multiplier = generator === 'dlss' ? T.frameGenMultiplier : FSR_MULTIPLIER;
  const minBase = T.frameGenMinBaseFps;
  // VSync and VRR tearing have no Runtime setting: the Deck sends nothing for them.
  const presentText = presentMode === 'tearing_vrr'
    ? tr('autoDetect.reason.fgPresentVrr')
    : tr('autoDetect.reason.fgPresentVsync');
  // Why frame generation is off.
  let frameGenWhy: string;
  if (fallback) {
    frameGenWhy = tr('autoDetect.reason.fgWhyFallback');
  } else if (upscalerMode === 'native') {
    frameGenWhy = tr('autoDetect.reason.fgWhyNative');
  } else if (t.bias === 'quality') {
    frameGenWhy = tr('autoDetect.reason.fgWhyBias');
  } else {
    frameGenWhy = tr('autoDetect.reason.fgWhyRefresh', {
      hz,
      cap: t.outputFpsCap,
      baseFps: fsrBase,
      minBase,
    });
  }
  // Why FSR's frame generation rather than DLSS's.
  let notDlssWhy: string;
  if (dlssCard) {
    notDlssWhy = tr('autoDetect.reason.fgNotDlssFiles');
  } else {
    switch (t.frameGenBlock) {
      case 'vendor':
        notDlssWhy = tr('autoDetect.reason.fgWhyVendor');
        break;
      case 'no-dlss':
        notDlssWhy = tr('autoDetect.reason.fgWhyNoDlss', { arch: archText });
        break;
      case 'arch':
        notDlssWhy = t.arch === 'rtx-unknown'
          ? tr('autoDetect.reason.fgWhyArchUnknown')
          : tr('autoDetect.reason.fgWhyArchOld', { arch: archText });
        break;
      default:
        notDlssWhy = tr('autoDetect.reason.fgNotDlssRefresh', { multiplier: T.frameGenMultiplier });
    }
  }
  let frameGenReason: string;
  if (generator === 'dlss') {
    frameGenReason = tr('autoDetect.reason.fgOn', { multiplier, arch: archText, targetFps, minBase });
  } else if (generator === 'fsr') {
    frameGenReason = tr('autoDetect.reason.fgOnFsr', { multiplier, notDlssWhy, targetFps, minBase });
  } else {
    frameGenReason = tr('autoDetect.reason.fgOff', { why: frameGenWhy, presentText });
  }

  const display = rawHz !== undefined && Math.round(rawHz) === hz
    ? tr('autoDetect.reason.displayExact', { hz })
    : tr('autoDetect.reason.displayAssumed', { hz });
  let fpsReason: string;
  if (frameGen) {
    fpsReason = tr('autoDetect.reason.fpsFrameGen', {
      targetFps,
      targetFrameMs,
      multiplier,
      shownFps: targetFps * multiplier,
      display,
    });
  } else if (fallback) {
    fpsReason = tr('autoDetect.reason.fpsFallback', {
      targetFps,
      targetFrameMs,
      fallbackFps: FALLBACK.targetFps,
    });
  } else if (t.vrr === 'no') {
    fpsReason = tr('autoDetect.reason.fpsNoVrr', { targetFps, targetFrameMs, display });
  } else if (t.vrr === 'yes') {
    fpsReason = tr('autoDetect.reason.fpsVrrYes', {
      targetFps,
      targetFrameMs,
      headroom: hz - targetFps,
      display,
    });
  } else {
    fpsReason = tr('autoDetect.reason.fpsVrrUnsure', {
      targetFps,
      targetFrameMs,
      headroom: hz - targetFps,
      display,
    });
  }

  const C = T.compileWorkers;
  const coreCount = cores !== undefined
    ? tr('autoDetect.reason.coresDetected', { cores: coresUsed })
    : tr('autoDetect.reason.coresAssumed', { cores: coresUsed });
  const coreRule = tr('autoDetect.reason.compileCoreRule', {
    pct: Math.round(C.coreFraction * 100),
    coreCount,
    keptFree: C.coresKeptFree,
    min: C.min,
    max: C.max,
  });
  let compileReason: string;
  if (t.lowCommitSafeCompile) {
    const ramWhy = ram !== undefined
      ? tr('autoDetect.reason.compileRamBelow', { ram: fmtRam(ram), maxGb: T.lowRamMaxGb })
      : tr('autoDetect.reason.compileRamAssumed', { defaultGb: DEFAULTS.ramGb });
    compileReason = t.compileWorkersByCores > T.lowRamCompileWorkersMax
      ? tr('autoDetect.reason.compileLowRamCapped', {
          workers: compileWorkersCap,
          cap: T.lowRamCompileWorkersMax,
          ramWhy,
        })
      : tr('autoDetect.reason.compileLowRamWithin', {
          workers: compileWorkersCap,
          coreRule,
          cap: T.lowRamCompileWorkersMax,
          ramWhy,
        });
  } else {
    compileReason = tr('autoDetect.reason.compileNormal', {
      workers: compileWorkersCap,
      coreRule,
      ram: fmtRam(ram ?? DEFAULTS.ramGb),
    });
  }

  let commitReserveReason: string;
  if (t.lowCommitSafeCompile) {
    const ramWhy = ram !== undefined
      ? tr('autoDetect.reason.compileRamBelow', { ram: fmtRam(ram), maxGb: T.lowRamMaxGb })
      : tr('autoDetect.reason.compileRamAssumed', { defaultGb: DEFAULTS.ramGb });
    commitReserveReason = tr('autoDetect.reason.commitReserveLowRam', { gb: commitReserveGb, ramWhy });
  } else {
    commitReserveReason = tr('autoDetect.reason.commitReserveNormal', {
      gb: commitReserveGb,
      ram: fmtRam(ram ?? DEFAULTS.ramGb),
      maxGb: T.lowRamMaxGb,
    });
  }

  const prewarmReason = tr('autoDetect.reason.prewarmSmart');

  const isEnglish = tr('language.label') === 'Language';
  const coresRange = isEnglish
    ? t.subrenderCoresText
    : t.subrenderCoresText
        .replace(/^(\d+)\s+to\s+(\d+)$/, '\u2066$1\u2013$2\u2069')
        .replace(/^(\d+)\s+or\s+fewer$/, '\u2066\u2264$1\u2069')
        .replace(/^more\s+than\s+(\d+)$/, '\u2066>$1\u2069')
        .replace(/(\d+)\s+to\s+(\d+)/g, '\u2066$1\u2013$2\u2069');

  const subrenderReason = tr('autoDetect.reason.subrender', {
    workers: subrenderWorkers,
    coresRange,
    coresNote:
      cores !== undefined
        ? tr('autoDetect.reason.subrenderDetected', { cores: coresUsed })
        : tr('autoDetect.reason.subrenderAssumed', { cores: coresUsed }),
  });

  const reflexOverride: 'On' | 'On + Boost' = vendor === 'nvidia-rtx' && frameGen ? 'On + Boost' : 'On';
  const anisotropyOverride: '8x' | '16x' = t.anisotropy === 8 ? '8x' : '16x';
  const textureDetailOverride: 'Full' | '1 level down' = t.textureDetail === '1' ? '1 level down' : 'Full';
  const coresOverride: 'Fast' = 'Fast';

  const reflexReason =
    reflexOverride === 'On + Boost'
      ? tr('autoDetect.reason.reflexBoost')
      : tr('autoDetect.reason.reflexOn');
  const anisotropyReason =
    anisotropyOverride === '8x'
      ? tr('autoDetect.reason.anisotropy8')
      : tr('autoDetect.reason.anisotropy16');
  const textureDetailReason =
    textureDetailOverride === '1 level down'
      ? tr('autoDetect.reason.textureDetail1', { vram: vramText })
      : tr('autoDetect.reason.textureDetailFull', { vram: vramText });
  const coresReason = tr('autoDetect.reason.coresFast');

  const dredReason = tr('autoDetect.reason.dred', {
    minPct: DRED.costPercentMin,
    maxPct: DRED.costPercentMax,
  });

  const settings: AutoDetectResult['settings'] = {
    upscaler: { reason: upscalerReason, certainty: t.certainty.upscaler },
    'upscaler-quality': { reason: qualityReason, certainty: t.certainty.upscalerQuality },
    // Only the safe profile settles frame generation; otherwise the display and the aim decide.
    'frame-generation': { reason: frameGenReason, certainty: fallback ? 'certain' : 'estimate' },
    reflex: { reason: reflexReason, certainty: t.certainty.reflex },
    anisotropy: { reason: anisotropyReason, certainty: t.certainty.anisotropy },
    'texture-detail': { reason: textureDetailReason, certainty: t.certainty.textureDetail },
    'target-fps': { reason: fpsReason, certainty: frameGen ? 'estimate' : t.certainty.targetFps },
    cores: { reason: coresReason, certainty: t.certainty.cores },
    'compile-workers': { reason: compileReason, certainty: t.certainty.compileWorkers },
    'commit-reserve': { reason: commitReserveReason, certainty: t.certainty.commitReserve },
    'prewarm-mode': { reason: prewarmReason, certainty: t.certainty.prewarmMode },
    'subrender-workers': { reason: subrenderReason, certainty: t.certainty.subrenderWorkers },
    dred: { reason: dredReason, certainty: t.certainty.dred },
  };

  // ---- Tuner advice the Runtime cannot use yet ----
  const notWired: string[] = [
    t.vramShieldEnabled
      ? tr('autoDetect.notWired.vramShieldOn', { mib: t.vramShieldMiB })
      : tr('autoDetect.notWired.vramShieldOff'),
  ];
  if (t.lowCommitSafeCompile || t.sparseUmaEnabled) {
    notWired.push(tr('autoDetect.notWired.lowCommitUma'));
  }
  const descriptorHeapLabel = Object.hasOwn(DESCRIPTOR_HEAP_KEYS, t.descriptorHeapMode)
    ? tr(DESCRIPTOR_HEAP_KEYS[t.descriptorHeapMode])
    : t.descriptorHeapMode;
  notWired.push(tr('autoDetect.notWired.descriptorHeap', { mode: descriptorHeapLabel }));
  if (!fallback && t.vendor === 'intel') {
    notWired.push(tr('autoDetect.notWired.xess', { quality: qualityLabel }));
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
    overrides: {
      'upscaler-quality': quality,
      'shader-prewarm': 'Smart Pre-warm',
      'dred-mode': 'Off',
      'nvidia-reflex': reflexOverride,
      anisotropy: anisotropyOverride,
      'texture-detail': textureDetailOverride,
      'cpu-cores': coresOverride,
    },
    settings,
    reasons: REASON_ORDER.map((id) => settings[id].reason),
    notWired,
  };
}
