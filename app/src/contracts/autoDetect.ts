// Auto-Detect engine: turns the backend host probe into a Runtime-safe TuningProfile.
// The decisions come from the shared tuner core in tools/ (the same code and the same
// tools/hardwareProfiles.json the Node CLI uses); this file only maps the tuner's advice
// onto the settings the Runtime accepts today and explains each one in plain English.
// Every number in a reason comes from that JSON file or from the result built on it.
import profileData from '../../../tools/hardwareProfiles.json';
import { createAutoTuner, type HardwareProfileRecommendation } from '../../../tools/autoTuneCore.mjs';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';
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

export type AutoDetectBias = 'performance' | 'balanced' | 'quality';
export type VrrAnswer = 'yes' | 'no' | 'unsure';
export type AutoDetectSettingId =
  | 'compile-workers'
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
  t?: TranslateFn;
}

/** One reason line per setting, always in this order, each starting "<label>: ". */
export const AUTO_DETECT_REASON_LABELS = [
  'Upscaler',
  'Upscaler quality',
  'Frame generation',
  'Target FPS',
  'Compile workers',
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
  'subrender-workers',
  'dred',
];

export interface AutoDetectResult {
  vendor: AutoDetectVendor;
  hardwareSummary: string;
  profile: TuningProfile;
  overrides: { 'upscaler-quality': UpscalerQuality; 'dred-mode': 'Off' };
  settings: Record<AutoDetectSettingId, { reason: string; certainty: Certainty }>;
  /** The settings' reasons, in AUTO_DETECT_REASON_LABELS order. */
  reasons: string[];
  notWired: string[];
}

/** Settings ranges the Runtime accepts. */
export const RUNTIME_RANGES = {
  compileWorkers: { min: 1, max: 24 },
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
  const upscalerMode = fallback ? 'native' : mapUpscaler(t);
  const quality: UpscalerQuality = upscalerMode === 'native' ? 'Native AA' : t.upscalerQuality;
  const frameGen = t.frameGenEnabled && vendor === 'nvidia-rtx' && upscalerMode !== 'native';
  const presentMode: TuningProfile['presentMode'] = frameGen
    ? 'frame_gen_dlss_g'
    : !fallback && t.presentMode === 'vrr-tearing-qpc' ? 'tearing_vrr' : 'vsync';
  const targetFps = clampInt(t.targetFps, RUNTIME_RANGES.targetFps.min, RUNTIME_RANGES.targetFps.max);
  const targetFrameMs = Math.round((1000 / targetFps) * 100) / 100;
  const compileWorkersCap = clampInt(t.compileWorkersCap, RUNTIME_RANGES.compileWorkers.min, RUNTIME_RANGES.compileWorkers.max);
  const subrenderWorkers = clampInt(t.subrenderWorkers, RUNTIME_RANGES.subrenderWorkers.min, RUNTIME_RANGES.subrenderWorkers.max);

  // ---- Summary ----
  const vramText = vramGb !== undefined ? tr('autoDetect.summary.vramDetected', { vram: fmtGb(vramGb) }) : tr('autoDetect.summary.vramUnknown');
  const hzText = rawHz !== undefined ? tr('autoDetect.summary.hzDetected', { hz }) : tr('autoDetect.summary.hzUnknown', { hz });
  const rest = `${ramText}, ${tr('autoDetect.summary.cores', { cores: coresUsed })}, ${hzText}`;
  let hardwareSummary: string;
  let failure = '';
  if (!probe) {
    failure = tr('autoDetect.summary.noProbeFailure');
    hardwareSummary = tr('autoDetect.summary.noProbe', { rest });
  } else if (fallback) {
    failure = t.reason.split(': safe fallback profile.')[0] || tr('autoDetect.summary.gpuUnconfirmedFailure');
    hardwareSummary = tr('autoDetect.summary.unconfirmedGpu', {
      adapter: adapter || tr('autoDetect.summary.unnamedAdapter'),
      vram: vramText,
      rest,
    });
  } else {
    hardwareSummary = tr('autoDetect.summary.confirmedGpu', {
      adapter: adapter || t.archLabel,
      arch: t.archLabel,
      vram: vramText,
      rest,
    });
  }

  // ---- Reasons: one sentence per setting ----
  const gpuName = adapter || 'the GPU';

  let upscalerReason: string;
  if (fallback) {
    upscalerReason = tr('autoDetect.reason.upscalerFallback', { failure });
  } else if (upscalerMode === 'dlss_sr' && t.arch === 'rtx-unknown') {
    upscalerReason = tr('autoDetect.reason.upscalerRtxUnknown', { gpu: gpuName, dxrTier: T.dxrTierRtClass });
  } else if (upscalerMode === 'dlss_sr') {
    upscalerReason = tr('autoDetect.reason.upscalerDlss', { gpu: gpuName, arch: t.archLabel });
  } else if (t.vendor === 'nvidia') {
    upscalerReason = tr('autoDetect.reason.upscalerNvidiaNoTensor', { gpu: gpuName, arch: t.archLabel });
  } else if (t.vendor === 'intel') {
    upscalerReason = tr('autoDetect.reason.upscalerIntel', { gpu: gpuName });
  } else {
    upscalerReason = tr('autoDetect.reason.upscalerAmd', { gpu: gpuName, arch: t.archLabel });
  }

  const scalePct = T.upscalerQualityScalePercent[quality];
  const minVram = T.upscalerQualityMinVramGb;
  let qualityReason: string;
  if (upscalerMode === 'native') {
    qualityReason = tr('autoDetect.reason.qualityNative', { quality, scale: scalePct });
  } else if (quality !== t.baseUpscalerQuality) {
    const kept = quality === 'Native AA' ? tr('autoDetect.reason.qualityKeptAa') : '';
    const step = t.bias === 'quality' ? tr('autoDetect.reason.qualityStepSharper') : tr('autoDetect.reason.qualityStepLighter');
    qualityReason = tr('autoDetect.reason.qualityBiasShifted', {
      quality,
      scale: scalePct,
      kept,
      bias: t.bias,
      step,
      baseQuality: t.baseUpscalerQuality,
      vram: vramText,
      minVram,
    });
  } else if (quality === 'Quality') {
    qualityReason = tr('autoDetect.reason.qualityHighVram', { quality, scale: scalePct, vram: vramText, minVram });
  } else {
    qualityReason = tr('autoDetect.reason.qualityLowVram', { quality, scale: scalePct, vram: vramText, minVram });
  }

  const multiplier = T.frameGenMultiplier;
  const minBase = T.frameGenMinBaseFps;
  const presentText = presentMode === 'tearing_vrr'
    ? tr('autoDetect.reason.fgPresentVrr')
    : tr('autoDetect.reason.fgPresentVsync');
  let frameGenWhy: string;
  switch (t.frameGenBlock) {
    case null:
      frameGenWhy = '';
      break;
    case 'fallback':
      frameGenWhy = tr('autoDetect.reason.fgWhyFallback');
      break;
    case 'vendor':
      frameGenWhy = tr('autoDetect.reason.fgWhyVendor');
      break;
    case 'no-dlss':
      frameGenWhy = tr('autoDetect.reason.fgWhyNoDlss', { arch: t.archLabel });
      break;
    case 'arch':
      frameGenWhy = t.arch === 'rtx-unknown'
        ? tr('autoDetect.reason.fgWhyArchUnknown')
        : tr('autoDetect.reason.fgWhyArchOld', { arch: t.archLabel });
      break;
    case 'bias':
      frameGenWhy = tr('autoDetect.reason.fgWhyBias');
      break;
    case 'refresh':
      frameGenWhy = tr('autoDetect.reason.fgWhyRefresh', {
        hz,
        cap: t.outputFpsCap,
        baseFps: Math.floor(t.outputFpsCap / multiplier),
        minBase,
      });
      break;
  }
  const frameGenReason = frameGen
    ? tr('autoDetect.reason.fgOn', { multiplier, arch: t.archLabel, targetFps, minBase })
    : tr('autoDetect.reason.fgOff', { why: frameGenWhy, presentText });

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

  const dredReason = tr('autoDetect.reason.dred', {
    minPct: DRED.costPercentMin,
    maxPct: DRED.costPercentMax,
  });

  const settings: AutoDetectResult['settings'] = {
    upscaler: { reason: upscalerReason, certainty: t.certainty.upscaler },
    'upscaler-quality': { reason: qualityReason, certainty: t.certainty.upscalerQuality },
    'frame-generation': { reason: frameGenReason, certainty: t.certainty.frameGeneration },
    'target-fps': { reason: fpsReason, certainty: t.certainty.targetFps },
    'compile-workers': { reason: compileReason, certainty: t.certainty.compileWorkers },
    'subrender-workers': { reason: subrenderReason, certainty: t.certainty.subrenderWorkers },
    dred: { reason: dredReason, certainty: t.certainty.dred },
  };

  // ---- Tuner advice the Runtime cannot use yet ----
  const notWired: string[] = [
    tr('autoDetect.notWired.commitReserve', { gb: t.commitReserveGb }),
    t.vramShieldEnabled
      ? tr('autoDetect.notWired.vramShieldOn', { mib: t.vramShieldMiB })
      : tr('autoDetect.notWired.vramShieldOff'),
  ];
  if (t.lowCommitSafeCompile || t.sparseUmaEnabled) {
    notWired.push(tr('autoDetect.notWired.lowCommitUma'));
  }
  notWired.push(tr('autoDetect.notWired.descriptorHeap', { mode: t.descriptorHeapMode }));
  if (frameGen) {
    notWired.push(
      t.vrr === 'no' ? tr('autoDetect.notWired.reflex') : tr('autoDetect.notWired.reflexVrr')
    );
  }
  if (!fallback && t.vendor === 'intel') {
    notWired.push(tr('autoDetect.notWired.xess', { quality }));
  }

  const profile: TuningProfile = {
    id: 'auto-detected',
    name: 'Auto-Detected',
    description: `Recommended for this PC: ${hardwareSummary}.`,
    targetFps,
    targetFrameMs,
    upscalerMode,
    presentMode,
    commitReserveGb: t.commitReserveGb,
    compileWorkersCap,
    subrenderWorkers,
    precisionGuardStrict: true,
    vramShieldEnabled: t.vramShieldEnabled,
    telemetryPauseWhenHidden: true,
  };

  return {
    vendor,
    hardwareSummary,
    profile,
    overrides: { 'upscaler-quality': quality, 'dred-mode': 'Off' },
    settings,
    reasons: REASON_ORDER.map((id) => settings[id].reason),
    notWired,
  };
}
