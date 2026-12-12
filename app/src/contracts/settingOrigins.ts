import {
  ANISOTROPY_DEFAULT,
  CPU_CORES_DEFAULT,
  DRED_MODE_DEFAULT,
  PREWARM_MODE_DEFAULT,
  REFLEX_DEFAULT,
  TEXTURE_DETAIL_DEFAULT,
  UPSCALER_QUALITY_DEFAULT,
} from './launch';
import type { TuningProfile } from './telemetry';

/** The launch settings the Runtime reads, one id each (Auto-Detect's setup sheet rows). */
export type LaunchSettingId =
  | 'compile-workers'
  | 'commit-reserve'
  | 'prewarm-mode'
  | 'target-fps'
  | 'upscaler'
  | 'upscaler-quality'
  | 'frame-generation'
  | 'reflex'
  | 'anisotropy'
  | 'texture-detail'
  | 'cores'
  | 'subrender-workers'
  | 'dred';

export const LAUNCH_SETTING_IDS: readonly LaunchSettingId[] = [
  'upscaler',
  'upscaler-quality',
  'frame-generation',
  'reflex',
  'anisotropy',
  'texture-detail',
  'target-fps',
  'compile-workers',
  'commit-reserve',
  'prewarm-mode',
  'cores',
  'subrender-workers',
  'dred',
];

/** The Deck state the launch settings come from. */
export interface SettingsState {
  profile: TuningProfile;
  overrides: Record<string, string>;
}

/** A launch setting's value as a comparable string. */
export function launchValue(id: LaunchSettingId, s: SettingsState): string {
  switch (id) {
    case 'compile-workers':
      return String(s.profile.compileWorkersCap);
    case 'commit-reserve':
      return String(s.profile.commitReserveGb);
    case 'prewarm-mode':
      return s.overrides['shader-prewarm'] ?? PREWARM_MODE_DEFAULT;
    case 'target-fps':
      return String(s.profile.targetFps);
    case 'upscaler':
      return s.profile.upscalerMode;
    case 'upscaler-quality':
      return s.overrides['upscaler-quality'] ?? UPSCALER_QUALITY_DEFAULT;
    case 'frame-generation':
      // The generator, so DLSS for FSR (or back) is a change too.
      if (s.profile.presentMode === 'frame_gen_dlss_g') return 'dlss';
      return s.profile.presentMode === 'frame_gen_fsr' ? 'fsr' : 'off';
    case 'reflex':
      return s.overrides['nvidia-reflex'] ?? REFLEX_DEFAULT;
    case 'anisotropy':
      return s.overrides.anisotropy ?? ANISOTROPY_DEFAULT;
    case 'texture-detail':
      return s.overrides['texture-detail'] ?? TEXTURE_DETAIL_DEFAULT;
    case 'cores':
      return s.overrides['cpu-cores'] ?? CPU_CORES_DEFAULT;
    case 'subrender-workers':
      return String(s.profile.subrenderWorkers);
    case 'dred':
      return s.overrides['dred-mode'] ?? DRED_MODE_DEFAULT;
  }
}

/** The launch settings whose value differs between two states. */
export function changedSettings(before: SettingsState, after: SettingsState): LaunchSettingId[] {
  return LAUNCH_SETTING_IDS.filter((id) => launchValue(id, before) !== launchValue(id, after));
}

/**
 * Adds the settings a direct edit changed to the hand-set list. Picking another preset (a
 * different profile id) is not setting each value by hand, so it adds nothing.
 */
export function markTouched(
  touched: readonly LaunchSettingId[],
  before: SettingsState,
  after: SettingsState
): LaunchSettingId[] {
  const out = [...touched];
  if (before.profile.id !== after.profile.id) return out;
  for (const id of changedSettings(before, after)) if (!out.includes(id)) out.push(id);
  return out;
}

/** The hardware facts a recommendation depends on. */
export interface FingerprintProbe {
  adapter_name: string;
  vendor_id: number;
  dedicated_vram_mb: number;
  cpu_logical_cores: number;
  display_refresh_hz: number;
  total_ram_mb?: number;
  /** "fallback" when DXGI could not be read (the hardware fields are then placeholders). */
  probe_mode?: string;
}

/** Identifies this PC's hardware for "did it change since the last detect?". */
export function hardwareFingerprint(p: FingerprintProbe): string {
  return [
    p.adapter_name.trim().toLowerCase(),
    p.vendor_id,
    Math.round(p.dedicated_vram_mb / 512),
    p.cpu_logical_cores,
    // A rate that could not be read (0) counts as the 60 Hz older probes assumed.
    p.display_refresh_hz > 0 ? Math.round(p.display_refresh_hz) : 60,
    Math.round((p.total_ram_mb ?? 0) / 1024),
  ].join('|');
}
