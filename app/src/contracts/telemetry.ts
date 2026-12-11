export type UpscalerMode =
  | 'native'
  | 'dlss_sr'
  | 'dlss_rr'
  | 'fsr'
  | 'xess'
  | 'unknown';

export type PresentMode =
  | 'vsync'
  | 'tearing_vrr'
  | 'frame_gen_dlss_g'
  | 'mailbox'
  | 'immediate'
  | 'unknown';

export type WatchdogState = 'healthy' | 'degraded' | 'stalled' | 'recovering';

export type WarningCode =
  | 'commit_budget_throttled'
  | 'commit_budget_critical'
  | 'pipeline_queue_backpressure'
  | 'vram_pressure'
  | 'vram_budget_shield_active'
  | 'shader_replacement_rejected'
  | 'hwnd_occluded_or_sleep'
  | 'present_failed'
  | 'audio_late'
  | 'frame_gen_stuck'
  | 'pacing_clock_anomaly'
  | 'telemetry_ring_dropped'
  | 'rr_descriptor_high_water';

/** Exact mirror of nohitch.telemetry.v1 schema (accepts legacy kerosene.telemetry.v1) */
export interface TelemetryFrame {
  schema: 'nohitch.telemetry.v1' | 'kerosene.telemetry.v1';
  pid: number;
  timestamp_qpc_us: number;
  cadence_hz: number;
  frame_index: number;
  frame_time_ms: number;
  cpu_ms: number;
  gpu_ms: number;
  fps_instant: number;
  fps_1pct_low: number;
  fps_01pct_low: number;
  pacing_jitter_ms: number;
  shader_queue_depth: number;
  shaders_compiled_total: number;
  vram_used_mb: number;
  vram_budget_mb: number;
  commit_used_mb: number;
  commit_budget_mb: number;
  /** Free commit memory as the Runtime reports it; set when use and cap are not reported. */
  commit_available_mb?: number;
  upscaler_mode: UpscalerMode;
  present_mode: PresentMode;
  watchdog_state: WatchdogState;
  active_warnings: WarningCode[];
}

export type StallCategory =
  | 'gpu_hang'
  | 'shader_compile_saturation'
  | 'dead_hwnd_sleep'
  | 'commit_budget_exhaustion'
  | 'audio_hle_stall'
  | 'unclassified';

/** Exact mirror of nohitch.stall.v1 schema (accepts legacy kerosene.stall.v1) */
export interface StallDiagnostic {
  schema: 'nohitch.stall.v1' | 'kerosene.stall.v1';
  incident_id: string;
  frame_index: number;
  timestamp_qpc_us: number;
  duration_ms: number;
  burst_frames?: number;
  burst_total_ms?: number;
  category: StallCategory;
  dxgi_code: string | null;
  dxgi_meaning: string | null;
  cpu_ms: number;
  gpu_ms: number;
  shader_queue_depth: number;
  commit_used_mb: number;
  commit_budget_mb: number;
  /** Free commit memory as the Runtime reports it; set when use and cap are not reported. */
  commit_available_mb?: number;
  summary: string;
  remediation: string;
}

export interface TuningProfile {
  id: string;
  name: string;
  description: string;
  targetFps: number;
  targetFrameMs: number;
  upscalerMode: UpscalerMode;
  presentMode: PresentMode;
  commitReserveGb: number;
  compileWorkersCap: number;
  subrenderWorkers: number;
  precisionGuardStrict: boolean;
  vramShieldEnabled: boolean;
  telemetryPauseWhenHidden: boolean;
}

export interface PreflightCheck {
  id: string;
  label: string;
  status: 'pass' | 'check' | 'blocked';
  detail: string;
  action?: string;
}

export interface ShaderInventoryItem {
  file: string;
  hash: string;
  stage: string;
  bytes: number;
  lines: number;
  preciseCount: number;
  rayQueries: number;
  hasViews: boolean;
  hasInterface: boolean;
  hasPositions: boolean;
  hasHeap: boolean;
  hasRgb9e5: boolean;
  precisionGuardStatus: 'verified' | 'guarded' | 'standard' | 'fault';
}

export interface ShaderInventory {
  generatedAt: string;
  sourceBase: string;
  totalShaders: number;
  byStage: Record<string, number>;
  withViews: number;
  withInterface: number;
  withRayQuery: number;
  withPrecisionGuard: number;
  totalPreciseQualifiers: number;
  precisionFaults: number;
  items: ShaderInventoryItem[];
}

export const STOCK_PROFILES: TuningProfile[] = [
  {
    id: 'stock-baseline',
    name: 'Stock Baseline',
    description: 'Pure original runtime defaults with safe Commit Budget ceiling and Precision Guard active.',
    targetFps: 60,
    targetFrameMs: 16.67,
    upscalerMode: 'native',
    presentMode: 'tearing_vrr',
    commitReserveGb: 4,
    compileWorkersCap: 6,
    subrenderWorkers: 4,
    precisionGuardStrict: true,
    vramShieldEnabled: true,
    telemetryPauseWhenHidden: true,
  },
  {
    id: '60-fps-locked',
    name: '60 FPS Locked',
    description: 'Vendor-matched upscaling and monotonic QPC pacing for flat 16.67 ms frametimes.',
    targetFps: 60,
    targetFrameMs: 16.67,
    upscalerMode: 'dlss_sr',
    presentMode: 'tearing_vrr',
    commitReserveGb: 4,
    compileWorkersCap: 8,
    subrenderWorkers: 6,
    precisionGuardStrict: true,
    vramShieldEnabled: true,
    telemetryPauseWhenHidden: true,
  },
  {
    id: '120-fps-high-refresh',
    name: '120 FPS High Refresh',
    description: 'High-refresh target (8.33 ms) using vendor-matched frame pacing and 512 MiB VRAM headroom.',
    targetFps: 120,
    targetFrameMs: 8.33,
    upscalerMode: 'dlss_sr',
    presentMode: 'frame_gen_dlss_g',
    commitReserveGb: 4,
    compileWorkersCap: 6,
    subrenderWorkers: 6,
    precisionGuardStrict: true,
    vramShieldEnabled: true,
    telemetryPauseWhenHidden: true,
  },
  {
    id: 'low-commit-safe',
    name: 'Low-Commit Safe Compile',
    description: 'Tight 6 GiB commit reserve and 4-worker bounded PSO queue for heavy first-run shader compilation.',
    targetFps: 60,
    targetFrameMs: 16.67,
    upscalerMode: 'dlss_sr',
    presentMode: 'vsync',
    commitReserveGb: 6,
    compileWorkersCap: 4,
    subrenderWorkers: 4,
    precisionGuardStrict: true,
    vramShieldEnabled: true,
    telemetryPauseWhenHidden: true,
  },
];

/**
 * CapFrameX-aligned time-weighted percentile integral (1% low = 99th pct, 0.1% low = 99.9th pct):
 * returns the FPS value of the single sorted frame where cumulative frame time reaches or exceeds
 * the target percentile of total capture time.
 */
export function computePercentileLowFps(frameTimesMs: readonly number[], percentile: 0.99 | 0.999): number {
  const valid = frameTimesMs.filter((t) => Number.isFinite(t) && t > 0);
  if (valid.length === 0) return 0;
  const sorted = [...valid].sort((a, b) => a - b);
  const totalTime = sorted.reduce((acc, v) => acc + v, 0);
  const cutoffTime = totalTime * percentile;
  let running = 0;
  let frameAtCutoff = sorted[sorted.length - 1];
  for (const ms of sorted) {
    running += ms;
    if (running >= cutoffTime) {
      frameAtCutoff = ms;
      break;
    }
  }
  return frameAtCutoff > 0 ? Number((1000 / frameAtCutoff).toFixed(1)) : 0;
}

export function computeP95JitterMs(frameTimesMs: readonly number[], targetMs: number): number {
  const errors = frameTimesMs
    .filter((t) => Number.isFinite(t) && t > 0)
    .map((t) => Math.abs(t - targetMs))
    .sort((a, b) => a - b);
  if (errors.length === 0) return 0;
  const idx = Math.min(errors.length - 1, Math.floor((errors.length - 1) * 0.95));
  return Number(errors[idx].toFixed(2));
}

export type HardwareVendor = 'nvidia-rtx' | 'amd-rdna' | 'intel-arc';

export function getHardwareGroupLabel(group: string, vendor: HardwareVendor): string {
  if (group === 'Upscaling & Frame Generation' && vendor !== 'nvidia-rtx') {
    return 'Upscaling & Pacing';
  }
  return group;
}

export function clampProfileForHardware(
  profile: TuningProfile,
  vendor: HardwareVendor,
  switchToVendorDefault = false
): TuningProfile {
  const next = { ...profile };
  if (switchToVendorDefault && next.upscalerMode !== 'native') {
    next.upscalerMode =
      vendor === 'nvidia-rtx' ? 'dlss_sr' : vendor === 'amd-rdna' ? 'fsr' : 'xess';
    if (vendor === 'nvidia-rtx' && next.id === '120-fps-high-refresh') {
      next.presentMode = 'frame_gen_dlss_g';
    }
  }
  if (vendor !== 'nvidia-rtx') {
    if (next.upscalerMode === 'dlss_sr' || next.upscalerMode === 'dlss_rr') {
      next.upscalerMode = vendor === 'amd-rdna' ? 'fsr' : 'xess';
    }
    if (next.presentMode === 'frame_gen_dlss_g') {
      next.presentMode = 'tearing_vrr';
    }
  }
  const upscalerText =
    next.upscalerMode === 'dlss_sr'
      ? 'DLSS Super Resolution'
      : next.upscalerMode === 'dlss_rr'
        ? 'DLSS Ray Reconstruction'
        : next.upscalerMode === 'fsr'
          ? 'AMD FSR 3.1'
          : next.upscalerMode === 'xess'
            ? 'Intel XeSS'
            : 'Native resolution';
  const presentText =
    next.presentMode === 'frame_gen_dlss_g'
      ? 'NVIDIA DLSS Frame Generation + Reflex QPC pacing'
      : next.presentMode === 'tearing_vrr'
        ? 'VRR Tearing + monotonic QPC pacing'
        : next.presentMode === 'vsync'
          ? 'VSync pacing'
          : 'Mailbox pacing';
  if (next.id === '60-fps-locked') {
    next.description = `${upscalerText} with ${presentText} targeting flat 16.67 ms frametimes.`;
  } else if (next.id === '120-fps-high-refresh') {
    next.description = `${upscalerText} with ${presentText} targeting 8.33 ms and 512 MiB VRAM headroom.`;
  }
  return next;
}

export function describeDxgiCode(code: string | number | null): string | null {
  if (code === null || code === undefined) return null;
  let hex: string;
  if (typeof code === 'number') {
    hex = `0X${(code >>> 0).toString(16).toUpperCase().padStart(8, '0')}`;
  } else {
    const trimmed = code.trim();
    if (!trimmed) return null;
    if (/^-?\d+$/.test(trimmed)) {
      const low32 = Number(BigInt(trimmed) & 0xffffffffn);
      hex = `0X${(low32 >>> 0).toString(16).toUpperCase().padStart(8, '0')}`;
    } else {
      const stripped = trimmed.toUpperCase().replace(/^0X/, '');
      const low32 = stripped.length > 8 && /^(?:F+|0+)[0-9A-F]{8}$/.test(stripped) ? stripped.slice(-8) : stripped;
      hex = `0X${low32.padStart(8, '0')}`;
    }
  }
  const map: Record<string, string> = {
    '0X887A0001': 'DXGI_ERROR_INVALID_CALL — application provided invalid parameter data (NOT device removal)',
    '0X887A0005': 'DXGI_ERROR_DEVICE_REMOVED — video card physically removed or driver upgrade occurred',
    '0X887A0006': 'DXGI_ERROR_DEVICE_HUNG — application device failed due to badly formed commands',
    '0X887A0007': 'DXGI_ERROR_DEVICE_RESET — device failed due to a badly formed command and was reset',
    '0X887A0020': 'DXGI_ERROR_DRIVER_INTERNAL_ERROR — graphics driver encountered an internal error',
    '0X087A0001': 'DXGI_STATUS_OCCLUDED — window content not visible (non-flip legacy status)',
  };
  return map[hex] ?? 'Unclassified DXGI status code';
}

export function classifyStall(input: {
  frameIndex: number;
  timestampQpcUs: number;
  durationMs: number;
  cpuMs: number;
  gpuMs: number;
  shaderQueueDepth: number;
  commitUsedMb: number;
  commitBudgetMb: number;
  hwndOccluded?: boolean;
  dxgiCode?: string | null;
}): StallDiagnostic {
  const commitRatio = input.commitBudgetMb > 0 ? input.commitUsedMb / input.commitBudgetMb : 0;
  let category: StallCategory = 'gpu_hang';
  let summary = 'GPU execution exceeded frame stall threshold.';
  let remediation = 'Capture DRED breadcrumbs and inspect active Ray Structure View updates.';
  // Never fabricate DXGI error codes the Runtime did not actually report.
  const dxgiCode = input.dxgiCode ?? null;

  if (input.hwndOccluded) {
    category = 'dead_hwnd_sleep';
    summary = 'Presentation paused because display entered sleep or window became occluded.';
    remediation = 'Runtime pauses render & compile queues and checks window visibility before resuming.';
  } else if (commitRatio >= 0.92) {
    category = 'commit_budget_exhaustion';
    summary = 'Windows virtual commit charge crossed 92% of safe Commit Budget during compile load.';
    remediation = 'Switch to Low-Commit Safe Compile profile or raise Windows commit reserve.';
  } else if (input.shaderQueueDepth >= 16) {
    category = 'shader_compile_saturation';
    summary = `Shader pipeline queue backed up (${input.shaderQueueDepth} jobs) and stalled submission.`;
    remediation = 'Cap compile workers below core count and keep bounded blob queue active.';
  } else if (input.cpuMs > input.gpuMs * 2 && input.cpuMs >= 35) {
    category = 'audio_hle_stall';
    summary = 'Host CPU / HLE worker blocked submission thread while GPU waited idle.';
    remediation = 'Check subrender worker count and audio/HLE thread placement.';
  }

  return {
    schema: 'nohitch.stall.v1',
    incident_id: `STALL-${input.frameIndex}`,
    frame_index: input.frameIndex,
    timestamp_qpc_us: input.timestampQpcUs,
    duration_ms: Number(input.durationMs.toFixed(2)),
    burst_frames: 1,
    burst_total_ms: Number(input.durationMs.toFixed(2)),
    category,
    dxgi_code: dxgiCode,
    dxgi_meaning: describeDxgiCode(dxgiCode),
    cpu_ms: Number(input.cpuMs.toFixed(2)),
    gpu_ms: Number(input.gpuMs.toFixed(2)),
    shader_queue_depth: input.shaderQueueDepth,
    commit_used_mb: input.commitUsedMb,
    commit_budget_mb: input.commitBudgetMb,
    summary,
    remediation,
  };
}

export function buildRuntimeLaunchArgs(
  profile: TuningProfile,
  extraOverrides: Record<string, string> = {}
): string[] {
  const base = [
    `NOHITCH_PROFILE=${profile.id}`,
    `NOHITCH_TARGET_FPS=${profile.targetFps}`,
    `NOHITCH_UPSCALER=${profile.upscalerMode}`,
    `NOHITCH_PRESENT_MODE=${profile.presentMode}`,
    `NOHITCH_COMMIT_RESERVE_GB=${profile.commitReserveGb}`,
    `LARP_PIPELINE_WORKERS=${profile.compileWorkersCap}`,
    `NOHITCH_SUBRENDER_WORKERS=${profile.subrenderWorkers}`,
    `NOHITCH_PRECISION_GUARD=${profile.precisionGuardStrict ? 'strict' : 'warn'}`,
    `NOHITCH_VRAM_SHIELD=${profile.vramShieldEnabled ? '1' : '0'}`,
  ];
  for (const [k, v] of Object.entries(extraOverrides)) {
    const key = k.replace(/[^a-z0-9_]/gi, '_').toUpperCase();
    base.push(`NOHITCH_OPT_${key}=${v}`);
  }
  return base;
}
