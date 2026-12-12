import {
  classifyStall,
  computeP95JitterMs,
  computePercentileLowFps,
  NO_REPLACEMENT_SHADERS_LABEL,
  type HardwareVendor,
  type PreflightCheck,
  type StallDiagnostic,
  type TelemetryFrame,
  type TuningProfile,
  type WarningCode,
} from '../contracts/telemetry';
import { NOT_WIRED_LABEL } from '../contracts/launch';
import type { StallFeedRead, TelemetryFeedRead } from '../contracts/runtimeFeed';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';
import { attachStallToSamples, liveSampleFor } from './liveCapture';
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

/** Empty honest starting state for Tauri desktop (0 frames, 0 stalls, no invented data). */
export function createEmptyTelemetryState(): TelemetrySimulatorState {
  return {
    samples: [],
    historyMs: [],
    stalls: [],
    frameIndex: 0,
    shadersCompiled: 0,
    qpcUs: 0,
    pendingBurstFrames: 0,
    pendingCommitSpikeFrames: 0,
    pendingStallMs: null,
    pendingSleepFrames: 0,
    lastStallCategory: null,
    lastStallFrameIndex: 0,
  };
}

/** Dev-only simulated inject/fault controls are NEVER allowed inside Tauri desktop or production builds. */
export function allowSimulatedControls(isDesktop: boolean, isDev: boolean): boolean {
  return isDev && !isDesktop;
}

/** Honest top-bar connection badge based on real Tauri desktop vs browser preview and runtime state. */
export function describeConnectionBadge(
  input: {
    isDesktop: boolean;
    liveRuntimeConnected: boolean;
    runtimeRunning: boolean;
    launchState: 'standby' | 'launching' | 'hidden-gaming';
  },
  t: TranslateFn = defaultTranslate
): string {
  if (!input.isDesktop) return t('topbar.badgeBrowserPreview');
  if (input.liveRuntimeConnected) return t('topbar.badgeLiveRuntime');
  if (input.launchState === 'launching') return t('topbar.badgeLaunching');
  if (input.runtimeRunning) return t('topbar.badgeWaitingFrames');
  return t('topbar.badgeDesktopIdle');
}

/** Whether the desktop live telemetry poller should stay active (keeps capturing during hidden-gaming!). */
export function shouldPollLiveTelemetry(input: {
  isDesktop: boolean;
  manualPaused: boolean;
  hiddenPaused: boolean;
  launchState: 'standby' | 'launching' | 'hidden-gaming';
  runtimeRunning: boolean;
}): boolean {
  if (!input.isDesktop || input.manualPaused) return false;
  if (input.runtimeRunning || input.launchState === 'hidden-gaming') return true;
  return !input.hiddenPaused;
}

export type TelemetrySessionMode = 'empty' | 'live' | 'last-run' | 'simulated';

export interface LivePollCursor {
  wasLive: boolean;
  hadLiveFrame: boolean;
  awaitingFreshLaunch: boolean;
  lastFrameIndex: number;
  lastPid: number;
  lastTimestampUs: number;
}

export function createInitialLiveCursor(): LivePollCursor {
  return {
    wasLive: false,
    hadLiveFrame: false,
    awaitingFreshLaunch: false,
    lastFrameIndex: -1,
    lastPid: -1,
    lastTimestampUs: -1,
  };
}

export interface LaunchTelemetryResetCallbacks {
  setSimState: (state: TelemetrySimulatorState) => void;
  setCursor: (cursor: LivePollCursor) => void;
  clearSelectedStall: () => void;
  clearSelectedFrameIndex?: () => void;
  setLiveConnected?: (connected: boolean) => void;
  setSessionMode?: (mode: TelemetrySessionMode) => void;
  clearLastRunAt?: () => void;
  clearHeroAvgMs?: () => void;
}

/**
 * Resets live telemetry state, cursor, and UI selection immediately when the Control Deck
 * starts a fresh Runtime launch, so an earlier run's frames/stalls can never merge into it.
 */
export function resetLiveTelemetryForLaunch(
  callbacks: LaunchTelemetryResetCallbacks
): { state: TelemetrySimulatorState; cursor: LivePollCursor } {
  const state = createEmptyTelemetryState();
  const cursor: LivePollCursor = { ...createInitialLiveCursor(), awaitingFreshLaunch: true };
  callbacks.setSimState(state);
  callbacks.setCursor(cursor);
  callbacks.clearSelectedStall();
  callbacks.clearSelectedFrameIndex?.();
  callbacks.setLiveConnected?.(false);
  callbacks.setSessionMode?.('empty');
  callbacks.clearLastRunAt?.();
  callbacks.clearHeroAvgMs?.();
  return { state, cursor };
}

export interface LivePollResult {
  connected: boolean;
  sessionMode: TelemetrySessionMode;
  cursor: LivePollCursor;
  changed: boolean;
  lastRunAgeMs: number | null;
  resetSelectedStall: boolean;
}

/**
 * Applies one desktop IPC poll result to `state` without ever seeding fake simulated frames.
 * - Live fresh frames append cleanly; initial connect, startup idle-last -> live transition,
 *   frame/timestamp regression, or PID change resets the buffer cleanly.
 * - Stale/idle disconnect preserves the real session's frames, stalls, and `lastPid` and marks `last-run`.
 * - A stale `telemetry.v1.json` read on startup populates `last-run` cleanly (`hadLiveFrame: false`) with its age.
 */
export function applyLiveTelemetryPoll(
  state: TelemetrySimulatorState,
  telemetry: TelemetryFeedRead,
  stall: StallFeedRead,
  cursor: LivePollCursor
): LivePollResult {
  let { wasLive, hadLiveFrame, awaitingFreshLaunch, lastFrameIndex, lastPid, lastTimestampUs } = cursor;
  let changed = false;
  let resetSelectedStall = false;

  if (telemetry.status === 'live' && telemetry.frame) {
    const liveFrame = telemetry.frame;
    const frameRegressed = lastFrameIndex >= 0 && liveFrame.frame_index < lastFrameIndex;
    const timestampRegressed = lastTimestampUs >= 0 && liveFrame.timestamp_qpc_us < lastTimestampUs;
    const pidChanged = liveFrame.pid > 0 && lastPid > 0 && liveFrame.pid !== lastPid;
    const shouldReset =
      !hadLiveFrame || state.samples.length === 0 || frameRegressed || timestampRegressed || pidChanged;

    if (shouldReset) {
      lastPid = liveFrame.pid;
      lastFrameIndex = -1;
      lastTimestampUs = -1;
      state.samples = [];
      state.historyMs = [];
      state.stalls = [];
      resetSelectedStall = true;
      changed = true;
    } else {
      // Same run continues (or resumed after a >5 s quiet gap): keep samples & stalls.
      if (liveFrame.pid > 0 && lastPid <= 0) {
        lastPid = liveFrame.pid;
      }
      if (!wasLive) {
        changed = true;
      }
    }
    wasLive = true;
    hadLiveFrame = true;
    awaitingFreshLaunch = false;
    const stallPidMatches =
      stall.runtimePid == null || liveFrame.pid === 0 || stall.runtimePid === liveFrame.pid;
    const incomingStall = stall.status === 'live' && stall.stall && stallPidMatches ? stall.stall : null;
    if (liveFrame.frame_index > lastFrameIndex) {
      lastFrameIndex = liveFrame.frame_index;
      lastTimestampUs = liveFrame.timestamp_qpc_us;
      state.historyMs.push(liveFrame.frame_time_ms);
      if (state.historyMs.length > 1000) state.historyMs.shift();
      state.samples = [
        ...state.samples,
        liveSampleFor(liveFrame, incomingStall ? [incomingStall, ...state.stalls] : state.stalls),
      ].slice(-600);
      changed = true;
    }
    if (
      incomingStall &&
      !state.stalls.some((s) => s.incident_id === incomingStall.incident_id)
    ) {
      state.stalls = [incomingStall, ...state.stalls].slice(0, 24);
      // The diagnostic can arrive after its frame: mark that frame if it is still shown.
      state.samples = attachStallToSamples(state.samples, incomingStall);
      changed = true;
    }
    return {
      connected: true,
      sessionMode: 'live',
      cursor: { wasLive, hadLiveFrame, awaitingFreshLaunch, lastFrameIndex, lastPid, lastTimestampUs },
      changed,
      lastRunAgeMs: null,
      resetSelectedStall,
    };
  }

  // Not live: NEVER reseed fake simulator frames and NEVER overwrite `lastPid` with 0.
  if (wasLive) {
    wasLive = false;
    const stallPidMatches =
      stall.runtimePid == null || lastPid <= 0 || stall.runtimePid === lastPid;
    if (
      stall.status === 'live' &&
      stall.stall &&
      stallPidMatches &&
      !state.stalls.some((s) => s.incident_id === stall.stall!.incident_id)
    ) {
      state.stalls = [stall.stall, ...state.stalls].slice(0, 24);
      state.samples = attachStallToSamples(state.samples, stall.stall);
    }
    changed = true;
    return {
      connected: false,
      sessionMode: state.samples.length > 0 ? 'last-run' : 'empty',
      cursor: { wasLive, hadLiveFrame, awaitingFreshLaunch, lastFrameIndex, lastPid, lastTimestampUs },
      changed,
      lastRunAgeMs: telemetry.ageMs,
      resetSelectedStall: false,
    };
  }

  // Startup / idle with an existing last-run telemetry.v1.json on disk: load once as last-run (idle).
  // Keep `hadLiveFrame: false` so the first real live frame ALWAYS wipes this startup snapshot.
  // Never re-load a pre-launch idle-last file while `awaitingFreshLaunch` is true.
  if (
    !awaitingFreshLaunch &&
    telemetry.status === 'idle-last' &&
    telemetry.frame &&
    state.samples.length === 0
  ) {
    const lastFrame = telemetry.frame;
    lastFrameIndex = lastFrame.frame_index;
    lastTimestampUs = lastFrame.timestamp_qpc_us;
    if (lastFrame.pid > 0) lastPid = lastFrame.pid;
    state.historyMs = [lastFrame.frame_time_ms];
    state.samples = [liveSampleFor(lastFrame, stall.stall ? [stall.stall] : [])];
    if (stall.stall && !state.stalls.some((s) => s.incident_id === stall.stall!.incident_id)) {
      state.stalls = [stall.stall];
    }
    return {
      connected: false,
      sessionMode: 'last-run',
      cursor: {
        wasLive: false,
        hadLiveFrame: false,
        awaitingFreshLaunch: false,
        lastFrameIndex,
        lastPid,
        lastTimestampUs,
      },
      changed: true,
      lastRunAgeMs: telemetry.ageMs,
      resetSelectedStall: false,
    };
  }

  return {
    connected: false,
    sessionMode: state.samples.length > 0 ? 'last-run' : 'empty',
    cursor: { wasLive: false, hadLiveFrame, awaitingFreshLaunch, lastFrameIndex, lastPid, lastTimestampUs },
    changed: false,
    lastRunAgeMs: awaitingFreshLaunch ? null : telemetry.ageMs,
    resetSelectedStall: false,
  };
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

export interface PreflightShaderBreakdown {
  verified: number;
  guarded: number;
  standard: number;
}

export interface PreflightEvalOptions {
  isDesktop?: boolean;
  probePending?: boolean;
  probeError?: string | null;
  shaderBreakdown?: PreflightShaderBreakdown;
  t?: TranslateFn;
  tBackend?: (raw: string) => string;
}

type PreflightHostProbe = Partial<HostProbeReport> &
  Pick<
    HostProbeReport,
    'os' | 'arch' | 'cpu_logical_cores' | 'state_dir_writable' | 'cache_save_isolated' | 'cache_save_isolation_reason'
  >;

function isKnownHardwareVendor(v: string | undefined): v is HardwareVendor {
  return v === 'nvidia-rtx' || v === 'amd-rdna' || v === 'intel-arc';
}

export function evaluatePreflightChecks(
  shaderCount: number,
  precisionFaults: number,
  profile: TuningProfile,
  vendor: HardwareVendor = 'nvidia-rtx',
  simulateFault = false,
  hostProbe: PreflightHostProbe | null = null,
  optionsOrT: PreflightEvalOptions | TranslateFn = {},
  tBackendArg?: (raw: string) => string
): { verdict: 'READY' | 'CHECK' | 'BLOCKED'; checks: PreflightCheck[] } {
  const options: PreflightEvalOptions = typeof optionsOrT === 'function' ? {} : optionsOrT;
  const t: TranslateFn =
    typeof optionsOrT === 'function' ? optionsOrT : (options.t ?? defaultTranslate);
  const tBackend: (raw: string) => string =
    typeof optionsOrT === 'function'
      ? (tBackendArg ?? ((raw) => raw))
      : (options.tBackend ?? tBackendArg ?? ((raw) => raw));
  const isDesktop = options.isDesktop ?? false;
  const probePending = Boolean(isDesktop && options.probePending && !hostProbe && !options.probeError);
  const probeError = isDesktop && options.probeError ? options.probeError : null;

  const dxgiValid = Boolean(
    hostProbe &&
      hostProbe.probe_mode === 'real_dxgi' &&
      hostProbe.adapter_name &&
      hostProbe.adapter_name.trim() !== '' &&
      hostProbe.adapter_name !== 'Unknown GPU Adapter'
  );
  const dxgiFallback = Boolean(hostProbe && !dxgiValid && hostProbe.probe_mode !== undefined);

  // Use the real probed GPU vendor when DXGI succeeded, rather than only the UI vendor toggle default.
  const effectiveVendor: HardwareVendor =
    dxgiValid && isKnownHardwareVendor(hostProbe?.vendor_profile) ? hostProbe.vendor_profile : vendor;

  const upscalerInvalidForVendor =
    effectiveVendor !== 'nvidia-rtx' &&
    (profile.upscalerMode === 'dlss_sr' || profile.upscalerMode === 'dlss_rr');
  const frameGenInvalidForVendor =
    effectiveVendor !== 'nvidia-rtx' && profile.presentMode === 'frame_gen_dlss_g';
  const vendorMismatch = upscalerInvalidForVendor || frameGenInvalidForVendor;
  // The Deck offers these, but the Runtime has no support for them yet, so nothing is sent.
  const unsentUpscaler =
    profile.upscalerMode === 'xess'
      ? 'Intel XeSS'
      : profile.upscalerMode === 'dlss_rr'
        ? 'DLSS Ray Reconstruction'
        : null;

  // Missing optional runtime DLLs (Streamline for DLSS FG, FSR via LARP_FSR_PATH).
  // DLSS Super Resolution uses the system NVIDIA driver's NGX core (_nvngx.dll) automatically.
  const missingStreamline =
    !vendorMismatch &&
    profile.presentMode === 'frame_gen_dlss_g' &&
    hostProbe?.streamline_dlls_present === false;
  const missingFsrDll =
    !vendorMismatch &&
    profile.upscalerMode === 'fsr' &&
    hostProbe?.fsr_dll_present === false;

  const preciseFault = precisionFaults > 0 || simulateFault;
  const notWiredLabel = t('launch.notWiredLabel') || NOT_WIRED_LABEL;

  // Host OS & GPU Probe row
  let hostStatus: PreflightCheck['status'] = 'pass';
  let hostDetail: string;
  let hostAction: string | undefined;
  let hostActionKind: PreflightCheck['actionKind'];

  if (probeError) {
    hostStatus = 'blocked';
    hostDetail = t('preflight.check.hostProbe.detailFailed', { error: tBackend(probeError) });
    hostAction = t('preflight.check.hostProbe.actionRetry');
    hostActionKind = 'rerun-probe';
  } else if (probePending) {
    hostStatus = 'check';
    hostDetail = t('preflight.check.hostProbe.detailPending');
    hostAction = t('preflight.check.hostProbe.actionRetry');
    hostActionKind = 'rerun-probe';
  } else if (hostProbe) {
    const vramStr =
      typeof hostProbe.dedicated_vram_mb === 'number' && hostProbe.dedicated_vram_mb > 0
        ? t('preflight.check.hostProbe.vramKnown', { gib: (hostProbe.dedicated_vram_mb / 1024).toFixed(1) })
        : t('preflight.check.hostProbe.vramUnknown');
    const dxrStr = hostProbe.dxr_tier
      ? t('preflight.check.hostProbe.dxrKnown', { tier: hostProbe.dxr_tier })
      : t('preflight.check.hostProbe.dxrUnknown');
    const gpuSummary = dxgiValid
      ? t('preflight.check.hostProbe.gpuValid', {
          adapter: hostProbe.adapter_name ?? '',
          vram: vramStr,
          dxr: dxrStr,
        })
      : t('preflight.check.hostProbe.gpuFallback', { mode: hostProbe.probe_mode ?? 'fallback' });
    const folderSummary = hostProbe.state_dir_writable
      ? t('preflight.check.hostProbe.folderWritable')
      : t('preflight.check.hostProbe.folderNotWritable');

    if (!hostProbe.state_dir_writable) {
      hostStatus = 'blocked';
      hostAction = t('preflight.check.hostProbe.actionRetry');
      hostActionKind = 'rerun-probe';
    } else if (dxgiFallback) {
      hostStatus = 'check';
      hostAction = t('preflight.check.hostProbe.actionRetry');
      hostActionKind = 'rerun-probe';
    }
    hostDetail = t('preflight.check.hostProbe.detailMeasured', {
      os: hostProbe.os,
      arch: hostProbe.arch,
      cores: hostProbe.cpu_logical_cores,
      gpu: gpuSummary,
      folder: folderSummary,
    });
  } else if (isDesktop) {
    hostStatus = 'check';
    hostDetail = t('preflight.check.hostProbe.detailIncomplete');
    hostAction = t('preflight.check.hostProbe.actionRun');
    hostActionKind = 'rerun-probe';
  } else {
    hostDetail = t('preflight.check.hostProbe.detailPreviewDxgi');
  }

  // Shader Precision Guards row
  const breakdown = options.shaderBreakdown;
  const manifestSummary =
    shaderCount === 0
      ? NO_REPLACEMENT_SHADERS_LABEL
      : breakdown
        ? t('preflight.check.shaderPrecision.manifestBreakdown', {
            count: shaderCount,
            verified: breakdown.verified,
            guarded: breakdown.guarded,
            standard: breakdown.standard,
          })
        : t('preflight.check.shaderPrecision.manifestSimple', { count: shaderCount });
  const shaderDetailBase =
    hostProbe && typeof hostProbe.shader_replace_dir_count === 'number'
      ? hostProbe.shader_replace_dir_count > 0
        ? t('preflight.check.shaderPrecision.detailBundledWithInstallDir', {
            manifest: manifestSummary,
            installNote: t('preflight.check.shaderPrecision.installDirFound', {
              count: hostProbe.shader_replace_dir_count,
            }),
          })
        : hostProbe.runtime_exe_found
          ? t('preflight.check.shaderPrecision.detailBundledWithInstallDir', {
              manifest: manifestSummary,
              installNote: t('preflight.check.shaderPrecision.installDirEmpty'),
            })
          : t('preflight.check.shaderPrecision.detailBundled', { manifest: manifestSummary })
      : t('preflight.check.shaderPrecision.detailBundled', { manifest: manifestSummary });

  // GPU Vendor & Upscaler/FG Match row
  let vendorStatus: PreflightCheck['status'] = 'pass';
  let vendorDetail: string;
  let vendorAction: string | undefined;
  let vendorActionKind: PreflightCheck['actionKind'];

  if (frameGenInvalidForVendor) {
    vendorStatus = 'blocked';
    vendorDetail = t('preflight.check.vendorUpscaler.detailFgInvalid', { vendor: effectiveVendor });
    vendorAction = t('preflight.check.vendorUpscaler.actionMismatch');
    vendorActionKind = 'open-settings';
  } else if (upscalerInvalidForVendor) {
    vendorStatus = 'blocked';
    vendorDetail = t('preflight.check.vendorUpscaler.detailUpscalerInvalid', {
      upscalerMode: profile.upscalerMode,
      vendor: effectiveVendor,
    });
    vendorAction = t('preflight.check.vendorUpscaler.actionMismatch');
    vendorActionKind = 'open-settings';
  } else if (unsentUpscaler) {
    vendorStatus = 'check';
    vendorDetail = t('preflight.check.vendorUpscaler.detailUnsent', { upscaler: unsentUpscaler });
    vendorAction =
      effectiveVendor === 'nvidia-rtx'
        ? t('preflight.check.vendorUpscaler.actionUnsentNvidia')
        : t('preflight.check.vendorUpscaler.actionUnsentOther');
    vendorActionKind = 'open-settings';
  } else if (missingStreamline) {
    vendorStatus = 'check';
    vendorDetail = t('preflight.check.vendorUpscaler.detailMissingStreamline');
    vendorAction = t('preflight.check.vendorUpscaler.actionReviewSettings');
    vendorActionKind = 'open-settings';
  } else if (missingFsrDll) {
    vendorStatus = 'check';
    vendorDetail = t('preflight.check.vendorUpscaler.detailMissingFsr');
    vendorAction = t('preflight.check.vendorUpscaler.actionReviewSettings');
    vendorActionKind = 'open-settings';
  } else {
    const vendorSource = dxgiValid
      ? t('preflight.check.vendorUpscaler.probedVendor', { vendor: effectiveVendor })
      : effectiveVendor;
    if (profile.upscalerMode === 'dlss_sr') {
      vendorDetail = t(
        hostProbe?.dlss_dll_present
          ? 'preflight.check.vendorUpscaler.detailMatchDlssOverride'
          : 'preflight.check.vendorUpscaler.detailMatchDlssNgx',
        {
          upscalerMode: profile.upscalerMode,
          presentMode: profile.presentMode,
          vendor: vendorSource,
        }
      );
    } else {
      vendorDetail = t('preflight.check.vendorUpscaler.detailMatch', {
        upscalerMode: profile.upscalerMode,
        presentMode: profile.presentMode,
        vendor: vendorSource,
      });
    }
  }

  const checks: PreflightCheck[] = [
    {
      id: 'd3d12-agility',
      label: t('preflight.check.hostProbe.label'),
      status: hostStatus,
      detail: hostDetail,
      action: hostAction,
      actionKind: hostActionKind,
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
        : `${shaderDetailBase}${
            profile.precisionGuardStrict
              ? ''
              : t('preflight.check.shaderPrecision.detailNotWiredSuffix', { notWiredLabel })
          }`,
      action: preciseFault ? t('preflight.check.shaderPrecision.actionOpenInspector') : undefined,
      actionKind: preciseFault ? 'open-shaders' : undefined,
    },
    {
      id: 'vendor-upscaler',
      label:
        effectiveVendor === 'nvidia-rtx'
          ? t('preflight.check.vendorUpscaler.labelNvidia')
          : t('preflight.check.vendorUpscaler.labelOther'),
      status: vendorStatus,
      detail: vendorDetail,
      action: vendorAction,
      actionKind: vendorActionKind,
    },
    {
      id: 'commit-headroom',
      label: t('preflight.check.commitHeadroom.label'),
      status: 'pass',
      detail: t('preflight.check.commitHeadroom.detailConfigured', {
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
        ? t('preflight.check.flipIsolation.detailConfiguredPaused')
        : t('preflight.check.flipIsolation.detailConfiguredActive'),
      action: !profile.telemetryPauseWhenHidden ? t('preflight.check.flipIsolation.actionOpenSettings') : undefined,
      actionKind: !profile.telemetryPauseWhenHidden ? 'open-settings' : undefined,
    },
    {
      id: 'clean-paths',
      label: t('preflight.check.cleanPaths.label'),
      // Without a host probe nothing was checked, so this cannot pass.
      status: !hostProbe ? 'check' : !hostProbe.cache_save_isolated ? 'blocked' : 'pass',
      detail: hostProbe
        ? hostProbe.cache_save_isolated
          ? t('preflight.check.cleanPaths.detailIsolated')
          : hostProbe.cache_save_isolation_reason
            ? t('preflight.check.cleanPaths.detailOverlapWithReason', {
                reason: tBackend(hostProbe.cache_save_isolation_reason),
              })
            : t('preflight.check.cleanPaths.detailOverlap')
        : t('preflight.check.cleanPaths.detailPreview'),
      advice:
        hostProbe && !hostProbe.cache_save_isolated
          ? t('preflight.check.cleanPaths.action')
          : undefined,
      action:
        hostProbe && !hostProbe.cache_save_isolated
          ? t('preflight.check.cleanPaths.actionRecheck')
          : undefined,
      actionKind: hostProbe && !hostProbe.cache_save_isolated ? 'rerun-probe' : undefined,
    },
  ];

  const hasBlocked = checks.some((c) => c.status === 'blocked');
  const hasCheck = checks.some((c) => c.status === 'check');
  return {
    verdict: hasBlocked ? 'BLOCKED' : hasCheck ? 'CHECK' : 'READY',
    checks,
  };
}
