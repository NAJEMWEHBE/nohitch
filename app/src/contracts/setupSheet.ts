// Auto-Detect's setup sheet: the current launch settings against the recommended ones, one row
// each, and what Apply does with the rows the user ticked. Pure functions: the panel only shows
// the rows and passes the ticks back.
import { recommendForHost, type AutoDetectBias, type AutoDetectProbe, type AutoDetectResult, type Certainty } from './autoDetect';
import { DRED_MODE_ALWAYS_ON, launchSettingsFor, planRuntimeEnv } from './launch';
import {
  LAUNCH_SETTING_IDS,
  hardwareFingerprint,
  launchValue,
  type FingerprintProbe,
  type LaunchSettingId,
  type SettingsState,
} from './settingOrigins';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';
import type { TranslationKey } from '../i18n/types';
import { clampProfileForHardware, type HardwareVendor } from './telemetry';

export const SETTING_LABELS: Record<LaunchSettingId, string> = {
  upscaler: 'Upscaler',
  'upscaler-quality': 'Upscaler quality',
  'frame-generation': 'Frame generation',
  reflex: 'NVIDIA Reflex',
  anisotropy: 'Anisotropic filtering',
  'texture-detail': 'Texture detail',
  'target-fps': 'Target FPS',
  cores: 'CPU core placement',
  'compile-workers': 'Compile workers',
  'commit-reserve': 'Commit reserve',
  'prewarm-mode': 'Pipeline pre-warm',
  'subrender-workers': 'Sub-render workers',
  dred: 'GPU crash breadcrumbs (DRED)',
};

/** The Runtime variables each launch setting becomes. */
const SETTING_VARS: Record<LaunchSettingId, readonly string[]> = {
  upscaler: ['LARP_UPSCALER'],
  'upscaler-quality': ['LARP_UPSCALER_SCALE'],
  'frame-generation': ['LARP_FRAME_GENERATION', 'LARP_FRAME_GENERATOR'],
  reflex: ['LARP_REFLEX'],
  anisotropy: ['LARP_ANISOTROPY'],
  'texture-detail': ['LARP_TEXTURE_DETAIL'],
  'target-fps': ['LARP_FRAME_RATE'],
  cores: ['LARP_CORES'],
  'compile-workers': ['LARP_PIPELINE_WORKERS'],
  'commit-reserve': ['LARP_COMMIT_RESERVE_GB'],
  'prewarm-mode': ['LARP_PREWARM_MODE'],
  'subrender-workers': ['LARP_SUBRENDER_WORKERS'],
  dred: ['LARP_D3D12_DRED'],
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

const SETTING_LABEL_KEYS: Record<LaunchSettingId, TranslationKey> = {
  upscaler: 'autoDetect.setting.upscaler',
  'upscaler-quality': 'autoDetect.setting.upscalerQuality',
  'frame-generation': 'autoDetect.setting.frameGeneration',
  reflex: 'autoDetect.setting.reflex',
  anisotropy: 'autoDetect.setting.anisotropy',
  'texture-detail': 'autoDetect.setting.textureDetail',
  'target-fps': 'autoDetect.setting.targetFps',
  cores: 'autoDetect.setting.cores',
  'compile-workers': 'autoDetect.setting.compileWorkers',
  'commit-reserve': 'autoDetect.setting.commitReserve',
  'prewarm-mode': 'autoDetect.setting.prewarmMode',
  'subrender-workers': 'autoDetect.setting.subrenderWorkers',
  dred: 'autoDetect.setting.dred',
};

const UPSCALER_QUALITY_WORD_KEYS: Record<string, TranslationKey> = {
  'Native AA': 'settings.item.upscaler-quality.opt.nativeAa',
  Quality: 'settings.item.upscaler-quality.opt.quality',
  Balanced: 'settings.item.upscaler-quality.opt.balanced',
  Performance: 'settings.item.upscaler-quality.opt.performance',
  'Ultra Performance': 'settings.item.upscaler-quality.opt.ultraPerformance',
};

const REFLEX_WORD_KEYS: Record<string, TranslationKey> = {
  Off: 'settings.item.nvidia-reflex.opt.off',
  On: 'settings.item.nvidia-reflex.opt.on',
  'On + Boost': 'settings.item.nvidia-reflex.opt.boost',
};

const ANISOTROPY_WORD_KEYS: Record<string, TranslationKey> = {
  Auto: 'settings.item.anisotropy.opt.auto',
  '4x': 'settings.item.anisotropy.opt.4x',
  '8x': 'settings.item.anisotropy.opt.8x',
  '16x': 'settings.item.anisotropy.opt.16x',
};

const TEXTURE_DETAIL_WORD_KEYS: Record<string, TranslationKey> = {
  Full: 'settings.item.texture-detail.opt.full',
  '1 level down': 'settings.item.texture-detail.opt.1',
  '2 levels down': 'settings.item.texture-detail.opt.2',
};

const CORES_WORD_KEYS: Record<string, TranslationKey> = {
  Fast: 'settings.item.cpu-cores.opt.fast',
  Split: 'settings.item.cpu-cores.opt.split',
  'Fast Shared': 'settings.item.cpu-cores.opt.fastShared',
  Title: 'settings.item.cpu-cores.opt.title',
  Free: 'settings.item.cpu-cores.opt.free',
};

const PREWARM_MODE_WORD_KEYS: Record<string, TranslationKey> = {
  'Smart Pre-warm': 'settings.item.shader-prewarm.opt.smart',
  'Full Pre-warm': 'settings.item.shader-prewarm.opt.full',
  'On-Demand': 'settings.item.shader-prewarm.opt.onDemand',
};

const UPSCALER_WORD_KEYS: Record<string, TranslationKey> = {
  native: 'autoDetect.value.upscalerNative',
  dlss_sr: 'autoDetect.value.upscalerDlss',
  fsr: 'autoDetect.value.upscalerFsr',
  dlss_rr: 'autoDetect.value.upscalerDlssRr',
  xess: 'autoDetect.value.upscalerXess',
};

function words(id: LaunchSettingId, value: string, t: TranslateFn = defaultTranslate): string {
  switch (id) {
    case 'upscaler':
      return Object.hasOwn(UPSCALER_WORD_KEYS, value) ? t(UPSCALER_WORD_KEYS[value]) : value;
    case 'upscaler-quality':
      return Object.hasOwn(UPSCALER_QUALITY_WORD_KEYS, value) ? t(UPSCALER_QUALITY_WORD_KEYS[value]) : value;
    case 'frame-generation':
      if (value === 'dlss') return t('autoDetect.value.fgOn');
      return value === 'fsr' ? t('autoDetect.value.fgOnFsr') : t('autoDetect.value.fgOff');
    case 'reflex':
      return Object.hasOwn(REFLEX_WORD_KEYS, value) ? t(REFLEX_WORD_KEYS[value]) : value;
    case 'anisotropy':
      return Object.hasOwn(ANISOTROPY_WORD_KEYS, value) ? t(ANISOTROPY_WORD_KEYS[value]) : value;
    case 'texture-detail':
      return Object.hasOwn(TEXTURE_DETAIL_WORD_KEYS, value) ? t(TEXTURE_DETAIL_WORD_KEYS[value]) : value;
    case 'cores':
      return Object.hasOwn(CORES_WORD_KEYS, value) ? t(CORES_WORD_KEYS[value]) : value;
    case 'target-fps':
      return t('autoDetect.value.fps', { fps: value });
    case 'commit-reserve':
      return t('autoDetect.value.gb', { gb: value });
    case 'prewarm-mode':
      return Object.hasOwn(PREWARM_MODE_WORD_KEYS, value) ? t(PREWARM_MODE_WORD_KEYS[value]) : value;
    case 'dred':
      return value === DRED_MODE_ALWAYS_ON ? t('autoDetect.value.on') : t('autoDetect.value.off');
    default:
      return value;
  }
}

/** The recommendation as a Deck settings state. */
export function recommendedState(rec: AutoDetectResult): SettingsState {
  return { profile: rec.profile, overrides: { ...rec.overrides } };
}

/** The name of a value the detected card cannot run, for the forced-row reason. */
function forcedWords(id: LaunchSettingId, value: string, t: TranslateFn = defaultTranslate): string {
  if (id === 'frame-generation') return t('profiles.desc.frameGen');
  if (id === 'upscaler') {
    const label = words(id, value, t);
    if (value === 'dlss_rr' || value === 'xess') {
      return label.replace(/\s*[(（][^()（）]+[)）]$/, '').trim();
    }
    return label;
  }
  return words(id, value, t);
}

/**
 * One row per launch setting. Pass the vendor the Deck is set to (`currentVendor`) so rows the
 * detected card cannot run are marked forced; without it no row is forced.
 */
export function buildSetupSheet(
  current: SettingsState,
  rec: AutoDetectResult,
  touched: readonly LaunchSettingId[],
  currentVendor?: HardwareVendor,
  t: TranslateFn = defaultTranslate
): SheetRow[] {
  const target = recommendedState(rec);
  const forced = currentVendor ? forcedIds(current, rec, currentVendor) : [];
  const vendorWords = currentVendor ? VENDOR_WORDS[applyVendorFor(rec, currentVendor)] : '';
  return LAUNCH_SETTING_IDS.map((id) => {
    const nowValue = launchValue(id, current);
    const recValue = launchValue(id, target);
    return {
      forced: forced.includes(id)
        ? t('autoDetect.forcedReason', { vendor: vendorWords, feature: forcedWords(id, nowValue, t) })
        : null,
      id,
      label: t(SETTING_LABEL_KEYS[id]),
      now: words(id, nowValue, t),
      recommended: words(id, recValue, t),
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
 * refresh rate suits a VRR display but repeats frames on a fixed-refresh one. A row linked
 * to a row that waits, or to a value set by hand, waits with it.
 */
export function defaultTicks(
  rows: readonly SheetRow[],
  { vrrAnswered = true }: { vrrAnswered?: boolean } = {}
): LaunchSettingId[] {
  const set = new Set(
    rows.filter((r) => !r.same && !r.userSet && (vrrAnswered || r.id !== 'target-fps')).map((r) => r.id)
  );
  return resolveLinks(rows, set, 'drop');
}

/**
 * Keeps the ticks true when settings change while the sheet is open: a row the user has just
 * set by hand is unticked, a row that now matches drops out, and linked rows stay together.
 */
export function reconcileTicks(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  prevTouched: readonly LaunchSettingId[],
  touched: readonly LaunchSettingId[],
  prevRows: readonly SheetRow[] = rows,
  picks?: readonly LaunchSettingId[],
  options: { vrrAnswered?: boolean } = {}
): LaunchSettingId[] {
  // Fresh: newly hand-set, or a value that changed since the ticks were set (a re-edit of a
  // row already hand-set counts too).
  const changed = (id: LaunchSettingId) => {
    const before = rowOf(prevRows, id);
    return before !== undefined && before.nowValue !== rowOf(rows, id)?.nowValue;
  };
  const fresh = LAUNCH_SETTING_IDS.filter((id) => (touched.includes(id) && !prevTouched.includes(id)) || changed(id));
  const kept = ticked.filter((id) => !fresh.includes(id) && rows.some((r) => r.id === id && !r.same));
  // With the panel's picks: a row a pick had pulled in goes when that pick no longer needs it.
  if (picks) return settleTicks(rows, kept, picks, options);
  return resolveLinks(rows, kept, 'drop');
}

/** The ticks plus every forced row: a forced row is always ticked. */
function withForced(rows: readonly SheetRow[], ticked: Iterable<LaunchSettingId>): Set<LaunchSettingId> {
  const set = new Set(ticked);
  for (const r of rows) if (r.forced) set.add(r.id);
  return set;
}

const UPSCALING = new Set(['dlss_sr', 'fsr']);

const rowOf = (rows: readonly SheetRow[], id: LaunchSettingId) => rows.find((r) => r.id === id);

/** A ticked row that would change without the row it depends on. */
interface BrokenLink {
  ticked: LaunchSettingId;
  partner: LaunchSettingId;
}

/**
 * Settings that change together:
 * - Frame generation needs an upscaler: the Runtime refuses frame generation with none.
 * - Frame generation and the FPS target are one decision: with frame generation on, the
 *   target is the game's own rate, half the cap. When both rows differ, they tick together,
 *   or frame generation would run at the full cap (or go off and leave the halved rate).
 *   A forced frame-generation row leaves an FPS target set by hand as it is.
 */
function brokenLink(rows: readonly SheetRow[], set: ReadonlySet<LaunchSettingId>): BrokenLink | null {
  const value = (id: LaunchSettingId) => {
    const row = rowOf(rows, id);
    if (!row) return '';
    return set.has(id) ? row.recValue : row.nowValue;
  };
  if (['dlss', 'fsr'].includes(value('frame-generation')) && !UPSCALING.has(value('upscaler'))) {
    if (set.has('frame-generation')) return { ticked: 'frame-generation', partner: 'upscaler' };
    if (set.has('upscaler')) return { ticked: 'upscaler', partner: 'frame-generation' };
  }
  const fg = rowOf(rows, 'frame-generation');
  const fps = rowOf(rows, 'target-fps');
  if (fg && fps && !fg.same && !fps.same && set.has(fg.id) !== set.has(fps.id)) {
    if (fg.forced && fps.userSet) return null;
    return set.has(fg.id) ? { ticked: fg.id, partner: fps.id } : { ticked: fps.id, partner: fg.id };
  }
  return null;
}

/**
 * Mends every broken link. 'add' ticks the partner (the user ticked a row: its partner comes
 * along); 'drop' unticks the lone row (it waits with its partner). A forced row is never
 * dropped: its partner is ticked instead.
 */
function resolveLinks(
  rows: readonly SheetRow[],
  ticked: Iterable<LaunchSettingId>,
  mode: 'add' | 'drop'
): LaunchSettingId[] {
  const set = withForced(rows, ticked);
  for (let i = 0; i < LAUNCH_SETTING_IDS.length * 2; i++) {
    const link = brokenLink(rows, set);
    if (!link) break;
    if (mode === 'add' || rowOf(rows, link.ticked)?.forced) set.add(link.partner);
    else set.delete(link.ticked);
  }
  return LAUNCH_SETTING_IDS.filter((id) => set.has(id));
}

/** The ticks with every forced row, and the partners linked rows need. */
export function normalizeTicks(rows: readonly SheetRow[], ticked: readonly LaunchSettingId[]): LaunchSettingId[] {
  return resolveLinks(rows, ticked, 'add');
}

/**
 * Ticks or unticks one row, keeping linked rows together. A forced row stays ticked.
 * `picks` are the rows the user ticked on purpose (the panel keeps them); `options` are the
 * ones the opening ticks were made with. Unticking a row releases every row only a link had
 * pulled in (neither in the opening ticks, nor picked, nor forced), so a value set by hand
 * is never overwritten unless the user ticked it, or the card forces it.
 */
export function toggleTick(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  id: LaunchSettingId,
  picks: readonly LaunchSettingId[] = [],
  options: { vrrAnswered?: boolean } = {}
): LaunchSettingId[] {
  if (!ticked.includes(id)) return resolveLinks(rows, [...ticked, id], 'add');
  if (rowOf(rows, id)?.forced) return resolveLinks(rows, ticked, 'add');
  return settleTicks(
    rows,
    ticked.filter((t) => t !== id),
    picks.filter((p) => p !== id),
    options
  );
}

/**
 * Keeps only allowed rows, mends links by dropping, and repeats: a pick that had to drop no
 * longer holds the partners it pulled in.
 */
function settleTicks(
  rows: readonly SheetRow[],
  ticked: readonly LaunchSettingId[],
  picks: readonly LaunchSettingId[],
  options: { vrrAnswered?: boolean }
): LaunchSettingId[] {
  let current = [...ticked];
  for (let i = 0; i <= LAUNCH_SETTING_IDS.length; i++) {
    const allowed = allowedTicks(
      rows,
      picks.filter((p) => current.includes(p)),
      options
    );
    const next = resolveLinks(
      rows,
      current.filter((t) => allowed.includes(t)),
      'drop'
    );
    if (next.length === current.length && next.every((t) => current.includes(t))) return next;
    current = next;
  }
  return current;
}

/**
 * The rows that may stay ticked: the opening ticks, the user's picks, the partners those
 * picks need, and forced rows. Any other row was pulled in by a link that no longer holds.
 */
function allowedTicks(
  rows: readonly SheetRow[],
  picks: readonly LaunchSettingId[],
  options: { vrrAnswered?: boolean }
): LaunchSettingId[] {
  const livePicks = picks.filter((p) => rows.some((r) => r.id === p && !r.same));
  return resolveLinks(rows, [...defaultTicks(rows, options), ...livePicks], 'add');
}

export interface ApplyResult {
  state: SettingsState;
  vendor: HardwareVendor;
  /** The rows whose value Apply changed. */
  applied: LaunchSettingId[];
  /** The hand-set list without the applied rows. */
  touched: LaunchSettingId[];
  /** "Applied N of 9. Sent at the next launch: ..." */
  summary: string;
}

/** Applies the ticked rows of the recommendation; everything else stays as it was. */
export function applyTicked(
  current: SettingsState,
  rec: AutoDetectResult,
  ticked: readonly LaunchSettingId[],
  touched: readonly LaunchSettingId[],
  currentVendor: HardwareVendor,
  t: TranslateFn = defaultTranslate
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
      case 'reflex':
        overrides['nvidia-reflex'] = rec.overrides['nvidia-reflex'];
        break;
      case 'anisotropy':
        overrides.anisotropy = rec.overrides.anisotropy;
        break;
      case 'texture-detail':
        overrides['texture-detail'] = rec.overrides['texture-detail'];
        break;
      case 'cores':
        overrides['cpu-cores'] = rec.overrides['cpu-cores'];
        break;
      case 'target-fps':
        profile.targetFps = rec.profile.targetFps;
        profile.targetFrameMs = Math.round((1000 / rec.profile.targetFps) * 100) / 100;
        break;
      case 'compile-workers':
        profile.compileWorkersCap = rec.profile.compileWorkersCap;
        break;
      case 'commit-reserve':
        profile.commitReserveGb = rec.profile.commitReserveGb;
        break;
      case 'prewarm-mode':
        overrides['shader-prewarm'] = rec.overrides['shader-prewarm'];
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

  let summary = t('autoDetect.applyNothing');
  if (applied.length > 0) {
    const plan = new Map(planRuntimeEnv(launchSettingsFor(profile, true, overrides)).set);
    const vars = applied.flatMap((id) => SETTING_VARS[id]);
    const sent = vars.filter((k) => plan.has(k)).map((k) => `${k}=${plan.get(k)}`);
    const notSent = vars.filter((k) => !plan.has(k));
    summary = t('autoDetect.applyCount', { applied: applied.length, total: LAUNCH_SETTING_IDS.length });
    if (sent.length > 0) summary += ` ${t('autoDetect.applySent', { vars: sent.join(', ') })}`;
    if (notSent.length > 0) summary += ` ${t('autoDetect.applyNotSent', { vars: notSent.join(', ') })}`;
  }

  return {
    state,
    vendor,
    applied,
    touched: touched.filter((id) => !applied.includes(id)),
    summary,
  };
}

/**
 * True when the G-SYNC/FreeSync answer changes the recommended FPS target. On the safe
 * fallback (no probe, an unconfirmed or integrated GPU) it does not, so the sheet neither
 * holds the FPS row nor asks the question for it.
 */
export function vrrChangesTarget(probe: AutoDetectProbe | null, bias: AutoDetectBias): boolean {
  const target = (vrr: 'yes' | 'no') => recommendForHost(probe, { bias, vrr }).profile.targetFps;
  return target('yes') !== target('no');
}

/**
 * True only when a saved Auto-Detect fingerprint exists and this PC's hardware differs from it.
 * A fallback probe (DXGI could not be read) says nothing about the hardware, so it never counts.
 */
export function hardwareChanged(saved: string | null, probe: FingerprintProbe | null | undefined): boolean {
  if (!saved || !probe || probe.probe_mode === 'fallback') return false;
  return hardwareFingerprint(probe) !== saved;
}

/** The fingerprint to keep after a detect: none for a fallback probe, so a later real detect sets it. */
export function fingerprintToSave(probe: FingerprintProbe): string | null {
  return probe.probe_mode === 'fallback' ? null : hardwareFingerprint(probe);
}
