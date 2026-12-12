import { useEffect, useMemo, useRef, useState } from 'react';
import {
  STOCK_PROFILES,
  getHardwareGroupLabel,
  type HardwareVendor,
  type PresentMode,
  type TuningProfile,
  type UpscalerMode,
} from '../contracts/telemetry';
import {
  DRED_MODE_ALWAYS_ON,
  DRED_MODE_DEFAULT,
  INPUT_MODE_DEFAULT,
  INPUT_MODE_OPTIONS,
  LAUNCHER_EXTRAS,
  PREWARM_MODE_DEFAULT,
  RUNTIME_WIRED_CATALOG_IDS,
  UPSCALER_QUALITY_DEFAULT,
  inputModeLabel,
  launchSettingsFor,
  listUnwiredProfileFields,
  parseInputModeLabel,
  parseTargetFps,
  planRuntimeEnv,
  type InputModeValue,
} from '../contracts/launch';
import { useI18n } from '../i18n/context';
import {
  formatProfileDescription,
  formatProfileName,
  formatSettingsGroupLabel,
  formatUnwiredProfileFieldLabel,
} from '../i18n/formatters';
import type { TranslationKey } from '../i18n/types';
import { LanguageSwitcher } from './LanguageSwitcher';
import { OVERLAY_DEFAULTS, overlayLaunchLines, overlayPreviewOptions, type OverlayChoice } from '../contracts/overlay';
import { OverlaySection } from './OverlaySection';
import type { PrewarmStatus } from '../contracts/prewarm';
import { isTauriDesktop } from '../services/tauriBridge';
import { PrewarmControl } from './PrewarmControl';

/** The Runtime variable or Keymap key each wired catalog row reaches (see contracts/launch.ts). */
const CATALOG_RUNTIME_VAR_KEYS: Readonly<Record<string, TranslationKey>> = {
  'upscaler-quality': 'settings.wired.upscaler-quality',
  'input-mode': 'settings.wired.input-mode',
  'shader-prewarm': 'settings.wired.shader-prewarm',
  'dred-mode': 'settings.wired.dred-mode',
};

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
      className="kd-input"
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

interface ProfilesPanelProps {
  activeProfile: TuningProfile;
  hardwareTier: HardwareVendor;
  overrides: Record<string, string>;
  onChangeOverrides: (next: Record<string, string>) => void;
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

type CatalogTag = 'All' | 'NVIDIA' | 'AMD' | 'Intel' | 'DXR' | 'VRR' | 'HDR' | 'Ultrawide' | 'Frame-Gen';

interface SettingCatalogRow {
  id: string;
  group:
    | 'Display & Ultrawide/HDR'
    | 'Upscaling & Frame Generation'
    | 'Graphics & Ray Tracing'
    | 'Performance & Commit Budget'
    | 'Audio & Input'
    | 'Storage & Diagnostics';
  name: string;
  nameKey: TranslationKey;
  impact: string;
  impactKey: TranslationKey;
  safeDefault: string;
  value: string;
  tag: CatalogTag;
  options: readonly { value: string; labelKey: TranslationKey }[];
}

const TAG_KEYS: Readonly<Record<CatalogTag, TranslationKey>> = {
  All: 'settings.tag.All',
  NVIDIA: 'settings.tag.NVIDIA',
  AMD: 'settings.tag.AMD',
  Intel: 'settings.tag.Intel',
  DXR: 'settings.tag.DXR',
  VRR: 'settings.tag.VRR',
  HDR: 'settings.tag.HDR',
  Ultrawide: 'settings.tag.Ultrawide',
  'Frame-Gen': 'settings.tag.Frame-Gen',
};

const DEFAULT_SETTINGS_CATALOG: SettingCatalogRow[] = [
  {
    id: 'window-mode',
    group: 'Display & Ultrawide/HDR',
    name: 'Window mode',
    nameKey: 'settings.item.window-mode.name',
    impact: 'Borderless switches windows fastest while preserving DXGI Independent Flip.',
    impactKey: 'settings.item.window-mode.impact',
    safeDefault: 'Borderless',
    value: 'Borderless',
    tag: 'All',
    options: [
      { value: 'Borderless', labelKey: 'settings.item.window-mode.opt.borderless' },
      { value: 'Fullscreen', labelKey: 'settings.item.window-mode.opt.fullscreen' },
      { value: 'Windowed', labelKey: 'settings.item.window-mode.opt.windowed' },
    ],
  },
  {
    id: 'ultrawide-aspect',
    group: 'Display & Ultrawide/HDR',
    name: 'Ultrawide aspect & HUD anchor',
    nameKey: 'settings.item.ultrawide-aspect.name',
    impact: 'Fills 21:9 or 32:9 natively without stretching cutscenes or HUD elements.',
    impactKey: 'settings.item.ultrawide-aspect.impact',
    safeDefault: 'Auto (Centre HUD)',
    value: 'Auto (Centre HUD)',
    tag: 'Ultrawide',
    options: [
      { value: 'Auto (Centre HUD)', labelKey: 'settings.item.ultrawide-aspect.opt.auto' },
      { value: 'Edge HUD', labelKey: 'settings.item.ultrawide-aspect.opt.edge' },
      { value: 'Standard 16:9', labelKey: 'settings.item.ultrawide-aspect.opt.standard169' },
    ],
  },
  {
    id: 'hdr-mode',
    group: 'Display & Ultrawide/HDR',
    name: 'HDR peak & tonemap',
    nameKey: 'settings.item.hdr-mode.name',
    impact: 'Matches display EDID peak nits and avoids cutscene overexposure.',
    impactKey: 'settings.item.hdr-mode.impact',
    safeDefault: 'Match Windows HDR',
    value: 'Match Windows HDR',
    tag: 'HDR',
    options: [
      { value: 'Match Windows HDR', labelKey: 'settings.item.hdr-mode.opt.matchWindows' },
      { value: 'SDR Reference', labelKey: 'settings.item.hdr-mode.opt.sdrReference' },
      { value: 'Force scRGB', labelKey: 'settings.item.hdr-mode.opt.forceScRgb' },
    ],
  },
  {
    id: 'upscaler-quality',
    group: 'Upscaling & Frame Generation',
    name: 'Upscaler quality tier',
    nameKey: 'settings.item.upscaler-quality.name',
    impact: 'Balances internal render resolution sharpness against raw GPU frame time.',
    impactKey: 'settings.item.upscaler-quality.impact',
    safeDefault: UPSCALER_QUALITY_DEFAULT,
    value: UPSCALER_QUALITY_DEFAULT,
    tag: 'All',
    options: [
      { value: 'Native AA', labelKey: 'settings.item.upscaler-quality.opt.nativeAa' },
      { value: 'Quality', labelKey: 'settings.item.upscaler-quality.opt.quality' },
      { value: 'Balanced', labelKey: 'settings.item.upscaler-quality.opt.balanced' },
      { value: 'Performance', labelKey: 'settings.item.upscaler-quality.opt.performance' },
    ],
  },
  {
    id: 'fg-floor',
    group: 'Upscaling & Frame Generation',
    name: 'Frame Generation base floor',
    nameKey: 'settings.item.fg-floor.name',
    impact: 'Drops cleanly to 60 Locked if base framerate falls under threshold.',
    impactKey: 'settings.item.fg-floor.impact',
    safeDefault: '50 FPS floor',
    value: '50 FPS floor',
    tag: 'Frame-Gen',
    options: [
      { value: '45 FPS floor', labelKey: 'settings.item.fg-floor.opt.45' },
      { value: '50 FPS floor', labelKey: 'settings.item.fg-floor.opt.50' },
      { value: '60 FPS floor', labelKey: 'settings.item.fg-floor.opt.60' },
    ],
  },
  {
    id: 'rt-quality',
    group: 'Graphics & Ray Tracing',
    name: 'Ray Structure View quality',
    nameKey: 'settings.item.rt-quality.name',
    impact: 'Controls inline RayQuery BVH density, shadows, and compaction budget.',
    impactKey: 'settings.item.rt-quality.impact',
    safeDefault: 'Medium (Compacted)',
    value: 'Medium (Compacted)',
    tag: 'DXR',
    options: [
      { value: 'Off', labelKey: 'settings.item.rt-quality.opt.off' },
      { value: 'Medium (Compacted)', labelKey: 'settings.item.rt-quality.opt.medium' },
      { value: 'High (Compacted)', labelKey: 'settings.item.rt-quality.opt.high' },
    ],
  },
  {
    id: 'shader-prewarm',
    group: 'Graphics & Ray Tracing',
    name: 'Pipeline pre-warm mode',
    nameKey: 'settings.item.shader-prewarm.name',
    impact:
      'Smart Pre-warm compiles Played Set pipelines (graphics and compute) and drawn quad-mask variants up front and builds the rest gently in the background; Full Pre-warm compiles every pipeline before play; On-Demand skips pre-warming.',
    impactKey: 'settings.item.shader-prewarm.impact',
    safeDefault: PREWARM_MODE_DEFAULT,
    value: PREWARM_MODE_DEFAULT,
    tag: 'All',
    options: [
      { value: 'Smart Pre-warm', labelKey: 'settings.item.shader-prewarm.opt.smart' },
      { value: 'Full Pre-warm', labelKey: 'settings.item.shader-prewarm.opt.full' },
      { value: 'On-Demand', labelKey: 'settings.item.shader-prewarm.opt.onDemand' },
    ],
  },
  {
    id: 'dstorage-stream',
    group: 'Performance & Commit Budget',
    name: 'DirectStorage & mip streaming',
    nameKey: 'settings.item.dstorage-stream.name',
    impact: 'Reuses async I/O queues with bounded staging memory to stop traversal stutter.',
    impactKey: 'settings.item.dstorage-stream.impact',
    safeDefault: 'Balanced (2x Queue)',
    value: 'Balanced (2x Queue)',
    tag: 'All',
    options: [
      { value: 'Balanced (2x Queue)', labelKey: 'settings.item.dstorage-stream.opt.balanced' },
      { value: 'Low-RAM Conservative', labelKey: 'settings.item.dstorage-stream.opt.lowRam' },
      { value: 'High-Throughput', labelKey: 'settings.item.dstorage-stream.opt.highThroughput' },
    ],
  },
  {
    id: 'audio-engine',
    group: 'Audio & Input',
    name: 'Audio mixer & XMA decoder',
    nameKey: 'settings.item.audio-engine.name',
    impact: 'Prevents buffer underruns and audio crackling during heavy shader bursts.',
    impactKey: 'settings.item.audio-engine.impact',
    safeDefault: 'Safe Multi-Buffer',
    value: 'Safe Multi-Buffer',
    tag: 'All',
    options: [
      { value: 'Safe Multi-Buffer', labelKey: 'settings.item.audio-engine.opt.safeMultiBuffer' },
      { value: 'Low-Latency', labelKey: 'settings.item.audio-engine.opt.lowLatency' },
      { value: 'Spatial Headphones', labelKey: 'settings.item.audio-engine.opt.spatialHeadphones' },
    ],
  },
  {
    id: 'input-mode',
    group: 'Audio & Input',
    name: 'Input Mode',
    nameKey: 'settings.item.input-mode.name',
    impact:
      'Auto keeps controllers and keyboard & mouse live; Controller Only blocks KB+M; Keyboard & Mouse Only blocks pads. NoHitch hotkeys always work.',
    impactKey: 'settings.item.input-mode.impact',
    safeDefault: inputModeLabel(INPUT_MODE_DEFAULT),
    value: inputModeLabel(INPUT_MODE_DEFAULT),
    tag: 'All',
    options: INPUT_MODE_OPTIONS.map((o) => ({
      value: o.label,
      labelKey:
        o.value === 'controller'
          ? ('settings.item.input-mode.opt.controller' as const)
          : o.value === 'kbm'
            ? ('settings.item.input-mode.opt.kbm' as const)
            : ('settings.item.input-mode.opt.auto' as const),
    })),
  },
  {
    id: 'dred-mode',
    group: 'Storage & Diagnostics',
    name: 'DRED crash breadcrumbs',
    nameKey: 'settings.item.dred-mode.name',
    impact: 'Always On sends LARP_D3D12_DRED=1 so the Runtime records GPU page-fault context; Off sends nothing.',
    impactKey: 'settings.item.dred-mode.impact',
    safeDefault: DRED_MODE_DEFAULT,
    value: DRED_MODE_DEFAULT,
    tag: 'All',
    options: [
      { value: DRED_MODE_DEFAULT, labelKey: 'settings.item.dred-mode.opt.off' },
      { value: DRED_MODE_ALWAYS_ON, labelKey: 'settings.item.dred-mode.opt.alwaysOn' },
    ],
  },
  {
    id: 'cache-cap',
    group: 'Storage & Diagnostics',
    name: 'Derived shader cache cap',
    nameKey: 'settings.item.cache-cap.name',
    impact: 'Limits local cache folder outside the repo; never touches persistent saves.',
    impactKey: 'settings.item.cache-cap.impact',
    safeDefault: '10 GB cap',
    value: '10 GB cap',
    tag: 'All',
    options: [
      { value: '5 GB cap', labelKey: 'settings.item.cache-cap.opt.5gb' },
      { value: '10 GB cap', labelKey: 'settings.item.cache-cap.opt.10gb' },
      { value: '20 GB cap', labelKey: 'settings.item.cache-cap.opt.20gb' },
    ],
  },
];

export function ProfilesPanel({
  activeProfile,
  hardwareTier,
  overrides,
  onChangeOverrides,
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
  const [settingsSearch, setSettingsSearch] = useState('');
  const [selectedGroup, setSelectedGroup] = useState<string>('All');
  const timerRef = useRef<number | null>(null);

  // Exactly what Launch sends (contracts/launch.ts mirrors the backend's launcher.rs);
  // the rest is labelled "no Runtime support yet".
  const envPlan = planRuntimeEnv(launchSettingsFor(activeProfile, true, overrides));
  const launchArgs = [
    t('launch.commandPlaceholder'),
    t('launch.stateDirPlaceholder'),
    ...envPlan.set.map(([k, v]) => `${k}=${v}`),
    ...overlayLaunchLines(overlay),
    ...LAUNCHER_EXTRAS,
  ];
  const unwiredFields = listUnwiredProfileFields();
  const groups = ['All', ...Array.from(new Set(DEFAULT_SETTINGS_CATALOG.map((s) => s.group)))];

  // Opening All settings re-reads the pre-compile status, so the count is current.
  useEffect(() => {
    // Once per open: a new callback identity must not re-fire it.
    onRefreshPrewarm?.();
  }, []);

  useEffect(() => {
    return () => {
      if (timerRef.current !== null) {
        window.clearInterval(timerRef.current);
      }
    };
  }, []);

  const visibleSettings = useMemo(() => {
    const q = settingsSearch.trim().toLowerCase();
    return DEFAULT_SETTINGS_CATALOG.filter((row) => {
      if (hardwareTier !== 'nvidia-rtx' && row.tag === 'Frame-Gen') return false;
      if (selectedGroup !== 'All' && row.group !== selectedGroup) return false;
      const shownGroup = getHardwareGroupLabel(row.group, hardwareTier);
      const translatedGroup = formatSettingsGroupLabel(row.group, hardwareTier, t);
      const translatedName = t(row.nameKey);
      const translatedImpact = t(row.impactKey);
      const translatedTag = t(TAG_KEYS[row.tag]);
      if (
        q &&
        !`${row.name} ${row.impact} ${shownGroup} ${row.tag} ${translatedName} ${translatedImpact} ${translatedGroup} ${translatedTag}`
          .toLowerCase()
          .includes(q)
      ) {
        return false;
      }
      return true;
    });
  }, [settingsSearch, selectedGroup, hardwareTier, t]);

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

  // DLSS RR and XeSS have no Runtime support: the Deck never sends them (LARP_UPSCALER takes off, dlss, fsr).
  const upscalers: { id: UpscalerMode; label: string; supported: boolean }[] = [
    // LARP_UPSCALER=off: the title keeps its own upscaler (it renders at two thirds of the output).
    { id: 'native', label: t('profiles.upscaler.native'), supported: true },
    { id: 'dlss_sr', label: t('profiles.upscaler.dlss_sr'), supported: hardwareTier === 'nvidia-rtx' },
    { id: 'dlss_rr', label: t('profiles.upscaler.dlss_rr'), supported: hardwareTier === 'nvidia-rtx' },
    { id: 'fsr', label: t('profiles.upscaler.fsr'), supported: true },
    { id: 'xess', label: t('profiles.upscaler.xess'), supported: true },
  ];

  // Only the two frame generators reach the Runtime; the other modes have no Runtime knob.
  // DLSS Frame Gen needs an RTX 40 or 50 card and NVIDIA's files (Auto-Detect fetches them);
  // FSR Frame Gen runs on any card.
  const presentModes: { id: PresentMode; label: string; supported: boolean }[] = [
    { id: 'tearing_vrr', label: t('profiles.present.tearing_vrr'), supported: true },
    { id: 'vsync', label: t('profiles.present.vsync'), supported: true },
    { id: 'frame_gen_dlss_g', label: t('profiles.present.frame_gen_dlss_g'), supported: hardwareTier === 'nvidia-rtx' },
    { id: 'frame_gen_fsr', label: t('profiles.present.frame_gen_fsr'), supported: true },
    { id: 'mailbox', label: t('profiles.present.mailbox'), supported: true },
  ];

  const handleRevertAll = () => {
    onChangeOverrides({});
    onRevertStock();
  };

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
            <h2 className="kd-panel-title">{t('profiles.coreDialsTitle')}</h2>
            <span className="kd-label">{t('profiles.reversibleLabel')}</span>
          </div>
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 18 }}>
            <div style={{ fontSize: 13, fontWeight: 600, color: 'var(--kd-kerosene)' }}>
              {t('profiles.wiredSummaryBanner')}
            </div>
            <div>
              <div className="kd-label" style={{ marginBottom: 8 }}>
                {t('profiles.upscalerModeLabel')}
              </div>
              <div className="kd-detent-group">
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
            </div>

            <div>
              <div className="kd-label" style={{ marginBottom: 8 }}>
                {t('profiles.presentModeLabel')}
              </div>
              <div className="kd-detent-group">
                {presentModes
                  .filter((m) => m.supported)
                  .map((m) => (
                    <button
                      key={m.id}
                      type="button"
                      className={`kd-detent-btn ${activeProfile.presentMode === m.id ? 'is-active' : ''}`}
                      onClick={() => onChangeProfile({ ...activeProfile, presentMode: m.id })}
                    >
                      {m.label}
                    </button>
                  ))}
              </div>
            </div>

            <div style={{ display: 'grid', gridTemplateColumns: 'repeat(2, minmax(0, 1fr))', gap: 16 }}>
              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  {t('profiles.commitReserveLabel', { gb: activeProfile.commitReserveGb })}
                </span>
                <input
                  type="range"
                  aria-label={t('profiles.commitReserveAria')}
                  min={1}
                  max={32}
                  step={1}
                  value={activeProfile.commitReserveGb}
                  onChange={(e) =>
                    onChangeProfile({ ...activeProfile, commitReserveGb: Number(e.target.value) })
                  }
                />
              </label>

              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  {t('profiles.compileWorkersLabel', { count: activeProfile.compileWorkersCap })}
                </span>
                <input
                  type="range"
                  aria-label={t('profiles.compileWorkersAria')}
                  min={1}
                  max={24}
                  step={1}
                  value={activeProfile.compileWorkersCap}
                  onChange={(e) =>
                    onChangeProfile({ ...activeProfile, compileWorkersCap: Number(e.target.value) })
                  }
                />
              </label>

              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  {t('profiles.targetFpsLabel', { fps: activeProfile.targetFps })}
                </span>
                <TargetFpsField
                  value={activeProfile.targetFps}
                  onCommit={(fps) =>
                    onChangeProfile({ ...activeProfile, targetFps: fps, targetFrameMs: Number((1000 / fps).toFixed(2)) })
                  }
                />
              </label>

              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  {t('profiles.subrenderWorkersLabel', { count: activeProfile.subrenderWorkers })}
                </span>
                <input
                  type="range"
                  aria-label={t('profiles.subrenderWorkersAria')}
                  min={5}
                  max={8}
                  step={1}
                  value={activeProfile.subrenderWorkers}
                  onChange={(e) =>
                    onChangeProfile({ ...activeProfile, subrenderWorkers: Number(e.target.value) })
                  }
                />
              </label>
            </div>

            <div style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}>
                <div>
                  <div style={{ fontWeight: 600 }}>{t('profiles.precisionGuardTitle')}</div>
                  <div className="kd-subtitle">{t('profiles.precisionGuardSubtitle')}</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={activeProfile.precisionGuardStrict}
                  aria-label={t('profiles.precisionGuardAria')}
                  className={`kd-rocker ${activeProfile.precisionGuardStrict ? 'is-on' : ''}`}
                  onClick={() =>
                    onChangeProfile({
                      ...activeProfile,
                      precisionGuardStrict: !activeProfile.precisionGuardStrict,
                    })
                  }
                >
                  <span className="kd-rocker-block" />
                </button>
              </div>

              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}>
                <div>
                  <div style={{ fontWeight: 600 }}>
                    {hardwareTier === 'nvidia-rtx'
                      ? t('profiles.vramShieldNvidiaTitle')
                      : t('profiles.vramShieldOtherTitle')}
                  </div>
                  <div className="kd-subtitle">{t('profiles.vramShieldSubtitle')}</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={activeProfile.vramShieldEnabled}
                  aria-label={t('profiles.vramShieldAria')}
                  className={`kd-rocker ${activeProfile.vramShieldEnabled ? 'is-on' : ''}`}
                  onClick={() =>
                    onChangeProfile({
                      ...activeProfile,
                      vramShieldEnabled: !activeProfile.vramShieldEnabled,
                    })
                  }
                >
                  <span className="kd-rocker-block" />
                </button>
              </div>

              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 12 }}>
                <div>
                  <div style={{ fontWeight: 600 }}>{t('profiles.pauseHiddenTitle')}</div>
                  <div className="kd-subtitle">{t('profiles.pauseHiddenSubtitle')}</div>
                </div>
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
              </div>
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
            {envPlan.warnings.length > 0 && (
              <div style={{ border: 'var(--kd-rule)', padding: 12 }}>
                <div className="kd-label" style={{ marginBottom: 4 }}>
                  {t('profiles.refusedNotSentLabel')}
                </div>
                {envPlan.warnings.map((w) => (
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
            <div className="kd-label">{t('profiles.savedUnwiredLabel')}</div>
            <div style={{ border: 'var(--kd-rule)', padding: 12 }}>
              {unwiredFields.map((f) => (
                <div key={f.field} style={{ fontSize: 13, color: 'var(--kd-text-mid)', padding: '2px 0' }}>
                  <bdi>{formatUnwiredProfileFieldLabel(f.field, f.label, t)}</bdi>:{' '}
                  <bdi dir="ltr">{String(activeProfile[f.field])}</bdi>
                </div>
              ))}
            </div>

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

      <div className="kd-panel">
        <div className="kd-panel-head" style={{ flexWrap: 'wrap' }}>
          <div>
            <h2 className="kd-panel-title">{t('settings.catalogTitle')}</h2>
            <div className="kd-subtitle">{t('settings.catalogSubtitle')}</div>
          </div>
          <div className="kd-row-actions">
            <select
              className="kd-input"
              aria-label={t('settings.filterGroupAria')}
              value={selectedGroup}
              onChange={(e) => setSelectedGroup(e.target.value)}
            >
              {groups.map((g) => (
                <option key={g} value={g}>
                  {formatSettingsGroupLabel(g, hardwareTier, t)}
                </option>
              ))}
            </select>
            <input
              type="search"
              className="kd-input"
              placeholder={t('settings.searchPlaceholder')}
              aria-label={t('settings.searchAria')}
              value={settingsSearch}
              onChange={(e) => setSettingsSearch(e.target.value)}
            />
          </div>
        </div>
        <div style={{ overflowX: 'auto' }}>
          <table className="kd-table">
            <thead>
              <tr>
                <th>{t('settings.colSetting')}</th>
                <th>{t('settings.colGroup')}</th>
                <th>{t('settings.colHardware')}</th>
                <th>{t('settings.colImpact')}</th>
                <th>{t('settings.colValue')}</th>
                <th>{t('settings.colRevert')}</th>
              </tr>
            </thead>
            <tbody>
              {visibleSettings.map((row) => {
                const isInputMode = row.id === 'input-mode';
                const current = isInputMode ? inputModeLabel(inputMode) : (overrides[row.id] ?? row.value);
                const modified = current !== row.safeDefault;
                const readOnly = isInputMode && inputModeReadOnly;
                const rowName = t(row.nameKey);
                const wiredBadge = Object.hasOwn(CATALOG_RUNTIME_VAR_KEYS, row.id)
                  ? t(CATALOG_RUNTIME_VAR_KEYS[row.id])
                  : t('settings.noRuntimeSupportYet');
                return (
                  <tr key={row.id} className={modified ? 'is-selected' : ''}>
                    <td style={{ fontWeight: 600 }}>
                      {rowName}
                      <div
                        style={{
                          fontSize: 11,
                          fontWeight: 600,
                          color: RUNTIME_WIRED_CATALOG_IDS.includes(row.id) ? 'var(--kd-text-mid)' : 'var(--kd-kerosene)',
                          marginTop: 2,
                        }}
                      >
                        {wiredBadge}
                      </div>
                      {readOnly && (
                        <div style={{ fontSize: 11, color: 'var(--kd-kerosene)', marginTop: 2 }}>
                          {inputModePath
                            ? t('settings.item.input-mode.readOnlyPath', { path: inputModePath })
                            : t('settings.item.input-mode.readOnly')}
                        </div>
                      )}
                      {isInputMode && inputModeError && (
                        <div style={{ fontSize: 11, color: 'var(--kd-flag-red)', marginTop: 2 }}>
                          {tBackend(inputModeError)}
                        </div>
                      )}
                    </td>
                    <td style={{ color: 'var(--kd-text-mid)' }}>
                      {formatSettingsGroupLabel(row.group, hardwareTier, t)}
                    </td>
                    <td>
                      <span
                        style={{
                          display: 'inline-block',
                          padding: '2px 6px',
                          border: 'var(--kd-rule)',
                          fontSize: 12,
                          fontWeight: 600,
                          color: 'var(--kd-text-mid)',
                        }}
                      >
                        {t(TAG_KEYS[row.tag])}
                      </span>
                    </td>
                    <td style={{ color: 'var(--kd-text-mid)' }}>{t(row.impactKey)}</td>
                    <td>
                      <select
                        className="kd-input"
                        style={{ height: 30, fontSize: 13 }}
                        aria-label={rowName}
                        disabled={readOnly}
                        value={current}
                        onChange={(e) => {
                          if (isInputMode) {
                            onChangeInputMode?.(parseInputModeLabel(e.target.value));
                          } else {
                            onChangeOverrides({ ...overrides, [row.id]: e.target.value });
                          }
                        }}
                      >
                        {row.options.map((opt) => (
                          <option key={opt.value} value={opt.value}>
                            {t(opt.labelKey)}
                          </option>
                        ))}
                      </select>
                    </td>
                    <td>
                      <button
                        type="button"
                        className="kd-key is-muted"
                        style={{ height: 30, padding: '0 10px' }}
                        disabled={!modified || readOnly}
                        onClick={() => {
                          if (isInputMode) {
                            onChangeInputMode?.(INPUT_MODE_DEFAULT);
                          } else {
                            const next = { ...overrides };
                            delete next[row.id];
                            onChangeOverrides(next);
                          }
                        }}
                      >
                        {t('settings.resetButton')}
                      </button>
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
