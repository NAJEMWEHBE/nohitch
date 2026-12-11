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
  // Seed a clean 1,000-frame session (~16.7 s at 60 Hz) with smooth ~16.5 ms frames and a single
  // visible 54.8 ms spike so CapFrameX 1% low (~57 FPS) and 0.1% low (18.2 FPS) match the trace exactly.
  for (let i = 0; i < 1000; i += 1) {
    if (i === 860) state.pendingStallMs = 54.8;
    stepTelemetrySimulator(state, profile);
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

  const isStall = frameMs >= Math.max(50, baseTarget * 3) || hwndOccluded;
  const watchdogState = hwndOccluded
    ? 'recovering'
    : isStall
      ? 'stalled'
      : warnings.length > 0
        ? 'degraded'
        : 'healthy';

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
    fps_1pct_low: computePercentileLowFps(state.historyMs, 0.99),
    fps_01pct_low: computePercentileLowFps(state.historyMs, 0.999),
    pacing_jitter_ms: computeP95JitterMs(state.historyMs, baseTarget),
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
  state.samples = [...state.samples, entry].slice(-maxSamples);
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
    | null = null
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

  const checks: PreflightCheck[] = [
    {
      id: 'd3d12-agility',
      label: 'Host OS & Runtime Probe',
      status: hostProbe && !hostProbe.state_dir_writable ? 'blocked' : 'pass',
      detail: hostProbe
        ? `${hostProbe.os}/${hostProbe.arch} · ${hostProbe.cpu_logical_cores} logical cores · ${
            hostProbe.state_dir_writable
              ? 'state folder is writable'
              : 'NoHitch cannot write to its state folder'
          } · GPU D3D12 check runs when Runtime attaches.`
        : 'Browser preview: run inside Tauri desktop to probe host OS, folders, and live Runtime.',
      action:
        hostProbe && !hostProbe.state_dir_writable
          ? 'Choose a writable state folder (NOHITCH_STATE_DIR)'
          : undefined,
    },
    {
      id: 'install-folder',
      label: 'Install Folder Safety',
      status:
        hostProbe && hostProbe.install_dir_safe === false
          ? 'check'
          : hostProbe && hostProbe.install_dir_safe === true
            ? 'pass'
            : 'unchecked',
      detail:
        hostProbe && hostProbe.install_dir_safe === false
          ? hostProbe.install_dir_warning?.trim() ||
            'NoHitch is inside a cloud-synced or protected folder. Move it to a plain local path like C:\\Games\\NoHitch.'
          : hostProbe && hostProbe.install_dir_safe === true
            ? hostProbe.install_dir?.trim()
              ? `Install folder verified: ${hostProbe.install_dir.trim()} (outside OneDrive and Program Files).`
              : 'Local install folder verified outside OneDrive and Program Files.'
            : 'Not checked yet — run the desktop host probe to verify the install folder.',
      action:
        hostProbe && hostProbe.install_dir_safe === false
          ? 'Move NoHitch to C:\\Games\\NoHitch'
          : undefined,
    },
    {
      id: 'shader-precision',
      label: 'Shader Precision Guards',
      // Only the bundled shader inventory moves this check: the Runtime does not read the
      // Strict Precision Guard setting yet, so turning it off changes nothing at launch.
      status: preciseFault ? 'blocked' : 'pass',
      detail: preciseFault
        ? 'Missing precise qualifier detected in lighting shader; launch blocked.'
        : `${shaderCount} replacement shaders verified from repo inventory with 0 RGB9E5 faults.${
            profile.precisionGuardStrict
              ? ''
              : ` The Strict Precision Guard switch is ${NOT_WIRED_LABEL}: the Runtime does not read it.`
          }`,
      action: preciseFault ? 'Restore Precision Guard in shaders/replace' : undefined,
    },
    {
      id: 'vendor-upscaler',
      label:
        vendor === 'nvidia-rtx'
          ? 'GPU Vendor & Upscaler/FG Match'
          : 'GPU Vendor & Upscaler/Pacing Match',
      status: vendorMismatch ? 'blocked' : unsentUpscaler ? 'check' : 'pass',
      detail: frameGenInvalidForVendor
        ? `NVIDIA DLSS Frame Generation (frame_gen_dlss_g) is unsupported on ${vendor}; switch to VRR Tearing or VSync.`
        : upscalerInvalidForVendor
          ? `Selected ${profile.upscalerMode} is unsupported on ${vendor}; switch to FSR.`
          : unsentUpscaler
            ? `${unsentUpscaler} has no Runtime support yet, so LARP_UPSCALER not sent and the title runs without it.`
            : `Active mode ${profile.upscalerMode} / ${profile.presentMode} matches ${vendor}.`,
      action: vendorMismatch
        ? 'Switch to vendor-supported mode'
        : unsentUpscaler
          ? `Pick ${vendor === 'nvidia-rtx' ? 'DLSS Super Resolution or FSR' : 'FSR'} to send an upscaler`
          : undefined,
    },
    {
      id: 'commit-headroom',
      label: 'Windows Commit Budget',
      // The Runtime does not read the commit reserve yet, so it cannot move the verdict.
      status: 'pass',
      detail: `Commit reserve ${profile.commitReserveGb} GiB is ${NOT_WIRED_LABEL}: the Runtime does not read it. Compile workers ${profile.compileWorkersCap}, sent as LARP_PIPELINE_WORKERS.`,
      action: undefined,
    },
    {
      id: 'flip-isolation',
      label: 'DXGI Independent Flip',
      status: profile.telemetryPauseWhenHidden ? 'pass' : 'check',
      detail: profile.telemetryPauseWhenHidden
        ? 'Graphs pause while the Deck is hidden; it still checks the Runtime once a second.'
        : 'Graphs keep drawing while the Deck is hidden; may cost DWM composition.',
      action: !profile.telemetryPauseWhenHidden ? 'Turn on "Pause graphs while the Deck is hidden"' : undefined,
    },
    {
      id: 'clean-paths',
      label: 'Cache & Save Isolation',
      status: hostProbe && !hostProbe.cache_save_isolated ? 'blocked' : 'pass',
      detail: hostProbe
        ? hostProbe.cache_save_isolated
          ? 'Shader cache and save folders are separate, so clearing the cache cannot touch saves.'
          : `Shader cache and save folders are not safely apart, so the cache will not be cleared${
              hostProbe.cache_save_isolation_reason ? ` (${hostProbe.cache_save_isolation_reason})` : ''
            }.`
        : 'Derived cache separated from persistent saves and outside source tree.',
      action:
        hostProbe && !hostProbe.cache_save_isolated
          ? 'Keep the shader cache and save folders apart'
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
