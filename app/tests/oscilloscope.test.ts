import { describe, expect, it } from 'vitest';
import { commitTraceRatio, resolveActiveIndex } from '../src/components/TelemetryOscilloscope';

describe('Commit Budget trace', () => {
  it('draws use against the cap when the cap is known', () => {
    expect(commitTraceRatio({ commit_used_mb: 512, commit_budget_mb: 1024 })).toBe(0.5);
    expect(commitTraceRatio({ commit_used_mb: 4096, commit_budget_mb: 1024 })).toBe(1);
  });

  it('draws nothing, not 0%, when the Runtime reports no cap (live frames give only free commit)', () => {
    expect(commitTraceRatio({ commit_used_mb: 0, commit_budget_mb: 0, commit_available_mb: 900 })).toBeNull();
    expect(commitTraceRatio({ commit_used_mb: Number.NaN, commit_budget_mb: 1024 })).toBeNull();
  });
});

describe('the cursor and the readout describe the same frame', () => {
  const window = [10, 11, 12, 13, 14, 15];

  it('a selected frame inside the window is used for both', () => {
    expect(resolveActiveIndex(window, null, 12)).toBe(2);
  });

  it('a selected frame that left the window falls back to the newest frame for both', () => {
    expect(resolveActiveIndex(window, null, 3)).toBe(5);
  });

  it('hover wins and is clamped to the window; no samples means no frame', () => {
    expect(resolveActiveIndex(window, 99, 12)).toBe(5);
    expect(resolveActiveIndex(window, 1, null)).toBe(1);
    expect(resolveActiveIndex([], null, 12)).toBe(-1);
  });
});
