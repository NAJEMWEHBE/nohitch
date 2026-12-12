import type { OverlayChoice } from './overlay';
import type { TuningProfile } from './telemetry';

/**
 * Real Runtime launch contract.
 *
 * The Control Deck starts `nohitch-runtime.exe run <title exe> --execute`, where the
 * title exe is a file the user picks themself. Settings reach the Runtime as environment
 * variables, which win over the title's own settings file. Only values the Runtime takes
 * are sent; a refused value is left out with a warning, and everything else in a Tuning
 * Profile or the settings catalog is shown as "no Runtime support yet".
 *
 * `planRuntimeEnv` mirrors `settings_env` in `src-tauri/src/launcher.rs` (the one that
 * really decides); both are checked against `tests/fixtures/launch-env-cases.json`.
 */

/** Every Runtime variable the Deck decides: sent, or removed from the child's environment. */
export const DECK_RUNTIME_VARS = [
  'LARP_PIPELINE_WORKERS',
  'LARP_FRAME_RATE',
  'LARP_UPSCALER',
  'LARP_UPSCALER_SCALE',
  'LARP_FRAME_GENERATION',
  'LARP_FRAME_GENERATOR',
  'LARP_SUBRENDER_WORKERS',
  'LARP_D3D12_DRED',
  'LARP_PREWARM_MODE',
  'LARP_COMMIT_RESERVE_GB',
] as const;

/**
 * The variables the backend's launcher adds beside the settings, from what it
 * finds at launch (shown in the launch preview as placeholders).
 */
export const LAUNCHER_EXTRAS = [
  'LARP_MNK_BINDINGS=<per-user bindings.ini in the Control Deck state folder, unless you set LARP_MNK_BINDINGS yourself>',
  'LARP_RESOLUTION_MAX=<largest output size that fits your main display, unless you set LARP_RESOLUTION yourself>',
  "LARP_FSR_PATH=<fidelityfx\\ next to nohitch-runtime.exe: AMD's FSR runtime, shipped in the zip>",
  "LARP_STREAMLINE_DIR=<NVIDIA's frame generation files, once Auto-Detect has fetched them>",
  "LARP_DLSS_PATH=<the same folder, for NVIDIA's DLSS model (nvngx_dlss.dll)>",
] as const;

/** The Runtime's limits for the values the Deck sends. */
const MAX_PIPELINE_WORKERS = 24;
const MAX_FRAME_RATE = 1000;
const MAX_COMMIT_RESERVE_GB = 32;

/** A typed target FPS: a whole number from 1 to 1000, else null (the field keeps its old value). */
export function parseTargetFps(text: string): number | null {
  const t = text.trim();
  if (!/^\d+$/.test(t)) return null;
  const n = Number(t);
  return n >= 1 && n <= MAX_FRAME_RATE ? n : null;
}
const BUILT_SUBRENDER_WORKERS = 5;
const MAX_SUBRENDER_WORKERS = 8;

/** Profile fields that reach a Runtime variable at launch. */
export const RUNTIME_WIRED_PROFILE_FIELDS: ReadonlyArray<keyof TuningProfile> = [
  'compileWorkersCap',
  'commitReserveGb',
  'targetFps',
  'upscalerMode',
  'presentMode',
  'subrenderWorkers',
];

/** Profile fields that are saved and shown but have no Runtime support yet. */
const UNWIRED_PROFILE_FIELDS: ReadonlyArray<{ field: keyof TuningProfile; label: string }> = [
  { field: 'precisionGuardStrict', label: 'Precision Guard strict' },
  { field: 'vramShieldEnabled', label: 'VRAM shield' },
  { field: 'telemetryPauseWhenHidden', label: 'Pause the Deck while hidden (Deck only)' },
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

/** Settings-catalog rows (by id) that reach the Runtime (launch env or live Keymap). */
export const RUNTIME_WIRED_CATALOG_IDS: ReadonlyArray<string> = [
  'upscaler-quality',
  'shader-prewarm',
  'input-mode',
  'dred-mode',
];

/** Canonical Runtime Input Mode values stored on `InputMode = ...` in bindings.ini. */
export type InputModeValue = 'auto' | 'controller' | 'kbm';

export const INPUT_MODE_DEFAULT: InputModeValue = 'auto';

export const INPUT_MODE_OPTIONS: ReadonlyArray<{ value: InputModeValue; label: string }> = [
  { value: 'auto', label: 'Auto' },
  { value: 'controller', label: 'Controller Only' },
  { value: 'kbm', label: 'Keyboard & Mouse Only' },
];

export function inputModeLabel(mode: InputModeValue): string {
  return INPUT_MODE_OPTIONS.find((o) => o.value === mode)?.label ?? 'Auto';
}

export function parseInputModeLabel(label: string): InputModeValue {
  const trimmed = label.trim().toLowerCase();
  if (trimmed === 'controller' || trimmed === 'controller only') return 'controller';
  if (trimmed === 'kbm' || trimmed === 'keyboard & mouse only') return 'kbm';
  return 'auto';
}

/** The catalog ids, in order, that have no Runtime support yet. */
export function listUnwiredCatalogIds(ids: ReadonlyArray<string>): string[] {
  return ids.filter((id) => !RUNTIME_WIRED_CATALOG_IDS.includes(id));
}

/** Catalog `upscaler-quality`: its default and each option's token for the launch. */
export const UPSCALER_QUALITY_DEFAULT = 'Quality';
const UPSCALER_QUALITY_TOKENS: Record<string, string> = {
  'Native AA': 'native_aa',
  Quality: 'quality',
  Balanced: 'balanced',
  Performance: 'performance',
};

/** Catalog `shader-prewarm`: its default and each option's token for the launch. */
export const PREWARM_MODE_DEFAULT = 'Smart Pre-warm';
const PREWARM_MODE_TOKENS: Record<string, string> = {
  'Smart Pre-warm': 'smart',
  'Full Pre-warm': 'full',
  'On-Demand': 'on_demand',
};

/** The values a launch can send, per wired catalog row (anything else is not a valid choice). */
export const WIRED_OVERRIDE_VALUES: Readonly<Record<string, readonly string[]>> = {
  'upscaler-quality': Object.keys(UPSCALER_QUALITY_TOKENS),
  'shader-prewarm': Object.keys(PREWARM_MODE_TOKENS),
  'dred-mode': ['Off', 'Always On (Diag)'],
};

/** Catalog `dred-mode`: its default and the one option that turns DRED on. */
export const DRED_MODE_DEFAULT = 'Off';
export const DRED_MODE_ALWAYS_ON = 'Always On (Diag)';

/** What the Deck sends with a launch. Mirrors `LaunchSettings` in launcher.rs (camelCase). */
export interface RuntimeLaunchSettings {
  telemetry: boolean;
  pipelineWorkers?: number;
  targetFps?: number;
  upscalerMode?: string;
  upscalerQuality?: string;
  /** `frame_gen_dlss_g` and `frame_gen_fsr` turn frame generation on (DLSS or FSR); the rest send nothing. */
  presentMode?: string;
  subrenderWorkers?: number;
  dredAlwaysOn?: boolean;
  prewarmMode?: string;
  commitReserveGb?: number;
  /** The in-game performance overlay; the backend sends LARP_OVERLAY* (contracts/overlay.ts). */
  overlay?: OverlayChoice;
}

export interface RuntimeLaunchRequest {
  titleExe: string;
  settings: RuntimeLaunchSettings;
}

/** Live state of the Runtime child process, as reported by the desktop backend. */
export interface RuntimeProcessStatus {
  running: boolean;
  pid: number | null;
  exit_code: number | null;
  log_tail: string[];
  log_path: string;
}

/** What `launch_runtime` returns: the child's state, what was refused, and what was sent. */
export interface RuntimeLaunchResult extends RuntimeProcessStatus {
  warnings: string[];
  sent_env: Array<[string, string]>;
}

/** The environment a launch gives the Runtime (after NOHITCH_STATE_DIR). */
export interface RuntimeEnvPlan {
  set: Array<[string, string]>;
  unset: string[];
  warnings: string[];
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

/** The launch settings for a profile and the catalog choices (`overrides`, by row id). */
export function launchSettingsFor(
  profile: TuningProfile,
  telemetry: boolean,
  overrides: Record<string, string> = {},
  overlay?: OverlayChoice
): RuntimeLaunchSettings {
  const quality = overrides['upscaler-quality'] ?? UPSCALER_QUALITY_DEFAULT;
  const prewarm = overrides['shader-prewarm'] ?? PREWARM_MODE_DEFAULT;
  return {
    ...(overlay ? { overlay } : {}),
    telemetry,
    pipelineWorkers: profile.compileWorkersCap,
    targetFps: profile.targetFps,
    upscalerMode: profile.upscalerMode,
    // An option the Runtime has no scale for goes as it is, and the backend refuses it.
    upscalerQuality: Object.hasOwn(UPSCALER_QUALITY_TOKENS, quality) ? UPSCALER_QUALITY_TOKENS[quality] : quality,
    presentMode: profile.presentMode,
    subrenderWorkers: profile.subrenderWorkers,
    dredAlwaysOn: (overrides['dred-mode'] ?? DRED_MODE_DEFAULT) === DRED_MODE_ALWAYS_ON,
    prewarmMode: Object.hasOwn(PREWARM_MODE_TOKENS, prewarm) ? PREWARM_MODE_TOKENS[prewarm] : prewarm,
    commitReserveGb: profile.commitReserveGb,
  };
}

export function buildRuntimeLaunchRequest(
  profile: TuningProfile,
  titleExe: string,
  telemetry: boolean,
  overrides: Record<string, string> = {},
  overlay?: OverlayChoice
): RuntimeLaunchRequest {
  const problem = validateTitleExePath(titleExe);
  if (problem) throw new Error(problem);
  return { titleExe: titleExe.trim(), settings: launchSettingsFor(profile, telemetry, overrides, overlay) };
}

/**
 * The Deck's launch request: the active profile, the catalog choices and the overlay, with
 * telemetry on. App's Launch key sends exactly this.
 */
export function deckLaunchRequest(
  own: { profile: TuningProfile; overrides: Record<string, string>; overlay: OverlayChoice },
  titleExe: string
): RuntimeLaunchRequest {
  return buildRuntimeLaunchRequest(own.profile, titleExe, true, own.overrides, own.overlay);
}

const UPSCALER_SCALES: Record<string, string> = {
  native_aa: '1.0',
  quality: '0.6667',
  balanced: '0.58',
  performance: '0.5',
};

const PRESENT_MODES_WITHOUT_KNOB = new Set(['vsync', 'tearing_vrr', 'mailbox', 'immediate', 'unknown']);

/** The present modes that turn frame generation on, and the generator each sends (`LARP_FRAME_GENERATOR`). */
const FRAME_GENERATORS: Record<string, { value: 'dlss' | 'fsr'; name: string }> = {
  frame_gen_dlss_g: { value: 'dlss', name: 'DLSS' },
  frame_gen_fsr: { value: 'fsr', name: 'FSR' },
};

/**
 * The Runtime variables a launch sets and removes, and every refused value.
 * Same rules, order and warnings as `settings_env` in launcher.rs.
 */
export function planRuntimeEnv(s: RuntimeLaunchSettings): RuntimeEnvPlan {
  const set: Array<[string, string]> = [['NOHITCH_TELEMETRY', s.telemetry ? '1' : '0']];
  const warnings: string[] = [];

  if (s.pipelineWorkers !== undefined) {
    const n = s.pipelineWorkers;
    if (Number.isInteger(n)) {
      const held = Math.min(MAX_PIPELINE_WORKERS, Math.max(1, n));
      if (held !== n) {
        warnings.push(`Compile workers ${n}: the Runtime takes 1 to ${MAX_PIPELINE_WORKERS}, held to ${held}.`);
      }
      set.push(['LARP_PIPELINE_WORKERS', String(held)]);
    } else {
      warnings.push(`Compile workers ${n} is not a whole number; LARP_PIPELINE_WORKERS not sent.`);
    }
  }

  if (s.targetFps !== undefined) {
    const n = s.targetFps;
    if (Number.isInteger(n) && n >= 1 && n <= MAX_FRAME_RATE) {
      set.push(['LARP_FRAME_RATE', String(n)]);
    } else {
      warnings.push(
        `Target FPS ${n} is not a whole number from 1 to ${MAX_FRAME_RATE}; LARP_FRAME_RATE not sent.`
      );
    }
  }

  let upscaler: string | null = null;
  switch (s.upscalerMode) {
    case undefined:
      break;
    case 'native':
      upscaler = 'off';
      break;
    case 'dlss_sr':
      upscaler = 'dlss';
      break;
    case 'fsr':
      upscaler = 'fsr';
      break;
    case 'dlss_rr':
      warnings.push(
        "DLSS Ray Reconstruction has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides."
      );
      break;
    case 'xess':
      warnings.push("XeSS has no Runtime support yet; LARP_UPSCALER not sent, the title's settings file decides.");
      break;
    default:
      warnings.push(
        `Upscaler mode ${s.upscalerMode} is not one the Runtime takes (native, DLSS or FSR); LARP_UPSCALER not sent.`
      );
  }
  if (upscaler !== null) set.push(['LARP_UPSCALER', upscaler]);
  const upscaling = upscaler === 'dlss' || upscaler === 'fsr';

  if (s.upscalerQuality !== undefined) {
    const scale = Object.hasOwn(UPSCALER_SCALES, s.upscalerQuality) ? UPSCALER_SCALES[s.upscalerQuality] : undefined;
    if (scale === undefined) {
      warnings.push(`Upscaler quality ${s.upscalerQuality} has no Runtime scale; LARP_UPSCALER_SCALE not sent.`);
    } else if (upscaling) {
      set.push(['LARP_UPSCALER_SCALE', scale]);
    }
  }

  const generator = Object.hasOwn(FRAME_GENERATORS, s.presentMode ?? '') ? FRAME_GENERATORS[s.presentMode!] : null;
  if (generator) {
    if (upscaling) {
      set.push(['LARP_FRAME_GENERATION', '2x'], ['LARP_FRAME_GENERATOR', generator.value]);
    } else {
      warnings.push(
        `${generator.name} Frame Generation needs DLSS or FSR upscaling on; LARP_FRAME_GENERATION and LARP_FRAME_GENERATOR not sent.`
      );
    }
  } else if (s.presentMode !== undefined && !PRESENT_MODES_WITHOUT_KNOB.has(s.presentMode)) {
    warnings.push(`Present mode ${s.presentMode} is not one the Deck knows; nothing sent for it.`);
  }

  if (s.subrenderWorkers !== undefined) {
    const n = s.subrenderWorkers;
    if (Number.isInteger(n) && n >= BUILT_SUBRENDER_WORKERS && n <= MAX_SUBRENDER_WORKERS) {
      set.push(['LARP_SUBRENDER_WORKERS', String(n)]);
    } else {
      warnings.push(
        `Sub-render workers ${n}: the Runtime takes ${BUILT_SUBRENDER_WORKERS} (the title's own, async compute on) or ` +
          `${BUILT_SUBRENDER_WORKERS + 1} to ${MAX_SUBRENDER_WORKERS} (async compute off); LARP_SUBRENDER_WORKERS not sent, ` +
          'so the Runtime defaults to maximum recording threads with async compute off ' +
          '(set LARP_ASYNC_COMPUTE=1 to opt into async compute).'
      );
    }
  }

  // Presence-only in the Runtime: any value, even 0, turns DRED on.
  if (s.dredAlwaysOn === true) set.push(['LARP_D3D12_DRED', '1']);

  if (s.prewarmMode !== undefined) {
    if (s.prewarmMode === 'smart' || s.prewarmMode === 'full' || s.prewarmMode === 'on_demand') {
      set.push(['LARP_PREWARM_MODE', s.prewarmMode]);
    } else {
      warnings.push(
        `Pre-warm mode ${s.prewarmMode} is not one the Runtime takes (smart, full or on_demand); LARP_PREWARM_MODE not sent.`
      );
    }
  }

  if (s.commitReserveGb !== undefined) {
    const n = s.commitReserveGb;
    if (Number.isInteger(n)) {
      const held = Math.min(MAX_COMMIT_RESERVE_GB, Math.max(1, n));
      if (held !== n) {
        warnings.push(`Commit reserve ${n} GiB: the Runtime takes 1 to ${MAX_COMMIT_RESERVE_GB} GiB, held to ${held}.`);
      }
      set.push(['LARP_COMMIT_RESERVE_GB', String(held)]);
    } else {
      warnings.push(`Commit reserve ${n} is not a whole number; LARP_COMMIT_RESERVE_GB not sent.`);
    }
  }

  const sent = new Set(set.map(([k]) => k));
  const unset = DECK_RUNTIME_VARS.filter((k) => !sent.has(k));
  return { set, unset, warnings };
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
  if (typeof f.commit_available_mb === 'number' && Number.isFinite(f.commit_available_mb) && f.commit_available_mb > 0) {
    return { value: `${gib(f.commit_available_mb)} GiB free`, foot: 'Free commit memory reported by the Runtime', barPercent: 0, red: false };
  }
  return { value: 'Not reported', foot: 'The Runtime did not report commit memory', barPercent: 0, red: false };
}

export interface RuntimeStatusDisplayOptions {
  stoppedByUser?: boolean;
}

export function isRuntimeErrorStatus(
  status: RuntimeProcessStatus | null,
  opts: RuntimeStatusDisplayOptions = {}
): boolean {
  if (!status || status.running) return false;
  if (opts.stoppedByUser) return false;
  return status.exit_code !== 0;
}

export function describeRuntimeStatus(
  status: RuntimeProcessStatus | null,
  opts: RuntimeStatusDisplayOptions = {}
): string {
  if (!status || status.pid === null) return 'Runtime not started.';
  // After a relaunch the original process exits and its successor runs on, so the PID is
  // only the one the Runtime started as.
  if (status.running) return `Runtime running (started as process ${status.pid}).`;
  if (opts.stoppedByUser) return 'Stopped by user.';
  const code = status.exit_code;
  const last = [...status.log_tail].reverse().find((l) => l.trim().length > 0);
  const lastText = last ? ` Last output: ${last.trim()}` : '';
  // Exit code 0 can come from a launcher stub whose successor failed, so it is not called normal.
  if (code === 0) return `Runtime ended (exit code 0).${lastText}`;
  const codeText = code === null ? 'no exit code' : `exit code ${code}`;
  return `Runtime stopped (${codeText}).${lastText}`;
}

export type PrimaryControlAction = 'launch' | 'stop-runtime' | 'resume-deck' | 'inspect-block' | 'none';

export interface PrimaryControlsPlan {
  canStop: boolean;
  canResumeDeck: boolean;
  topbarAction: PrimaryControlAction;
  topbarLabel: string;
  compactAction: PrimaryControlAction;
  compactLabel: string;
}

/**
 * Resolves exact button labels and actions for the topbar and Compact Play card so:
 * - "Stop Runtime" always stops the running process (never just flips hidden-gaming -> standby)
 * - "Resume Deck" is strictly separate from "Stop Runtime"
 * - "Fix Preflight Block" navigates to Preflight Health and NEVER stops a running game.
 */
export function resolvePrimaryControls(input: {
  launchState: 'standby' | 'launching' | 'hidden-gaming';
  runtimeRunning: boolean;
  preflightVerdict: 'READY' | 'CHECK' | 'BLOCKED';
}): PrimaryControlsPlan {
  const { launchState, runtimeRunning, preflightVerdict } = input;
  const canStop = runtimeRunning && launchState !== 'launching';
  const canResumeDeck = launchState === 'hidden-gaming';

  let topbarAction: PrimaryControlAction;
  let topbarLabel: string;
  if (launchState === 'launching') {
    topbarAction = 'none';
    topbarLabel = 'Starting…';
  } else if (launchState === 'hidden-gaming') {
    topbarAction = 'resume-deck';
    topbarLabel = 'Resume Deck';
  } else if (runtimeRunning) {
    topbarAction = 'stop-runtime';
    topbarLabel = 'Stop Runtime';
  } else if (preflightVerdict === 'BLOCKED') {
    topbarAction = 'inspect-block';
    topbarLabel = 'Inspect Block';
  } else {
    topbarAction = 'launch';
    topbarLabel = 'Launch Runtime';
  }

  let compactAction: PrimaryControlAction;
  let compactLabel: string;
  if (preflightVerdict === 'BLOCKED') {
    compactAction = 'inspect-block';
    compactLabel = 'Fix Preflight Block';
  } else if (launchState === 'launching') {
    compactAction = 'none';
    compactLabel = 'Starting…';
  } else if (runtimeRunning) {
    compactAction = 'stop-runtime';
    compactLabel = 'Stop Runtime';
  } else {
    compactAction = 'launch';
    compactLabel = 'Launch Runtime cleanly';
  }

  return { canStop, canResumeDeck, topbarAction, topbarLabel, compactAction, compactLabel };
}

/**
 * Runs a user-initiated Runtime stop while setting the stopped-by-user guard synchronously
 * BEFORE awaiting the stop IPC, so a concurrent 1 s status poll observing exit code 1 cannot
 * flash a red crash banner while the stop is in flight. Clears the guard only if stop fails.
 */
export async function executeUserStop(opts: {
  setStoppedByUser: (value: boolean) => void;
  setLaunchError: (error: string | null) => void;
  setRuntimeStatus: (status: RuntimeProcessStatus) => void;
  setLaunchStateStandby: () => void;
  stopRuntime: () => Promise<{ status: RuntimeProcessStatus | null; error: string | null }>;
}): Promise<boolean> {
  opts.setLaunchError(null);
  opts.setStoppedByUser(true);
  try {
    const { status, error } = await opts.stopRuntime();
    if (error) {
      opts.setStoppedByUser(false);
      opts.setLaunchError(`Could not stop Runtime: ${error}`);
      return false;
    }
    if (status) opts.setRuntimeStatus(status);
    opts.setLaunchStateStandby();
    return true;
  } catch (err) {
    opts.setStoppedByUser(false);
    opts.setLaunchError(`Could not stop Runtime: ${err instanceof Error ? err.message : String(err)}`);
    return false;
  }
}
