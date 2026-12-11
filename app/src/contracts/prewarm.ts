/**
 * Shader pre-compile ("pre-warm") status, as the backend reports it.
 *
 * Field names match the backend's `PrewarmStatus` struct exactly (snake_case, as sent over
 * IPC). `tests/ipcContract.test.ts` checks this interface against the backend's JSON sample.
 */

import { defaultTranslate, type TranslateFn } from '../i18n/formatters';

export type PrewarmRunState = 'idle' | 'running' | 'stopping' | 'done' | 'error';
export type PrewarmStage = 'idle' | 'compute' | 'graphics';

export interface PrewarmStatus {
  state: PrewarmRunState;
  /** Every shader the Runtime knows about. */
  total: number;
  /** Shaders already compiled and saved. */
  warm: number;
  /** Shaders still to compile. */
  remaining: number;
  /** How many of the remaining ones are compute shaders. */
  compute_remaining: number;
  /** Shaders finished in the current (or last) run. */
  done: number;
  rate_per_sec: number;
  stage: PrewarmStage;
  /** Shaders compiled successfully in the current (or last) run. */
  compiled: number;
  /** Shaders that failed to compile in the current (or last) run. */
  failed: number;
  elapsed_ms: number;
  /** A plain-English note from the backend, such as the reason for an error. */
  message: string | null;
}

export const EMPTY_PREWARM_STATUS: PrewarmStatus = {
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
};

const STATES: readonly PrewarmRunState[] = ['idle', 'running', 'stopping', 'done', 'error'];
const STAGES: readonly PrewarmStage[] = ['idle', 'compute', 'graphics'];
const NUMBER_FIELDS = [
  'total',
  'warm',
  'remaining',
  'compute_remaining',
  'done',
  'rate_per_sec',
  'compiled',
  'failed',
  'elapsed_ms',
] as const;

export const PRECOMPILE_GAME_RUNNING_REASON = 'Close the running game before pre-compiling shaders.';
export const PRECOMPILE_ALREADY_RUNNING_REASON = 'A pre-compile is already running.';
export const PRECOMPILE_ALL_DONE_REASON = 'All known shaders are already compiled.';

const isActive = (s: PrewarmStatus) => s.state === 'running' || s.state === 'stopping';

/** A count the UI can show: finite and not below zero. */
const safeCount = (n: number) => (Number.isFinite(n) && n > 0 ? n : 0);
const fmt = (n: number) => Math.round(safeCount(n)).toLocaleString('en-US');

/** Compact Play shows the pre-compile bar only while it runs or when shaders are left to compile. */
export function shouldShowCompactPrewarm(status: PrewarmStatus | null): boolean {
  return status !== null && (isActive(status) || status.remaining > 0);
}

/** Whether a pre-compile may start now, and the plain-English reason when it may not. */
export function canStartPrewarm(
  status: PrewarmStatus | null,
  gameRunning: boolean,
  t: TranslateFn = defaultTranslate
): { allowed: boolean; reason: string | null } {
  if (gameRunning) return { allowed: false, reason: t('prewarm.reasonGameRunning') };
  if (status !== null && isActive(status)) return { allowed: false, reason: t('prewarm.reasonAlreadyRunning') };
  if (status !== null && status.total > 0 && status.remaining === 0 && status.state !== 'error') {
    return { allowed: false, reason: t('prewarm.reasonAllDone') };
  }
  return { allowed: true, reason: null };
}

/**
 * How far along the bar is, 0 to 100. While a run is active it measures that run (finished
 * against finished plus remaining), so the bar moves visibly even when most shaders were
 * already compiled. At rest it shows compiled shaders against every known shader.
 */
export function prewarmProgressPercent(status: PrewarmStatus): number {
  let fraction = 0;
  if (isActive(status)) {
    const run = safeCount(status.done) + safeCount(status.remaining);
    fraction = run > 0 ? safeCount(status.done) / run : 0;
  } else {
    const total = safeCount(status.total);
    fraction = total > 0 ? safeCount(status.warm) / total : 0;
  }
  if (!Number.isFinite(fraction)) return 0;
  return Math.min(100, Math.max(0, fraction * 100));
}

/** One plain sentence describing the status. */
export function formatPrewarmSummary(status: PrewarmStatus, t: TranslateFn = defaultTranslate): string {
  if (status.state === 'stopping') return t('prewarm.summaryStopping');

  if (status.state === 'running') {
    if (status.stage === 'idle') return t('prewarm.summaryStarting');
    const done = safeCount(status.done);
    const run = done + safeCount(status.remaining);
    const rate = safeCount(status.rate_per_sec);
    const rateText = rate > 0 ? ` (${rate.toFixed(1)}/s)` : '';
    const stageLabel =
      status.stage === 'compute' ? t('prewarm.stage.compute') : t('prewarm.stage.graphics');
    return t('prewarm.summaryCompiling', {
      stage: stageLabel,
      done: fmt(done),
      run: fmt(run),
      rate: rateText,
    });
  }

  if (status.state === 'error') {
    return status.message
      ? t('prewarm.summaryErrorWithMessage', { message: status.message })
      : t('prewarm.summaryError');
  }

  if (status.total <= 0 && status.remaining <= 0) return t('prewarm.summaryNoneKnown');
  if (status.remaining <= 0) return t('prewarm.summaryAllDone', { total: fmt(status.total) });

  // A run that ended before it finished leaves its work saved; say so instead of a bare count.
  if (status.state === 'idle' && safeCount(status.done) > 0) return t('prewarm.summaryStoppedSaved');

  const remaining = Math.round(safeCount(status.remaining));
  let text = t(remaining === 1 ? 'prewarm.summaryRemainingSingular' : 'prewarm.summaryRemainingPlural', {
    count: fmt(remaining),
  });
  if (status.compute_remaining > 0) {
    text += t('prewarm.summaryComputeSuffix', { count: fmt(status.compute_remaining) });
  }
  if (status.failed > 0) {
    text += t('prewarm.summaryFailedSuffix', { count: fmt(status.failed) });
  }
  return text;
}

const isCount = (v: unknown): v is number => typeof v === 'number' && Number.isFinite(v) && v >= 0;

/** Checks an IPC answer and returns it as a `PrewarmStatus`, or null when any field is wrong. */
export function parsePrewarmStatus(raw: unknown): PrewarmStatus | null {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) return null;
  const r = raw as Record<string, unknown>;
  if (!STATES.includes(r.state as PrewarmRunState)) return null;
  if (!STAGES.includes(r.stage as PrewarmStage)) return null;
  for (const key of NUMBER_FIELDS) {
    if (!isCount(r[key])) return null;
  }
  const message = r.message ?? null;
  if (message !== null && typeof message !== 'string') return null;
  return {
    state: r.state as PrewarmRunState,
    total: r.total as number,
    warm: r.warm as number,
    remaining: r.remaining as number,
    compute_remaining: r.compute_remaining as number,
    done: r.done as number,
    rate_per_sec: r.rate_per_sec as number,
    stage: r.stage as PrewarmStage,
    compiled: r.compiled as number,
    failed: r.failed as number,
    elapsed_ms: r.elapsed_ms as number,
    message,
  };
}
