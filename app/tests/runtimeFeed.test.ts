import { describe, expect, it } from 'vitest';
import {
  adaptRuntimeStall,
  adaptRuntimeTelemetry,
  unwrapStallEnvelope,
  unwrapTelemetryEnvelope,
} from '../src/contracts/runtimeFeed';

// Exactly what larp-core `TelemetrySnapshot::to_json` writes (crates/larp-core/src/telemetry.rs).
const runtimeSnapshot = {
  schema: 'nohitch.telemetry.v1',
  taken_us: 5_000_000,
  frames: 300,
  avg_fps: 59.9,
  low_1pct_fps: 52.1,
  low_01pct_fps: 48.4,
  target_ms: 16.667,
  p95_jitter_ms: 0.8,
  dropped_samples: 0,
  last: {
    frame: 299,
    timestamp_us: 4_990_000,
    frame_time_us: 16_700,
    cpu_submit_us: 4_200,
    gpu_busy_us: 11_000,
    pso_queue: 3,
    pso_in_flight: 2,
    vram_used_mib: 6_100,
    vram_budget_mib: 11_000,
    commit_avail_mib: 9_000,
    warning_bits: 5,
    warnings: ['commit_low', 'pso_backlog', 'frame_gen_stuck'],
    upscaler: 'dlss',
    present: 'allow_tearing',
    watchdog: 'starving',
    generated_frames: 0,
  },
};

// Exactly what larp-core `StallReport::to_json` writes.
const runtimeStall = {
  schema: 'nohitch.stall.v1',
  taken_us: 7_000_000,
  frame: 410,
  stalled_ms: 950,
  kind: 'shader_compile_saturation',
  reason: 'every compile slot is busy',
  hresult: '0x00000000',
  hresult_name: null,
  fence_stuck_ms: 0,
  compiles_in_flight: 8,
  compile_slots: 8,
  compiles_queued: 40,
  window_alive: true,
  commit_avail_bytes: 2 * 1024 * 1024 * 1024,
  audio_idle_ms: 0,
};

describe('runtime telemetry file -> Control Deck frame', () => {
  it('translates the real runtime snapshot fields', () => {
    const f = adaptRuntimeTelemetry(runtimeSnapshot)!;
    expect(f.schema).toBe('nohitch.telemetry.v1');
    expect(f.frame_index).toBe(299);
    expect(f.frame_time_ms).toBeCloseTo(16.7, 5);
    expect(f.cpu_ms).toBeCloseTo(4.2, 5);
    expect(f.gpu_ms).toBeCloseTo(11, 5);
    expect(f.fps_instant).toBeCloseTo(1000 / 16.7, 3);
    expect(f.fps_1pct_low).toBeCloseTo(52.1, 5);
    expect(f.fps_01pct_low).toBeCloseTo(48.4, 5);
    expect(f.pacing_jitter_ms).toBeCloseTo(0.8, 5);
    expect(f.shader_queue_depth).toBe(5);
    expect(f.vram_used_mb).toBe(6100);
    expect(f.vram_budget_mb).toBe(11000);
    expect(f.upscaler_mode).toBe('dlss_sr');
    expect(f.present_mode).toBe('tearing_vrr');
    expect(f.watchdog_state).toBe('degraded');
    expect(f.active_warnings).toEqual(['commit_budget_throttled', 'pipeline_queue_backpressure', 'frame_gen_stuck']);
  });

  it('returns null for a snapshot with no frames yet or a foreign schema', () => {
    expect(adaptRuntimeTelemetry({ ...runtimeSnapshot, last: null })).toBeNull();
    expect(adaptRuntimeTelemetry({ ...runtimeSnapshot, schema: 'other.v1' })).toBeNull();
    expect(adaptRuntimeTelemetry(null)).toBeNull();
  });

  it('unwraps only a fresh, connected backend envelope', () => {
    expect(unwrapTelemetryEnvelope({ connected: true, fresh: true, payload: runtimeSnapshot })?.frame_index).toBe(299);
    expect(unwrapTelemetryEnvelope({ connected: true, fresh: false, payload: runtimeSnapshot })).toBeNull();
    expect(unwrapTelemetryEnvelope({ connected: false, fresh: false, payload: null })).toBeNull();
    expect(unwrapTelemetryEnvelope(null)).toBeNull();
  });
});

describe('runtime stall file -> Control Deck stall', () => {
  it('translates the real runtime stall report', () => {
    const s = adaptRuntimeStall(runtimeStall)!;
    expect(s.schema).toBe('nohitch.stall.v1');
    expect(s.incident_id).toBe('7000000-410');
    expect(s.frame_index).toBe(410);
    expect(s.duration_ms).toBe(950);
    expect(s.category).toBe('shader_compile_saturation');
    expect(s.summary).toBe('every compile slot is busy');
    expect(s.shader_queue_depth).toBe(48);
    expect(s.commit_available_mb).toBe(2048);
    expect(s.remediation.length).toBeGreaterThan(10);
  });

  it('shows a long frame with no named cause as an unclassified hitch', () => {
    const s = adaptRuntimeStall({ ...runtimeStall, kind: null, reason: null })!;
    expect(s.category).toBe('unclassified');
    expect(s.duration_ms).toBe(950);
    expect(s.summary).toMatch(/no single cause/i);
  });

  it('unwraps only a present, fresh stall report (an old file from an earlier session is ignored)', () => {
    expect(unwrapStallEnvelope({ present: true, fresh: true, payload: runtimeStall })?.frame_index).toBe(410);
    expect(unwrapStallEnvelope({ present: true, fresh: false, payload: runtimeStall })).toBeNull();
    expect(unwrapStallEnvelope({ present: false, fresh: false, payload: null })).toBeNull();
  });
});
