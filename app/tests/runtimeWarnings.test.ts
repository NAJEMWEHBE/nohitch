import { describe, expect, it } from 'vitest';
import { adaptRuntimeStall, adaptRuntimeTelemetry } from '../src/contracts/runtimeFeed';

const snapshotWith = (warnings: string[]) => ({
  schema: 'nohitch.telemetry.v1',
  taken_us: 1,
  frames: 2,
  target_ms: 16.6,
  last: { frame: 1, frame_time_us: 16_600, warnings },
});

describe('Runtime warnings and stall codes', () => {
  it('keeps every warning name the Runtime emits, each under its own meaning', () => {
    const f = adaptRuntimeTelemetry(
      snapshotWith([
        'commit_low',
        'vram_over_target',
        'pso_backlog',
        'compile_saturated',
        'present_failed',
        'audio_late',
        'frame_gen_stuck',
        'samples_dropped',
      ]),
    )!;
    expect(f.active_warnings).toEqual([
      'commit_budget_throttled',
      'vram_pressure',
      'pipeline_queue_backpressure',
      'present_failed',
      'audio_late',
      'frame_gen_stuck',
      'telemetry_ring_dropped',
    ]);
    expect(f.active_warnings).not.toContain('hwnd_occluded_or_sleep');
  });

  it('maps pso_backlog and compile_saturated each on its own (the Runtime sets them independently)', () => {
    expect(adaptRuntimeTelemetry(snapshotWith(['pso_backlog']))!.active_warnings).toEqual([
      'pipeline_queue_backpressure',
    ]);
    expect(adaptRuntimeTelemetry(snapshotWith(['compile_saturated']))!.active_warnings).toEqual([
      'pipeline_queue_backpressure',
    ]);
    // Both at once still show one warning.
    expect(adaptRuntimeTelemetry(snapshotWith(['pso_backlog', 'compile_saturated']))!.active_warnings).toEqual([
      'pipeline_queue_backpressure',
    ]);
  });

  it('shows no graphics error box for a stall whose last result was S_OK', () => {
    const s = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 9,
      frame: 4,
      stalled_ms: 700,
      kind: 'shader_compile_saturation',
      reason: 'every compile slot is busy',
      hresult: '0x00000000',
      hresult_name: 'S_OK',
    })!;
    expect(s.dxgi_code).toBeNull();
    expect(s.dxgi_meaning).toBeNull();
  });

  it('keeps a real graphics error code', () => {
    const s = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 9,
      frame: 4,
      stalled_ms: 700,
      kind: 'gpu_hang',
      reason: 'device hung',
      hresult: '0x887A0006',
      hresult_name: 'DXGI_ERROR_DEVICE_HUNG',
    })!;
    expect(s.dxgi_code).toBe('0x887A0006');
    expect(s.dxgi_meaning).toBe('DXGI_ERROR_DEVICE_HUNG');
  });
});
