import { describe, expect, it } from 'vitest';
import type { StallDiagnostic, TelemetryFrame } from '../src/contracts/telemetry';
import {
  attachStallToSamples,
  liveSampleFor,
  liveTransition,
  resetsSelection,
} from '../src/services/liveCapture';
import {
  applyLiveTelemetryPoll,
  createEmptyTelemetryState,
  createInitialLiveCursor,
  type TelemetryStreamSample,
} from '../src/services/telemetryFeed';

function frame(index: number): TelemetryFrame {
  return {
    schema: 'nohitch.telemetry.v1',
    pid: 0,
    timestamp_qpc_us: index * 16_667,
    cadence_hz: 60,
    frame_index: index,
    frame_time_ms: 16.7,
    cpu_ms: 0,
    gpu_ms: 0,
    fps_instant: 60,
    fps_1pct_low: 0,
    fps_01pct_low: 0,
    pacing_jitter_ms: 0,
    shader_queue_depth: 0,
    shaders_compiled_total: 0,
    vram_used_mb: 0,
    vram_budget_mb: 0,
    commit_used_mb: 0,
    commit_budget_mb: 0,
    upscaler_mode: 'native',
    present_mode: 'unknown',
    watchdog_state: 'healthy',
    active_warnings: [],
  };
}

function stall(frameIndex: number): StallDiagnostic {
  return {
    schema: 'nohitch.stall.v1',
    incident_id: `9-${frameIndex}`,
    frame_index: frameIndex,
    timestamp_qpc_us: 9,
    duration_ms: 80,
    category: 'gpu_hang',
    dxgi_code: null,
    dxgi_meaning: null,
    cpu_ms: 0,
    gpu_ms: 0,
    shader_queue_depth: 0,
    commit_used_mb: 0,
    commit_budget_mb: 0,
    summary: 'long frame',
    remediation: 'relaunch',
  };
}

const samples = (...indexes: number[]): TelemetryStreamSample[] =>
  indexes.map((i) => ({ frame: frame(i), stallFlag: null, shaderEvent: false }));

describe('live Stall Diagnostics reach the oscilloscope samples', () => {
  it('a live frame that already has a Stall Diagnostic is drawn as a stall', () => {
    const s = stall(42);
    expect(liveSampleFor(frame(42), [s]).stallFlag).toBe(s);
    expect(liveSampleFor(frame(43), [s]).stallFlag).toBeNull();
  });

  it('a Stall Diagnostic that arrives after its frame marks the retained sample', () => {
    const s = stall(11);
    const out = attachStallToSamples(samples(10, 11, 12), s);
    expect(out.map((x) => x.stallFlag)).toEqual([null, s, null]);
  });

  it('a Stall Diagnostic for a frame no longer retained changes nothing', () => {
    const before = samples(10, 11);
    expect(attachStallToSamples(before, stall(3))).toBe(before);
  });

  it('applyLiveTelemetryPoll attaches live and late-arriving Stall Diagnostics to oscilloscope samples', () => {
    const state = createEmptyTelemetryState();
    let cursor = createInitialLiveCursor();
    const noStall = { status: 'empty' as const, stall: null, ageMs: null, runtimePid: null, error: null };

    // Frame 10 arrives before its stall diagnostic.
    let res = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: { ...frame(10), pid: 700 }, ageMs: 5, error: null },
      noStall,
      cursor
    );
    cursor = res.cursor;
    expect(state.samples[0].stallFlag).toBeNull();

    // Stall for frame 10 arrives on a later poll with frame 11: marks retained sample 10.
    const lateStall = stall(10);
    res = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: { ...frame(11), pid: 700 }, ageMs: 5, error: null },
      { status: 'live', stall: lateStall, ageMs: 5, runtimePid: 700, error: null },
      cursor
    );
    cursor = res.cursor;
    expect(state.samples.map((x) => x.stallFlag)).toEqual([lateStall, null]);

    // Frame 12 arrives on the same poll as its stall diagnostic: marked immediately.
    const samePollStall = stall(12);
    applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: { ...frame(12), pid: 700 }, ageMs: 5, error: null },
      { status: 'live', stall: samePollStall, ageMs: 5, runtimePid: 700, error: null },
      cursor
    );
    expect(state.samples.map((x) => x.stallFlag)).toEqual([lateStall, null, samePollStall]);
  });
});

describe('a capture change clears the selected incident and frame', () => {
  const last = { pid: 0, frame: 100 };

  it('names each live poll outcome', () => {
    expect(liveTransition(false, last, null)).toBe('idle');
    expect(liveTransition(false, last, frame(1))).toBe('connect');
    expect(liveTransition(true, last, frame(101))).toBe('continue');
    expect(liveTransition(true, last, frame(5))).toBe('restart');
    expect(liveTransition(true, last, null)).toBe('disconnect');
  });

  it('a disconnect (replay replaces the capture) and a restart both clear the selection', () => {
    expect(resetsSelection('disconnect')).toBe(true);
    expect(resetsSelection('restart')).toBe(true);
    expect(resetsSelection('connect')).toBe(true);
    expect(resetsSelection('continue')).toBe(false);
    expect(resetsSelection('idle')).toBe(false);
  });
});
