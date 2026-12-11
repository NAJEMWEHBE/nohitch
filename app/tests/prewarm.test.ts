import { describe, expect, it } from 'vitest';
import {
  EMPTY_PREWARM_STATUS,
  canStartPrewarm,
  formatPrewarmSummary,
  parsePrewarmStatus,
  prewarmProgressPercent,
  shouldShowCompactPrewarm,
  type PrewarmStatus,
} from '../src/contracts/prewarm';

const make = (over: Partial<PrewarmStatus> = {}): PrewarmStatus => ({ ...EMPTY_PREWARM_STATUS, ...over });

const running = make({
  state: 'running',
  stage: 'compute',
  total: 83530,
  warm: 81200,
  remaining: 2330,
  compute_remaining: 330,
  done: 120,
  rate_per_sec: 14.2,
});

describe('EMPTY_PREWARM_STATUS', () => {
  it('is an idle status with every count at zero and no message', () => {
    expect(EMPTY_PREWARM_STATUS).toEqual({
      state: 'idle',
      total: 0,
      warm: 0,
      remaining: 0,
      compute_remaining: 0,
      done: 0,
      rate_per_sec: 0,
      stage: 'idle',
      compiled: 0,
      failed: 0,
      elapsed_ms: 0,
      message: null,
    });
  });
});

describe('shouldShowCompactPrewarm (Compact Play shows it only when there is something to say)', () => {
  it('hides it before the status is known', () => {
    expect(shouldShowCompactPrewarm(null)).toBe(false);
  });

  it('hides it when idle with nothing left to compile', () => {
    expect(shouldShowCompactPrewarm(make({ total: 500, warm: 500, remaining: 0 }))).toBe(false);
    expect(shouldShowCompactPrewarm(EMPTY_PREWARM_STATUS)).toBe(false);
  });

  it('shows it while running or stopping, even when remaining reads zero', () => {
    expect(shouldShowCompactPrewarm(make({ state: 'running' }))).toBe(true);
    expect(shouldShowCompactPrewarm(make({ state: 'stopping' }))).toBe(true);
  });

  it('shows it when shaders remain, in any resting state', () => {
    for (const state of ['idle', 'done', 'error'] as const) {
      expect(shouldShowCompactPrewarm(make({ state, total: 10, remaining: 3 }))).toBe(true);
    }
  });

  it('hides it when finished and nothing remains', () => {
    expect(shouldShowCompactPrewarm(make({ state: 'done', total: 10, warm: 10, remaining: 0 }))).toBe(false);
  });
});

describe('canStartPrewarm', () => {
  it('blocks while the game runs, with the plain-English reason', () => {
    const r = canStartPrewarm(make({ total: 10, remaining: 3 }), true);
    expect(r).toEqual({ allowed: false, reason: 'Close the running game before pre-compiling shaders.' });
  });

  it('blocks on the game even when the status is unknown or already running', () => {
    expect(canStartPrewarm(null, true).allowed).toBe(false);
    expect(canStartPrewarm(running, true).reason).toBe('Close the running game before pre-compiling shaders.');
  });

  it('blocks while a pre-compile is running or stopping', () => {
    for (const state of ['running', 'stopping'] as const) {
      const r = canStartPrewarm(make({ state, total: 10, remaining: 3 }), false);
      expect(r.allowed).toBe(false);
      expect(r.reason).toBe('A pre-compile is already running.');
    }
  });

  it('blocks when every known shader is already compiled', () => {
    for (const state of ['idle', 'done'] as const) {
      const r = canStartPrewarm(make({ state, total: 83530, warm: 83530, remaining: 0 }), false);
      expect(r).toEqual({ allowed: false, reason: 'All known shaders are already compiled.' });
    }
  });

  it('lets a failed run start again even if the counts read as complete', () => {
    const r = canStartPrewarm(make({ state: 'error', total: 10, warm: 10, remaining: 0, message: 'boom' }), false);
    expect(r).toEqual({ allowed: true, reason: null });
  });

  it('allows a start when shaders remain', () => {
    expect(canStartPrewarm(make({ total: 10, warm: 7, remaining: 3 }), false)).toEqual({ allowed: true, reason: null });
  });

  it('allows a start when the status is not known yet (the backend decides)', () => {
    expect(canStartPrewarm(null, false)).toEqual({ allowed: true, reason: null });
  });

  it('allows a start when the total is zero (nothing is known to be complete)', () => {
    expect(canStartPrewarm(EMPTY_PREWARM_STATUS, false)).toEqual({ allowed: true, reason: null });
  });
});

describe('prewarmProgressPercent', () => {
  it('is 0 for an empty status, never NaN', () => {
    expect(prewarmProgressPercent(EMPTY_PREWARM_STATUS)).toBe(0);
    expect(prewarmProgressPercent(make({ state: 'running' }))).toBe(0);
  });

  it('measures this run (done against done + remaining) while running', () => {
    const p = prewarmProgressPercent(make({ state: 'running', done: 120, remaining: 330 }));
    expect(p).toBeCloseTo((120 / 450) * 100, 6);
  });

  it('measures this run while stopping', () => {
    expect(prewarmProgressPercent(make({ state: 'stopping', done: 50, remaining: 50 }))).toBe(50);
  });

  it('measures warm shaders against the known total when not running', () => {
    expect(prewarmProgressPercent(make({ total: 200, warm: 50, remaining: 150 }))).toBe(25);
    expect(prewarmProgressPercent(make({ state: 'done', total: 200, warm: 200, remaining: 0 }))).toBe(100);
  });

  it('is 0 when not running and the total is zero', () => {
    expect(prewarmProgressPercent(make({ total: 0, warm: 5 }))).toBe(0);
  });

  it('clamps to 0..100', () => {
    expect(prewarmProgressPercent(make({ total: 10, warm: 99 }))).toBe(100);
    expect(prewarmProgressPercent(make({ total: 10, warm: -4 }))).toBe(0);
    // A negative "remaining" counts as nothing left, so five of five is complete.
    expect(prewarmProgressPercent(make({ state: 'running', done: 5, remaining: -20 }))).toBe(100);
  });

  it('treats non-finite numbers as zero', () => {
    expect(prewarmProgressPercent(make({ total: Number.NaN, warm: 5 }))).toBe(0);
    expect(prewarmProgressPercent(make({ state: 'running', done: Number.POSITIVE_INFINITY, remaining: 1 }))).toBe(0);
  });
});

describe('formatPrewarmSummary', () => {
  it('describes a compute-stage run with the count and rate', () => {
    const s = make({ state: 'running', stage: 'compute', done: 120, remaining: 330, rate_per_sec: 14.2 });
    expect(formatPrewarmSummary(s)).toBe('Compiling compute shaders: 120 / 450 (14.2/s)');
  });

  it('describes a graphics-stage run', () => {
    const s = make({ state: 'running', stage: 'graphics', done: 1500, remaining: 2330, rate_per_sec: 3 });
    expect(formatPrewarmSummary(s)).toBe('Compiling graphics shaders: 1,500 / 3,830 (3.0/s)');
  });

  it('leaves the rate out until one is measured', () => {
    const s = make({ state: 'running', stage: 'compute', done: 0, remaining: 450, rate_per_sec: 0 });
    expect(formatPrewarmSummary(s)).toBe('Compiling compute shaders: 0 / 450');
  });

  it('says it is starting when running with no stage yet', () => {
    expect(formatPrewarmSummary(make({ state: 'running', stage: 'idle' }))).toBe('Starting the shader pre-compile…');
  });

  it('describes a stop in progress', () => {
    expect(formatPrewarmSummary(make({ state: 'stopping', stage: 'graphics' }))).toBe(
      'Stopping — finishing the shaders already in progress…'
    );
  });

  it('counts what remains, with the compute share', () => {
    const s = make({ total: 83530, warm: 81200, remaining: 2330, compute_remaining: 140 });
    expect(formatPrewarmSummary(s)).toBe('2,330 shaders remaining (140 compute)');
  });

  it('drops the compute share when there is none, and singularises', () => {
    expect(formatPrewarmSummary(make({ total: 10, warm: 7, remaining: 3 }))).toBe('3 shaders remaining');
    expect(formatPrewarmSummary(make({ total: 10, warm: 9, remaining: 1 }))).toBe('1 shader remaining');
  });

  it('says all shaders are compiled when nothing remains', () => {
    expect(formatPrewarmSummary(make({ total: 83530, warm: 83530, remaining: 0 }))).toBe(
      'All 83,530 known shaders compiled'
    );
    expect(formatPrewarmSummary(make({ state: 'done', total: 83530, warm: 83530, remaining: 0 }))).toBe(
      'All 83,530 known shaders compiled'
    );
  });

  it('says there is nothing known yet when the total is zero', () => {
    expect(formatPrewarmSummary(EMPTY_PREWARM_STATUS)).toBe('No known shaders to compile yet.');
  });

  it('says a cut-short run is saved', () => {
    const s = make({ state: 'idle', total: 100, warm: 40, remaining: 60, done: 25 });
    expect(formatPrewarmSummary(s)).toBe('Stopped — completed shaders are saved.');
  });

  it('reports a failed run with the backend message', () => {
    expect(formatPrewarmSummary(make({ state: 'error', message: 'Out of memory' }))).toBe(
      'Pre-compile failed: Out of memory'
    );
    expect(formatPrewarmSummary(make({ state: 'error' }))).toBe('Pre-compile failed.');
  });

  it('mentions shaders that failed to compile after a finished run', () => {
    const s = make({ state: 'done', total: 100, warm: 98, remaining: 2, done: 50, failed: 2 });
    expect(formatPrewarmSummary(s)).toBe('2 shaders remaining · 2 failed to compile');
  });

  it('never prints NaN or negative counts', () => {
    const s = make({ state: 'running', stage: 'compute', done: -3, remaining: Number.NaN, rate_per_sec: Number.NaN });
    expect(formatPrewarmSummary(s)).toBe('Compiling compute shaders: 0 / 0');
  });
});

describe('parsePrewarmStatus', () => {
  const valid = {
    state: 'running',
    total: 100,
    warm: 40,
    remaining: 60,
    compute_remaining: 5,
    done: 10,
    rate_per_sec: 2.5,
    stage: 'graphics',
    compiled: 9,
    failed: 1,
    elapsed_ms: 4000,
    message: null,
  };

  it('accepts a well-formed status', () => {
    expect(parsePrewarmStatus(valid)).toEqual(valid);
  });

  it('keeps a string message', () => {
    expect(parsePrewarmStatus({ ...valid, state: 'error', message: 'No driver' })?.message).toBe('No driver');
  });

  it('treats a missing message as null', () => {
    const { message: _message, ...rest } = valid;
    expect(parsePrewarmStatus(rest)?.message).toBeNull();
  });

  it('accepts every state and stage the backend can send', () => {
    for (const state of ['idle', 'running', 'stopping', 'done', 'error']) {
      expect(parsePrewarmStatus({ ...valid, state })?.state).toBe(state);
    }
    for (const stage of ['idle', 'compute', 'graphics']) {
      expect(parsePrewarmStatus({ ...valid, stage })?.stage).toBe(stage);
    }
  });

  it('rejects things that are not objects', () => {
    for (const bad of [null, undefined, 5, 'running', [], true]) {
      expect(parsePrewarmStatus(bad)).toBeNull();
    }
  });

  it('rejects an unknown state or stage', () => {
    expect(parsePrewarmStatus({ ...valid, state: 'paused' })).toBeNull();
    expect(parsePrewarmStatus({ ...valid, stage: 'link' })).toBeNull();
  });

  it('rejects a missing, non-numeric, negative or non-finite count', () => {
    const { total: _total, ...missing } = valid;
    expect(parsePrewarmStatus(missing)).toBeNull();
    expect(parsePrewarmStatus({ ...valid, warm: '40' })).toBeNull();
    expect(parsePrewarmStatus({ ...valid, remaining: -1 })).toBeNull();
    expect(parsePrewarmStatus({ ...valid, rate_per_sec: Number.NaN })).toBeNull();
    expect(parsePrewarmStatus({ ...valid, elapsed_ms: Number.POSITIVE_INFINITY })).toBeNull();
  });

  it('rejects a message that is neither a string nor null', () => {
    expect(parsePrewarmStatus({ ...valid, message: 7 })).toBeNull();
  });
});
