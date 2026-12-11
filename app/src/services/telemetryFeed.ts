import {
  classifyStall,
  computeP95JitterMs,
  computePercentileLowFps,
  type HardwareVendor,
  type PreflightCheck,
  type StallDiagnostic,
  type TelemetryFrame,
  type TuningProfile,
  type WarningCode,
} from '../contracts/telemetry';
import { NOT_WIRED_LABEL } from '../contracts/launch';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';
import type { HostProbeReport } from './tauriBridge';

export interface TelemetryStreamSample {
  frame: TelemetryFrame;
  stallFlag: StallDiagnostic | null;
  shaderEvent: boolean;
}

export interface TelemetrySimulatorState {
  samples: TelemetryStreamSample[];
  historyMs: number[];
  stalls: StallDiagnostic[];
  frameIndex: number;
  shadersCompiled: number;
  qpcUs: number;
  pendingBurstFrames: number;
  pendingCommitSpikeFrames: number;
  pendingStallMs: number | null;
  pendingSleepFrames: number;
  lastStallCategory: string | null;
  lastStallFrameIndex: number;
}

interface SeedTracker {
  sortedHistory: number[];
  sortedJitter: number[];
  keepSample: boolean;
}

function insertSorted(arr: number[], value: number): void {
  let lo = 0;
  let hi = arr.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (arr[mid] < value) lo = mid + 1;
    else hi = mid;
  }
  arr.splice(lo, 0, value);
}

function computePercentileLowsFromSorted(sorted: readonly number[]): { low1: number; low01: number } {
  const n = sorted.length;
  if (n === 0) return { low1: 0, low01: 0 };
  let totalTime = 0;
  for (let i = 0; i < n; i += 1) totalTime += sorted[i];
  const cutoff1 = totalTime * 0.99;
  const cutoff01 = totalTime * 0.999;
  let running = 0;
  let frame1 = sorted[n - 1];
  let frame01 = sorted[n - 1];
  let found1 = false;
  for (let i = 0; i < n; i += 1) {
    const ms = sorted[i];
    running += ms;
    if (!found1 && running >= cutoff1) {
      frame1 = ms;
      found1 = true;
    }
    if (running >= cutoff01) {
      frame01 = ms;
      break;
    }
  }
  return {
    low1: frame1 > 0 ? Number((1000 / frame1).toFixed(1)) : 0,
    low01: frame01 > 0 ? Number((1000 / frame01).toFixed(1)) : 0,
  };
}

export function createInitialTelemetryState(profile: TuningProfile): TelemetrySimulatorState {
  const state: TelemetrySimulatorState = {
    samples: [],
    historyMs: [],
    stalls: [],
    frameIndex: 1000,
    shadersCompiled: 412,
    qpcUs: 84_200_000,
    pendingBurstFrames: 0,
    pendingCommitSpikeFrames: 0,
    pendingStallMs: null,
    pendingSleepFrames: 0,
    lastStallCategory: null,
    lastStallFrameIndex: 0,
  };
  const seedFrames = 1000;
  const keepSamples = 600;
  const tracker: SeedTracker = {
    sortedHistory: [],
    sortedJitter: [],
    keepSample: false,
  };
  // Seed a clean 1,000-frame session (~16.7 s at 60 Hz) with smooth ~16.5 ms frames and a single
  // visible 54.8 ms spike so CapFrameX 1% low (~57 FPS) and 0.1% low (18.2 FPS) match the trace exactly.
  for (let i = 0; i < seedFrames; i += 1) {
    if (i === 860) state.pendingStallMs = 54.8;
    tracker.keepSample = i >= seedFrames - keepSamples;
    stepTelemetrySimulatorInternal(state, profile, keepSamples, tracker);
  }
  return state;
}

function deterministicNoise(index: number): number {
  const s = Math.sin(index * 12.9898) * 43758.5453;
  return s - Math.floor(s);
}

export function stepTelemetrySimulator(
  state: TelemetrySimulatorState,
  profile: TuningProfile,
  maxSamples = 600
): TelemetryStreamSample {
  return stepTelemetrySimulatorInternal(state, profile, maxSamples, null);
}

function stepTelemetrySimulatorInternal(
  state: TelemetrySimulatorState,
  profile: TuningProfile,
  maxSamples: number,
  seedTracker: SeedTracker | null
): TelemetryStreamSample {
  state.frameIndex += 1;
  const n = deterministicNoise(state.frameIndex);
  const baseTarget = profile.targetFrameMs;

  let shaderQueue = 0;
  let shaderEvent = false;
  let frameMs = baseTarget * (0.94 + n * 0.11);
  let cpuMs = frameMs * (0.42 + n * 0.08);
  let gpuMs = frameMs * (0.76 + n * 0.09);

  if (state.pendingBurstFrames > 0) {
    shaderQueue = 20 + Math.round(n * 10);
    state.shadersCompiled += 2;
    shaderEvent = true;
    // Peak frame of a shader burst crosses the 50 ms stall threshold so saturation classification is reachable.
    if (state.pendingBurstFrames === 8) {
      frameMs = 53.6;
      cpuMs = 28.4;
      gpuMs = 19.2;
    } else {
      frameMs += 6.2 + n * 4.2;
      cpuMs += 4.6;
    }
    state.pendingBurstFrames -= 1;
  } else if (state.frameIndex % 67 === 0) {
    shaderQueue = 3;
    state.shadersCompiled += 1;
    shaderEvent = true;
  }

  const commitBudgetMb = Math.max(8192, 24576 - profile.commitReserveGb * 1024);
  let commitUsedMb = 6420 + shaderQueue * 95 + Math.round(n * 120);
  if (state.pendingCommitSpikeFrames > 0) {
    commitUsedMb = Math.round(commitBudgetMb * 0.95);
    frameMs = Math.max(frameMs, 58.2);
    cpuMs = 46.0;
    state.pendingCommitSpikeFrames -= 1;
  }

  const hwndOccluded = state.pendingSleepFrames > 0;
  if (hwndOccluded) {
    state.pendingSleepFrames -= 1;
    frameMs = 62.0;
    cpuMs = 2.1;
    gpuMs = 0.0;
  }

  if (state.pendingStallMs !== null) {
    frameMs = state.pendingStallMs;
    gpuMs = state.pendingStallMs * 0.88;
    cpuMs = 9.4;
    state.pendingStallMs = null;
  }

  state.qpcUs += Math.round(frameMs * 1000);

  const vramBudgetMb = 11468;
  const vramBase = profile.presentMode === 'frame_gen_dlss_g' ? 8650 : 7920;
  const vramUsedMb = vramBase + Math.round(n * 210);

  const warnings: WarningCode[] = [];
  if (commitUsedMb / commitBudgetMb >= 0.92) warnings.push('commit_budget_critical');
  else if (commitUsedMb / commitBudgetMb >= 0.82) warnings.push('commit_budget_throttled');
  if (shaderQueue >= 16) warnings.push('pipeline_queue_backpressure');
  if (vramUsedMb / vramBudgetMb >= 0.85) warnings.push('vram_pressure');
  if (hwndOccluded) warnings.push('hwnd_occluded_or_sleep');

  // Keep 1,000-sample rolling history so 1% low and 0.1% low separate cleanly (CapFrameX guidance).
  state.historyMs.push(frameMs);
  if (state.historyMs.length > 1000) {
    state.historyMs.shift();
  }
  if (seedTracker && Number.isFinite(frameMs) && frameMs > 0) {
    insertSorted(seedTracker.sortedHistory, frameMs);
    insertSorted(seedTracker.sortedJitter, Math.abs(frameMs - baseTarget));
  }

  const isStall = frameMs >= Math.max(50, baseTarget * 3) || hwndOccluded;
  const watchdogState = hwndOccluded
    ? 'recovering'
    : isStall
      ? 'stalled'
      : warnings.length > 0
        ? 'degraded'
        : 'healthy';

  let fps1PctLow = 0;
  let fps01PctLow = 0;
  let pacingJitterMs = 0;
  if (!seedTracker) {
    fps1PctLow = computePercentileLowFps(state.historyMs, 0.99);
    fps01PctLow = computePercentileLowFps(state.historyMs, 0.999);
    pacingJitterMs = computeP95JitterMs(state.historyMs, baseTarget);
  } else if (seedTracker.keepSample) {
    const lows = computePercentileLowsFromSorted(seedTracker.sortedHistory);
    fps1PctLow = lows.low1;
    fps01PctLow = lows.low01;
    const jitterLen = seedTracker.sortedJitter.length;
    pacingJitterMs =
      jitterLen > 0
        ? Number(seedTracker.sortedJitter[Math.min(jitterLen - 1, Math.floor((jitterLen - 1) * 0.95))].toFixed(2))
        : 0;
  }

  const frame: TelemetryFrame = {
    schema: 'nohitch.telemetry.v1',
    pid: 18420,
    timestamp_qpc_us: state.qpcUs,
    cadence_hz: 60,
    frame_index: state.frameIndex,
    frame_time_ms: Number(frameMs.toFixed(2)),
    cpu_ms: Number(cpuMs.toFixed(2)),
    gpu_ms: Number(gpuMs.toFixed(2)),
    fps_instant: frameMs > 0 ? Number((1000 / frameMs).toFixed(1)) : 0,
    fps_1pct_low: fps1PctLow,
    fps_01pct_low: fps01PctLow,
    pacing_jitter_ms: pacingJitterMs,
    shader_queue_depth: shaderQueue,
    shaders_compiled_total: state.shadersCompiled,
    vram_used_mb: vramUsedMb,
    vram_budget_mb: vramBudgetMb,
    commit_used_mb: commitUsedMb,
    commit_budget_mb: commitBudgetMb,
    upscaler_mode: profile.upscalerMode,
    present_mode: profile.presentMode,
    watchdog_state: watchdogState,
    active_warnings: warnings,
  };

  let stallFlag: StallDiagnostic | null = null;
  if (isStall) {
    const candidate = classifyStall({
      frameIndex: state.frameIndex,
      timestampQpcUs: state.qpcUs,
      durationMs: frameMs,
      cpuMs,
      gpuMs,
      shaderQueueDepth: shaderQueue,
      commitUsedMb,
      commitBudgetMb,
      hwndOccluded,
    });
    // Coalesce consecutive frames of the same ongoing incident into one Stall Diagnostic,
    // tracking exact burst frame count and total burst duration so 1% low impact is transparent.
    const isDuplicateRun =
      state.lastStallCategory === candidate.category &&
      state.frameIndex - state.lastStallFrameIndex <= 8;
    if (!isDuplicateRun) {
      stallFlag = candidate;
      state.stalls = [candidate, ...state.stalls].slice(0, 24);
      state.lastStallCategory = candidate.category;
      state.lastStallFrameIndex = state.frameIndex;
    } else if (state.stalls.length > 0 && state.stalls[0].category === candidate.category) {
      const prev = state.stalls[0];
      const updated: StallDiagnostic = {
        ...prev,
        duration_ms: Number(Math.max(prev.duration_ms, frameMs).toFixed(2)),
        burst_frames: (prev.burst_frames ?? 1) + 1,
        burst_total_ms: Number(((prev.burst_total_ms ?? prev.duration_ms) + frameMs).toFixed(1)),
      };
      state.stalls = [updated, ...state.stalls.slice(1)];
      state.lastStallFrameIndex = state.frameIndex;
    }
  }

  const entry: TelemetryStreamSample = { frame, stallFlag, shaderEvent };
  if (seedTracker) {
    if (seedTracker.keepSample) {
      state.samples.push(entry);
    }
  } else {
    state.samples = [...state.samples, entry].slice(-maxSamples);
  }
  return entry;
}

export function evaluatePreflightChecks(
  shaderCount: number,
  precisionFaults: number,
  profile: TuningProfile,
  vendor: HardwareVendor = 'nvidia-rtx',
  simulateFault = false,
  hostProbe:
    | (Pick<
        HostProbeReport,
        'os' | 'arch' | 'cpu_logical_cores' | 'state_dir_writable' | 'cache_save_isolated' | 'cache_save_isolation_reason'
      > &
        Partial<Pick<HostProbeReport, 'install_dir' | 'install_dir_safe' | 'install_dir_warning'>>)
    | null = null,
  t: TranslateFn = defaultTranslate,
  tBackend: (raw: string) => string = (raw) => raw
): { verdict: 'READY' | 'CHECK' | 'BLOCKED'; checks: PreflightCheck[] } {
  const upscalerInvalidForVendor =
    vendor !== 'nvidia-rtx' &&
    (profile.upscalerMode === 'dlss_sr' || profile.upscalerMode === 'dlss_rr');
  const frameGenInvalidForVendor =
    vendor !== 'nvidia-rtx' && profile.presentMode === 'frame_gen_dlss_g';
  const vendorMismatch = upscalerInvalidForVendor || frameGenInvalidForVendor;
  // The Deck offers these, but the Runtime has no support for them yet, so nothing is sent.
  const unsentUpscaler =
    profile.upscalerMode === 'xess'
      ? 'Intel XeSS'
      : profile.upscalerMode === 'dlss_rr'
        ? 'DLSS Ray Reconstruction'
        : null;
  const preciseFault = precisionFaults > 0 || simulateFault;
  const notWiredLabel = t('launch.notWiredLabel') || NOT_WIRED_LABEL;

  const checks: PreflightCheck[] = [
    {
      id: 'd3d12-agility',
      label: t('preflight.check.hostProbe.label'),
      status: hostProbe && !hostProbe.state_dir_writable ? 'blocked' : 'pass',
      detail: hostProbe
        ? t(
            hostProbe.state_dir_writable
              ? 'preflight.check.hostProbe.detailWritable'
              : 'preflight.check.hostProbe.detailNotWritable',
            { os: hostProbe.os, arch: hostProbe.arch, cores: hostProbe.cpu_logical_cores }
          )
        : t('preflight.check.hostProbe.detailPreview'),
      action:
        hostProbe && !hostProbe.state_dir_writable
          ? t('preflight.check.hostProbe.action')
          : undefined,
    },
    {
      id: 'install-folder',
      label: t('preflight.check.installFolder.label'),
      status:
        hostProbe && hostProbe.install_dir_safe === false
          ? 'check'
          : hostProbe && hostProbe.install_dir_safe === true
            ? 'pass'
            : 'unchecked',
      detail:
        hostProbe && hostProbe.install_dir_safe === false
          ? hostProbe.install_dir_warning?.trim()
            ? tBackend(hostProbe.install_dir_warning.trim())
            : t('preflight.check.installFolder.detailUnsafeDefault')
          : hostProbe && hostProbe.install_dir_safe === true
            ? hostProbe.install_dir?.trim()
              ? t('preflight.check.installFolder.detailSafePath', { path: hostProbe.install_dir.trim() })
              : t('preflight.check.installFolder.detailSafeGeneric')
            : t('preflight.check.installFolder.detailUnchecked'),
      action:
        hostProbe && hostProbe.install_dir_safe === false
          ? t('preflight.check.installFolder.action')
          : undefined,
    },
    {
      id: 'shader-precision',
      label: t('preflight.check.shaderPrecision.label'),
      // Only the bundled shader inventory moves this check: the Runtime does not read the
      // Strict Precision Guard setting yet, so turning it off changes nothing at launch.
      status: preciseFault ? 'blocked' : 'pass',
      detail: preciseFault
        ? t('preflight.check.shaderPrecision.detailFault')
        : `${t('preflight.check.shaderPrecision.detailPass', { count: shaderCount })}${
            profile.precisionGuardStrict
              ? ''
              : t('preflight.check.shaderPrecision.detailNotWiredSuffix', { notWiredLabel })
          }`,
      action: preciseFault ? t('preflight.check.shaderPrecision.action') : undefined,
    },
    {
      id: 'vendor-upscaler',
      label:
        vendor === 'nvidia-rtx'
          ? t('preflight.check.vendorUpscaler.labelNvidia')
          : t('preflight.check.vendorUpscaler.labelOther'),
      status: vendorMismatch ? 'blocked' : unsentUpscaler ? 'check' : 'pass',
      detail: frameGenInvalidForVendor
        ? t('preflight.check.vendorUpscaler.detailFgInvalid', { vendor })
        : upscalerInvalidForVendor
          ? t('preflight.check.vendorUpscaler.detailUpscalerInvalid', {
              upscalerMode: profile.upscalerMode,
              vendor,
            })
          : unsentUpscaler
            ? t('preflight.check.vendorUpscaler.detailUnsent', { upscaler: unsentUpscaler })
            : t('preflight.check.vendorUpscaler.detailMatch', {
                upscalerMode: profile.upscalerMode,
                presentMode: profile.presentMode,
                vendor,
              }),
      action: vendorMismatch
        ? t('preflight.check.vendorUpscaler.actionMismatch')
        : unsentUpscaler
          ? vendor === 'nvidia-rtx'
            ? t('preflight.check.vendorUpscaler.actionUnsentNvidia')
            : t('preflight.check.vendorUpscaler.actionUnsentOther')
          : undefined,
    },
    {
      id: 'commit-headroom',
      label: t('preflight.check.commitHeadroom.label'),
      status: 'pass',
      detail: t('preflight.check.commitHeadroom.detail', {
        reserveGb: profile.commitReserveGb,
        compileWorkers: profile.compileWorkersCap,
      }),
      action: undefined,
    },
    {
      id: 'flip-isolation',
      label: t('preflight.check.flipIsolation.label'),
      status: profile.telemetryPauseWhenHidden ? 'pass' : 'check',
      detail: profile.telemetryPauseWhenHidden
        ? t('preflight.check.flipIsolation.detailPaused')
        : t('preflight.check.flipIsolation.detailActive'),
      action: !profile.telemetryPauseWhenHidden
        ? t('preflight.check.flipIsolation.action')
        : undefined,
    },
    {
      id: 'clean-paths',
      label: t('preflight.check.cleanPaths.label'),
      status: hostProbe && !hostProbe.cache_save_isolated ? 'blocked' : 'pass',
      detail: hostProbe
        ? hostProbe.cache_save_isolated
          ? t('preflight.check.cleanPaths.detailIsolated')
          : hostProbe.cache_save_isolation_reason
            ? t('preflight.check.cleanPaths.detailOverlapWithReason', {
                reason: tBackend(hostProbe.cache_save_isolation_reason),
              })
            : t('preflight.check.cleanPaths.detailOverlap')
        : t('preflight.check.cleanPaths.detailPreview'),
      action:
        hostProbe && !hostProbe.cache_save_isolated
          ? t('preflight.check.cleanPaths.action')
          : undefined,
    },
  ];

  const hasBlocked = checks.some((c) => c.status === 'blocked');
  const hasCheck = checks.some((c) => c.status === 'check');
  return {
    verdict: hasBlocked ? 'BLOCKED' : hasCheck ? 'CHECK' : 'READY',
    checks,
  };
}
