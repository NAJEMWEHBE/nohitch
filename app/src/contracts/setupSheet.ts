// Auto-Detect's setup sheet: the current launch settings against the recommended ones, one row
// each, and what Apply does with the rows the user ticked. Pure functions: the panel only shows
// the rows and passes the ticks back.
import type { AutoDetectResult, Certainty } from './autoDetect';
import { DRED_MODE_ALWAYS_ON, launchSettingsFor, planRuntimeEnv } from './launch';
import {
  LAUNCH_SETTING_IDS,
  hardwareFingerprint,
  launchValue,
  type FingerprintProbe,
  type LaunchSettingId,
  type SettingsState,
} from './settingOrigins';
import { clampProfileForHardware, type HardwareVendor } from './telemetry';

export const SETTING_LABELS: Record<LaunchSettingId, string> = {
  upscaler: 'Upscaler',
  'upscaler-quality': 'Upscaler quality',
  'frame-generation': 'Frame generation',
  'target-fps': 'Target FPS',
  'compile-workers': 'Compile workers',
  'subrender-workers': 'Sub-render workers',
  dred: 'GPU crash breadcrumbs (DRED)',
};

/** The Runtime variables each launch setting becomes. */
const SETTING_VARS: Record<LaunchSettingId, readonly string[]> = {
  upscaler: ['LARP_UPSCALER'],
  'upscaler-quality': ['LARP_UPSCALER_SCALE'],
  'frame-generation': ['LARP_FRAME_GENERATION', 'LARP_FRAME_GENERATOR'],
  'target-fps': ['LARP_FRAME_RATE'],
  'compile-workers': ['LARP_PIPELINE_WORKERS'],
  'subrender-workers': ['LARP_SUBRENDER_WORKERS'],
  dred: ['LARP_D3D12_DRED'],
};

const UPSCALER_WORDS: Record<string, string> = {
  native: "Off (title's own)",
  dlss_sr: 'DLSS',
  fsr: 'FSR',
  dlss_rr: 'DLSS Ray Reconstruction (not sent)',
  xess: 'XeSS (not sent)',
};

export interface SheetRow {
  id: LaunchSettingId;
  label: string;
  /** The current value, in words. */
  now: string;
  /** The recommended value, in words. */
  recommended: string;
  reason: string;
  certainty: Certainty;
  /** The current value already matches the recommendation. */
  same: boolean;
  /** The user set this value by hand: it starts unticked. */
  userSet: boolean;
  /**
   * Why this row must change: the current value cannot run on the detected graphics card, so
   * Apply replaces it whether ticked or not. The row is shown ticked and locked. Null otherwise.
   */
  forced: string | null;
  /** Comparable values (launchValue), used to keep dependent ticks together. */
  nowValue: string;
  recValue: string;
}

const VENDOR_WORDS: Record<HardwareVendor, string> = {
  'nvidia-rtx': 'NVIDIA RTX',
  'amd-rdna': 'AMD',
  'intel-arc': 'Intel',
};

/** The vendor Apply clamps to: the detected one, or the current one when detection could not tell. */
function applyVendorFor(rec: AutoDetectResult, currentVendor: HardwareVendor): HardwareVendor {
  return rec.vendor === 'unknown' ? currentVendor : rec.vendor;
}

/** The rows whose current value the detected graphics card cannot run (Apply would change them anyway). */
function forcedIds(current: SettingsState, rec: AutoDetectResult, currentVendor: HardwareVendor): LaunchSettingId[] {
  const clamped: SettingsState = {
    profile: clampProfileForHardware(current.profile, applyVendorFor(rec, currentVendor)),
    overrides: current.overrides,
  };
  return LAUNCH_SETTING_IDS.filter((id) => launchValue(id, clamped) !== launchValue(id, current));
}

function words(id: LaunchSettingId, value: string): string {
  switch (id) {
    case 'upscaler':
      return Object.hasOwn(UPSCALER_WORDS, value) ? UPSCALER_WORDS[value] : value;
    case 'frame-generation':
      return value === 'on' ? 'On (DLSS 2x)' : 'Off';
    case 'target-fps':
      return `${value} FPS`;
    case 'dred':
      return value === DRED_MODE_ALWAYS_ON ? 'On' : 'Off';
    default:
      return value;
  }
}

/** The recommendation as a Deck settings state. */
export function recommendedState(rec: AutoDetectResult): SettingsState {
  return { profile: rec.profile, overrides: { ...rec.overrides } };
}

/**
 * One row per launch setting. Pass the vendor the Deck is set to (`currentVendor`) so rows the
 * detected card cannot run are marked forced; without it no row is forced.
 */
export function buildSetupSheet(
  current: SettingsState,
  rec: AutoDetectResult,
  touched: readonly LaunchSettingId[],
  currentVendor?: HardwareVendor
): SheetRow[] {
  const target = recommendedState(rec);
  const forced = currentVendor ? forcedIds(current, rec, currentVendor) : [];
  const vendorWords = currentVendor ? VENDOR_WORDS[applyVendorFor(rec, currentVendor)] : '';
  return LAUNCH_SETTING_IDS.map((id) => {
    const nowValue = launchValue(id, current);
    const recValue = launchValue(id, target);
    return {
      forced: forced.includes(id)
        ? `This ${vendorWords} card cannot run ${words(id, nowValue)}, so Apply changes it either way.`
        : null,
      id,
      label: SETTING_LABELS[id],
      now: words(id, nowValue),
      recommended: words(id, recValue),
      reason: rec.settings[id].reason,
      certainty: rec.settings[id].certainty,
      same: nowValue === recValue,
      userSet: touched.includes(id),
      nowValue,
      recValue,
    };
  });
}

/**
 * Rows ticked when the sheet opens: every changed row the user did not set by hand. Until
 * the G-SYNC/FreeSync question is answered the FPS cap row waits: a cap just under the
 * refresh rate suits a VRR display but repeats frames on a fixed-refresh one.
 */
export function defaultTicks(
  rows: readonly SheetRow[],
  { vrrAnswered = true }: { vrrAnswered?: boolean } = {}
): LaunchSettingId[] {
  const set = new Set(
    rows.filter((r) => !r.same && !r.userSet && (vrrAnswered || r.id !== 'target-fps')).map((r) => r.id)
  );
  return normalizeTicks(rows, [...dropLonePairMember(rows, set)]);
}

/**
 * Frame generation and the upscaler must change together. When the ticks hold one of the pair
 * but not the other (the other was set by hand), the ticked one is dropped, rather than ticking
 * the hand-set value. A forced row is never dropped.
 */
function dropLonePairMember(rows: readonly SheetRow[], ticked: Iterable<LaunchSettingId>): Set<LaunchSettingId> {
  const set = new Set(ticked);
  if (!frameGenWithoutUpscaler(rows, withForced(rows, set))) return set;
  const pair: Array<[LaunchSettingId, LaunchSettingId]> = [
    ['frame-generation', 'upscaler'],
    ['upscaler', 'frame-generation'],
  ];
  for (const [id, partner] of pair) {
    const forced = rows.some((r) => r.id === id && r.forced);
    if (set.has(id) && !set.has(partner) && !forced) set.delete(id);
  }
  return set;
}

/**
 * Keeps the ticks true when settings change while the sheet is open: a row the user has just
 * set by hand is unticked, a row that now matches drops out, and the pair stays whole.
 */
export function reconcileTicks(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  prevTouched: readonly LaunchSettingId[],
  touched: readonly LaunchSettingId[]
): LaunchSettingId[] {
  const fresh = touched.filter((id) => !prevTouched.includes(id));
  const kept = ticked.filter((id) => !fresh.includes(id) && rows.some((r) => r.id === id && !r.same));
  return normalizeTicks(rows, [...dropLonePairMember(rows, kept)]);
}

/** The ticks plus every forced row: a forced row is always ticked. */
function withForced(rows: readonly SheetRow[], ticked: Iterable<LaunchSettingId>): Set<LaunchSettingId> {
  const set = new Set(ticked);
  for (const r of rows) if (r.forced) set.add(r.id);
  return set;
}

const UPSCALING = new Set(['dlss_sr', 'fsr']);

/** True when the ticks would leave frame generation on with no upscaler (the Runtime refuses it). */
function frameGenWithoutUpscaler(rows: readonly SheetRow[], ticked: ReadonlySet<LaunchSettingId>): boolean {
  const pick = (id: LaunchSettingId) => {
    const row = rows.find((r) => r.id === id);
    if (!row) return '';
    return ticked.has(id) ? row.recValue : row.nowValue;
  };
  return pick('frame-generation') === 'on' && !UPSCALING.has(pick('upscaler'));
}

/**
 * Frame generation needs an upscaler: when the ticks would leave it on with none, the partner
 * row is ticked too (frame generation pulls the upscaler in, and an upscaler turned off pulls
 * frame generation off).
 */
export function normalizeTicks(rows: readonly SheetRow[], ticked: readonly LaunchSettingId[]): LaunchSettingId[] {
  const set = withForced(rows, ticked);
  if (frameGenWithoutUpscaler(rows, set)) {
    set.add(set.has('frame-generation') ? 'upscaler' : 'frame-generation');
  }
  return LAUNCH_SETTING_IDS.filter((id) => set.has(id));
}

/** Ticks or unticks one row, keeping frame generation and the upscaler together. A forced row stays ticked. */
export function toggleTick(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  id: LaunchSettingId
): LaunchSettingId[] {
  if (!ticked.includes(id)) return normalizeTicks(rows, [...ticked, id]);
  if (rows.find((r) => r.id === id)?.forced) return normalizeTicks(rows, ticked);
  const set = new Set(ticked.filter((t) => t !== id));
  if (frameGenWithoutUpscaler(rows, set)) {
    set.delete(id === 'upscaler' ? 'frame-generation' : 'upscaler');
  }
  // A partner that is forced cannot go: normalizing then puts this row back.
  return normalizeTicks(rows, [...set]);
}

export interface ApplyResult {
  state: SettingsState;
  vendor: HardwareVendor;
  /** The rows whose value Apply changed. */
  applied: LaunchSettingId[];
  /** The hand-set list without the applied rows. */
  touched: LaunchSettingId[];
  /** "Applied N of 7. Sent at the next launch: ..." */
  summary: string;
}

/** Applies the ticked rows of the recommendation; everything else stays as it was. */
export function applyTicked(
  current: SettingsState,
  rec: AutoDetectResult,
  ticked: readonly LaunchSettingId[],
  touched: readonly LaunchSettingId[],
  currentVendor: HardwareVendor
): ApplyResult {
  // A row the detected card cannot run changes whether ticked or not, so it takes the
  // recommended value (the one the sheet showed) rather than whatever the clamp leaves.
  const take = new Set([...ticked, ...forcedIds(current, rec, currentVendor)]);
  let profile = { ...current.profile };
  const overrides = { ...current.overrides };
  for (const id of LAUNCH_SETTING_IDS.filter((t) => take.has(t))) {
    switch (id) {
      case 'upscaler':
        profile.upscalerMode = rec.profile.upscalerMode;
        break;
      case 'upscaler-quality':
        overrides['upscaler-quality'] = rec.overrides['upscaler-quality'];
        break;
      case 'frame-generation':
        profile.presentMode = rec.profile.presentMode;
        break;
      case 'target-fps':
        profile.targetFps = rec.profile.targetFps;
        profile.targetFrameMs = Math.round((1000 / rec.profile.targetFps) * 100) / 100;
        break;
      case 'compile-workers':
        profile.compileWorkersCap = rec.profile.compileWorkersCap;
        break;
      case 'subrender-workers':
        profile.subrenderWorkers = rec.profile.subrenderWorkers;
        break;
      case 'dred':
        overrides['dred-mode'] = rec.overrides['dred-mode'];
        break;
    }
  }
  const vendor = applyVendorFor(rec, currentVendor);
  profile = clampProfileForHardware(profile, vendor);
  // Every value that differs from before counts as applied, ticked or forced.
  const applied = LAUNCH_SETTING_IDS.filter(
    (id) => launchValue(id, current) !== launchValue(id, { profile, overrides })
  );
  if (applied.length > 0) {
    // Clamped again so the description matches the new name.
    profile = clampProfileForHardware({ ...profile, id: rec.profile.id, name: rec.profile.name }, vendor);
  }
  const state = { profile, overrides };

  let summary = 'Nothing applied. Your settings are unchanged.';
  if (applied.length > 0) {
    const plan = new Map(planRuntimeEnv(launchSettingsFor(profile, true, overrides)).set);
    const vars = applied.flatMap((id) => SETTING_VARS[id]);
    const sent = vars.filter((k) => plan.has(k)).map((k) => `${k}=${plan.get(k)}`);
    const notSent = vars.filter((k) => !plan.has(k));
    summary = `Applied ${applied.length} of ${LAUNCH_SETTING_IDS.length}.`;
    if (sent.length > 0) summary += ` Sent at the next launch: ${sent.join(', ')}.`;
    if (notSent.length > 0) summary += ` Not sent at the next launch: ${notSent.join(', ')}.`;
  }

  return {
    state,
    vendor,
    applied,
    touched: touched.filter((id) => !applied.includes(id)),
    summary,
  };
}

/** True only when a saved Auto-Detect fingerprint exists and this PC's hardware differs from it. */
export function hardwareChanged(saved: string | null, probe: FingerprintProbe | null | undefined): boolean {
  if (!saved || !probe) return false;
  return hardwareFingerprint(probe) !== saved;
}
