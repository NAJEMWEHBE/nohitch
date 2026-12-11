import type {
  PresentMode,
  StallCategory,
  StallDiagnostic,
  TelemetryFrame,
  UpscalerMode,
  WarningCode,
  WatchdogState,
} from './telemetry';

/**
 * Translates the files the Runtime really writes (`larp-core` `TelemetrySnapshot::to_json`
 * and `StallReport::to_json`) into the Control Deck's display types.
 */

type Json = Record<string, unknown>;

const num = (v: unknown, fallback = 0): number =>
  typeof v === 'number' && Number.isFinite(v) ? v : fallback;

const UPSCALER: Record<string, UpscalerMode> = {
  off: 'native',
  dlss: 'dlss_sr',
  fsr: 'fsr',
  nis: 'unknown',
  other: 'unknown',
};

const PRESENT: Record<string, PresentMode> = {
  vsync: 'vsync',
  immediate: 'immediate',
  allow_tearing: 'tearing_vrr',
  unknown: 'unknown',
};

const WATCHDOG: Record<string, WatchdogState> = {
  idle: 'healthy',
  fed: 'healthy',
  starving: 'degraded',
  tripped: 'stalled',
};

const WARNING: Record<string, WarningCode> = {
  commit_low: 'commit_budget_throttled',
  vram_over_target: 'vram_pressure',
  pso_backlog: 'pipeline_queue_backpressure',
  compile_saturated: 'pipeline_queue_backpressure',
  // The Runtime sets present_failed only for failing HRESULTs (never for an occluded window).
  present_failed: 'present_failed',
  audio_late: 'audio_late',
  frame_gen_stuck: 'frame_gen_stuck',
  samples_dropped: 'telemetry_ring_dropped',
};

const STALL_KINDS: ReadonlyArray<StallCategory> = [
  'gpu_hang',
  'shader_compile_saturation',
  'dead_hwnd_sleep',
  'commit_budget_exhaustion',
  'audio_hle_stall',
];

const REMEDIATION: Record<StallCategory, string> = {
  gpu_hang: 'Update the graphics driver and close other programs using the GPU, then relaunch the Runtime.',
  shader_compile_saturation: 'Let shaders finish compiling once; lower compile workers if the PC stays busy.',
  dead_hwnd_sleep: 'The game window closed or slept; relaunch the Runtime.',
  commit_budget_exhaustion: 'Close other programs or raise the Windows page file size, then relaunch.',
  audio_hle_stall: 'Check the audio output device and relaunch the Runtime.',
  unclassified: 'One long frame; if it repeats, note what was on screen and attach the runtime log.',
};

const UNCLASSIFIED_SUMMARY = 'Long frame with no single cause named by the Runtime.';

const positivePid = (v: unknown): number =>
  typeof v === 'number' && Number.isFinite(v) && v > 0 ? Math.trunc(v) : 0;

export function adaptRuntimeTelemetry(raw: unknown, runtimePid?: number | null): TelemetryFrame | null {
  if (!raw || typeof raw !== 'object') return null;
  const snap = raw as Json;
  if (snap.schema !== 'nohitch.telemetry.v1') return null;
  const last = snap.last as Json | null | undefined;
  if (!last || typeof last !== 'object') return null;

  const frameTimeMs = num(last.frame_time_us) / 1000;
  const warnings = Array.isArray(last.warnings) ? (last.warnings as unknown[]) : [];
  const mapped: WarningCode[] = [];
  for (const w of warnings) {
    const code = typeof w === 'string' ? WARNING[w] : undefined;
    if (code && !mapped.includes(code)) mapped.push(code);
  }
  const targetMs = num(snap.target_ms, 16.667);

  const commitAvail = num(last.commit_avail_mib);
  const pid = positivePid(snap.pid) || positivePid(last.pid) || positivePid(runtimePid);
  return {
    schema: 'nohitch.telemetry.v1',
    pid,
    timestamp_qpc_us: num(last.timestamp_us),
    cadence_hz: targetMs > 0 ? Math.round(1000 / targetMs) : 60,
    frame_index: num(last.frame),
    frame_time_ms: frameTimeMs,
    cpu_ms: num(last.cpu_submit_us) / 1000,
    gpu_ms: num(last.gpu_busy_us) / 1000,
    fps_instant: frameTimeMs > 0 ? 1000 / frameTimeMs : 0,
    fps_1pct_low: num(snap.low_1pct_fps),
    fps_01pct_low: num(snap.low_01pct_fps),
    pacing_jitter_ms: num(snap.p95_jitter_ms),
    shader_queue_depth: num(last.pso_queue) + num(last.pso_in_flight),
    shaders_compiled_total: 0,
    vram_used_mb: num(last.vram_used_mib),
    vram_budget_mb: num(last.vram_budget_mib),
    commit_used_mb: 0,
    commit_budget_mb: 0,
    commit_available_mb: commitAvail > 0 ? commitAvail : undefined,
    upscaler_mode: UPSCALER[String(last.upscaler)] ?? 'unknown',
    present_mode: PRESENT[String(last.present)] ?? 'unknown',
    watchdog_state: WATCHDOG[String(last.watchdog)] ?? 'healthy',
    active_warnings: mapped,
  };
}

export function adaptRuntimeStall(raw: unknown): StallDiagnostic | null {
  if (!raw || typeof raw !== 'object') return null;
  const s = raw as Json;
  if (s.schema !== 'nohitch.stall.v1') return null;
  // The Runtime writes kind null for a long frame it cannot pin on one cause.
  const kind: StallCategory | undefined =
    s.kind === null || s.kind === undefined ? 'unclassified' : STALL_KINDS.find((k) => k === s.kind);
  if (!kind) return null;
  const takenUs = num(s.taken_us);
  const frame = num(s.frame);
  // Only a failing HRESULT (high bit set) is a graphics error; S_OK and status codes are not.
  const hr = typeof s.hresult === 'string' ? Number.parseInt(s.hresult, 16) : Number.NaN;
  const hasGraphicsError = Number.isFinite(hr) && hr >= 0x80000000;
  const commitAvailMb = Math.floor(num(s.commit_avail_bytes) / (1024 * 1024));
  return {
    schema: 'nohitch.stall.v1',
    incident_id: `${takenUs}-${frame}`,
    frame_index: frame,
    timestamp_qpc_us: takenUs,
    duration_ms: num(s.stalled_ms),
    category: kind,
    dxgi_code: hasGraphicsError ? (s.hresult as string) : null,
    dxgi_meaning: hasGraphicsError && typeof s.hresult_name === 'string' ? s.hresult_name : null,
    cpu_ms: 0,
    gpu_ms: 0,
    shader_queue_depth: num(s.compiles_queued) + num(s.compiles_in_flight),
    commit_used_mb: 0,
    commit_budget_mb: 0,
    commit_available_mb: commitAvailMb > 0 ? commitAvailMb : undefined,
    summary: typeof s.reason === 'string' ? s.reason : UNCLASSIFIED_SUMMARY,
    remediation: REMEDIATION[kind],
  };
}

/** What `read_live_telemetry` returns (Rust `TelemetryEnvelope`); the fields the UI reads. */
export interface TelemetryEnvelope {
  connected: boolean;
  fresh: boolean;
  stale: boolean;
  age_ms: number | null;
  runtime_pid?: number | null;
  error: string | null;
  /** The Runtime's `telemetry.v1.json`, when it could be read. */
  payload: unknown;
}

/** What `read_stall_report` returns (Rust `StallEnvelope`); the fields the UI reads. */
export interface StallEnvelope {
  present: boolean;
  fresh: boolean;
  age_ms: number | null;
  runtime_pid?: number | null;
  error: string | null;
  /** The Runtime's `stall.v1.json`, when it could be read. */
  payload: unknown;
}

export interface TelemetryFeedRead {
  status: 'live' | 'idle-last' | 'empty' | 'error';
  frame: TelemetryFrame | null;
  ageMs: number | null;
  error: string | null;
}

export interface StallFeedRead {
  status: 'live' | 'idle-last' | 'empty' | 'error';
  stall: StallDiagnostic | null;
  ageMs: number | null;
  runtimePid?: number | null;
  error: string | null;
}

/** Interprets a backend telemetry envelope, distinguishing live, stale last-run, empty, and error states. */
export function interpretTelemetryEnvelope(env: unknown): TelemetryFeedRead {
  if (!env || typeof env !== 'object') {
    return { status: 'empty', frame: null, ageMs: null, error: null };
  }
  const e = env as Json;
  const ageMs = typeof e.age_ms === 'number' && Number.isFinite(e.age_ms) ? e.age_ms : null;
  const err = typeof e.error === 'string' && e.error.trim() ? e.error : null;
  if (err && e.payload == null) {
    return { status: 'error', frame: null, ageMs, error: err };
  }
  const runtimePid = typeof e.runtime_pid === 'number' && Number.isFinite(e.runtime_pid) ? e.runtime_pid : null;
  const frame = adaptRuntimeTelemetry(e.payload, runtimePid);
  if (e.connected === true && e.fresh === true && frame) {
    return { status: 'live', frame, ageMs, error: null };
  }
  if (frame) {
    return { status: 'idle-last', frame, ageMs, error: err };
  }
  return { status: err ? 'error' : 'empty', frame: null, ageMs, error: err };
}

/** Interprets a backend stall envelope, distinguishing live, stale last-run, empty, and error states. */
export function interpretStallEnvelope(env: unknown): StallFeedRead {
  if (!env || typeof env !== 'object') {
    return { status: 'empty', stall: null, ageMs: null, runtimePid: null, error: null };
  }
  const e = env as Json;
  const ageMs = typeof e.age_ms === 'number' && Number.isFinite(e.age_ms) ? e.age_ms : null;
  const runtimePid =
    typeof e.runtime_pid === 'number' && Number.isFinite(e.runtime_pid) && e.runtime_pid > 0
      ? Math.trunc(e.runtime_pid)
      : null;
  const err = typeof e.error === 'string' && e.error.trim() ? e.error : null;
  if (e.present !== true) {
    return { status: err ? 'error' : 'empty', stall: null, ageMs, runtimePid: null, error: err };
  }
  const stall = adaptRuntimeStall(e.payload);
  if (e.fresh === true && stall) {
    return { status: 'live', stall, ageMs, runtimePid, error: null };
  }
  if (stall) {
    return { status: 'idle-last', stall, ageMs, runtimePid, error: err };
  }
  return { status: err ? 'error' : 'empty', stall: null, ageMs, runtimePid: null, error: err };
}

/** Honest CPU/GPU split string: shows "—" for unreported (0) values instead of "0 ms / 0 ms". */
export function formatCpuGpuSplit(cpuMs: number, gpuMs: number): string {
  const cpu = Number.isFinite(cpuMs) && cpuMs > 0 ? `${cpuMs} ms` : '—';
  const gpu = Number.isFinite(gpuMs) && gpuMs > 0 ? `${gpuMs} ms` : '—';
  return `${cpu} / ${gpu}`;
}

/** Honest ms readout for a single metric: shows "—" when 0 or unreported. */
export function formatMetricMs(ms: number | null | undefined, digits = 1): string {
  if (ms === null || ms === undefined || !Number.isFinite(ms) || ms <= 0) return '—';
  return `${ms.toFixed(digits)} ms`;
}

/** Honest FPS readout: shows "—" when 0 or unreported. */
export function formatMetricFps(fps: number | null | undefined, digits = 1): string {
  if (fps === null || fps === undefined || !Number.isFinite(fps) || fps <= 0) return '—';
  return fps.toFixed(digits);
}

export interface VramReadout {
  primary: string;
  unit: string;
  foot: string;
  barPercent: number;
  overTarget: boolean;
}

/** Honest VRAM readout: shows "N/A" when the Runtime reports 0 / 0 instead of "0.0 / 0.0 GiB". */
export function formatVramReadout(
  frame: Pick<TelemetryFrame, 'vram_used_mb' | 'vram_budget_mb'> | null | undefined
): VramReadout {
  if (!frame) {
    return { primary: 'N/A', unit: '', foot: 'Waiting for Runtime telemetry', barPercent: 0, overTarget: false };
  }
  const used = Number.isFinite(frame.vram_used_mb) ? frame.vram_used_mb : 0;
  const budget = Number.isFinite(frame.vram_budget_mb) ? frame.vram_budget_mb : 0;
  if (used <= 0 && budget <= 0) {
    return { primary: 'N/A', unit: '', foot: 'Not reported by Runtime', barPercent: 0, overTarget: false };
  }
  if (budget <= 0) {
    return {
      primary: (used / 1024).toFixed(1),
      unit: 'GiB used',
      foot: 'VRAM budget not reported',
      barPercent: 0,
      overTarget: false,
    };
  }
  const pct = Math.max(0, Math.min(100, (used / budget) * 100));
  return {
    primary: (used / 1024).toFixed(1),
    unit: `/ ${(budget / 1024).toFixed(1)} GiB`,
    foot: '',
    barPercent: pct,
    overTarget: pct > 85,
  };
}

/** Backend `read_live_telemetry` envelope -> frame, only when connected and fresh. */
export function unwrapTelemetryEnvelope(env: unknown): TelemetryFrame | null {
  if (!env || typeof env !== 'object') return null;
  const e = env as Json;
  if (e.connected !== true || e.fresh !== true) return null;
  const runtimePid = typeof e.runtime_pid === 'number' && Number.isFinite(e.runtime_pid) ? e.runtime_pid : null;
  return adaptRuntimeTelemetry(e.payload, runtimePid);
}

/**
 * Backend `read_stall_report` envelope -> stall, only when a report is present and fresh
 * (nothing deletes `stall.v1.json`, so a file from an earlier session must not reappear).
 */
export function unwrapStallEnvelope(env: unknown): StallDiagnostic | null {
  if (!env || typeof env !== 'object') return null;
  const e = env as Json;
  if (e.present !== true || e.fresh !== true) return null;
  return adaptRuntimeStall(e.payload);
}
