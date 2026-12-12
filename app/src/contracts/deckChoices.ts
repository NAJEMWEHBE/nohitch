import { WIRED_OVERRIDE_VALUES, type InputModeValue } from './launch';
import { OVERLAY_DEFAULTS, restoreOverlayChoice, type OverlayChoice } from './overlay';
import { LAUNCH_SETTING_IDS, type LaunchSettingId } from './settingOrigins';
import { STOCK_PROFILES, type HardwareVendor, type TuningProfile } from './telemetry';

/**
 * The user's own Deck choices (active profile, catalog choices, GPU vendor), kept in app
 * storage so they survive a restart. Every value is pulled back into the range the Runtime
 * takes when it is read, so a hand-edited or stale entry can never reach a launch broken.
 */
export interface DeckChoices {
  version: 1;
  hardwareTier: HardwareVendor;
  profile: TuningProfile;
  overrides: Record<string, string>;
  /** Launch settings the user set by hand: Auto-Detect leaves them unticked. */
  touched: LaunchSettingId[];
  /** This PC's hardware at the last Auto-Detect (null before the first). */
  hardwareFingerprint: string | null;
  /** The in-game performance overlay (a save from before it loads with the Runtime defaults). */
  overlay: OverlayChoice;
}

/** The user's own choices as the Deck holds them while it runs (everything saved but the version). */
export type DeckOwnChoices = Omit<DeckChoices, 'version'>;

/** What the Deck saves: every own choice, the overlay included. */
export function choicesToSave(own: DeckOwnChoices): DeckChoices {
  return {
    version: 1,
    hardwareTier: own.hardwareTier,
    profile: own.profile,
    overrides: own.overrides,
    touched: own.touched,
    hardwareFingerprint: own.hardwareFingerprint,
    overlay: own.overlay,
  };
}

/** The overlay the Deck opens on: the saved one, else a fresh copy of the Runtime defaults. */
export function openingOverlay(saved: DeckChoices | null): OverlayChoice {
  return saved?.overlay ?? { ...OVERLAY_DEFAULTS, items: [...OVERLAY_DEFAULTS.items] };
}

/** Revert all: the first stock profile, no catalog choices, nothing hand-set, the overlay's defaults. */
export function revertedChoices(): Pick<DeckOwnChoices, 'profile' | 'overrides' | 'touched' | 'overlay'> {
  return {
    profile: STOCK_PROFILES[0],
    overrides: {},
    touched: [],
    overlay: { ...OVERLAY_DEFAULTS, items: [...OVERLAY_DEFAULTS.items] },
  };
}

export const DECK_CHOICES_STORAGE_KEY = 'nohitch.deck-choices.v1';

/** Storage the Deck reads and writes (window.localStorage in the app). */
export interface ChoiceStorage {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
}

const VENDORS: HardwareVendor[] = ['nvidia-rtx', 'amd-rdna', 'intel-arc'];
const UPSCALERS: TuningProfile['upscalerMode'][] = ['native', 'dlss_sr', 'dlss_rr', 'fsr', 'xess'];
const PRESENT_MODES: TuningProfile['presentMode'][] = [
  'tearing_vrr',
  'vsync',
  'mailbox',
  'immediate',
  'frame_gen_dlss_g',
  'frame_gen_fsr',
];
/** Catalog rows whose choice is kept in Deck storage; `input-mode` is owned by the Keymap. */
const KEPT_OVERRIDE_IDS = new Set([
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
  // Legacy unwired keys kept silently in storage for backwards compatibility with older saves
  // (never rendered as dead controls in the UI, never sent to the Runtime).
  'ultrawide-aspect',
  'hdr-mode',
  'fg-floor',
  'rt-quality',
  'dstorage-stream',
  'audio-engine',
]);

/** Legacy `input-mode` value found in `nohitch.deck-choices.v1`, always migrated to `auto`. */
export interface LegacyInputModeMigration {
  legacyValue: string;
  migratedMode: InputModeValue;
}

/**
 * Inspects stored Deck choices for a legacy `input-mode` override (`'Auto (KBM + Gamepad)'`,
 * `'Controller Priority'`, `'Raw Mouse Priority'`, etc.) so it can be migrated once into
 * the per-user Keymap as `auto` without silently locking anyone out.
 */
export function extractLegacyInputMode(storage: ChoiceStorage): LegacyInputModeMigration | null {
  try {
    const text = storage.getItem(DECK_CHOICES_STORAGE_KEY);
    if (!text) return null;
    const raw: unknown = JSON.parse(text);
    if (!isObject(raw) || !isObject(raw.overrides)) return null;
    const legacy = raw.overrides['input-mode'];
    if (typeof legacy !== 'string' || legacy.trim().length === 0) return null;
    return { legacyValue: legacy, migratedMode: 'auto' };
  } catch {
    return null;
  }
}

/** Removes any legacy `input-mode` key from `nohitch.deck-choices.v1` after migration. */
export function dropLegacyInputModeFromStorage(storage: ChoiceStorage): void {
  try {
    const text = storage.getItem(DECK_CHOICES_STORAGE_KEY);
    if (!text) return;
    const raw: unknown = JSON.parse(text);
    if (!isObject(raw) || !isObject(raw.overrides) || !('input-mode' in raw.overrides)) return;
    const nextOverrides = { ...raw.overrides };
    delete nextOverrides['input-mode'];
    storage.setItem(DECK_CHOICES_STORAGE_KEY, JSON.stringify({ ...raw, overrides: nextOverrides }));
  } catch {
    // Storage unavailable or malformed: ignored safely.
  }
}

/** Runtime ranges (launcher.rs / planRuntimeEnv). */
const RANGES = {
  targetFps: [1, 1000],
  compileWorkersCap: [1, 24],
  subrenderWorkers: [5, 8],
  commitReserveGb: [1, 32],
} as const;

const isObject = (v: unknown): v is Record<string, unknown> =>
  typeof v === 'object' && v !== null && !Array.isArray(v);

function wholeInRange(v: unknown, [lo, hi]: readonly [number, number], fallback: number): number {
  if (typeof v !== 'number' || !Number.isInteger(v)) return fallback;
  return Math.min(hi, Math.max(lo, v));
}

function oneOf<T>(v: unknown, allowed: readonly T[], fallback: T): T {
  return allowed.includes(v as T) ? (v as T) : fallback;
}

function restoreProfile(raw: Record<string, unknown>): TuningProfile {
  const stock = STOCK_PROFILES.find((p) => p.id === raw.id) ?? STOCK_PROFILES[1];
  const bool = (v: unknown, fallback: boolean) => (typeof v === 'boolean' ? v : fallback);
  const targetFps = wholeInRange(raw.targetFps, RANGES.targetFps, stock.targetFps);
  return {
    ...stock,
    id: typeof raw.id === 'string' && raw.id.length > 0 && raw.id.length <= 64 ? raw.id : stock.id,
    name: typeof raw.name === 'string' && raw.name.length <= 80 ? raw.name : stock.name,
    description: typeof raw.description === 'string' && raw.description.length <= 400 ? raw.description : stock.description,
    targetFps,
    targetFrameMs: Number((1000 / targetFps).toFixed(2)),
    upscalerMode: oneOf(raw.upscalerMode, UPSCALERS, stock.upscalerMode),
    presentMode: oneOf(raw.presentMode, PRESENT_MODES, stock.presentMode),
    commitReserveGb: wholeInRange(raw.commitReserveGb, RANGES.commitReserveGb, stock.commitReserveGb),
    compileWorkersCap: wholeInRange(raw.compileWorkersCap, RANGES.compileWorkersCap, stock.compileWorkersCap),
    subrenderWorkers: wholeInRange(raw.subrenderWorkers, RANGES.subrenderWorkers, stock.subrenderWorkers),
    precisionGuardStrict: bool(raw.precisionGuardStrict, stock.precisionGuardStrict),
    vramShieldEnabled: bool(raw.vramShieldEnabled, stock.vramShieldEnabled),
    telemetryPauseWhenHidden: bool(raw.telemetryPauseWhenHidden, stock.telemetryPauseWhenHidden),
  };
}

/** Validates stored choices; null when there is nothing usable (the Deck then starts on its defaults). */
export function restoreDeckChoices(raw: unknown): DeckChoices | null {
  if (!isObject(raw) || raw.version !== 1 || !isObject(raw.profile)) return null;
  const overrides: Record<string, string> = {};
  if (isObject(raw.overrides)) {
    for (const [k, v] of Object.entries(raw.overrides)) {
      if (!KEPT_OVERRIDE_IDS.has(k) || typeof v !== 'string' || v.length > 80) continue;
      // Legacy duplicate CPU core placement 'Split' maps cleanly to 'Fast' (identical in Runtime placement.rs).
      if (k === 'cpu-cores' && (v === 'Split' || v === 'split')) {
        overrides[k] = 'Fast';
        continue;
      }
      // A setting sent at launch keeps only a value the launch can send.
      if (Object.hasOwn(WIRED_OVERRIDE_VALUES, k) && !WIRED_OVERRIDE_VALUES[k].includes(v)) continue;
      overrides[k] = v;
    }
  }
  const touched: LaunchSettingId[] = [];
  if (Array.isArray(raw.touched)) {
    for (const id of raw.touched) {
      if (LAUNCH_SETTING_IDS.includes(id as LaunchSettingId) && !touched.includes(id as LaunchSettingId)) {
        touched.push(id as LaunchSettingId);
      }
    }
  }
  const fp = raw.hardwareFingerprint;
  return {
    version: 1,
    hardwareTier: oneOf(raw.hardwareTier, VENDORS, 'nvidia-rtx'),
    profile: restoreProfile(raw.profile),
    overrides,
    touched,
    hardwareFingerprint: typeof fp === 'string' && fp.length > 0 && fp.length <= 300 ? fp : null,
    overlay: restoreOverlayChoice(raw.overlay),
  };
}

export function loadDeckChoices(storage: ChoiceStorage): DeckChoices | null {
  try {
    const text = storage.getItem(DECK_CHOICES_STORAGE_KEY);
    return text ? restoreDeckChoices(JSON.parse(text)) : null;
  } catch {
    return null;
  }
}

export function saveDeckChoices(choices: DeckChoices, storage: ChoiceStorage): void {
  try {
    storage.setItem(DECK_CHOICES_STORAGE_KEY, JSON.stringify(choices));
  } catch {
    // Storage full or blocked: the choices still apply to this session.
  }
}
