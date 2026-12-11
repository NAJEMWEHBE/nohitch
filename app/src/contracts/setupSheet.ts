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
  /** Comparable values (launchValue), used to keep dependent ticks together. */
  nowValue: string;
  recValue: string;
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

export function buildSetupSheet(
  current: SettingsState,
  rec: AutoDetectResult,
  touched: readonly LaunchSettingId[]
): SheetRow[] {
  const target = recommendedState(rec);
  return LAUNCH_SETTING_IDS.map((id) => {
    const nowValue = launchValue(id, current);
    const recValue = launchValue(id, target);
    return {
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
  return normalizeTicks(
    rows,
    rows.filter((r) => !r.same && !r.userSet && (vrrAnswered || r.id !== 'target-fps')).map((r) => r.id)
  );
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
  const set = new Set(ticked);
  if (frameGenWithoutUpscaler(rows, set)) {
    set.add(set.has('frame-generation') ? 'upscaler' : 'frame-generation');
  }
  return LAUNCH_SETTING_IDS.filter((id) => set.has(id));
}

/** Ticks or unticks one row, keeping frame generation and the upscaler together. */
export function toggleTick(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  id: LaunchSettingId
): LaunchSettingId[] {
  if (!ticked.includes(id)) return normalizeTicks(rows, [...ticked, id]);
  const set = new Set(ticked.filter((t) => t !== id));
  if (frameGenWithoutUpscaler(rows, set)) {
    set.delete(id === 'upscaler' ? 'frame-generation' : 'upscaler');
  }
  return LAUNCH_SETTING_IDS.filter((t) => set.has(t));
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
  const target = recommendedState(rec);
  const applied = LAUNCH_SETTING_IDS.filter(
    (id) => ticked.includes(id) && launchValue(id, current) !== launchValue(id, target)
  );
  let profile = { ...current.profile };
  const overrides = { ...current.overrides };
  for (const id of applied) {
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
  if (applied.length > 0) {
    profile = { ...profile, id: rec.profile.id, name: rec.profile.name };
  }
  const vendor: HardwareVendor = rec.vendor === 'unknown' ? currentVendor : rec.vendor;
  profile = clampProfileForHardware(profile, vendor);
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
