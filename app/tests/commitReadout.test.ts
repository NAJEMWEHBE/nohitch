import { describe, expect, it } from 'vitest';
import { describeCommit } from '../src/contracts/launch';
import { adaptRuntimeStall, adaptRuntimeTelemetry } from '../src/contracts/runtimeFeed';

const snapshot = {
  schema: 'nohitch.telemetry.v1',
  taken_us: 1,
  frames: 10,
  avg_fps: 60,
  low_1pct_fps: 50,
  low_01pct_fps: 40,
  target_ms: 16.6,
  p95_jitter_ms: 1,
  dropped_samples: 0,
  last: {
    frame: 9,
    timestamp_us: 1,
    frame_time_us: 16_600,
    cpu_submit_us: 1,
    gpu_busy_us: 1,
    pso_queue: 0,
    pso_in_flight: 0,
    vram_used_mib: 1,
    vram_budget_mib: 2,
    commit_avail_mib: 9_216,
    warning_bits: 0,
    warnings: [],
    upscaler: 'off',
    present: 'flip_discard',
    watchdog: 'fed',
    generated_frames: 0,
  },
};

describe('commit memory readout', () => {
  it('keeps the free commit memory the Runtime reports, without inventing use or a cap', () => {
    const f = adaptRuntimeTelemetry(snapshot)!;
    expect(f.commit_available_mb).toBe(9_216);
    expect(f.commit_used_mb).toBe(0);
    expect(f.commit_budget_mb).toBe(0);
  });

  it('keeps the stall report free commit memory in MiB', () => {
    const s = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 5,
      frame: 3,
      stalled_ms: 900,
      kind: null,
      reason: null,
      commit_avail_bytes: 3 * 1024 * 1024 * 1024,
    })!;
    expect(s.commit_available_mb).toBe(3072);
    expect(s.commit_budget_mb).toBe(0);
  });

  it('shows free memory when the Runtime reports only what is available', () => {
    const r = describeCommit({ commit_used_mb: 0, commit_budget_mb: 0, commit_available_mb: 9_216 });
    expect(r.value).toBe('9.0 GiB free');
    expect(r.foot).toBe('Free commit memory reported by the Runtime');
    expect(r.barPercent).toBe(0);
    expect(r.red).toBe(false);
  });

  it('shows use against the cap when both are known', () => {
    const r = describeCommit({ commit_used_mb: 7_372.8, commit_budget_mb: 8_192 });
    expect(r.value).toBe('7.2 GiB');
    expect(r.foot).toBe('Cap 8.0 GiB');
    expect(r.barPercent).toBeCloseTo(90, 5);
    expect(r.red).toBe(true);
  });

  it('never shows a broken number when nothing is known', () => {
    const r = describeCommit({ commit_used_mb: 0, commit_budget_mb: 0 });
    expect(r.value).toBe('Not reported');
    expect(r.barPercent).toBe(0);
    expect(r.red).toBe(false);
  });
});
