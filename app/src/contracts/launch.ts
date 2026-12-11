import type { TuningProfile } from './telemetry';

/**
 * Real Runtime launch contract.
 *
 * The Control Deck starts `nohitch-runtime.exe run <title exe> --execute`, where the
 * title exe is a file the user picks themself. Only settings the Runtime actually
 * reads are sent; everything else in a Tuning Profile is shown as "not wired yet".
 */

/** Profile fields the Runtime really reads today (via `LARP_PIPELINE_WORKERS`). */
export const RUNTIME_WIRED_PROFILE_FIELDS: ReadonlyArray<keyof TuningProfile> = ['compileWorkersCap'];

/** Profile fields that are saved and shown but not read by the Runtime yet. */
const UNWIRED_PROFILE_FIELDS: ReadonlyArray<{ field: keyof TuningProfile; label: string }> = [
  { field: 'targetFps', label: 'Target FPS' },
  { field: 'upscalerMode', label: 'Upscaler mode' },
  { field: 'presentMode', label: 'Present mode' },
  { field: 'commitReserveGb', label: 'Commit reserve' },
  { field: 'subrenderWorkers', label: 'Sub-render workers' },
  { field: 'precisionGuardStrict', label: 'Precision Guard strict' },
  { field: 'vramShieldEnabled', label: 'VRAM shield' },
];

export function listUnwiredProfileFields(): Array<{ field: keyof TuningProfile; label: string }> {
  return UNWIRED_PROFILE_FIELDS.map((f) => ({ ...f }));
}

/** The label every view shows next to a setting the Runtime does not read yet. */
export const NOT_WIRED_LABEL = 'Not wired yet';

/** True only for profile fields the Runtime really reads (`RUNTIME_WIRED_PROFILE_FIELDS`). */
export function isProfileFieldWired(field: keyof TuningProfile): boolean {
  return RUNTIME_WIRED_PROFILE_FIELDS.includes(field);
}

export interface RuntimeLaunchRequest {
  titleExe: string;
  pipelineWorkers: number;
  telemetry: boolean;
}

/** Live state of the Runtime child process, as reported by the desktop backend. */
export interface RuntimeProcessStatus {
  running: boolean;
  pid: number | null;
  exit_code: number | null;
  log_tail: string[];
  log_path: string;
}

/** Returns null when the path is usable, otherwise a plain-English reason. */
export function validateTitleExePath(path: string): string | null {
  const p = path.trim();
  if (!p) return 'Pick the title .exe first.';
  const absolute = /^[a-zA-Z]:[\\/]/.test(p) || p.startsWith('\\\\');
  if (!absolute) return 'Use the full path to the title .exe (for example D:\\Folder\\title.exe).';
  if (!/\.exe$/i.test(p)) return 'The title must be a .exe file.';
  return null;
}

export function buildRuntimeLaunchRequest(
  profile: TuningProfile,
  titleExe: string,
  telemetry: boolean
): RuntimeLaunchRequest {
  const problem = validateTitleExePath(titleExe);
  if (problem) throw new Error(problem);
  return {
    titleExe: titleExe.trim(),
    pipelineWorkers: profile.compileWorkersCap,
    telemetry,
  };
}

/** Bar fill in percent, 0..100; 0 when the budget is unknown (zero). */
export function barWidthPercent(used: number, budget: number): number {
  if (!(budget > 0) || !Number.isFinite(used)) return 0;
  return Math.max(0, Math.min(100, (used / budget) * 100));
}

export interface CommitFields {
  commit_used_mb: number;
  commit_budget_mb: number;
  commit_available_mb?: number;
}

export interface CommitReadout {
  value: string;
  foot: string;
  barPercent: number;
  red: boolean;
}

/** One honest commit-memory readout: use against a cap when known, else the free memory the Runtime reports. */
export function describeCommit(f: CommitFields): CommitReadout {
  const gib = (mb: number) => (mb / 1024).toFixed(1);
  if (f.commit_budget_mb > 0 && Number.isFinite(f.commit_used_mb)) {
    const barPercent = barWidthPercent(f.commit_used_mb, f.commit_budget_mb);
    return { value: `${gib(f.commit_used_mb)} GiB`, foot: `Cap ${gib(f.commit_budget_mb)} GiB`, barPercent, red: barPercent >= 88 };
  }
  if (typeof f.commit_available_mb === 'number' && Number.isFinite(f.commit_available_mb)) {
    return { value: `${gib(f.commit_available_mb)} GiB free`, foot: 'Free commit memory reported by the Runtime', barPercent: 0, red: false };
  }
  return { value: 'Not reported', foot: 'The Runtime did not report commit memory', barPercent: 0, red: false };
}

export function describeRuntimeStatus(status: RuntimeProcessStatus | null): string {
  if (!status || status.pid === null) return 'Runtime not started.';
  if (status.running) return `Runtime running (process ${status.pid}).`;
  const code = status.exit_code;
  const last = [...status.log_tail].reverse().find((l) => l.trim().length > 0);
  if (code === 0) return `Runtime closed normally (exit code 0).`;
  const codeText = code === null ? 'no exit code' : `exit code ${code}`;
  return `Runtime stopped (${codeText}).${last ? ` Last output: ${last.trim()}` : ''}`;
}
