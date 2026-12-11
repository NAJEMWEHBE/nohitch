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
import { OVERLAY_DEFAULTS, overlayLaunchLines, overlayPreviewOptions, type OverlayChoice } from '../contracts/overlay';
import { OverlaySection } from './OverlaySection';

import type { PrewarmStatus } from '../contracts/prewarm';
import { isTauriDesktop } from '../services/tauriBridge';
import { PrewarmControl } from './PrewarmControl';

/** The Runtime variable or Keymap line each wired catalog row reaches (see contracts/launch.ts). */
const CATALOG_RUNTIME_VAR: Record<string, string> = {
  'upscaler-quality': 'Sent at launch: LARP_UPSCALER_SCALE (with DLSS or FSR)',
  'input-mode': 'Live in Keymap: InputMode (bindings.ini)',
  'shader-prewarm': 'Sent at launch: LARP_PREWARM_MODE',
  'dred-mode': `Sent at launch: LARP_D3D12_DRED (${DRED_MODE_ALWAYS_ON} only)`,
};

/**
 * The target FPS box: typing edits a draft, and the value is committed on Enter or when the
 * box loses focus (a half-typed "1" on the way to "144" is never applied). Escape or an
 * entry outside 1 to 1000 puts the saved value back.
 */
export function TargetFpsField({ value, onCommit }: { value: number; onCommit: (fps: number) => void }) {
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
      aria-label="Target FPS"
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
  impact: string;
  safeDefault: string;
  value: string;
  tag: 'All' | 'NVIDIA' | 'AMD' | 'Intel' | 'DXR' | 'VRR' | 'HDR' | 'Ultrawide' | 'Frame-Gen';
  options: string[];
}

const DEFAULT_SETTINGS_CATALOG: SettingCatalogRow[] = [
  {
    id: 'window-mode',
    group: 'Display & Ultrawide/HDR',
    name: 'Window mode',
    impact: 'Borderless switches windows fastest while preserving DXGI Independent Flip.',
    safeDefault: 'Borderless',
    value: 'Borderless',
    tag: 'All',
    options: ['Borderless', 'Fullscreen', 'Windowed'],
  },
  {
    id: 'ultrawide-aspect',
    group: 'Display & Ultrawide/HDR',
    name: 'Ultrawide aspect & HUD anchor',
    impact: 'Fills 21:9 or 32:9 natively without stretching cutscenes or HUD elements.',
    safeDefault: 'Auto (Centre HUD)',
    value: 'Auto (Centre HUD)',
    tag: 'Ultrawide',
    options: ['Auto (Centre HUD)', 'Edge HUD', 'Standard 16:9'],
  },
  {
    id: 'hdr-mode',
    group: 'Display & Ultrawide/HDR',
    name: 'HDR peak & tonemap',
    impact: 'Matches display EDID peak nits and avoids cutscene overexposure.',
    safeDefault: 'Match Windows HDR',
    value: 'Match Windows HDR',
    tag: 'HDR',
    options: ['Match Windows HDR', 'SDR Reference', 'Force scRGB'],
  },
  {
    id: 'upscaler-quality',
    group: 'Upscaling & Frame Generation',
    name: 'Upscaler quality tier',
    impact: 'Balances internal render resolution sharpness against raw GPU frame time.',
    safeDefault: UPSCALER_QUALITY_DEFAULT,
    value: UPSCALER_QUALITY_DEFAULT,
    tag: 'All',
    options: ['Native AA', 'Quality', 'Balanced', 'Performance'],
  },
  {
    id: 'fg-floor',
    group: 'Upscaling & Frame Generation',
    name: 'Frame Generation base floor',
    impact: 'Drops cleanly to 60 Locked if base framerate falls under threshold.',
    safeDefault: '50 FPS floor',
    value: '50 FPS floor',
    tag: 'Frame-Gen',
    options: ['45 FPS floor', '50 FPS floor', '60 FPS floor'],
  },
  {
    id: 'rt-quality',
    group: 'Graphics & Ray Tracing',
    name: 'Ray Structure View quality',
    impact: 'Controls inline RayQuery BVH density, shadows, and compaction budget.',
    safeDefault: 'Medium (Compacted)',
    value: 'Medium (Compacted)',
    tag: 'DXR',
    options: ['Off', 'Medium (Compacted)', 'High (Compacted)'],
  },
  {
    id: 'shader-prewarm',
    group: 'Graphics & Ray Tracing',
    name: 'Pipeline pre-warm mode',
    impact:
      'Smart Pre-warm compiles Played Set pipelines (graphics and compute) and drawn quad-mask variants up front and builds the rest gently in the background; Full Pre-warm compiles every pipeline before play; On-Demand skips pre-warming.',
    safeDefault: PREWARM_MODE_DEFAULT,
    value: PREWARM_MODE_DEFAULT,
    tag: 'All',
    options: ['Smart Pre-warm', 'Full Pre-warm', 'On-Demand'],
  },
  {
    id: 'dstorage-stream',
    group: 'Performance & Commit Budget',
    name: 'DirectStorage & mip streaming',
    impact: 'Reuses async I/O queues with bounded staging memory to stop traversal stutter.',
    safeDefault: 'Balanced (2x Queue)',
    value: 'Balanced (2x Queue)',
    tag: 'All',
    options: ['Balanced (2x Queue)', 'Low-RAM Conservative', 'High-Throughput'],
  },
  {
    id: 'audio-engine',
    group: 'Audio & Input',
    name: 'Audio mixer & XMA decoder',
    impact: 'Prevents buffer underruns and audio crackling during heavy shader bursts.',
    safeDefault: 'Safe Multi-Buffer',
    value: 'Safe Multi-Buffer',
    tag: 'All',
    options: ['Safe Multi-Buffer', 'Low-Latency', 'Spatial Headphones'],
  },
  {
    id: 'input-mode',
    group: 'Audio & Input',
    name: 'Input Mode',
    impact: 'Auto keeps controllers and keyboard & mouse live; Controller Only blocks KB+M; Keyboard & Mouse Only blocks pads. NoHitch hotkeys always work.',
    safeDefault: inputModeLabel(INPUT_MODE_DEFAULT),
    value: inputModeLabel(INPUT_MODE_DEFAULT),
    tag: 'All',
    options: INPUT_MODE_OPTIONS.map((o) => o.label),
  },
  {
    id: 'dred-mode',
    group: 'Storage & Diagnostics',
    name: 'DRED crash breadcrumbs',
    impact: 'Always On sends LARP_D3D12_DRED=1 so the Runtime records GPU page-fault context; Off sends nothing.',
    safeDefault: DRED_MODE_DEFAULT,
    value: DRED_MODE_DEFAULT,
    tag: 'All',
    options: [DRED_MODE_DEFAULT, DRED_MODE_ALWAYS_ON],
  },
  {
    id: 'cache-cap',
    group: 'Storage & Diagnostics',
    name: 'Derived shader cache cap',
    impact: 'Limits local cache folder outside the repo; never touches persistent saves.',
    safeDefault: '10 GB cap',
    value: '10 GB cap',
    tag: 'All',
    options: ['5 GB cap', '10 GB cap', '20 GB cap'],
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
  const [holdProgress, setHoldProgress] = useState(0);
  const [settingsSearch, setSettingsSearch] = useState('');
  const [selectedGroup, setSelectedGroup] = useState<string>('All');
  const timerRef = useRef<number | null>(null);

  // Exactly what Launch sends (contracts/launch.ts mirrors the backend's launcher.rs);
  // the rest is labelled "no Runtime support yet".
  const envPlan = planRuntimeEnv(launchSettingsFor(activeProfile, true, overrides));
  const launchArgs = [
    'nohitch-runtime.exe run "<your title .exe>" --execute',
    'NOHITCH_STATE_DIR=<Control Deck state folder>',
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
      if (q && !`${row.name} ${row.impact} ${shownGroup} ${row.tag}`.toLowerCase().includes(q)) {
        return false;
      }
      return true;
    });
  }, [settingsSearch, selectedGroup, hardwareTier]);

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
    { id: 'native', label: 'Native', supported: true },
    { id: 'dlss_sr', label: 'DLSS SR', supported: hardwareTier === 'nvidia-rtx' },
    { id: 'dlss_rr', label: 'DLSS RR (no Runtime support yet)', supported: hardwareTier === 'nvidia-rtx' },
    { id: 'fsr', label: 'FSR', supported: true },
    { id: 'xess', label: 'XeSS (no Runtime support yet)', supported: true },
  ];

  // Only the two frame generators reach the Runtime; the other modes have no Runtime knob.
  // DLSS Frame Gen needs an RTX 40 or 50 card and NVIDIA's files (Auto-Detect fetches them);
  // FSR Frame Gen runs on any card.
  const presentModes: { id: PresentMode; label: string; supported: boolean }[] = [
    { id: 'tearing_vrr', label: 'VRR Tearing (no Runtime support yet)', supported: true },
    { id: 'vsync', label: 'VSync (no Runtime support yet)', supported: true },
    { id: 'frame_gen_dlss_g', label: 'DLSS Frame Gen', supported: hardwareTier === 'nvidia-rtx' },
    { id: 'frame_gen_fsr', label: 'FSR Frame Gen', supported: true },
    { id: 'mailbox', label: 'Mailbox (no Runtime support yet)', supported: true },
  ];

  const handleRevertAll = () => {
    onChangeOverrides({});
    onRevertStock();
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className="kd-panel">
        <div className="kd-panel-head">
          <h2 className="kd-panel-title">Hardware target &amp; Tuning Profile</h2>
          <button type="button" className="kd-key is-muted" onClick={handleRevertAll}>
            Revert all to Stock Baseline
          </button>
        </div>
        <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 18 }}>
          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              GPU vendor profile (picks the upscalers offered and what is sent at launch)
            </div>
            <div className="kd-detent-group" role="group" aria-label="Hardware vendor">
              {(
                [
                  ['nvidia-rtx', 'NVIDIA RTX (30/40/50)'],
                  ['amd-rdna', 'AMD Radeon RDNA'],
                  ['intel-arc', 'Intel Arc'],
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
              Active Tuning Profile
            </div>
            <div className="kd-detent-group" role="group" aria-label="Tuning Profile">
              {STOCK_PROFILES.map((preset) => (
                <button
                  key={preset.id}
                  type="button"
                  className={`kd-detent-btn ${activeProfile.id === preset.id ? 'is-active' : ''}`}
                  onClick={() => onChangeProfile({ ...preset })}
                >
                  {preset.name}
                </button>
              ))}
            </div>
            <p className="kd-subtitle" style={{ marginTop: 10 }}>
              {activeProfile.description}
            </p>
          </div>
        </div>
      </div>

      <div className="kd-bay">
        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">Core Runtime &amp; Pacing dials</h2>
            <span className="kd-label">Every change is reversible</span>
          </div>
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 18 }}>
            <div style={{ fontSize: 13, fontWeight: 600, color: 'var(--kd-kerosene)' }}>
              Sent to the Runtime at launch: upscaler (Native, DLSS SR or FSR), DLSS or FSR Frame Gen,
              target FPS, sub-render workers, commit reserve and the compile-worker cap. No Runtime support yet:
              DLSS RR, XeSS, the other present modes, Precision Guard and VRAM shield
              (saved, not sent).
            </div>
            <div>
              <div className="kd-label" style={{ marginBottom: 8 }}>
                Upscaler Mode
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
                Frame Pacing presentation mode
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

            <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: 16 }}>
              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  Commit reserve ({activeProfile.commitReserveGb} GB)
                </span>
                <input
                  type="range"
                  aria-label="Commit reserve"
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
                  Pipeline compile workers cap ({activeProfile.compileWorkersCap} threads)
                </span>
                <input
                  type="range"
                  aria-label="Compile workers"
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
                <span className="kd-label">Target FPS ({activeProfile.targetFps} FPS)</span>
                <TargetFpsField
                  value={activeProfile.targetFps}
                  onCommit={(fps) =>
                    onChangeProfile({ ...activeProfile, targetFps: fps, targetFrameMs: Number((1000 / fps).toFixed(2)) })
                  }
                />
              </label>

              <label style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
                <span className="kd-label">
                  Sub-render workers ({activeProfile.subrenderWorkers} threads)
                </span>
                <input
                  type="range"
                  aria-label="Sub-render workers"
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
              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <div>
                  <div style={{ fontWeight: 600 }}>Strict Precision Guard</div>
                  <div className="kd-subtitle">Block shaders that strip required precise qualifiers</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={activeProfile.precisionGuardStrict}
                  aria-label="Strict Precision Guard"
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

              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <div>
                  <div style={{ fontWeight: 600 }}>
                    {hardwareTier === 'nvidia-rtx'
                      ? 'VRAM Budget Shield (512 MiB upscaler & Frame Gen headroom)'
                      : 'VRAM Budget Shield (512 MiB upscaler headroom)'}
                  </div>
                  <div className="kd-subtitle">Prevents D3D12 residency stalls on 8–10 GB cards</div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={activeProfile.vramShieldEnabled}
                  aria-label="VRAM Budget Shield"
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

              <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
                <div>
                  <div style={{ fontWeight: 600 }}>Pause graphs while the Deck is hidden</div>
                  <div className="kd-subtitle">
                    Graphs pause; the Deck checks the Runtime once a second while the game runs.
                  </div>
                </div>
                <button
                  type="button"
                  role="switch"
                  aria-checked={activeProfile.telemetryPauseWhenHidden}
                  aria-label="Pause graphs while hidden"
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
            <h2 className="kd-panel-title">Runtime environment &amp; cache reset</h2>
          </div>
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 14 }}>
            <div className="kd-label">Sent to the Runtime at launch</div>
            <div style={{ border: 'var(--kd-rule)', backgroundColor: 'var(--kd-asphalt-950)', padding: 12 }}>
              {launchArgs.map((arg) => (
                <div key={arg} style={{ fontSize: 13, color: 'var(--kd-text-hi)', padding: '2px 0' }}>
                  {arg}
                </div>
              ))}
            </div>
            {envPlan.warnings.length > 0 && (
              <div style={{ border: 'var(--kd-rule)', padding: 12 }}>
                <div className="kd-label" style={{ marginBottom: 4 }}>
                  Refused — not sent
                </div>
                {envPlan.warnings.map((w) => (
                  <div key={w} style={{ fontSize: 13, color: 'var(--kd-kerosene)', padding: '2px 0' }}>
                    {w}
                  </div>
                ))}
              </div>
            )}
            {envPlan.unset.length > 0 && (
              <div className="kd-subtitle">
                Not sent, and cleared if set elsewhere (the title's settings file decides):{' '}
                {envPlan.unset.join(', ')}
              </div>
            )}
            <div className="kd-label">Saved in this profile — no Runtime support yet (not sent)</div>
            <div style={{ border: 'var(--kd-rule)', padding: 12 }}>
              {unwiredFields.map((f) => (
                <div key={f.field} style={{ fontSize: 13, color: 'var(--kd-text-mid)', padding: '2px 0' }}>
                  {f.label}: {String(activeProfile[f.field])}
                </div>
              ))}
            </div>

            <div style={{ borderTop: 'var(--kd-rule)', paddingTop: 14 }}>
              <div className="kd-label" style={{ marginBottom: 8 }}>
                Shader cache (hold 600 ms to clear)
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
                    <span>Hold to clear derived shader cache</span>
                  </button>
                  {cacheResetMessage && (
                    <div className="kd-subtitle" style={{ color: 'var(--kd-kerosene)', marginTop: 8 }}>
                      {cacheResetMessage}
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
            <h2 className="kd-panel-title">Complete All-Settings Catalog (6 groups, hardware-tagged)</h2>
            <div className="kd-subtitle">
              Upscaler quality, pipeline pre-warm mode, Input Mode and DRED reach the Runtime (Input Mode updates
              live in bindings.ini; the others are sent at launch). Every other row is saved but has no Runtime
              support yet.
            </div>
          </div>
          <div className="kd-row-actions">
            <select
              className="kd-input"
              aria-label="Filter settings group"
              value={selectedGroup}
              onChange={(e) => setSelectedGroup(e.target.value)}
            >
              {groups.map((g) => (
                <option key={g} value={g}>
                  {getHardwareGroupLabel(g, hardwareTier)}
                </option>
              ))}
            </select>
            <input
              type="search"
              className="kd-input"
              placeholder="Search all settings..."
              aria-label="Search all settings"
              value={settingsSearch}
              onChange={(e) => setSettingsSearch(e.target.value)}
            />
          </div>
        </div>
        <div style={{ overflowX: 'auto' }}>
          <table className="kd-table">
            <thead>
              <tr>
                <th>Setting</th>
                <th>Group</th>
                <th>Hardware</th>
                <th>Plain-English impact</th>
                <th>Value</th>
                <th>Revert</th>
              </tr>
            </thead>
            <tbody>
              {visibleSettings.map((row) => {
                const isInputMode = row.id === 'input-mode';
                const current = isInputMode ? inputModeLabel(inputMode) : (overrides[row.id] ?? row.value);
                const modified = current !== row.safeDefault;
                const readOnly = isInputMode && inputModeReadOnly;
                return (
                  <tr key={row.id} className={modified ? 'is-selected' : ''}>
                    <td style={{ fontWeight: 600 }}>
                      {row.name}
                      <div
                        style={{
                          fontSize: 11,
                          fontWeight: 600,
                          color: RUNTIME_WIRED_CATALOG_IDS.includes(row.id) ? 'var(--kd-text-mid)' : 'var(--kd-kerosene)',
                          marginTop: 2,
                        }}
                      >
                        {CATALOG_RUNTIME_VAR[row.id] ?? 'No Runtime support yet'}
                      </div>
                      {readOnly && (
                        <div style={{ fontSize: 11, color: 'var(--kd-kerosene)', marginTop: 2 }}>
                          Read-only (LARP_MNK_BINDINGS set{inputModePath ? `: ${inputModePath}` : ''})
                        </div>
                      )}
                      {isInputMode && inputModeError && (
                        <div style={{ fontSize: 11, color: 'var(--kd-flag-red)', marginTop: 2 }}>
                          {inputModeError}
                        </div>
                      )}
                    </td>
                    <td style={{ color: 'var(--kd-text-mid)' }}>
                      {getHardwareGroupLabel(row.group, hardwareTier)}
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
                        {row.tag}
                      </span>
                    </td>
                    <td style={{ color: 'var(--kd-text-mid)' }}>{row.impact}</td>
                    <td>
                      <select
                        className="kd-input"
                        style={{ height: 30, fontSize: 13 }}
                        aria-label={row.name}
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
                          <option key={opt} value={opt}>
                            {opt}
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
                        Reset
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
