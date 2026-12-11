// Auto-Detect engine: turns the backend host probe into a Runtime-safe TuningProfile.
// The decisions come from the shared tuner core in tools/ (the same code and the same
// tools/hardwareProfiles.json the Node CLI uses); this file only maps the tuner's advice
// onto the settings the Runtime accepts today and explains each one in plain English.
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

/** The Performance · Balanced · Quality switch: moves render scale and Frame Generation together. */
export type AutoDetectBias = 'performance' | 'balanced' | 'quality';
/** The user's answer to "Is G-SYNC / FreeSync (VRR) on?": the one thing the probe cannot tell. */
export type VrrAnswer = 'yes' | 'no' | 'unsure';
/** The launch settings a recommendation covers (same ids as the Deck's setting origins). */
export type AutoDetectSettingId =
  | 'compile-workers'
  | 'target-fps'
  | 'upscaler'
  | 'upscaler-quality'
  | 'frame-generation'
  | 'subrender-workers'
  | 'dred';
/** Certain: from a hard capability fact. Estimate: from a rule of thumb. */
export type Certainty = 'certain' | 'estimate';
export interface AutoDetectOptions {
  ramGb?: number;
  bias?: AutoDetectBias;
  vrr?: VrrAnswer;
}

export const UPSCALER_QUALITY_OPTIONS = ['Native AA', 'Quality', 'Balanced', 'Performance'] as const;
export type UpscalerQuality = (typeof UPSCALER_QUALITY_OPTIONS)[number];

/** One reason line per Runtime-wired setting, always in this order, each starting "<label>: ". */
export const AUTO_DETECT_REASON_LABELS = [
  'Upscaler',
  'Upscaler quality',
  'Frame generation',
  'Target FPS',
  'Compile workers',
  'Sub-render workers',
] as const;

export interface AutoDetectResult {
  vendor: AutoDetectVendor;
  hardwareSummary: string;
  profile: TuningProfile;
  overrides: { 'upscaler-quality': UpscalerQuality; 'dred-mode': 'Off' };
  /** One plain-English reason and a Certain/Estimate tag per launch setting. */
  settings: Record<AutoDetectSettingId, { reason: string; certainty: Certainty }>;
  reasons: string[];
  notWired: string[];
}

/** Settings ranges the Runtime accepts. */
export const RUNTIME_RANGES = {
  compileWorkers: { min: 1, max: 24 },
  targetFps: { min: 1, max: 1000 },
  subrenderWorkers: { min: 5, max: 8 },
} as const;

const SAFE_FPS = 60;
const QUALITY_SCALE: Record<UpscalerQuality, string> = {
  'Native AA': '100%',
  Quality: '67%',
  Balanced: '58%',
  Performance: '50%',
};
const VENDOR_KEY: Record<string, HardwareVendor> = {
  nvidia: 'nvidia-rtx',
  amd: 'amd-rdna',
  intel: 'intel-arc',
};

const T = tuner.PROFILE_DATA.thresholds as {
  upscalerQualityMinVramGb: number;
  frameGenMinDisplayHz: number;
  minValidDisplayHz: number;
  lowRamMaxGb: number;
  lowRamCompileWorkersMax: number;
  compileWorkers: { min: number; max: number };
};
const DEFAULT_RAM_GB = tuner.PROFILE_DATA.defaults.ramGb;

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

function mapQuality(t: HardwareProfileRecommendation, upscaler: TuningProfile['upscalerMode']): UpscalerQuality {
  if (upscaler === 'native') return 'Native AA';
  const tier = UPSCALER_QUALITY_OPTIONS.find((q) => q !== 'Native AA' && new RegExp(`\\b${q}\\b`).test(t.upscalerMode));
  return tier ?? 'Balanced';
}

/**
 * Recommend Runtime settings for this PC from the backend host probe.
 * @param probe the `probe_host_environment` report, or null/undefined when it is not available
 * @param ramGb system RAM in GB; when omitted, the probe's `total_ram_mb` is used
 */
export function recommendForHost(
  probe: AutoDetectProbe | null | undefined,
  options?: number | AutoDetectOptions,
): AutoDetectResult {
  const ramGb = typeof options === 'number' ? options : options?.ramGb;
  const ram = resolveRamGb(probe, ramGb);
  const cores = probe && finitePos(probe.cpu_logical_cores) ? Math.floor(probe.cpu_logical_cores) : undefined;
  const rawHz = probe && finitePos(probe.display_refresh_hz) ? probe.display_refresh_hz : undefined;
  const vramGb = probe && typeof probe.dedicated_vram_mb === 'number' && probe.dedicated_vram_mb >= 0
    ? probe.dedicated_vram_mb / 1024
    : undefined;
  const adapter = probe && typeof probe.adapter_name === 'string' ? probe.adapter_name.trim() : '';

  const t = tuner.recommendHardwareProfile(probe
    ? {
        vendor: probe.vendor_id,
        gpuName: adapter,
        vramGb,
        ramGb: ram,
        logicalCores: cores,
        displayHz: rawHz,
        dxrTier: parseDxrTier(probe.dxr_tier),
      }
    : { ramGb: ram });

  const fallback = t.profileId.startsWith('fallback-');
  const hz = rawHz !== undefined && rawHz >= T.minValidDisplayHz ? Math.round(rawHz) : SAFE_FPS;
  const coresUsed = cores ?? (tuner.PROFILE_DATA.defaults.logicalCores as number);
  const ramText = ram !== undefined ? `${fmtRam(ram)} RAM` : 'RAM not detected';
  const ramForText = ram ?? DEFAULT_RAM_GB;

  // ---- Wired settings ----
  const vendor: AutoDetectVendor = fallback ? 'unknown' : (VENDOR_KEY[t.vendor] ?? 'unknown');
  const upscalerMode = fallback ? 'native' : mapUpscaler(t);
  const quality = mapQuality(t, upscalerMode);
  const frameGen = !fallback && t.frameGenEnabled && vendor === 'nvidia-rtx'
    && (upscalerMode === 'dlss_sr' || upscalerMode === 'fsr');
  const presentMode: TuningProfile['presentMode'] = frameGen
    ? 'frame_gen_dlss_g'
    : !fallback && t.presentMode === 'vrr-tearing-qpc' ? 'tearing_vrr' : 'vsync';
  const targetFps = clampInt(
    fallback ? Math.min(SAFE_FPS, hz) : t.targetFps,
    RUNTIME_RANGES.targetFps.min,
    RUNTIME_RANGES.targetFps.max,
  );
  const targetFrameMs = Math.round((1000 / targetFps) * 100) / 100;
  const compileWorkersCap = clampInt(t.compileWorkersCap, RUNTIME_RANGES.compileWorkers.min, RUNTIME_RANGES.compileWorkers.max);
  const subrenderWorkers = clampInt(t.subrenderWorkers, RUNTIME_RANGES.subrenderWorkers.min, RUNTIME_RANGES.subrenderWorkers.max);

  // ---- Summary ----
  const vramText = vramGb !== undefined ? `${fmtGb(vramGb)} VRAM` : 'VRAM not detected';
  const rest = `${ramText}, ${coresUsed} logical cores, ${hz} Hz display`;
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

  // ---- Reasons: one per wired setting ----
  const reasons: string[] = [];
  const gpuName = adapter || 'the GPU';
  if (fallback) {
    reasons.push(`Upscaler: Native (off), because GPU detection failed: ${failure}. No vendor upscaler is used on hardware we cannot confirm.`);
  } else if (upscalerMode === 'dlss_sr') {
    reasons.push(`Upscaler: DLSS Super Resolution, because ${gpuName} is an NVIDIA ${t.archLabel} card with tensor cores.`);
  } else if (t.vendor === 'nvidia') {
    reasons.push(`Upscaler: FSR, because ${gpuName} (${t.archLabel}) has no confirmed tensor cores, so DLSS stays off.`);
  } else if (t.vendor === 'intel') {
    reasons.push(`Upscaler: FSR, because the tuner's pick for ${gpuName}, Intel XeSS, has no Runtime support yet and FSR runs on any modern GPU.`);
  } else {
    reasons.push(`Upscaler: FSR, the AMD upscaler, for ${gpuName} (${t.archLabel}).`);
  }

  if (upscalerMode === 'native') {
    reasons.push(`Upscaler quality: Native AA (full ${QUALITY_SCALE['Native AA']} resolution), because no upscaler is used.`);
  } else if (quality === 'Quality') {
    reasons.push(`Upscaler quality: Quality (renders at ${QUALITY_SCALE.Quality} scale), because ${vramText} is ${T.upscalerQualityMinVramGb} GB or more, so the sharper mode fits.`);
  } else {
    reasons.push(`Upscaler quality: ${quality} (renders at ${QUALITY_SCALE[quality]} scale), because ${vramText} is under ${T.upscalerQualityMinVramGb} GB, so a lower internal resolution saves memory.`);
  }

  const presentText = presentMode === 'tearing_vrr'
    ? 'frames are presented with VRR and tearing allowed'
    : 'frames are locked to vsync';
  const fgArch = t.arch === 'ada' || t.arch === 'blackwell';
  if (frameGen) {
    reasons.push(`Frame generation: DLSS Frame Generation on, because ${t.archLabel} supports it and the ${hz} Hz display is ${T.frameGenMinDisplayHz} Hz or more.`);
  } else if (fallback) {
    reasons.push(`Frame generation: off, because the GPU is not confirmed; ${presentText}.`);
  } else if (vendor !== 'nvidia-rtx') {
    reasons.push(`Frame generation: off, because DLSS Frame Generation is NVIDIA-only; ${presentText}.`);
  } else if (fgArch) {
    reasons.push(`Frame generation: off, because the ${hz} Hz display is below ${T.frameGenMinDisplayHz} Hz, where generated frames add latency for no visible gain; ${presentText}.`);
  } else {
    reasons.push(`Frame generation: off, because ${t.archLabel} is not RTX 40 or RTX 50 (Frame Generation needs Ada or Blackwell); ${presentText}.`);
  }

  if (fallback) {
    reasons.push(`Target FPS: ${targetFps} FPS (${targetFrameMs} ms per frame), the safe rate (${SAFE_FPS}, or the display rate if lower) while the GPU is not confirmed.`);
  } else if (targetFps === hz) {
    reasons.push(`Target FPS: ${targetFps} FPS (${targetFrameMs} ms per frame), matching the ${hz} Hz display.`);
  } else {
    reasons.push(`Target FPS: ${targetFps} FPS (${targetFrameMs} ms per frame), a steady rate ${vramText} can hold inside the ${hz} Hz VRR range rather than chasing ${hz}.`);
  }

  if (t.lowCommitSafeCompile) {
    const ramWhy = ram !== undefined
      ? `${fmtRam(ram)} RAM is ${T.lowRamMaxGb} GB or less`
      : `RAM was not detected, so ${DEFAULT_RAM_GB} GB (the low-RAM case) is assumed`;
    reasons.push(`Compile workers: ${compileWorkersCap}, capped at min(${T.lowRamCompileWorkersMax}, cores/2) because ${ramWhy}, so shader compiles cannot run the PC out of memory.`);
  } else {
    reasons.push(`Compile workers: ${compileWorkersCap}, half of the ${coresUsed} logical cores (kept between ${T.compileWorkers.min} and ${T.compileWorkers.max}), with ${fmtRam(ramForText)} RAM leaving room for parallel compiles.`);
  }

  reasons.push(`Sub-render workers: ${subrenderWorkers}, half of the ${coresUsed} logical cores, kept between ${RUNTIME_RANGES.subrenderWorkers.min} and ${RUNTIME_RANGES.subrenderWorkers.max}, the range the Runtime accepts.`);

  // ---- Tuner advice the Runtime cannot use yet ----
  const notWired: string[] = [
    `Commit reserve: ${t.commitReserveGb} GiB kept back for the system (the Runtime has no setting for it yet).`,
    t.vramShieldEnabled
      ? `VRAM Budget Shield: on, ${t.vramShieldMiB} MiB of video memory kept free (not wired to the Runtime yet).`
      : 'VRAM Budget Shield: off, enough video memory (not wired to the Runtime yet).',
  ];
  if (t.lowCommitSafeCompile || t.sparseUmaEnabled) {
    notWired.push('Low-Commit Safe Compile with sparse tiled-UMA eviction: on for low system RAM (not wired to the Runtime yet).');
  }
  notWired.push(`Descriptor heap: ${t.descriptorHeapMode} (not wired to the Runtime yet).`);
  if (frameGen) {
    notWired.push('NVIDIA Reflex low-latency mode with VRR: paired with Frame Generation by the tuner (not wired to the Runtime yet).');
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
    commitReserveGb: t.commitReserveGb,
    compileWorkersCap,
    subrenderWorkers,
    precisionGuardStrict: true,
    vramShieldEnabled: t.vramShieldEnabled,
    telemetryPauseWhenHidden: true,
  };

  // Contract stub: the rules job replaces these tags with per-rule ones.
  const settings: AutoDetectResult['settings'] = {
    upscaler: { reason: reasons[0], certainty: 'certain' },
    'upscaler-quality': { reason: reasons[1], certainty: 'estimate' },
    'frame-generation': { reason: reasons[2], certainty: 'estimate' },
    'target-fps': { reason: reasons[3], certainty: 'estimate' },
    'compile-workers': { reason: reasons[4], certainty: 'estimate' },
    'subrender-workers': { reason: reasons[5], certainty: 'estimate' },
    dred: {
      reason: 'DRED: Off, because the GPU crash breadcrumbs cost a few percent of speed and only help diagnose a GPU crash.',
      certainty: 'certain',
    },
  };

  return {
    vendor,
    hardwareSummary,
    profile,
    overrides: { 'upscaler-quality': quality, 'dred-mode': 'Off' },
    settings,
    reasons,
    notWired,
  };
}
