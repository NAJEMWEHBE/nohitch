import { describe, expect, it } from 'vitest';
import {
  adaptRuntimeStall,
  adaptRuntimeTelemetry,
  interpretTelemetryEnvelope,
  unwrapStallEnvelope,
  unwrapTelemetryEnvelope,
} from '../src/contracts/runtimeFeed';
// Golden files written by the Runtime's own writers (larp-core `TelemetrySnapshot::to_json` and
// `StallReport::to_json`) in crates/larp-core/tests/runtime_fixtures.rs, which fails when the
// Runtime's output and these files part. Rewrite them with
// `UPDATE_RUNTIME_FIXTURES=1 cargo test -p larp-core --test runtime_fixtures`; never edit by hand.
import runtimeSnapshot from './fixtures/runtime/telemetry-frame-with-warnings.json';
import runtimeSnapshotNoFrames from './fixtures/runtime/telemetry-no-frames-yet.json';
import runtimeStall from './fixtures/runtime/stall-shader-compile-saturation.json';
import runtimeStallUnclassified from './fixtures/runtime/stall-unclassified.json';
import runtimeStallCommit from './fixtures/runtime/stall-commit-budget-exhaustion.json';

describe('runtime telemetry file -> Control Deck frame', () => {
  it('translates the real runtime snapshot fields', () => {
    const f = adaptRuntimeTelemetry(runtimeSnapshot)!;
    expect(f.schema).toBe('nohitch.telemetry.v1');
    expect(f.frame_index).toBe(299);
    expect(f.timestamp_qpc_us).toBe(2_590_000);
    // From target_ms 8.333; the adapter's fallback when the key is missing would give 60.
    expect(f.cadence_hz).toBe(120);
    expect(f.frame_time_ms).toBeCloseTo(8.4, 5);
    expect(f.cpu_ms).toBeCloseTo(2.1, 5);
    expect(f.gpu_ms).toBeCloseTo(6.5, 5);
    expect(f.fps_instant).toBeCloseTo(1000 / 8.4, 3);
    expect(f.fps_1pct_low).toBeCloseTo(50, 5);
    expect(f.fps_01pct_low).toBeCloseTo(40, 5);
    expect(f.pacing_jitter_ms).toBeCloseTo(1.667, 5);
    expect(f.shader_queue_depth).toBe(5);
    expect(f.vram_used_mb).toBe(6100);
    expect(f.vram_budget_mb).toBe(8000);
    // The Runtime reports free commit only, so the Deck shows it as free memory, not a cap.
    expect(f.commit_available_mb).toBe(9000);
    expect(f.commit_budget_mb).toBe(0);
    expect(f.upscaler_mode).toBe('dlss_sr');
    expect(f.present_mode).toBe('tearing_vrr');
    expect(f.watchdog_state).toBe('degraded');
    expect(runtimeSnapshot.last.warnings).toEqual(['commit_low', 'pso_backlog', 'frame_gen_stuck']);
    expect(f.active_warnings).toEqual(['commit_budget_throttled', 'pipeline_queue_backpressure', 'frame_gen_stuck']);
  });

  it('returns null for a snapshot with no frames yet or a foreign schema', () => {
    expect(runtimeSnapshotNoFrames.last).toBeNull();
    expect(adaptRuntimeTelemetry(runtimeSnapshotNoFrames)).toBeNull();
    expect(adaptRuntimeTelemetry({ ...runtimeSnapshot, schema: 'other.v1' })).toBeNull();
    expect(adaptRuntimeTelemetry(null)).toBeNull();
  });

  it('unwraps only a fresh, connected backend envelope', () => {
    expect(unwrapTelemetryEnvelope({ connected: true, fresh: true, payload: runtimeSnapshot })?.frame_index).toBe(299);
    expect(unwrapTelemetryEnvelope({ connected: true, fresh: false, payload: runtimeSnapshot })).toBeNull();
    expect(unwrapTelemetryEnvelope({ connected: true, fresh: true, payload: runtimeSnapshotNoFrames })).toBeNull();
    expect(unwrapTelemetryEnvelope({ connected: false, fresh: false, payload: null })).toBeNull();
    expect(unwrapTelemetryEnvelope(null)).toBeNull();
  });

  it('passes runtime_pid or payload.pid into frame.pid and falls back to 0 only when neither is known', () => {
    const fromEnvelope = interpretTelemetryEnvelope({
      connected: true,
      fresh: true,
      stale: false,
      age_ms: 80,
      runtime_pid: 4242,
      error: null,
      payload: runtimeSnapshot,
    });
    expect(fromEnvelope.status).toBe('live');
    expect(fromEnvelope.frame?.pid).toBe(4242);

    const fromPayload = interpretTelemetryEnvelope({
      connected: true,
      fresh: true,
      stale: false,
      age_ms: 80,
      runtime_pid: null,
      error: null,
      payload: { ...runtimeSnapshot, pid: 7777 },
    });
    expect(fromPayload.status).toBe('live');
    expect(fromPayload.frame?.pid).toBe(7777);

    const payloadWinsOverEnvelope = interpretTelemetryEnvelope({
      connected: true,
      fresh: true,
      stale: false,
      age_ms: 80,
      runtime_pid: 4242,
      error: null,
      payload: { ...runtimeSnapshot, pid: 7777 },
    });
    expect(payloadWinsOverEnvelope.frame?.pid).toBe(7777);

    const fallbackZero = interpretTelemetryEnvelope({
      connected: true,
      fresh: true,
      stale: false,
      age_ms: 80,
      error: null,
      payload: runtimeSnapshot,
    });
    expect(fallbackZero.frame?.pid).toBe(0);

    expect(
      unwrapTelemetryEnvelope({
        connected: true,
        fresh: true,
        runtime_pid: 5150,
        payload: runtimeSnapshot,
      })?.pid
    ).toBe(5150);
  });
});

describe('runtime stall file -> Control Deck stall', () => {
  it('translates the real runtime stall report', () => {
    const s = adaptRuntimeStall(runtimeStall)!;
    expect(s.schema).toBe('nohitch.stall.v1');
    expect(s.incident_id).toBe('7000000-410');
    expect(s.frame_index).toBe(410);
    expect(s.timestamp_qpc_us).toBe(7_000_000);
    expect(s.duration_ms).toBe(950);
    expect(s.category).toBe('shader_compile_saturation');
    expect(s.summary).toBe(
      'every pipeline compile slot is busy and more pipelines wait: the frame waits on shader compiles',
    );
    // S_OK is no graphics error, so no error box.
    expect(s.dxgi_code).toBeNull();
    expect(s.dxgi_meaning).toBeNull();
    expect(s.shader_queue_depth).toBe(48);
    expect(s.commit_available_mb).toBe(2048);
    expect(s.remediation.length).toBeGreaterThan(10);
  });

  it('shows a long frame with no named cause as an unclassified hitch', () => {
    expect(runtimeStallUnclassified.kind).toBeNull();
    const s = adaptRuntimeStall(runtimeStallUnclassified)!;
    expect(s.category).toBe('unclassified');
    expect(s.incident_id).toBe('7500000-455');
    expect(s.duration_ms).toBe(180);
    expect(s.summary).toMatch(/no single cause/i);
    // A result code the Runtime has no name for comes through as the code alone.
    expect(s.dxgi_code).toBe('0x8007000E');
    expect(s.dxgi_meaning).toBeNull();
  });

  it('translates a commit-exhaustion stall with its headroom in MiB', () => {
    const s = adaptRuntimeStall(runtimeStallCommit)!;
    expect(s.category).toBe('commit_budget_exhaustion');
    expect(s.incident_id).toBe('8000000-512');
    expect(s.duration_ms).toBe(1200);
    expect(s.summary).toBe("the PC's commit charge is nearly at its limit");
    expect(s.commit_available_mb).toBe(256);
    expect(s.shader_queue_depth).toBe(0);
    expect(s.remediation).toMatch(/page file/i);
  });

  it('unwraps only a present, fresh stall report (an old file from an earlier session is ignored)', () => {
    expect(unwrapStallEnvelope({ present: true, fresh: true, payload: runtimeStall })?.frame_index).toBe(410);
    expect(unwrapStallEnvelope({ present: true, fresh: false, payload: runtimeStall })).toBeNull();
    expect(unwrapStallEnvelope({ present: false, fresh: false, payload: null })).toBeNull();
  });
});
