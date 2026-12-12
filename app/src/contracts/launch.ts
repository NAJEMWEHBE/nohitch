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

/**
 * Every Runtime variable the Deck decides: sent, or removed from the child's environment.
 * `LARP_RESOLUTION` is intentionally excluded: on Auto, a user-set `LARP_RESOLUTION`
 * passes through untouched (and suppresses `LARP_RESOLUTION_MAX`), while an explicit
 * Deck resolution sets `LARP_RESOLUTION` directly.
 */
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
  'LARP_BORDERLESS',
  'LARP_EDGE_DPI_AWARE',
  'LARP_EDGE_SCALING',
  'LARP_REFLEX',
  'LARP_SHARPENING',
  'LARP_ANISOTROPY',
  'LARP_SAMPLER_MIP_BIAS',
  'LARP_TEXTURE_DETAIL',
  'LARP_DLSS_PRESET',
  'LARP_ALIAS_SHARE',
  'LARP_PIPELINE_CACHE_CAP_GB',
  'LARP_DSTORAGE_CACHE_GB',
  'LARP_CORES',
  'LARP_ASYNC_SUBMIT',
  'LARP_BIND_CACHE',
  'LARP_LOCKFREE_VIEWS',
  'LARP_FRAME_TIMELINE',
  'LARP_PERF_OVERLAY',
  'LARP_STALL_S',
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

/**
 * The launcher extras that apply to this plan. Mirrors `build_launch_plan` in launcher.rs:
 * a Deck-picked resolution (`LARP_RESOLUTION` sent) skips the `LARP_RESOLUTION_MAX` cap.
 */
export function launcherExtrasFor(set: ReadonlyArray<readonly [string, string]>): string[] {
  const explicitResolution = set.some(([k]) => k === 'LARP_RESOLUTION');
  return LAUNCHER_EXTRAS.filter((line) => !(explicitResolution && line.startsWith('LARP_RESOLUTION_MAX=')));
}

/** The Runtime's limits for the values the Deck sends. */
const MAX_PIPELINE_WORKERS = 24;
const MAX_FRAME_RATE = 1000;
const MAX_COMMIT_RESERVE_GB = 32;
const MAX_PIPELINE_CACHE_CAP_GB = 64;
const MAX_STALL_SECONDS = 300;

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
  'window-mode',
  'output-resolution',
  'edge-dpi-aware',
  'edge-scaling',
  'upscaler-quality',
  'fg-multiplier',
  'nvidia-reflex',
  'upscaler-sharpening',
  'anisotropy',
  'sampler-mip-bias',
  'texture-detail',
  'dlss-preset',
  'alias-share',
  'input-mode',
  'overlay-keys',
  'shader-prewarm',
  'cache-cap',
  'dstorage-cache',
  'cpu-cores',
  'exp-async-submit',
  'exp-bind-cache',
  'exp-lockfree-views',
  'diag-frame-timeline',
  'diag-perf-overlay',
  'diag-stall-s',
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
  'Ultra Performance': 'ultra_performance',
};

/** Catalog `shader-prewarm`: its default and each option's token for the launch. */
export const PREWARM_MODE_DEFAULT = 'Smart Pre-warm';
const PREWARM_MODE_TOKENS: Record<string, string> = {
  'Smart Pre-warm': 'smart',
  'Full Pre-warm': 'full',
  'On-Demand': 'on_demand',
};

export const WINDOW_MODE_DEFAULT = 'Borderless';
const WINDOW_MODE_TOKENS: Record<string, string> = {
  Borderless: 'borderless',
  Windowed: 'windowed',
};

export const OUTPUT_RESOLUTION_DEFAULT = 'Auto';
const OUTPUT_RESOLUTION_TOKENS: Record<string, string> = {
  Auto: 'auto',
  '1280x720': '1280x720',
  '1664x936': '1664x936',
  '1920x1080': '1920x1080',
  '2560x1440': '2560x1440',
  '3840x2160': '3840x2160',
};

export const EDGE_DPI_AWARE_DEFAULT = 'Off';
const EDGE_DPI_AWARE_TOKENS: Record<string, string> = {
  Off: 'off',
  On: 'on',
};

export const EDGE_SCALING_DEFAULT = 'Stretch';
const EDGE_SCALING_TOKENS: Record<string, string> = {
  Stretch: 'stretch',
  None: 'none',
};

export const FG_MULTIPLIER_DEFAULT = '2x';
const FG_MULTIPLIER_TOKENS: Record<string, string> = {
  '2x': '2x',
  '3x': '3x',
  '4x': '4x',
};

export const REFLEX_DEFAULT = 'On';
const REFLEX_TOKENS: Record<string, string> = {
  Off: 'off',
  On: 'on',
  'On + Boost': 'boost',
};

export const SHARPENING_DEFAULT = 'Off';
const SHARPENING_TOKENS: Record<string, string> = {
  Off: 'off',
  '10%': '0.1',
  '20%': '0.2',
  '30%': '0.3',
  '40%': '0.4',
  '50%': '0.5',
  '60%': '0.6',
  '70%': '0.7',
  '80%': '0.8',
  '90%': '0.9',
  '100%': '1.0',
};

export const ANISOTROPY_DEFAULT = 'Auto';
const ANISOTROPY_TOKENS: Record<string, string> = {
  Auto: 'auto',
  '4x': '4',
  '8x': '8',
  '16x': '16',
};

export const SAMPLER_MIP_BIAS_DEFAULT = 'Auto';
const SAMPLER_MIP_BIAS_TOKENS: Record<string, string> = {
  Auto: 'auto',
  Off: 'off',
  '-0.5': '-0.5',
  '-1.0': '-1.0',
  '-1.5': '-1.5',
};

export const TEXTURE_DETAIL_DEFAULT = 'Full';
const TEXTURE_DETAIL_TOKENS: Record<string, string> = {
  Full: 'full',
  '1 level down': '1',
  '2 levels down': '2',
};

export const DLSS_PRESET_DEFAULT = 'Auto';
const DLSS_PRESET_TOKENS: Record<string, string> = {
  Auto: 'auto',
  E: 'E',
  F: 'F',
  J: 'J',
  K: 'K',
  L: 'L',
  M: 'M',
};

export const ALIAS_SHARE_DEFAULT = 'Auto';
const ALIAS_SHARE_TOKENS: Record<string, string> = {
  Auto: 'auto',
  'On (1)': '1',
  'Off (0)': '0',
};

export const CACHE_CAP_DEFAULT = '10 GB cap';
const CACHE_CAP_NUMBERS: Record<string, number> = {
  '5 GB cap': 5,
  '10 GB cap': 10,
  '20 GB cap': 20,
  '32 GB cap': 32,
  '64 GB cap': 64,
};

export const DSTORAGE_CACHE_DEFAULT = 'Auto';
const DSTORAGE_CACHE_TOKENS: Record<string, string> = {
  Auto: 'auto',
  '2 GB': '2',
  '4 GB': '4',
  '8 GB': '8',
  '16 GB': '16',
};

export const CPU_CORES_DEFAULT = 'Fast';
const CPU_CORES_TOKENS: Record<string, string> = {
  Fast: 'fast',
  'Fast Shared': 'fast-shared',
  Title: 'title',
  Free: 'free',
};

export const TOGGLE_OFF_DEFAULT = 'Off';
const TOGGLE_VALUES = ['Off', 'On'] as const;

export const STALL_S_DEFAULT = '20 s (Default)';
const STALL_S_NUMBERS: Record<string, number> = {
  'Off (0 s)': 0,
  '10 s': 10,
  '20 s (Default)': 20,
  '45 s': 45,
};

/** Catalog `dred-mode`: its default and the one option that turns DRED on. */
export const DRED_MODE_DEFAULT = 'Off';
export const DRED_MODE_ALWAYS_ON = 'Always On (Diag)';

/** The values a launch can send, per wired catalog row (anything else is not a valid choice). */
export const WIRED_OVERRIDE_VALUES: Readonly<Record<string, readonly string[]>> = {
  'window-mode': Object.keys(WINDOW_MODE_TOKENS),
  'output-resolution': Object.keys(OUTPUT_RESOLUTION_TOKENS),
  'edge-dpi-aware': Object.keys(EDGE_DPI_AWARE_TOKENS),
  'edge-scaling': Object.keys(EDGE_SCALING_TOKENS),
  'upscaler-quality': Object.keys(UPSCALER_QUALITY_TOKENS),
  'fg-multiplier': Object.keys(FG_MULTIPLIER_TOKENS),
  'nvidia-reflex': Object.keys(REFLEX_TOKENS),
  'upscaler-sharpening': Object.keys(SHARPENING_TOKENS),
  anisotropy: Object.keys(ANISOTROPY_TOKENS),
  'sampler-mip-bias': Object.keys(SAMPLER_MIP_BIAS_TOKENS),
  'texture-detail': Object.keys(TEXTURE_DETAIL_TOKENS),
  'dlss-preset': Object.keys(DLSS_PRESET_TOKENS),
  'alias-share': Object.keys(ALIAS_SHARE_TOKENS),
  'shader-prewarm': Object.keys(PREWARM_MODE_TOKENS),
  'cache-cap': Object.keys(CACHE_CAP_NUMBERS),
  'dstorage-cache': Object.keys(DSTORAGE_CACHE_TOKENS),
  'cpu-cores': Object.keys(CPU_CORES_TOKENS),
  'exp-async-submit': TOGGLE_VALUES,
  'exp-bind-cache': TOGGLE_VALUES,
  'exp-lockfree-views': TOGGLE_VALUES,
  'diag-frame-timeline': TOGGLE_VALUES,
  'diag-perf-overlay': TOGGLE_VALUES,
  'diag-stall-s': Object.keys(STALL_S_NUMBERS),
  'dred-mode': ['Off', 'Always On (Diag)'],
};

/** What the Deck sends with a launch. Mirrors `LaunchSettings` in launcher.rs (camelCase). */
export interface RuntimeLaunchSettings {
  telemetry: boolean;
  pipelineWorkers?: number;
  targetFps?: number;
  upscalerMode?: string;
  upscalerQuality?: string;
  /** `frame_gen_dlss_g` and `frame_gen_fsr` turn frame generation on (DLSS or FSR); the rest send nothing. */
  presentMode?: string;
  /** `2x`, `3x`, or `4x` for DLSS Frame Generation (FSR is held to `2x`). Defaults to `2x`. */
  frameGenMultiplier?: string;
  subrenderWorkers?: number;
  dredAlwaysOn?: boolean;
  prewarmMode?: string;
  commitReserveGb?: number;
  /** Display: `borderless` or `windowed` (`LARP_BORDERLESS`). */
  windowMode?: string;
  /** Display: `auto` or explicit `1280x720`..`3840x2160` (`LARP_RESOLUTION`). */
  resolution?: string;
  /** Display advanced: `off` or `on` (`LARP_EDGE_DPI_AWARE`). */
  edgeDpiAware?: string;
  /** Display advanced: `stretch` or `none` (`LARP_EDGE_SCALING`). */
  edgeScaling?: string;
  /** Graphics: `off`, `on`, or `boost` (`LARP_REFLEX`). */
  reflex?: string;
  /** Graphics: `off` or `0.1`..`1.0` (`LARP_SHARPENING`). */
  sharpening?: string;
  /** Graphics: `auto`, `4`, `8`, or `16` (`LARP_ANISOTROPY`). */
  anisotropy?: string;
  /** Graphics advanced: `auto`, `off`, `-0.5`, `-1.0`, or `-1.5` (`LARP_SAMPLER_MIP_BIAS`). */
  samplerMipBias?: string;
  /** Graphics: `full` (`0`), `1`, or `2` (`LARP_TEXTURE_DETAIL`). */
  textureDetail?: string;
  /** Graphics advanced: `auto`, `E`, `F`, `J`, `K`, `L`, or `M` (`LARP_DLSS_PRESET`). */
  dlssPreset?: string;
  /** Graphics advanced: `auto`, `1`, or `0` (`LARP_ALIAS_SHARE`). */
  aliasShare?: string;
  /** Performance: whole GiB 1..64 (`LARP_PIPELINE_CACHE_CAP_GB`). */
  pipelineCacheCapGb?: number;
  /** Performance: `auto`, `2`, `4`, `8`, or `16` (`LARP_DSTORAGE_CACHE_GB`). */
  dstorageCacheGb?: string;
  /** Performance advanced: `fast`, `fast-shared`, `title`, or `free` (`LARP_CORES`; legacy `split` maps to `fast`). */
  cores?: string;
  /** Experimental CPU booster: `LARP_ASYNC_SUBMIT=1`. */
  asyncSubmit?: boolean;
  /** Experimental CPU booster: `LARP_BIND_CACHE=1`. */
  bindCache?: boolean;
  /** Experimental CPU booster: `LARP_LOCKFREE_VIEWS=1`. */
  lockfreeViews?: boolean;
  /** Diagnostics: `LARP_FRAME_TIMELINE=1`. */
  frameTimeline?: boolean;
  /** Diagnostics: `LARP_PERF_OVERLAY=1`. */
  perfOverlay?: boolean;
  /** Diagnostics: stall watchdog timeout in seconds (`LARP_STALL_S`). */
  stallSeconds?: number;
  /** Controls: custom overlay toggle/cycle hotkey pair (`LARP_OVERLAY_KEYS`), default unset. */
  overlayKeys?: string;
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

/** Lookup helper for catalog override tables (passes unknown values through so planRuntimeEnv warns). */
function mapToken(table: Record<string, string>, raw: string): string {
  return Object.hasOwn(table, raw) ? table[raw] : raw;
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
  const settings: RuntimeLaunchSettings = {
    ...(overlay ? { overlay } : {}),
    telemetry,
    pipelineWorkers: profile.compileWorkersCap,
    targetFps: profile.targetFps,
    upscalerMode: profile.upscalerMode,
    // An option the Runtime has no scale for goes as it is, and the backend refuses it.
    upscalerQuality: mapToken(UPSCALER_QUALITY_TOKENS, quality),
    presentMode: profile.presentMode,
    subrenderWorkers: profile.subrenderWorkers,
    dredAlwaysOn: (overrides['dred-mode'] ?? DRED_MODE_DEFAULT) === DRED_MODE_ALWAYS_ON,
    prewarmMode: mapToken(PREWARM_MODE_TOKENS, prewarm),
    commitReserveGb: profile.commitReserveGb,
  };

  if (Object.hasOwn(overrides, 'fg-multiplier')) {
    settings.frameGenMultiplier = mapToken(FG_MULTIPLIER_TOKENS, overrides['fg-multiplier']);
  }
  if (Object.hasOwn(overrides, 'window-mode')) {
    settings.windowMode = mapToken(WINDOW_MODE_TOKENS, overrides['window-mode']);
  }
  if (Object.hasOwn(overrides, 'output-resolution')) {
    settings.resolution = mapToken(OUTPUT_RESOLUTION_TOKENS, overrides['output-resolution']);
  }
  if (Object.hasOwn(overrides, 'edge-dpi-aware')) {
    settings.edgeDpiAware = mapToken(EDGE_DPI_AWARE_TOKENS, overrides['edge-dpi-aware']);
  }
  if (Object.hasOwn(overrides, 'edge-scaling')) {
    settings.edgeScaling = mapToken(EDGE_SCALING_TOKENS, overrides['edge-scaling']);
  }
  if (Object.hasOwn(overrides, 'nvidia-reflex')) {
    settings.reflex = mapToken(REFLEX_TOKENS, overrides['nvidia-reflex']);
  }
  if (Object.hasOwn(overrides, 'upscaler-sharpening')) {
    settings.sharpening = mapToken(SHARPENING_TOKENS, overrides['upscaler-sharpening']);
  }
  if (Object.hasOwn(overrides, 'anisotropy')) {
    settings.anisotropy = mapToken(ANISOTROPY_TOKENS, overrides.anisotropy);
  }
  if (Object.hasOwn(overrides, 'sampler-mip-bias')) {
    settings.samplerMipBias = mapToken(SAMPLER_MIP_BIAS_TOKENS, overrides['sampler-mip-bias']);
  }
  if (Object.hasOwn(overrides, 'texture-detail')) {
    settings.textureDetail = mapToken(TEXTURE_DETAIL_TOKENS, overrides['texture-detail']);
  }
  if (Object.hasOwn(overrides, 'dlss-preset')) {
    settings.dlssPreset = mapToken(DLSS_PRESET_TOKENS, overrides['dlss-preset']);
  }
  if (Object.hasOwn(overrides, 'alias-share')) {
    settings.aliasShare = mapToken(ALIAS_SHARE_TOKENS, overrides['alias-share']);
  }
  if (Object.hasOwn(overrides, 'cache-cap')) {
    const raw = overrides['cache-cap'];
    const num = Object.hasOwn(CACHE_CAP_NUMBERS, raw) ? CACHE_CAP_NUMBERS[raw] : Number(raw);
    if (Number.isFinite(num)) settings.pipelineCacheCapGb = num;
  }
  if (Object.hasOwn(overrides, 'dstorage-cache')) {
    settings.dstorageCacheGb = mapToken(DSTORAGE_CACHE_TOKENS, overrides['dstorage-cache']);
  }
  if (Object.hasOwn(overrides, 'cpu-cores')) {
    const raw = overrides['cpu-cores'];
    settings.cores = raw === 'Split' || raw === 'split' ? 'fast' : mapToken(CPU_CORES_TOKENS, raw);
  }
  if (overrides['exp-async-submit'] === 'On') settings.asyncSubmit = true;
  if (overrides['exp-bind-cache'] === 'On') settings.bindCache = true;
  if (overrides['exp-lockfree-views'] === 'On') settings.lockfreeViews = true;
  if (overrides['diag-frame-timeline'] === 'On') settings.frameTimeline = true;
  if (overrides['diag-perf-overlay'] === 'On') settings.perfOverlay = true;
  if (Object.hasOwn(overrides, 'diag-stall-s')) {
    const raw = overrides['diag-stall-s'];
    const num = Object.hasOwn(STALL_S_NUMBERS, raw) ? STALL_S_NUMBERS[raw] : Number(raw);
    if (Number.isFinite(num)) settings.stallSeconds = num;
  }
  if (Object.hasOwn(overrides, 'overlay-keys') && trimOverlayKeys(overrides['overlay-keys']).length > 0) {
    settings.overlayKeys = trimOverlayKeys(overrides['overlay-keys']);
  }

  return settings;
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
  ultra_performance: '0.3333',
};

const VALID_RESOLUTIONS = new Set(['1280x720', '1664x936', '1920x1080', '2560x1440', '3840x2160']);
const VALID_SHARPENING = new Set(['0.1', '0.2', '0.3', '0.4', '0.5', '0.6', '0.7', '0.8', '0.9', '1.0', '1']);
const VALID_ANISOTROPY = new Set(['4', '8', '16']);
const VALID_MIP_BIAS = new Set(['off', '-0.5', '-1.0', '-1.5']);
const VALID_DLSS_PRESETS = new Set(['E', 'F', 'J', 'K', 'L', 'M']);
const VALID_DSTORAGE_CACHE = new Set(['2', '4', '8', '16']);
const VALID_CORES = new Set(['fast', 'fast-shared', 'title', 'free']);
const VALID_FG_MULTIPLIERS = new Set(['2x', '3x', '4x']);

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
      let mult = s.frameGenMultiplier ?? '2x';
      if (!VALID_FG_MULTIPLIERS.has(mult)) {
        warnings.push(
          `Frame generation multiplier ${mult} is not one the Runtime takes (2x, 3x or 4x); LARP_FRAME_GENERATION held to 2x.`
        );
        mult = '2x';
      } else if (generator.value === 'fsr' && mult !== '2x') {
        warnings.push(
          `FSR Frame Generation supports 2x only (${mult} needs DLSS); LARP_FRAME_GENERATION held to 2x.`
        );
        mult = '2x';
      }
      set.push(['LARP_FRAME_GENERATION', mult], ['LARP_FRAME_GENERATOR', generator.value]);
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

  if (s.windowMode !== undefined) {
    if (s.windowMode === 'borderless' || s.windowMode === 'windowed') {
      set.push(['LARP_BORDERLESS', s.windowMode]);
    } else {
      warnings.push(
        `Window mode ${s.windowMode} is not one the Runtime takes (borderless or windowed); LARP_BORDERLESS not sent.`
      );
    }
  }

  if (s.resolution !== undefined && s.resolution !== 'auto') {
    if (VALID_RESOLUTIONS.has(s.resolution)) {
      set.push(['LARP_RESOLUTION', s.resolution]);
    } else {
      warnings.push(
        `Output resolution ${s.resolution} is not one the Runtime takes (auto, 1280x720, 1664x936, 1920x1080, 2560x1440 or 3840x2160); LARP_RESOLUTION not sent.`
      );
    }
  }

  if (s.edgeDpiAware !== undefined && s.edgeDpiAware !== 'off') {
    if (s.edgeDpiAware === 'on') {
      set.push(['LARP_EDGE_DPI_AWARE', 'on']);
    } else {
      warnings.push(
        `DPI awareness ${s.edgeDpiAware} is not one the Runtime takes (off or on); LARP_EDGE_DPI_AWARE not sent.`
      );
    }
  }

  if (s.edgeScaling !== undefined && s.edgeScaling !== 'stretch') {
    if (s.edgeScaling === 'none') {
      set.push(['LARP_EDGE_SCALING', 'none']);
    } else {
      warnings.push(
        `Edge scaling ${s.edgeScaling} is not one the Runtime takes (stretch or none); LARP_EDGE_SCALING not sent.`
      );
    }
  }

  if (s.reflex !== undefined) {
    if (s.reflex === 'off' || s.reflex === 'on' || s.reflex === 'boost') {
      set.push(['LARP_REFLEX', s.reflex]);
    } else {
      warnings.push(
        `NVIDIA Reflex ${s.reflex} is not one the Runtime takes (off, on or boost); LARP_REFLEX not sent.`
      );
    }
  }

  if (s.sharpening !== undefined) {
    if (s.sharpening === 'off') {
      set.push(['LARP_SHARPENING', 'off']);
    } else if (VALID_SHARPENING.has(s.sharpening)) {
      set.push(['LARP_SHARPENING', s.sharpening === '1' ? '1.0' : s.sharpening]);
    } else {
      warnings.push(
        `Upscaler sharpening ${s.sharpening} is not one the Runtime takes (off or 0.1 to 1.0); LARP_SHARPENING not sent.`
      );
    }
  }

  if (s.anisotropy !== undefined && s.anisotropy !== 'auto') {
    if (VALID_ANISOTROPY.has(s.anisotropy)) {
      set.push(['LARP_ANISOTROPY', s.anisotropy]);
    } else {
      warnings.push(
        `Anisotropic filtering ${s.anisotropy} is not one the Runtime takes (auto, 4, 8 or 16); LARP_ANISOTROPY not sent.`
      );
    }
  }

  if (s.samplerMipBias !== undefined && s.samplerMipBias !== 'auto') {
    if (VALID_MIP_BIAS.has(s.samplerMipBias)) {
      set.push(['LARP_SAMPLER_MIP_BIAS', s.samplerMipBias]);
    } else {
      warnings.push(
        `Sampler mip bias ${s.samplerMipBias} is not one the Runtime takes (auto, off, -0.5, -1.0 or -1.5); LARP_SAMPLER_MIP_BIAS not sent.`
      );
    }
  }

  if (s.textureDetail !== undefined) {
    if (s.textureDetail === 'full' || s.textureDetail === '0') {
      set.push(['LARP_TEXTURE_DETAIL', '0']);
    } else if (s.textureDetail === '1' || s.textureDetail === '2') {
      set.push(['LARP_TEXTURE_DETAIL', s.textureDetail]);
    } else {
      warnings.push(
        `Texture detail ${s.textureDetail} is not one the Runtime takes (full, 0, 1 or 2); LARP_TEXTURE_DETAIL not sent.`
      );
    }
  }

  if (s.dlssPreset !== undefined && s.dlssPreset !== 'auto') {
    if (VALID_DLSS_PRESETS.has(s.dlssPreset)) {
      set.push(['LARP_DLSS_PRESET', s.dlssPreset]);
    } else {
      warnings.push(
        `DLSS preset ${s.dlssPreset} is not one the Runtime takes (auto, E, F, J, K, L or M); LARP_DLSS_PRESET not sent.`
      );
    }
  }

  if (s.aliasShare !== undefined && s.aliasShare !== 'auto') {
    if (s.aliasShare === '1' || s.aliasShare === '0') {
      set.push(['LARP_ALIAS_SHARE', s.aliasShare]);
    } else {
      warnings.push(
        `VRAM alias sharing ${s.aliasShare} is not one the Runtime takes (auto, 1 or 0); LARP_ALIAS_SHARE not sent.`
      );
    }
  }

  if (s.pipelineCacheCapGb !== undefined) {
    const n = s.pipelineCacheCapGb;
    if (Number.isInteger(n)) {
      const held = Math.min(MAX_PIPELINE_CACHE_CAP_GB, Math.max(1, n));
      if (held !== n) {
        warnings.push(
          `Pipeline cache cap ${n} GiB: the Runtime takes 1 to ${MAX_PIPELINE_CACHE_CAP_GB} GiB, held to ${held}.`
        );
      }
      set.push(['LARP_PIPELINE_CACHE_CAP_GB', String(held)]);
    } else {
      warnings.push(`Pipeline cache cap ${n} is not a whole number; LARP_PIPELINE_CACHE_CAP_GB not sent.`);
    }
  }

  if (s.dstorageCacheGb !== undefined && s.dstorageCacheGb !== 'auto') {
    if (VALID_DSTORAGE_CACHE.has(s.dstorageCacheGb)) {
      set.push(['LARP_DSTORAGE_CACHE_GB', s.dstorageCacheGb]);
    } else {
      warnings.push(
        `DirectStorage cache ${s.dstorageCacheGb} is not one the Runtime takes (auto, 2, 4, 8 or 16); LARP_DSTORAGE_CACHE_GB not sent.`
      );
    }
  }

  if (s.cores !== undefined) {
    if (s.cores === 'split') {
      set.push(['LARP_CORES', 'fast']);
    } else if (VALID_CORES.has(s.cores)) {
      set.push(['LARP_CORES', s.cores]);
    } else {
      warnings.push(
        `CPU core placement ${s.cores} is not one the Runtime takes (fast, fast-shared, title or free); LARP_CORES not sent.`
      );
    }
  }

  if (s.asyncSubmit === true) set.push(['LARP_ASYNC_SUBMIT', '1']);
  if (s.bindCache === true) set.push(['LARP_BIND_CACHE', '1']);
  if (s.lockfreeViews === true) set.push(['LARP_LOCKFREE_VIEWS', '1']);
  if (s.frameTimeline === true) set.push(['LARP_FRAME_TIMELINE', '1']);
  if (s.perfOverlay === true) set.push(['LARP_PERF_OVERLAY', '1']);

  if (s.stallSeconds !== undefined) {
    const n = s.stallSeconds;
    if (Number.isInteger(n) && n >= 0 && n <= MAX_STALL_SECONDS) {
      set.push(['LARP_STALL_S', String(n)]);
    } else {
      warnings.push(
        `Stall timeout ${n} is not a whole number from 0 to ${MAX_STALL_SECONDS}; LARP_STALL_S not sent.`
      );
    }
  }

  const sent = new Set(set.map(([k]) => k));
  const unset = DECK_RUNTIME_VARS.filter((k) => !sent.has(k));
  return { set, unset, warnings };
}

// ---------------------------------------------------------------------------
// Overlay custom hotkeys (`LARP_OVERLAY_KEYS`) — matches Runtime hud.rs `parse_keys`
// ---------------------------------------------------------------------------

const OVERLAY_MODIFIER_MAP: Record<string, string> = {
  rshift: 'rshift',
  rightshift: 'rshift',
  lshift: 'lshift',
  leftshift: 'lshift',
  rctrl: 'rctrl',
  rightctrl: 'rctrl',
  rcontrol: 'rctrl',
  rightcontrol: 'rctrl',
  lctrl: 'lctrl',
  leftctrl: 'lctrl',
  lcontrol: 'lctrl',
  leftcontrol: 'lctrl',
  ralt: 'ralt',
  rightalt: 'ralt',
  lalt: 'lalt',
  leftalt: 'lalt',
};
const SIDELESS_MODIFIERS = new Set(['shift', 'ctrl', 'control', 'alt']);
const OVERLAY_NAMED_KEYS: Record<string, string> = {
  insert: 'insert',
  ins: 'insert',
  delete: 'delete',
  del: 'delete',
  home: 'home',
  end: 'end',
  pageup: 'pageup',
  pgup: 'pageup',
  pagedown: 'pagedown',
  pgdn: 'pagedown',
  pause: 'pause',
  scrolllock: 'scrolllock',
};
const RESERVED_OVERLAY_KEYS = new Set(['f1', 'f9', 'f10']);

function canonicalOverlayKey(name: string): string | null {
  if (/^f\d+$/.test(name)) {
    const n = Number(name.slice(1));
    return n >= 1 && n <= 24 ? `f${n}` : null;
  }
  if (/^numpad\d$/.test(name)) return name;
  if (name.length === 1 && /^[a-z0-9]$/.test(name)) return name;
  return Object.hasOwn(OVERLAY_NAMED_KEYS, name) ? OVERLAY_NAMED_KEYS[name] : null;
}

/**
 * Rust's `str::trim`: strips exactly the Unicode `White_Space` characters. Unlike JS
 * `String.prototype.trim` it keeps U+FEFF (byte-order mark) and strips U+0085 (next line).
 */
function isRustWhiteSpace(c: number): boolean {
  return (
    (c >= 0x09 && c <= 0x0d) ||
    c === 0x20 ||
    c === 0x85 ||
    c === 0xa0 ||
    c === 0x1680 ||
    (c >= 0x2000 && c <= 0x200a) ||
    c === 0x2028 ||
    c === 0x2029 ||
    c === 0x202f ||
    c === 0x205f ||
    c === 0x3000
  );
}

/**
 * Trims overlay hotkey text the way the Rust launcher does (`str::trim`).
 * An index scan from both ends: linear even on long inner whitespace runs, where an
 * end-anchored regex retries from every position. Every `White_Space` character is a
 * single UTF-16 code unit, so scanning code units is exact.
 */
export function trimOverlayKeys(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isRustWhiteSpace(value.charCodeAt(start))) start++;
  while (end > start && isRustWhiteSpace(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

/** Rust's `str::to_ascii_lowercase`: only A-Z change (the Kelvin sign stays as it is). */
function asciiLowercase(value: string): string {
  return value.replace(/[A-Z]/g, (c) => String.fromCharCode(c.charCodeAt(0) + 32));
}

function parseOverlayChord(text: string): { ok: true; canonical: string; key: string } | { ok: false; error: string } {
  const cleaned = asciiLowercase(trimOverlayKeys(text)).replace(/[ _-]+/g, '');
  if (!cleaned) return { ok: false, error: 'Enter two keys split by a comma (for example rshift+f12,rshift+f11).' };
  const plus = cleaned.lastIndexOf('+');
  let mod = '';
  let keyPart = cleaned;
  if (plus >= 0) {
    const rawMod = cleaned.slice(0, plus);
    keyPart = cleaned.slice(plus + 1);
    if (SIDELESS_MODIFIERS.has(rawMod)) {
      return { ok: false, error: 'Name the side of the modifier (rshift, lshift, rctrl, lctrl, ralt, lalt).' };
    }
    if (!Object.hasOwn(OVERLAY_MODIFIER_MAP, rawMod)) {
      return { ok: false, error: `"${rawMod}" is not a valid modifier.` };
    }
    mod = OVERLAY_MODIFIER_MAP[rawMod];
  }
  const key = canonicalOverlayKey(keyPart);
  if (!key) {
    return { ok: false, error: `"${keyPart || trimOverlayKeys(text)}" is not a recognised key.` };
  }
  if (RESERVED_OVERLAY_KEYS.has(key)) {
    return { ok: false, error: `${key.toUpperCase()} is reserved for NoHitch (F1, F9, F10).` };
  }
  return { ok: true, canonical: mod ? `${mod}+${key}` : key, key };
}

/** Rust's `char::is_control` (general category Cc): C0, DEL and the C1 range. */
const CONTROL_CHAR_RE = /[\u0000-\u001f\u007f-\u009f]/;

/**
 * Validates a custom `LARP_OVERLAY_KEYS` string (`<toggle>,<cycle>`).
 * Empty or spaces-only string is valid (means Runtime default `rshift+f12,rshift+f11`).
 * Control characters (including tabs and newlines) are rejected so pasted tabs never
 * fail silently in the Runtime's chord parser.
 * Returns null when valid, otherwise a plain-English error.
 */
export function validateOverlayKeys(value: string): string | null {
  if (CONTROL_CHAR_RE.test(value)) {
    return 'Overlay hotkeys cannot contain tabs or control characters.';
  }
  const trimmed = trimOverlayKeys(value);
  if (!trimmed) return null;
  const parts = trimmed.split(',');
  if (parts.length !== 2) {
    return 'Enter two keys split by a comma (toggle,cycle), for example rshift+f12,rshift+f11.';
  }
  const first = parseOverlayChord(parts[0]);
  if (!first.ok) return first.error;
  const second = parseOverlayChord(parts[1]);
  if (!second.ok) return second.error;
  if (first.canonical === second.canonical) {
    return 'The toggle key and cycle key cannot be the same.';
  }
  return null;
}

/**
 * Plans `LARP_OVERLAY_KEYS` (never placed in `env_remove`, respects user's PC environment).
 * Mirrors `overlay_keys_env` in launcher.rs.
 */
export function planOverlayKeysEnv(
  overlayKeys: string | undefined,
  userValue: (name: string) => string | undefined = () => undefined
): { set: Array<[string, string]>; warnings: string[] } {
  const raw = overlayKeys ?? '';
  const trimmed = trimOverlayKeys(raw);
  if (!trimmed && !CONTROL_CHAR_RE.test(raw)) return { set: [], warnings: [] };
  const shown = trimmed || raw;
  const err = validateOverlayKeys(raw);
  if (err) {
    return { set: [], warnings: [`Overlay hotkeys "${shown}" refused (${err}); LARP_OVERLAY_KEYS not sent.`] };
  }
  const own = userValue('LARP_OVERLAY_KEYS');
  if (own !== undefined && trimOverlayKeys(own) !== '') {
    return {
      set: [],
      warnings: [
        `LARP_OVERLAY_KEYS is already set on this PC, so the Runtime uses that value; the Deck's choice (${trimmed}) is not sent.`,
      ],
    };
  }
  return { set: [['LARP_OVERLAY_KEYS', trimmed]], warnings: [] };
}

/** Launch preview line for custom overlay hotkeys (empty when using Runtime default). */
export function overlayKeysLaunchLines(overlayKeys: string | undefined): string[] {
  return planOverlayKeysEnv(overlayKeys).set.map(
    ([k, v]) => `${k}=${v} <unless you set ${k} yourself>`
  );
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
