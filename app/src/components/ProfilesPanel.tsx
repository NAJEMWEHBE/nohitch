import { useEffect, useMemo, useRef, useState } from 'react';
import {
  STOCK_PROFILES,
  clampProfileForHardware,
  type HardwareVendor,
  type PresentMode,
  type TuningProfile,
  type UpscalerMode,
} from '../contracts/telemetry';
import {
  ALIAS_SHARE_DEFAULT,
  ANISOTROPY_DEFAULT,
  CACHE_CAP_DEFAULT,
  CPU_CORES_DEFAULT,
  DLSS_PRESET_DEFAULT,
  DRED_MODE_ALWAYS_ON,
  DRED_MODE_DEFAULT,
  DSTORAGE_CACHE_DEFAULT,
  EDGE_DPI_AWARE_DEFAULT,
  EDGE_SCALING_DEFAULT,
  FG_MULTIPLIER_DEFAULT,
  INPUT_MODE_DEFAULT,
  INPUT_MODE_OPTIONS,
  OUTPUT_RESOLUTION_DEFAULT,
  PREWARM_MODE_DEFAULT,
  REFLEX_DEFAULT,
  SAMPLER_MIP_BIAS_DEFAULT,
  SHARPENING_DEFAULT,
  STALL_S_DEFAULT,
  TEXTURE_DETAIL_DEFAULT,
  TOGGLE_OFF_DEFAULT,
  UPSCALER_QUALITY_DEFAULT,
  WINDOW_MODE_DEFAULT,
  inputModeLabel,
  launcherExtrasFor,
  launchSettingsFor,
  overlayKeysLaunchLines,
  parseInputModeLabel,
  parseTargetFps,
  planOverlayKeysEnv,
  planRuntimeEnv,
  trimOverlayKeys,
  validateOverlayKeys,
  type InputModeValue,
} from '../contracts/launch';
import { recommendForHost, type AutoDetectResult } from '../contracts/autoDetect';
import { launchValue, type LaunchSettingId } from '../contracts/settingOrigins';
import { useI18n } from '../i18n/context';
import { formatProfileDescription, formatProfileName } from '../i18n/formatters';
import type { TranslationKey } from '../i18n/types';
import { LanguageSwitcher } from './LanguageSwitcher';
import { OVERLAY_DEFAULTS, overlayLaunchLines, overlayPreviewOptions, type OverlayChoice } from '../contracts/overlay';
import { OverlaySection } from './OverlaySection';
import type { PrewarmStatus } from '../contracts/prewarm';
import { isTauriDesktop } from '../services/tauriBridge';
import { PrewarmControl } from './PrewarmControl';

export type SettingsTabId = 'display' | 'graphics' | 'controls' | 'performance';

export type ApplyTiming = 'live' | 'frame-reset' | 'next-launch';

/**
 * The target FPS box: typing edits a draft, and the value is committed on Enter or when the
 * box loses focus (a half-typed "1" on the way to "144" is never applied). Escape or an
 * entry outside 1 to 1000 puts the saved value back.
 */
export function TargetFpsField({ value, onCommit }: { value: number; onCommit: (fps: number) => void }) {
  const { t } = useI18n();
  const [draft, setDraft] = useState<string | null>(null);
  const commit = () => {
    if (draft === null) return;
    const fps = parseTargetFps(draft);
    setDraft(null);
    if (fps !== null && fps !== value) onCommit(fps);
  };
  return (
    <input
      type="number"
      className="kd-input kd-pro-number"
      aria-label={t('profiles.targetFpsAria')}
      min={1}
      max={1000}
      step={1}
      value={draft ?? String(value)}
      onChange={(e) => setDraft(e.target.value)}
      onBlur={commit}
      onKeyDown={(e) => {
        if (e.key === 'Enter') commit();
        if (e.key === 'Escape') setDraft(null);
      }}
    />
  );
}

/** Pure helper: resets a single Settings tab back to Auto-Detect recommendations & safe defaults. */
export function resetSettingsTabToAutoDetect(
  tab: SettingsTabId,
  currentProfile: TuningProfile,
  currentOverrides: Record<string, string>,
  currentTouched: readonly LaunchSettingId[],
  recommended: AutoDetectResult,
  hardwareTier: HardwareVendor
): {
  profile: TuningProfile;
  overrides: Record<string, string>;
  touched: LaunchSettingId[];
  resetInputMode: boolean;
} {
  let profile: TuningProfile = { ...currentProfile };
  const overrides: Record<string, string> = { ...currentOverrides };
  let dropTouched: LaunchSettingId[] = [];
  let resetInputMode = false;

  if (tab === 'display') {
    profile.targetFps = recommended.profile.targetFps;
    profile.targetFrameMs = recommended.profile.targetFrameMs;
    delete overrides['window-mode'];
    delete overrides['output-resolution'];
    delete overrides['edge-dpi-aware'];
    delete overrides['edge-scaling'];
    dropTouched = ['target-fps'];
  } else if (tab === 'graphics') {
    profile.upscalerMode = recommended.profile.upscalerMode;
    profile.presentMode = recommended.profile.presentMode;
    profile = clampProfileForHardware(profile, hardwareTier);
    overrides['upscaler-quality'] = recommended.overrides['upscaler-quality'];
    overrides['nvidia-reflex'] = recommended.overrides['nvidia-reflex'];
    overrides.anisotropy = recommended.overrides.anisotropy;
    overrides['texture-detail'] = recommended.overrides['texture-detail'];
    delete overrides['fg-multiplier'];
    delete overrides['upscaler-sharpening'];
    delete overrides['sampler-mip-bias'];
    delete overrides['dlss-preset'];
    delete overrides['alias-share'];
    dropTouched = ['upscaler', 'upscaler-quality', 'frame-generation', 'reflex', 'anisotropy', 'texture-detail'];
  } else if (tab === 'controls') {
    delete overrides['overlay-keys'];
    resetInputMode = true;
  } else if (tab === 'performance') {
    profile.compileWorkersCap = recommended.profile.compileWorkersCap;
    profile.commitReserveGb = recommended.profile.commitReserveGb;
    profile.subrenderWorkers = recommended.profile.subrenderWorkers;
    profile.telemetryPauseWhenHidden = true;
    overrides['shader-prewarm'] = recommended.overrides['shader-prewarm'];
    overrides['dred-mode'] = recommended.overrides['dred-mode'];
    overrides['cpu-cores'] = recommended.overrides['cpu-cores'];
    delete overrides['cache-cap'];
    delete overrides['dstorage-cache'];
    delete overrides['exp-async-submit'];
    delete overrides['exp-bind-cache'];
    delete overrides['exp-lockfree-views'];
    delete overrides['diag-frame-timeline'];
    delete overrides['diag-perf-overlay'];
    delete overrides['diag-stall-s'];
    dropTouched = ['compile-workers', 'commit-reserve', 'prewarm-mode', 'subrender-workers', 'dred', 'cores'];
  }

  return {
    profile,
    overrides,
    touched: currentTouched.filter((id) => !dropTouched.includes(id)),
    resetInputMode,
  };
}

interface ProfilesPanelProps {
  activeProfile: TuningProfile;
  hardwareTier: HardwareVendor;
  overrides: Record<string, string>;
  onChangeOverrides: (next: Record<string, string>) => void;
  touched?: readonly LaunchSettingId[];
  autoDetectRecommended?: AutoDetectResult | null;
  onResetSettingsTab?: (tab: SettingsTabId) => void;
  onOpenControlsTab?: () => void;
  inputMode?: InputModeValue;
  inputModeReadOnly?: boolean;
  inputModePath?: string | null;
  inputModeError?: string | null;
  onChangeInputMode?: (mode: InputModeValue) => void;
  overlay?: OverlayChoice;
  onChangeOverlay?: (next: OverlayChoice) => void;
  onSelectHardwareTier: (tier: HardwareVendor) => void;
  onChangeProfile: (profile: TuningProfile) => void;
  onRevertStock: () => void;
  onCacheReset: () => void;
  cacheResetMessage: string | null;
  /** Shader pre-compile: all optional, so the panel still renders without a backend. */
  prewarmStatus?: PrewarmStatus | null;
  /** The game is running, so a pre-compile may not start. */
  gameRunning?: boolean;
  onStartPrewarm?: () => void;
  onStopPrewarm?: () => void;
  /** Re-reads the pre-compile status when All settings opens. */
  onRefreshPrewarm?: () => void;
  /** Why the last pre-compile start was refused. */
  prewarmError?: string | null;
}

const SHARPENING_STEPS = ['Off', '10%', '20%', '30%', '40%', '50%', '60%', '70%', '80%', '90%', '100%'] as const;

function sharpeningToPercent(value: string | undefined): number {
  const idx = SHARPENING_STEPS.indexOf((value ?? SHARPENING_DEFAULT) as (typeof SHARPENING_STEPS)[number]);
  return idx > 0 ? idx * 10 : 0;
}

function percentToSharpening(pct: number): string {
  const step = Math.max(0, Math.min(10, Math.round(pct / 10)));
  return SHARPENING_STEPS[step];
}

interface SettingRowShellProps {
  title: string;
  description: string;
  timing: ApplyTiming;
  origin: 'auto' | 'custom';
  wiringText: string;
  experimental?: boolean;
  children: React.ReactNode;
}

function SettingRowShell({
  title,
  description,
  timing,
  origin,
  wiringText,
  experimental = false,
  children,
}: SettingRowShellProps) {
  const { t } = useI18n();
  const timingLabel =
    timing === 'live'
      ? t('settings.badge.live')
      : timing === 'frame-reset'
        ? t('settings.badge.frameReset')
        : t('settings.badge.nextLaunch');
  return (
    <div className={`kd-pro-row ${origin === 'custom' ? 'is-custom' : ''}`}>
      <div className="kd-pro-row-copy">
        <div className="kd-pro-row-head">
          <span className="kd-pro-row-title">{title}</span>
          <div className="kd-pro-badges">
            <span className={`kd-pro-badge is-timing-${timing}`}>{timingLabel}</span>
            <span className={`kd-pro-badge ${origin === 'custom' ? 'is-custom' : 'is-auto'}`}>
              {origin === 'custom' ? t('settings.badge.custom') : t('settings.badge.autoDetect')}
            </span>
            {experimental && <span className="kd-pro-badge is-experimental">{t('settings.badge.experimental')}</span>}
          </div>
        </div>
        <div className="kd-subtitle">{description}</div>
        <div className="kd-pro-wiring">{wiringText}</div>
      </div>
      <div className="kd-pro-row-control">{children}</div>
    </div>
  );
}

export function ProfilesPanel({
  activeProfile,
  hardwareTier,
  overrides,
  onChangeOverrides,
  touched = [],
  autoDetectRecommended = null,
  onResetSettingsTab,
  onOpenControlsTab,
  inputMode = INPUT_MODE_DEFAULT,
  inputModeReadOnly = false,
  inputModePath = null,
  inputModeError = null,
  onChangeInputMode,
  overlay = OVERLAY_DEFAULTS,
  onChangeOverlay = () => {},
  onSelectHardwareTier,
  onChangeProfile,
  onRevertStock,
  onCacheReset,
  cacheResetMessage,
  prewarmStatus = null,
  gameRunning = false,
  onStartPrewarm,
  onStopPrewarm,
  onRefreshPrewarm,
  prewarmError = null,
}: ProfilesPanelProps) {
  const { t, tBackend } = useI18n();
  const [holdProgress, setHoldProgress] = useState(0);
  const [activeSettingsTab, setActiveSettingsTab] = useState<SettingsTabId>('display');
  const timerRef = useRef<number | null>(null);

  const baselineRec = useMemo(() => autoDetectRecommended ?? recommendForHost(null, { t }), [autoDetectRecommended, t]);

  // Exactly what Launch sends (contracts/launch.ts mirrors the backend's launcher.rs).
  const launchSettings = launchSettingsFor(activeProfile, true, overrides);
  const envPlan = planRuntimeEnv(launchSettings);
  // The field shows what was typed; checks and the preview use what Launch sends (trimmed).
  const overlayKeysValue = overrides['overlay-keys'] ?? '';
  // Badge and Reset use the same Rust trim as Launch (JS trim drops U+FEFF, keeps U+0085).
  const overlayKeysTrimmed = trimOverlayKeys(overlayKeysValue);
  const overlayKeysSent = launchSettings.overlayKeys;
  const overlayKeysPlan = planOverlayKeysEnv(overlayKeysSent);
  const overlayKeysError = validateOverlayKeys(overlayKeysSent ?? '');
  const allWarnings = [...envPlan.warnings, ...overlayKeysPlan.warnings];

  const launchArgs = [
    t('launch.commandPlaceholder'),
    t('launch.stateDirPlaceholder'),
    ...envPlan.set.map(([k, v]) => `${k}=${v}`),
    ...overlayLaunchLines(overlay),
    ...overlayKeysLaunchLines(overlayKeysSent),
    ...launcherExtrasFor(envPlan.set),
  ];

  // Opening All settings re-reads the pre-compile status, so the count is current.
  useEffect(() => {
    onRefreshPrewarm?.();
  }, []);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearInterval(timerRef.current);
      }
    };
  }, []);

  const startHold = () => {
    if (timerRef.current !== null) return;
    const started = performance.now();
    timerRef.current = window.setInterval(() => {
      const pct = Math.min(100, ((performance.now() - started) / 600) * 100);
      setHoldProgress(pct);
      if (pct >= 100) {
        stopHold();
        onCacheReset();
      }
    }, 24);
  };

  const stopHold = () => {
    if (timerRef.current !== null) {
      window.clearInterval(timerRef.current);
      timerRef.current = null;
    }
    setHoldProgress(0);
  };

  const setOverride = (key: string, value: string, defaultValue: string) => {
    const next = { ...overrides };
    if (value === defaultValue) delete next[key];
    else next[key] = value;
    onChangeOverrides(next);
  };

  const originForAutoSetting = (id: LaunchSettingId): 'auto' | 'custom' => {
    if (touched.includes(id)) return 'custom';
    const currentVal = launchValue(id, { profile: activeProfile, overrides });
    const recVal = launchValue(id, { profile: baselineRec.profile, overrides: baselineRec.overrides });
    return currentVal === recVal ? 'auto' : 'custom';
  };

  const originForDefault = (current: string, defaultVal: string): 'auto' | 'custom' =>
    current === defaultVal ? 'auto' : 'custom';

  const handleResetTab = (tab: SettingsTabId) => {
    if (onResetSettingsTab) {
      onResetSettingsTab(tab);
      return;
    }
    const next = resetSettingsTabToAutoDetect(
      tab,
      activeProfile,
      overrides,
      touched,
      baselineRec,
      hardwareTier
    );
    onChangeOverrides(next.overrides);
    onChangeProfile(next.profile);
    if (next.resetInputMode && !inputModeReadOnly) {
      onChangeInputMode?.(INPUT_MODE_DEFAULT);
    }
  };

  const handleRevertAll = () => {
    onChangeOverrides({});
    onRevertStock();
  };

  // Current resolved values for wired controls
  const windowMode = overrides['window-mode'] ?? WINDOW_MODE_DEFAULT;
  const outputResolution = overrides['output-resolution'] ?? OUTPUT_RESOLUTION_DEFAULT;
  const edgeDpiAware = overrides['edge-dpi-aware'] ?? EDGE_DPI_AWARE_DEFAULT;
  const edgeScaling = overrides['edge-scaling'] ?? EDGE_SCALING_DEFAULT;
  const upscalerQuality = overrides['upscaler-quality'] ?? UPSCALER_QUALITY_DEFAULT;
  const fgMultiplier = overrides['fg-multiplier'] ?? FG_MULTIPLIER_DEFAULT;
  const nvidiaReflex = overrides['nvidia-reflex'] ?? REFLEX_DEFAULT;
  const sharpening = overrides['upscaler-sharpening'] ?? SHARPENING_DEFAULT;
  const sharpeningPct = sharpeningToPercent(sharpening);
  const anisotropy = overrides.anisotropy ?? ANISOTROPY_DEFAULT;
  const samplerMipBias = overrides['sampler-mip-bias'] ?? SAMPLER_MIP_BIAS_DEFAULT;
  const textureDetail = overrides['texture-detail'] ?? TEXTURE_DETAIL_DEFAULT;
  const dlssPreset = overrides['dlss-preset'] ?? DLSS_PRESET_DEFAULT;
  const aliasShare = overrides['alias-share'] ?? ALIAS_SHARE_DEFAULT;
  const shaderPrewarm = overrides['shader-prewarm'] ?? PREWARM_MODE_DEFAULT;
  const cacheCap = overrides['cache-cap'] ?? CACHE_CAP_DEFAULT;
  const dstorageCache = overrides['dstorage-cache'] ?? DSTORAGE_CACHE_DEFAULT;
  const cpuCores =
    overrides['cpu-cores'] === 'Split' || overrides['cpu-cores'] === 'split'
      ? CPU_CORES_DEFAULT
      : (overrides['cpu-cores'] ?? CPU_CORES_DEFAULT);
  const expAsyncSubmit = (overrides['exp-async-submit'] ?? TOGGLE_OFF_DEFAULT) === 'On';
  const expBindCache = (overrides['exp-bind-cache'] ?? TOGGLE_OFF_DEFAULT) === 'On';
  const expLockfreeViews = (overrides['exp-lockfree-views'] ?? TOGGLE_OFF_DEFAULT) === 'On';
  const diagFrameTimeline = (overrides['diag-frame-timeline'] ?? TOGGLE_OFF_DEFAULT) === 'On';
  const diagPerfOverlay = (overrides['diag-perf-overlay'] ?? TOGGLE_OFF_DEFAULT) === 'On';
  const diagStallS = overrides['diag-stall-s'] ?? STALL_S_DEFAULT;
  const dredMode = overrides['dred-mode'] ?? DRED_MODE_DEFAULT;

  // Working upscaler options only (zero dead controls: DLSS RR and XeSS have no Runtime path).
  const upscalers: { id: UpscalerMode; label: string; supported: boolean }[] = [
    { id: 'native', label: t('profiles.upscaler.native'), supported: true },
    { id: 'dlss_sr', label: t('profiles.upscaler.dlss_sr'), supported: hardwareTier === 'nvidia-rtx' },
    { id: 'fsr', label: t('profiles.upscaler.fsr'), supported: true },
  ];

  // Working Frame Generation modes only (Off / DLSS Frame Gen / FSR Frame Gen).
  const isDlssFg = activeProfile.presentMode === 'frame_gen_dlss_g';
  const isFsrFg = activeProfile.presentMode === 'frame_gen_fsr';
  const fgModeKey: 'off' | 'dlss' | 'fsr' = isDlssFg ? 'dlss' : isFsrFg ? 'fsr' : 'off';
  const fgOptions: { id: 'off' | 'dlss' | 'fsr'; presentMode: PresentMode; label: string; supported: boolean }[] = [
    { id: 'off', presentMode: 'vsync', label: t('settings.item.fg-mode.opt.off'), supported: true },
    {
      id: 'dlss',
      presentMode: 'frame_gen_dlss_g',
      label: t('settings.item.fg-mode.opt.dlss'),
      supported: hardwareTier === 'nvidia-rtx',
    },
    { id: 'fsr', presentMode: 'frame_gen_fsr', label: t('settings.item.fg-mode.opt.fsr'), supported: true },
  ];

  const tabs: { id: SettingsTabId; labelKey: TranslationKey; descKey: TranslationKey }[] = [
    { id: 'display', labelKey: 'settings.tab.display', descKey: 'settings.tabDesc.display' },
    { id: 'graphics', labelKey: 'settings.tab.graphics', descKey: 'settings.tabDesc.graphics' },
    { id: 'controls', labelKey: 'settings.tab.controls', descKey: 'settings.tabDesc.controls' },
    { id: 'performance', labelKey: 'settings.tab.performance', descKey: 'settings.tabDesc.performance' },
  ];

  const currentTabMeta = tabs.find((tab) => tab.id === activeSettingsTab) ?? tabs[0];

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <LanguageSwitcher variant="settings" />

      <div className="kd-panel">
        <div className="kd-panel-head">
          <h2 className="kd-panel-title">{t('profiles.hwTargetTitle')}</h2>
          <button type="button" className="kd-key is-muted" onClick={handleRevertAll}>
            {t('profiles.revertAllStock')}
          </button>
        </div>
        <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 18 }}>
          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {t('profiles.gpuVendorLabel')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={t('profiles.gpuVendorAria')}>
              {(
                [
                  ['nvidia-rtx', t('profiles.vendorNvidia')],
                  ['amd-rdna', t('profiles.vendorAmd')],
                  ['intel-arc', t('profiles.vendorIntel')],
                ] as const
              ).map(([id, label]) => (
                <button
                  key={id}
                  type="button"
                  className={`kd-detent-btn ${hardwareTier === id ? 'is-active' : ''}`}
                  onClick={() => onSelectHardwareTier(id)}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>

          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {t('profiles.activeProfileLabel')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={t('profiles.activeProfileAria')}>
              {STOCK_PROFILES.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  className={`kd-detent-btn ${activeProfile.id === preset.id ? 'is-active' : ''}`}
                  onClick={() => onChangeProfile({ ...preset })}
                >
                  {formatProfileName(preset, t)}
                </button>
              ))}
            </div>
            <p className="kd-subtitle" style={{ marginTop: 10 }}>
              {formatProfileDescription(activeProfile, t)}
            </p>
          </div>
        </div>
      </div>

      <div className="kd-bay">
        <div className="kd-panel">
          <div className="kd-panel-head">
            <div>
              <h2 className="kd-panel-title">{t('settings.proTitle')}</h2>
              <div className="kd-subtitle">{t('settings.proSubtitle')}</div>
            </div>
            <button
              type="button"
              className="kd-pro-reset-btn"
              onClick={() => handleResetTab(activeSettingsTab)}
            >
              {t('settings.resetTabAutoDetect')}
            </button>
          </div>

          <div className="kd-pro-tablist" role="tablist" aria-label={t('settings.tabAria')}>
            {tabs.map((tab) => (
              <button
                key={tab.id}
                id={`kd-settings-tab-${tab.id}`}
                type="button"
                role="tab"
                aria-selected={activeSettingsTab === tab.id}
                aria-controls={`kd-settings-panel-${tab.id}`}
                className={`kd-pro-tab ${activeSettingsTab === tab.id ? 'is-active' : ''}`}
                onClick={() => setActiveSettingsTab(tab.id)}
              >
                {t(tab.labelKey)}
              </button>
            ))}
          </div>

          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-subtitle" style={{ margin: 0 }}>
              {t(currentTabMeta.descKey)}
            </div>

            {/* ================= TAB 1: DISPLAY ================= */}
            <div
              id="kd-settings-panel-display"
              role="tabpanel"
              aria-labelledby="kd-settings-tab-display"
              hidden={activeSettingsTab !== 'display'}
              className="kd-pro-tab-content"
            >
              <SettingRowShell
                title={t('settings.item.window-mode.name')}
                description={t('settings.item.window-mode.impact')}
                timing="next-launch"
                origin={originForDefault(windowMode, WINDOW_MODE_DEFAULT)}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_BORDERLESS' })}
              >
                <div className="kd-detent-group" role="group" aria-label={t('settings.item.window-mode.name')}>
                  {(
                    [
                      ['Borderless', 'settings.item.window-mode.opt.borderless'],
                      ['Windowed', 'settings.item.window-mode.opt.windowed'],
                    ] as const
                  ).map(([val, labelKey]) => (
                    <button
                      key={val}
                      type="button"
                      className={`kd-detent-btn ${windowMode === val ? 'is-active' : ''}`}
                      onClick={() => setOverride('window-mode', val, WINDOW_MODE_DEFAULT)}
                    >
                      {t(labelKey)}
                    </button>
                  ))}
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.output-resolution.name')}
                description={t('settings.item.output-resolution.impact')}
                timing="next-launch"
                origin={originForDefault(outputResolution, OUTPUT_RESOLUTION_DEFAULT)}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_RESOLUTION' })}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.output-resolution.name')}
                  value={outputResolution}
                  onChange={(e) => setOverride('output-resolution', e.target.value, OUTPUT_RESOLUTION_DEFAULT)}
                >
                  <option value="Auto">{t('settings.item.output-resolution.opt.auto')}</option>
                  <option value="1280x720">1280x720</option>
                  <option value="1664x936">1664x936</option>
                  <option value="1920x1080">1920x1080</option>
                  <option value="2560x1440">2560x1440</option>
                  <option value="3840x2160">3840x2160</option>
                </select>
              </SettingRowShell>

              <SettingRowShell
                title={t('profiles.targetFpsLabel', { fps: activeProfile.targetFps })}
                description={t('settings.item.target-fps.impact')}
                timing="next-launch"
                origin={originForAutoSetting('target-fps')}
                wiringText={t('settings.wired.targetFpsVar')}
              >
                <TargetFpsField
                  value={activeProfile.targetFps}
                  onCommit={(fps) =>
                    onChangeProfile({
                      ...activeProfile,
                      targetFps: fps,
                      targetFrameMs: Number((1000 / fps).toFixed(2)),
                    })
                  }
                />
              </SettingRowShell>

              <details className="kd-pro-details">
                <summary className="kd-pro-details-summary">{t('settings.section.advancedDisplay')}</summary>
                <div className="kd-pro-details-body">
                  <SettingRowShell
                    title={t('settings.item.edge-dpi-aware.name')}
                    description={t('settings.item.edge-dpi-aware.impact')}
                    timing="next-launch"
                    origin={originForDefault(edgeDpiAware, EDGE_DPI_AWARE_DEFAULT)}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_EDGE_DPI_AWARE' })}
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={edgeDpiAware === 'On'}
                      aria-label={t('settings.item.edge-dpi-aware.name')}
                      className={`kd-rocker ${edgeDpiAware === 'On' ? 'is-on' : ''}`}
                      onClick={() =>
                        setOverride('edge-dpi-aware', edgeDpiAware === 'On' ? 'Off' : 'On', EDGE_DPI_AWARE_DEFAULT)
                      }
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.edge-scaling.name')}
                    description={t('settings.item.edge-scaling.impact')}
                    timing="next-launch"
                    origin={originForDefault(edgeScaling, EDGE_SCALING_DEFAULT)}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_EDGE_SCALING' })}
                  >
                    <div className="kd-detent-group" role="group" aria-label={t('settings.item.edge-scaling.name')}>
                      {(
                        [
                          ['Stretch', 'settings.item.edge-scaling.opt.stretch'],
                          ['None', 'settings.item.edge-scaling.opt.none'],
                        ] as const
                      ).map(([val, labelKey]) => (
                        <button
                          key={val}
                          type="button"
                          className={`kd-detent-btn ${edgeScaling === val ? 'is-active' : ''}`}
                          onClick={() => setOverride('edge-scaling', val, EDGE_SCALING_DEFAULT)}
                        >
                          {t(labelKey)}
                        </button>
                      ))}
                    </div>
                  </SettingRowShell>
                </div>
              </details>
            </div>

            {/* ================= TAB 2: GRAPHICS & CLARITY ================= */}
            <div
              id="kd-settings-panel-graphics"
              role="tabpanel"
              aria-labelledby="kd-settings-tab-graphics"
              hidden={activeSettingsTab !== 'graphics'}
              className="kd-pro-tab-content"
            >
              <SettingRowShell
                title={t('profiles.upscalerModeLabel')}
                description={t('settings.item.upscaler-quality.impact')}
                timing="next-launch"
                origin={originForAutoSetting('upscaler')}
                wiringText={t('settings.wired.upscalerVar')}
              >
                <div className="kd-detent-group" role="group" aria-label={t('profiles.upscalerModeLabel')}>
                  {upscalers
                    .filter((u) => u.supported)
                    .map((u) => (
                      <button
                        key={u.id}
                        type="button"
                        className={`kd-detent-btn ${activeProfile.upscalerMode === u.id ? 'is-active' : ''}`}
                        onClick={() => onChangeProfile({ ...activeProfile, upscalerMode: u.id })}
                      >
                        {u.label}
                      </button>
                    ))}
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.upscaler-quality.name')}
                description={t('settings.item.upscaler-quality.impact')}
                timing="next-launch"
                origin={originForAutoSetting('upscaler-quality')}
                wiringText={t('settings.wired.upscaler-quality')}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.upscaler-quality.name')}
                  value={upscalerQuality}
                  onChange={(e) => setOverride('upscaler-quality', e.target.value, UPSCALER_QUALITY_DEFAULT)}
                >
                  <option value="Native AA">{t('settings.item.upscaler-quality.opt.nativeAa')}</option>
                  <option value="Quality">{t('settings.item.upscaler-quality.opt.quality')}</option>
                  <option value="Balanced">{t('settings.item.upscaler-quality.opt.balanced')}</option>
                  <option value="Performance">{t('settings.item.upscaler-quality.opt.performance')}</option>
                  <option value="Ultra Performance">{t('settings.item.upscaler-quality.opt.ultraPerformance')}</option>
                </select>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.fg-mode.name')}
                description={t('settings.item.fg-mode.impact')}
                timing="next-launch"
                origin={
                  originForAutoSetting('frame-generation') === 'custom' || fgMultiplier !== FG_MULTIPLIER_DEFAULT
                    ? 'custom'
                    : 'auto'
                }
                wiringText={t('settings.wired.frameGenVars')}
              >
                <div style={{ display: 'flex', flexDirection: 'column', gap: 8, alignItems: 'flex-end' }}>
                  <div className="kd-detent-group" role="group" aria-label={t('settings.item.fg-mode.name')}>
                    {fgOptions
                      .filter((opt) => opt.supported)
                      .map((opt) => (
                        <button
                          key={opt.id}
                          type="button"
                          className={`kd-detent-btn ${fgModeKey === opt.id ? 'is-active' : ''}`}
                          onClick={() => {
                            if (opt.id === 'fsr' && fgMultiplier !== '2x') {
                              setOverride('fg-multiplier', '2x', FG_MULTIPLIER_DEFAULT);
                            }
                            onChangeProfile({ ...activeProfile, presentMode: opt.presentMode });
                          }}
                        >
                          {opt.label}
                        </button>
                      ))}
                  </div>
                  {isDlssFg && (
                    <div className="kd-detent-group" role="group" aria-label={t('settings.item.fg-multiplier.name')}>
                      {(['2x', '3x', '4x'] as const).map((mult) => (
                        <button
                          key={mult}
                          type="button"
                          className={`kd-detent-btn ${fgMultiplier === mult ? 'is-active' : ''}`}
                          onClick={() => setOverride('fg-multiplier', mult, FG_MULTIPLIER_DEFAULT)}
                        >
                          {mult}
                        </button>
                      ))}
                    </div>
                  )}
                  {isFsrFg && (
                    <div className="kd-subtitle" style={{ margin: 0 }}>
                      {t('settings.item.fg-multiplier.fsrCapNote')}
                    </div>
                  )}
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.nvidia-reflex.name')}
                description={t('settings.item.nvidia-reflex.impact')}
                timing="next-launch"
                origin={originForAutoSetting('reflex')}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_REFLEX' })}
              >
                <div className="kd-detent-group" role="group" aria-label={t('settings.item.nvidia-reflex.name')}>
                  {(
                    [
                      ['Off', 'settings.item.nvidia-reflex.opt.off'],
                      ['On', 'settings.item.nvidia-reflex.opt.on'],
                      ['On + Boost', 'settings.item.nvidia-reflex.opt.boost'],
                    ] as const
                  ).map(([val, labelKey]) => (
                    <button
                      key={val}
                      type="button"
                      className={`kd-detent-btn ${nvidiaReflex === val ? 'is-active' : ''}`}
                      onClick={() => setOverride('nvidia-reflex', val, REFLEX_DEFAULT)}
                    >
                      {t(labelKey)}
                    </button>
                  ))}
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.upscaler-sharpening.name')}
                description={t('settings.item.upscaler-sharpening.impact')}
                timing="next-launch"
                origin={originForDefault(sharpening, SHARPENING_DEFAULT)}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_SHARPENING' })}
              >
                <div className="kd-pro-slider-wrap">
                  <input
                    type="range"
                    className="kd-controls-slider"
                    aria-label={t('settings.item.upscaler-sharpening.name')}
                    min={0}
                    max={100}
                    step={10}
                    value={sharpeningPct}
                    onChange={(e) =>
                      setOverride('upscaler-sharpening', percentToSharpening(Number(e.target.value)), SHARPENING_DEFAULT)
                    }
                  />
                  <span className="kd-pro-slider-val">
                    {sharpeningPct === 0 ? t('settings.item.upscaler-sharpening.off') : `${sharpeningPct}%`}
                  </span>
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.texture-detail.name')}
                description={t('settings.item.texture-detail.impact')}
                timing="next-launch"
                origin={originForAutoSetting('texture-detail')}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_TEXTURE_DETAIL' })}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.texture-detail.name')}
                  value={textureDetail}
                  onChange={(e) => setOverride('texture-detail', e.target.value, TEXTURE_DETAIL_DEFAULT)}
                >
                  <option value="Full">{t('settings.item.texture-detail.opt.full')}</option>
                  <option value="1 level down">{t('settings.item.texture-detail.opt.1')}</option>
                  <option value="2 levels down">{t('settings.item.texture-detail.opt.2')}</option>
                </select>
              </SettingRowShell>

              <p className="kd-pro-note">{t('settings.graphics.postFxNote')}</p>

              <details className="kd-pro-details">
                <summary className="kd-pro-details-summary">{t('settings.section.advancedClarity')}</summary>
                <div className="kd-pro-details-body">
                  <SettingRowShell
                    title={t('settings.item.anisotropy.name')}
                    description={t('settings.item.anisotropy.impact')}
                    timing="next-launch"
                    origin={originForAutoSetting('anisotropy')}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_ANISOTROPY' })}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.anisotropy.name')}
                      value={anisotropy}
                      onChange={(e) => setOverride('anisotropy', e.target.value, ANISOTROPY_DEFAULT)}
                    >
                      <option value="Auto">{t('settings.item.anisotropy.opt.auto')}</option>
                      <option value="4x">{t('settings.item.anisotropy.opt.4x')}</option>
                      <option value="8x">{t('settings.item.anisotropy.opt.8x')}</option>
                      <option value="16x">{t('settings.item.anisotropy.opt.16x')}</option>
                    </select>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.sampler-mip-bias.name')}
                    description={t('settings.item.sampler-mip-bias.impact')}
                    timing="next-launch"
                    origin={originForDefault(samplerMipBias, SAMPLER_MIP_BIAS_DEFAULT)}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_SAMPLER_MIP_BIAS' })}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.sampler-mip-bias.name')}
                      value={samplerMipBias}
                      onChange={(e) => setOverride('sampler-mip-bias', e.target.value, SAMPLER_MIP_BIAS_DEFAULT)}
                    >
                      <option value="Auto">{t('settings.item.sampler-mip-bias.opt.auto')}</option>
                      <option value="Off">{t('settings.item.sampler-mip-bias.opt.off')}</option>
                      <option value="-0.5">-0.5</option>
                      <option value="-1.0">-1.0</option>
                      <option value="-1.5">-1.5</option>
                    </select>
                  </SettingRowShell>

                  {hardwareTier === 'nvidia-rtx' && (
                    <SettingRowShell
                      title={t('settings.item.dlss-preset.name')}
                      description={t('settings.item.dlss-preset.impact')}
                      timing="next-launch"
                      origin={originForDefault(dlssPreset, DLSS_PRESET_DEFAULT)}
                      wiringText={t('settings.wired.genericVar', { varName: 'LARP_DLSS_PRESET' })}
                    >
                      <select
                        className="kd-input kd-pro-select"
                        aria-label={t('settings.item.dlss-preset.name')}
                        value={dlssPreset}
                        onChange={(e) => setOverride('dlss-preset', e.target.value, DLSS_PRESET_DEFAULT)}
                      >
                        <option value="Auto">{t('settings.item.dlss-preset.opt.auto')}</option>
                        <option value="E">E</option>
                        <option value="F">F</option>
                        <option value="J">J</option>
                        <option value="K">K</option>
                        <option value="L">L</option>
                        <option value="M">M</option>
                      </select>
                    </SettingRowShell>
                  )}

                  <SettingRowShell
                    title={t('settings.item.alias-share.name')}
                    description={t('settings.item.alias-share.impact')}
                    timing="next-launch"
                    origin={originForDefault(aliasShare, ALIAS_SHARE_DEFAULT)}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_ALIAS_SHARE' })}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.alias-share.name')}
                      value={aliasShare}
                      onChange={(e) => setOverride('alias-share', e.target.value, ALIAS_SHARE_DEFAULT)}
                    >
                      <option value="Auto">{t('settings.item.alias-share.opt.auto')}</option>
                      <option value="On (1)">{t('settings.item.alias-share.opt.on')}</option>
                      <option value="Off (0)">{t('settings.item.alias-share.opt.off')}</option>
                    </select>
                  </SettingRowShell>
                </div>
              </details>
            </div>

            {/* ================= TAB 3: CONTROLS ================= */}
            <div
              id="kd-settings-panel-controls"
              role="tabpanel"
              aria-labelledby="kd-settings-tab-controls"
              hidden={activeSettingsTab !== 'controls'}
              className="kd-pro-tab-content"
            >
              <SettingRowShell
                title={t('settings.item.input-mode.name')}
                description={t('settings.item.input-mode.impact')}
                timing="live"
                origin={inputMode === INPUT_MODE_DEFAULT ? 'auto' : 'custom'}
                wiringText={t('settings.wired.input-mode')}
              >
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6, alignItems: 'flex-end' }}>
                  <select
                    className="kd-input kd-pro-select"
                    aria-label={t('settings.item.input-mode.name')}
                    disabled={inputModeReadOnly}
                    value={inputModeLabel(inputMode)}
                    onChange={(e) => onChangeInputMode?.(parseInputModeLabel(e.target.value))}
                  >
                    {INPUT_MODE_OPTIONS.map((o) => (
                      <option key={o.value} value={o.label}>
                        {o.value === 'controller'
                          ? t('settings.item.input-mode.opt.controller')
                          : o.value === 'kbm'
                            ? t('settings.item.input-mode.opt.kbm')
                            : t('settings.item.input-mode.opt.auto')}
                      </option>
                    ))}
                  </select>
                  {inputModeReadOnly && (
                    <div style={{ fontSize: 12, color: 'var(--kd-kerosene)' }}>
                      {inputModePath
                        ? t('settings.item.input-mode.readOnlyPath', { path: inputModePath })
                        : t('settings.item.input-mode.readOnly')}
                    </div>
                  )}
                  {inputModeError && (
                    <div style={{ fontSize: 12, color: 'var(--kd-flag-red)' }}>{tBackend(inputModeError)}</div>
                  )}
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.overlay-keys.name')}
                description={t('settings.item.overlay-keys.impact')}
                timing="next-launch"
                origin={overlayKeysTrimmed === '' ? 'auto' : 'custom'}
                wiringText={t('settings.wired.overlayKeysVar')}
              >
                <div style={{ display: 'flex', flexDirection: 'column', gap: 6, alignItems: 'flex-end', width: '100%' }}>
                  <div style={{ display: 'flex', gap: 8, width: '100%', justifyContent: 'flex-end' }}>
                    <input
                      type="text"
                      dir="ltr"
                      className="kd-input kd-pro-hotkey-input"
                      aria-label={t('settings.item.overlay-keys.name')}
                      placeholder={t('settings.item.overlay-keys.placeholder')}
                      value={overlayKeysValue}
                      onChange={(e) => setOverride('overlay-keys', e.target.value, '')}
                    />
                    <button
                      type="button"
                      className="kd-pro-reset-btn"
                      disabled={overlayKeysTrimmed === ''}
                      onClick={() => setOverride('overlay-keys', '', '')}
                    >
                      {t('settings.resetButton')}
                    </button>
                  </div>
                  {overlayKeysError && (
                    <div style={{ fontSize: 12, color: 'var(--kd-kerosene)' }}>{tBackend(overlayKeysError)}</div>
                  )}
                </div>
              </SettingRowShell>

              <div className="kd-pro-note-bar">
                <span className="kd-subtitle" style={{ margin: 0 }}>
                  {t('settings.controls.fullControlsNote')}
                </span>
                {onOpenControlsTab && (
                  <button type="button" className="kd-pro-reset-btn" onClick={onOpenControlsTab}>
                    {t('settings.controls.openFullControls')}
                  </button>
                )}
              </div>
            </div>

            {/* ================= TAB 4: PERFORMANCE ================= */}
            <div
              id="kd-settings-panel-performance"
              role="tabpanel"
              aria-labelledby="kd-settings-tab-performance"
              hidden={activeSettingsTab !== 'performance'}
              className="kd-pro-tab-content"
            >
              <SettingRowShell
                title={t('settings.item.shader-prewarm.name')}
                description={t('settings.item.shader-prewarm.impact')}
                timing="next-launch"
                origin={originForAutoSetting('prewarm-mode')}
                wiringText={t('settings.wired.shader-prewarm')}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.shader-prewarm.name')}
                  value={shaderPrewarm}
                  onChange={(e) => setOverride('shader-prewarm', e.target.value, PREWARM_MODE_DEFAULT)}
                >
                  <option value="Smart Pre-warm">{t('settings.item.shader-prewarm.opt.smart')}</option>
                  <option value="Full Pre-warm">{t('settings.item.shader-prewarm.opt.full')}</option>
                  <option value="On-Demand">{t('settings.item.shader-prewarm.opt.onDemand')}</option>
                </select>
              </SettingRowShell>

              <SettingRowShell
                title={t('profiles.compileWorkersLabel', { count: activeProfile.compileWorkersCap })}
                description={t('settings.item.compile-workers.impact')}
                timing="next-launch"
                origin={originForAutoSetting('compile-workers')}
                wiringText={t('settings.wired.compileWorkersVar')}
              >
                <div className="kd-pro-slider-wrap">
                  <input
                    type="range"
                    className="kd-controls-slider"
                    aria-label={t('profiles.compileWorkersAria')}
                    min={1}
                    max={24}
                    step={1}
                    value={activeProfile.compileWorkersCap}
                    onChange={(e) =>
                      onChangeProfile({ ...activeProfile, compileWorkersCap: Number(e.target.value) })
                    }
                  />
                  <span className="kd-pro-slider-val">{activeProfile.compileWorkersCap}</span>
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('profiles.commitReserveLabel', { gb: activeProfile.commitReserveGb })}
                description={t('settings.item.commit-reserve.impact')}
                timing="next-launch"
                origin={originForAutoSetting('commit-reserve')}
                wiringText={t('settings.wired.commitReserveVar')}
              >
                <div className="kd-pro-slider-wrap">
                  <input
                    type="range"
                    className="kd-controls-slider"
                    aria-label={t('profiles.commitReserveAria')}
                    min={1}
                    max={32}
                    step={1}
                    value={activeProfile.commitReserveGb}
                    onChange={(e) =>
                      onChangeProfile({ ...activeProfile, commitReserveGb: Number(e.target.value) })
                    }
                  />
                  <span className="kd-pro-slider-val">{activeProfile.commitReserveGb} GB</span>
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('profiles.subrenderWorkersLabel', { count: activeProfile.subrenderWorkers })}
                description={t('settings.item.subrender-workers.impact')}
                timing="next-launch"
                origin={originForAutoSetting('subrender-workers')}
                wiringText={t('settings.wired.subrenderWorkersVar')}
              >
                <div className="kd-pro-slider-wrap">
                  <input
                    type="range"
                    className="kd-controls-slider"
                    aria-label={t('profiles.subrenderWorkersAria')}
                    min={5}
                    max={8}
                    step={1}
                    value={activeProfile.subrenderWorkers}
                    onChange={(e) =>
                      onChangeProfile({ ...activeProfile, subrenderWorkers: Number(e.target.value) })
                    }
                  />
                  <span className="kd-pro-slider-val">{activeProfile.subrenderWorkers}</span>
                </div>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.cache-cap.name')}
                description={t('settings.item.cache-cap.impact')}
                timing="next-launch"
                origin={originForDefault(cacheCap, CACHE_CAP_DEFAULT)}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_PIPELINE_CACHE_CAP_GB' })}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.cache-cap.name')}
                  value={cacheCap}
                  onChange={(e) => setOverride('cache-cap', e.target.value, CACHE_CAP_DEFAULT)}
                >
                  <option value="5 GB cap">{t('settings.item.cache-cap.opt.5gb')}</option>
                  <option value="10 GB cap">{t('settings.item.cache-cap.opt.10gb')}</option>
                  <option value="20 GB cap">{t('settings.item.cache-cap.opt.20gb')}</option>
                  <option value="32 GB cap">{t('settings.item.cache-cap.opt.32gb')}</option>
                  <option value="64 GB cap">{t('settings.item.cache-cap.opt.64gb')}</option>
                </select>
              </SettingRowShell>

              <SettingRowShell
                title={t('settings.item.dstorage-cache.name')}
                description={t('settings.item.dstorage-cache.impact')}
                timing="next-launch"
                origin={originForDefault(dstorageCache, DSTORAGE_CACHE_DEFAULT)}
                wiringText={t('settings.wired.genericVar', { varName: 'LARP_DSTORAGE_CACHE_GB' })}
              >
                <select
                  className="kd-input kd-pro-select"
                  aria-label={t('settings.item.dstorage-cache.name')}
                  value={dstorageCache}
                  onChange={(e) => setOverride('dstorage-cache', e.target.value, DSTORAGE_CACHE_DEFAULT)}
                >
                  <option value="Auto">{t('settings.item.dstorage-cache.opt.auto')}</option>
                  <option value="2 GB">{t('settings.item.dstorage-cache.opt.2gb')}</option>
                  <option value="4 GB">{t('settings.item.dstorage-cache.opt.4gb')}</option>
                  <option value="8 GB">{t('settings.item.dstorage-cache.opt.8gb')}</option>
                  <option value="16 GB">{t('settings.item.dstorage-cache.opt.16gb')}</option>
                </select>
              </SettingRowShell>

              <details className="kd-pro-details">
                <summary className="kd-pro-details-summary">{t('settings.section.advancedPerformance')}</summary>
                <div className="kd-pro-details-body">
                  <SettingRowShell
                    title={t('settings.item.cpu-cores.name')}
                    description={t('settings.item.cpu-cores.impact')}
                    timing="next-launch"
                    origin={originForAutoSetting('cores')}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_CORES' })}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.cpu-cores.name')}
                      value={cpuCores}
                      onChange={(e) => setOverride('cpu-cores', e.target.value, CPU_CORES_DEFAULT)}
                    >
                      <option value="Fast">{t('settings.item.cpu-cores.opt.fast')}</option>
                      <option value="Fast Shared">{t('settings.item.cpu-cores.opt.fastShared')}</option>
                      <option value="Title">{t('settings.item.cpu-cores.opt.title')}</option>
                      <option value="Free">{t('settings.item.cpu-cores.opt.free')}</option>
                    </select>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('profiles.pauseHiddenTitle')}
                    description={t('profiles.pauseHiddenSubtitle')}
                    timing="live"
                    origin={activeProfile.telemetryPauseWhenHidden ? 'auto' : 'custom'}
                    wiringText={t('settings.wired.deckOnly')}
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={activeProfile.telemetryPauseWhenHidden}
                      aria-label={t('profiles.pauseHiddenAria')}
                      className={`kd-rocker ${activeProfile.telemetryPauseWhenHidden ? 'is-on' : ''}`}
                      onClick={() =>
                        onChangeProfile({
                          ...activeProfile,
                          telemetryPauseWhenHidden: !activeProfile.telemetryPauseWhenHidden,
                        })
                      }
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <div className="kd-pro-subhead">
                    <span className="kd-label">{t('settings.section.experimentalCpu')}</span>
                    <span className="kd-subtitle" style={{ margin: 0 }}>
                      {t('settings.section.experimentalCpuNote')}
                    </span>
                  </div>

                  <SettingRowShell
                    title={t('settings.item.exp-async-submit.name')}
                    description={t('settings.item.exp-async-submit.impact')}
                    timing="next-launch"
                    origin={expAsyncSubmit ? 'custom' : 'auto'}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_ASYNC_SUBMIT' })}
                    experimental
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={expAsyncSubmit}
                      aria-label={t('settings.item.exp-async-submit.name')}
                      className={`kd-rocker ${expAsyncSubmit ? 'is-on' : ''}`}
                      onClick={() => setOverride('exp-async-submit', expAsyncSubmit ? 'Off' : 'On', TOGGLE_OFF_DEFAULT)}
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.exp-bind-cache.name')}
                    description={t('settings.item.exp-bind-cache.impact')}
                    timing="next-launch"
                    origin={expBindCache ? 'custom' : 'auto'}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_BIND_CACHE' })}
                    experimental
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={expBindCache}
                      aria-label={t('settings.item.exp-bind-cache.name')}
                      className={`kd-rocker ${expBindCache ? 'is-on' : ''}`}
                      onClick={() => setOverride('exp-bind-cache', expBindCache ? 'Off' : 'On', TOGGLE_OFF_DEFAULT)}
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.exp-lockfree-views.name')}
                    description={t('settings.item.exp-lockfree-views.impact')}
                    timing="next-launch"
                    origin={expLockfreeViews ? 'custom' : 'auto'}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_LOCKFREE_VIEWS' })}
                    experimental
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={expLockfreeViews}
                      aria-label={t('settings.item.exp-lockfree-views.name')}
                      className={`kd-rocker ${expLockfreeViews ? 'is-on' : ''}`}
                      onClick={() =>
                        setOverride('exp-lockfree-views', expLockfreeViews ? 'Off' : 'On', TOGGLE_OFF_DEFAULT)
                      }
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>
                </div>
              </details>

              <details className="kd-pro-details">
                <summary className="kd-pro-details-summary">{t('settings.section.diagnostics')}</summary>
                <div className="kd-pro-details-body">
                  <SettingRowShell
                    title={t('settings.item.diag-frame-timeline.name')}
                    description={t('settings.item.diag-frame-timeline.impact')}
                    timing="next-launch"
                    origin={diagFrameTimeline ? 'custom' : 'auto'}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_FRAME_TIMELINE' })}
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={diagFrameTimeline}
                      aria-label={t('settings.item.diag-frame-timeline.name')}
                      className={`kd-rocker ${diagFrameTimeline ? 'is-on' : ''}`}
                      onClick={() =>
                        setOverride('diag-frame-timeline', diagFrameTimeline ? 'Off' : 'On', TOGGLE_OFF_DEFAULT)
                      }
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.diag-perf-overlay.name')}
                    description={t('settings.item.diag-perf-overlay.impact')}
                    timing="next-launch"
                    origin={diagPerfOverlay ? 'custom' : 'auto'}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_PERF_OVERLAY' })}
                  >
                    <button
                      type="button"
                      role="switch"
                      aria-checked={diagPerfOverlay}
                      aria-label={t('settings.item.diag-perf-overlay.name')}
                      className={`kd-rocker ${diagPerfOverlay ? 'is-on' : ''}`}
                      onClick={() =>
                        setOverride('diag-perf-overlay', diagPerfOverlay ? 'Off' : 'On', TOGGLE_OFF_DEFAULT)
                      }
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.diag-stall-s.name')}
                    description={t('settings.item.diag-stall-s.impact')}
                    timing="next-launch"
                    origin={originForDefault(diagStallS, STALL_S_DEFAULT)}
                    wiringText={t('settings.wired.genericVar', { varName: 'LARP_STALL_S' })}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.diag-stall-s.name')}
                      value={diagStallS}
                      onChange={(e) => setOverride('diag-stall-s', e.target.value, STALL_S_DEFAULT)}
                    >
                      <option value="Off (0 s)">{t('settings.item.diag-stall-s.opt.off')}</option>
                      <option value="10 s">{t('settings.item.diag-stall-s.opt.10s')}</option>
                      <option value="20 s (Default)">{t('settings.item.diag-stall-s.opt.20s')}</option>
                      <option value="45 s">{t('settings.item.diag-stall-s.opt.45s')}</option>
                    </select>
                  </SettingRowShell>

                  <SettingRowShell
                    title={t('settings.item.dred-mode.name')}
                    description={t('settings.item.dred-mode.impact')}
                    timing="next-launch"
                    origin={originForAutoSetting('dred')}
                    wiringText={t('settings.wired.dred-mode')}
                  >
                    <select
                      className="kd-input kd-pro-select"
                      aria-label={t('settings.item.dred-mode.name')}
                      value={dredMode}
                      onChange={(e) => setOverride('dred-mode', e.target.value, DRED_MODE_DEFAULT)}
                    >
                      <option value={DRED_MODE_DEFAULT}>{t('settings.item.dred-mode.opt.off')}</option>
                      <option value={DRED_MODE_ALWAYS_ON}>{t('settings.item.dred-mode.opt.alwaysOn')}</option>
                    </select>
                  </SettingRowShell>
                </div>
              </details>
            </div>
          </div>
        </div>

        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">{t('profiles.runtimeEnvTitle')}</h2>
          </div>
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
            <div className="kd-label">{t('profiles.sentAtLaunchLabel')}</div>
            <div
              dir="ltr"
              style={{
                border: 'var(--kd-rule)',
                backgroundColor: 'var(--kd-asphalt-950)',
                padding: 12,
                textAlign: 'start',
              }}
            >
              {launchArgs.map((arg) => (
                <div key={arg} style={{ fontSize: 13, color: 'var(--kd-text-hi)', padding: '2px 0' }}>
                  <bdi dir="ltr">{arg}</bdi>
                </div>
              ))}
            </div>
            {allWarnings.length > 0 && (
              <div style={{ border: 'var(--kd-rule)', padding: 12 }}>
                <div className="kd-label" style={{ marginBottom: 4 }}>
                  {t('profiles.refusedNotSentLabel')}
                </div>
                {allWarnings.map((w) => (
                  <div key={w} style={{ fontSize: 13, color: 'var(--kd-kerosene)', padding: '2px 0' }}>
                    {tBackend(w)}
                  </div>
                ))}
              </div>
            )}
            {envPlan.unset.length > 0 && (
              <div className="kd-subtitle">
                {t('profiles.unsetVarsNote', { vars: envPlan.unset.join(', ') })}
              </div>
            )}

            <div style={{ borderTop: 'var(--kd-rule)', paddingTop: 14 }}>
              <div className="kd-label" style={{ marginBottom: 8 }}>
                {t('profiles.cacheMaintenanceLabel')}
              </div>
              <div className="kd-cache-actions">
                <div>
                  <button
                    type="button"
                    className="kd-key is-danger"
                    onPointerDown={startHold}
                    onPointerUp={stopHold}
                    onPointerLeave={stopHold}
                    onPointerCancel={stopHold}
                    onKeyDown={(e) => {
                      if ((e.key === 'Enter' || e.key === ' ') && !e.repeat) {
                        e.preventDefault();
                        startHold();
                      }
                    }}
                    onKeyUp={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        stopHold();
                      }
                    }}
                    onBlur={stopHold}
                  >
                    <span className="kd-key-fill" style={{ height: `${holdProgress}%` }} />
                    <span>{t('profiles.cacheClearButton')}</span>
                  </button>
                  {cacheResetMessage && (
                    <div className="kd-subtitle" style={{ color: 'var(--kd-kerosene)', marginTop: 8 }}>
                      {tBackend(cacheResetMessage)}
                    </div>
                  )}
                </div>
                <PrewarmControl
                  variant="settings"
                  status={prewarmStatus}
                  gameRunning={gameRunning}
                  desktop={isTauriDesktop()}
                  onStart={() => onStartPrewarm?.()}
                  onStop={() => onStopPrewarm?.()}
                  error={prewarmError}
                />
              </div>
            </div>
          </div>
        </div>
      </div>

      <OverlaySection
        choice={overlay}
        targetFps={activeProfile.targetFps}
        preview={overlayPreviewOptions(envPlan.set)}
        onChange={onChangeOverlay}
      />
    </div>
  );
}
