import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import rawShaderInventory from './data/shaderInventory.json';
import {
  NO_REPLACEMENT_SHADERS_LABEL,
  STOCK_PROFILES,
  clampProfileForHardware,
  type HardwareVendor,
  type PreflightCheck,
  type ShaderInventory,
  type StallDiagnostic,
  type TuningProfile,
} from './contracts/telemetry';
import {
  allowSimulatedControls,
  applyLiveTelemetryPoll,
  createEmptyTelemetryState,
  createInitialLiveCursor,
  createInitialTelemetryState,
  describeConnectionBadge,
  evaluatePreflightChecks,
  resetLiveTelemetryForLaunch,
  shouldPollLiveTelemetry,
  stepTelemetrySimulator,
  type LivePollCursor,
  type TelemetrySessionMode,
  type TelemetrySimulatorState,
} from './services/telemetryFeed';
import {
  clearDerivedShaderCache,
  getNvidiaFrameGenFiles,
  getNvidiaFrameGenStatus,
  getPrewarmStatus,
  getRuntimeStatusResult,
  isTauriDesktop,
  launchRuntime,
  listInputDevices,
  persistTuningProfile,
  pickTitleExeResult,
  probeHostEnvironment,
  probeHostEnvironmentResult,
  readInputMode,
  readKeymap,
  readLiveInputSnapshot,
  readStallFeed,
  readTelemetryFeed,
  resetKeymap,
  startPrewarm,
  stopPrewarm,
  stopRuntimeResult,
  writeInputMode,
  writeKeymapLines,
  writePromptProfile,
  type HostProbeReport,
  type InputModeState,
} from './services/tauriBridge';
import { shouldShowCompactPrewarm, type PrewarmStatus } from './contracts/prewarm';
import { PrewarmControl } from './components/PrewarmControl';
import {
  deckLaunchRequest,
  executeUserStop,
  INPUT_MODE_DEFAULT,
  isRuntimeErrorStatus,
  launchSettingsFor,
  listUnwiredProfileFields,
  parseInputModeLabel,
  planRuntimeEnv,
  resolvePrimaryControls,
  validateTitleExePath,
  type InputModeValue,
  type PrimaryControlAction,
  type RuntimeProcessStatus,
} from './contracts/launch';
import { formatMetricFps } from './contracts/runtimeFeed';
import { TelemetryOscilloscope } from './components/TelemetryOscilloscope';
import { PreflightPanel } from './components/PreflightPanel';
import { ProfilesPanel, resetSettingsTabToAutoDetect, type SettingsTabId } from './components/ProfilesPanel';
import { recommendForHost } from './contracts/autoDetect';
import { LanguageSwitcher } from './components/LanguageSwitcher';
import {
  choicesToSave,
  dropLegacyInputModeFromStorage,
  extractLegacyInputMode,
  loadDeckChoices,
  openingOverlay,
  revertedChoices,
  saveDeckChoices,
  type DeckChoices,
  type DeckOwnChoices,
} from './contracts/deckChoices';
import type { OverlayChoice } from './contracts/overlay';
import { OverlayQuickPicker } from './components/OverlaySection';
import { markTouched, type LaunchSettingId } from './contracts/settingOrigins';
import { fingerprintToSave, hardwareChanged, type ApplyResult } from './contracts/setupSheet';
import { markQuickGuideSeen, shouldAutoOpenQuickGuide } from './contracts/quickGuide';
import { AutoDetectPanel } from './components/AutoDetectPanel';
import { ControlsTab } from './components/ControlsTab';
import { DeviceBadge } from './components/DeviceBadge';
import {
  DEVICE_BADGE_POLL_MS,
  describeDeviceBadge,
  resolveDetectedInputFamily,
  shouldPollDeviceBadge,
  type DeviceBadgeView,
  type InputDevices,
  type InputFamily,
  type RuntimeInput,
} from './contracts/inputDevice';
import { ShaderInspectorPanel } from './components/ShaderInspectorPanel';
import { StallDiagnosticsPanel } from './components/StallDiagnosticsPanel';
import { QuickGuidePanel } from './components/QuickGuidePanel';
import { IconControls, IconDeck, IconPreflight, IconProfiles, IconSetup, IconShaders, IconStall } from './components/Icons';
import {
  createDefaultKeymapViewState,
  mergeKeymapUpdate,
  type KeymapState,
  type KeymapViewState,
  type PromptProfileValue,
} from './contracts/controls';
import {
  applyPatchesToKeymapView,
  createResetKeymapState,
  type KeymapPatchInput,
} from './contracts/keymapEditor';
import { CURRENT_APP_VERSION, RELEASES_PAGE_URL, checkForUpdates, type UpdateCheckResult } from './services/updateCheck';
import { useI18n } from './i18n/context';
import {
  defaultTranslate,
  formatCommit,
  formatMetricMsLocalized,
  formatPrimaryControlLabels,
  formatProfileName,
  formatRuntimeStatus,
  formatUnwiredProfileFieldLabel,
  formatUpdateError,
  formatVerdict,
  formatVram,
  localizeStall,
  type TranslateFn,
} from './i18n/formatters';

const TITLE_EXE_STORAGE_KEY = 'nohitch.titleExe';

type NavTab = 'deck' | 'controls' | 'setup' | 'preflight' | 'profiles' | 'shaders' | 'stalls';
type DeckMode = 'compact' | 'pitwall';
type PreflightTimestampState =
  | { kind: 'initial' }
  | { kind: 'preview'; time: string }
  | { kind: 'error'; time: string; error: string }
  | { kind: 'probed'; time: string; report: HostProbeReport | null };

const shaderInventory = rawShaderInventory as ShaderInventory;
const shaderBreakdown = {
  verified: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'verified').length,
  guarded: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'guarded').length,
  standard: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'standard').length,
};

/** The user's saved Deck choices, read once when the Deck opens. */
function readSavedChoices(): DeckChoices | null {
  try {
    return loadDeckChoices(window.localStorage);
  } catch {
    return null;
  }
}

/** Polls live Runtime input telemetry first, falling back to the local Deck device probe. */
export async function pollInputDeviceState(t: TranslateFn = defaultTranslate): Promise<{
  badge: DeviceBadgeView;
  detectedFamily: InputFamily | null;
  runtime: RuntimeInput | null;
  probe: InputDevices | null;
}> {
  const runtime = await readLiveInputSnapshot();
  const probe = runtime ? null : await listInputDevices();
  return {
    badge: describeDeviceBadge({ runtime, probe }, t),
    detectedFamily: resolveDetectedInputFamily({ runtime, probe }),
    runtime,
    probe,
  };
}

/** Resets the per-user Keymap to shipped defaults and refreshes Input Mode from disk. */
export async function resetKeymapAndRefreshInputMode(): Promise<{
  keymap: KeymapState | null;
  inputMode: InputModeState | null;
}> {
  const keymap = await resetKeymap();
  const inputMode = await readInputMode();
  return { keymap, inputMode };
}

export interface AppProps {
  initialTab?: NavTab;
  initialDetectedFamily?: InputFamily | null;
}

export function App(props: AppProps) {
  const { initialTab = 'deck', initialDetectedFamily = null } = props;
  const { locale, dir, t, tBackend } = useI18n();
  const isLiveDesktop = isTauriDesktop();
  // Read before saveDeckChoices runs so only a brand-new install auto-opens the Quick Guide modal.
  const [showWelcomeGuide, setShowWelcomeGuide] = useState<boolean>(() => {
    try {
      return shouldAutoOpenQuickGuide(window.localStorage);
    } catch {
      return false;
    }
  });
  const showSimControls = allowSimulatedControls(isLiveDesktop, import.meta.env.DEV);
  const [savedChoices] = useState(readSavedChoices);
  const [deckMode, setDeckMode] = useState<DeckMode>('compact');
  const [activeTab, setActiveTab] = useState<NavTab>(initialTab);
  const [hardwareTier, setHardwareTier] = useState<HardwareVendor>(savedChoices?.hardwareTier ?? 'nvidia-rtx');
  const [activeProfile, setActiveProfile] = useState<TuningProfile>(() =>
    savedChoices
      ? clampProfileForHardware(savedChoices.profile, savedChoices.hardwareTier)
      : { ...STOCK_PROFILES[1] }
  );
  const [settingsOverrides, setSettingsOverrides] = useState<Record<string, string>>(savedChoices?.overrides ?? {});
  const [inputMode, setInputMode] = useState<InputModeValue>(INPUT_MODE_DEFAULT);
  const [inputModeReadOnly, setInputModeReadOnly] = useState(false);
  const [inputModePath, setInputModePath] = useState<string | null>(null);
  const [inputModeError, setInputModeError] = useState<string | null>(null);
  const [keymapView, setKeymapView] = useState<KeymapViewState>(createDefaultKeymapViewState);

  const applyInputModeState = (state: InputModeState | null) => {
    if (!state) return;
    setInputMode(parseInputModeLabel(state.mode));
    setInputModeReadOnly(state.read_only);
    setInputModePath(state.keymap_path || null);
    setInputModeError(state.error);
  };

  useEffect(() => {
    if (!isLiveDesktop) return;
    let cancelled = false;
    const syncKeymap = () => {
      if (document.hidden) return;
      void readKeymap().then((state) => {
        if (!cancelled && state) {
          setKeymapView((prev) => mergeKeymapUpdate(prev, state));
        }
      });
    };
    syncKeymap();
    document.addEventListener('visibilitychange', syncKeymap);
    window.addEventListener('focus', syncKeymap);
    return () => {
      cancelled = true;
      document.removeEventListener('visibilitychange', syncKeymap);
      window.removeEventListener('focus', syncKeymap);
    };
  }, [isLiveDesktop]);

  useEffect(() => {
    if (!isLiveDesktop || activeTab !== 'controls') return;
    let cancelled = false;
    void readKeymap().then((state) => {
      if (!cancelled && state) {
        setKeymapView((prev) => mergeKeymapUpdate(prev, state));
      }
    });
    return () => {
      cancelled = true;
    };
  }, [isLiveDesktop, activeTab]);

  const handleSelectPromptProfile = (nextProfile: PromptProfileValue) => {
    setKeymapView((prev) => ({ ...prev, promptProfile: nextProfile, error: null, errorLine: null, errorLineText: null }));
    if (!isLiveDesktop) return;
    void writePromptProfile(nextProfile)
      .then((state) => {
        if (state) setKeymapView((prev) => mergeKeymapUpdate(prev, state));
      })
      .catch((err) => {
        const message = err instanceof Error ? err.message : String(err);
        setKeymapView((prev) => ({ ...prev, error: message }));
        void readKeymap().then((state) => {
          if (state) setKeymapView((prev) => mergeKeymapUpdate(prev, state));
        });
      });
  };

  const handlePatchKeymap = (patches: KeymapPatchInput[]) => {
    if (patches.length === 0) return;
    setKeymapView((prev) => applyPatchesToKeymapView(prev, patches));
    if (!isLiveDesktop) return;
    void writeKeymapLines(patches)
      .then((state) => {
        if (state) setKeymapView((prev) => mergeKeymapUpdate(prev, state));
      })
      .catch((err) => {
        const message = err instanceof Error ? err.message : String(err);
        setKeymapView((prev) => ({ ...prev, error: message }));
        void readKeymap().then((state) => {
          if (state) setKeymapView((prev) => mergeKeymapUpdate(prev, state));
        });
      });
  };

  const handleResetKeymap = () => {
    setKeymapView((prev) => createResetKeymapState(prev.keymapPath));
    setInputMode(INPUT_MODE_DEFAULT);
    setInputModeError(null);
    if (!isLiveDesktop) return;
    void resetKeymapAndRefreshInputMode()
      .then(({ keymap, inputMode: modeState }) => {
        if (keymap) setKeymapView((prev) => mergeKeymapUpdate(prev, keymap));
        applyInputModeState(modeState);
      })
      .catch((err) => {
        const message = err instanceof Error ? err.message : String(err);
        setKeymapView((prev) => ({ ...prev, error: message }));
        void readKeymap().then((state) => {
          if (state) setKeymapView((prev) => mergeKeymapUpdate(prev, state));
        });
        void readInputMode().then((modeState) => applyInputModeState(modeState));
      });
  };

  // One-time migration of legacy input-mode values in Deck storage -> Keymap `auto`,
  // plus syncing with the Keymap whenever the Deck opens or returns to the front (e.g. after F10 edits).
  useEffect(() => {
    let cancelled = false;
    const migrateAndLoad = async () => {
      let legacy = null;
      try {
        legacy = extractLegacyInputMode(window.localStorage);
      } catch {
        legacy = null;
      }

      if (legacy) {
        if (isLiveDesktop) {
          try {
            const migrated = await writeInputMode(legacy.migratedMode);
            if (!cancelled) applyInputModeState(migrated);
          } catch {
            // Read-only user override or I/O error: still drop legacy Deck copy and show real Keymap state.
            const current = await readInputMode();
            if (!cancelled) applyInputModeState(current);
          }
        }
        try {
          dropLegacyInputModeFromStorage(window.localStorage);
        } catch {
          // Storage unavailable: safe to ignore.
        }
        return;
      }

      if (isLiveDesktop) {
        const current = await readInputMode();
        if (!cancelled) applyInputModeState(current);
      }
    };

    void migrateAndLoad();

    if (!isLiveDesktop) {
      return () => {
        cancelled = true;
      };
    }

    const refresh = () => {
      if (document.hidden) return;
      void readInputMode().then((state) => {
        if (!cancelled) applyInputModeState(state);
      });
    };
    document.addEventListener('visibilitychange', refresh);
    window.addEventListener('focus', refresh);
    return () => {
      cancelled = true;
      document.removeEventListener('visibilitychange', refresh);
      window.removeEventListener('focus', refresh);
    };
  }, [isLiveDesktop]);

  const handleChangeInputMode = (nextMode: InputModeValue) => {
    setInputMode(nextMode);
    setInputModeError(null);
    if (!isLiveDesktop) return;
    void writeInputMode(nextMode)
      .then((state) => applyInputModeState(state))
      .catch((err) => {
        setInputModeError(err instanceof Error ? err.message : String(err));
        void readInputMode().then((state) => applyInputModeState(state));
      });
  };
  // Launch settings the user set by hand (Auto-Detect leaves them unticked) and the hardware
  // fingerprint of the last Auto-Detect.
  const [touchedSettings, setTouchedSettings] = useState<LaunchSettingId[]>(savedChoices?.touched ?? []);
  const [hardwareFingerprint, setHardwareFingerprint] = useState<string | null>(
    savedChoices?.hardwareFingerprint ?? null
  );
  useEffect(() => {
    if (typeof document !== 'undefined') {
      document.title = t('topbar.appTitle');
    }
  }, [t]);

  // The in-game performance overlay (sent as LARP_OVERLAY* only where it differs from the Runtime defaults).
  const [overlayChoice, setOverlayChoice] = useState<OverlayChoice>(() => openingOverlay(savedChoices));
  // The user's own choices in one place: what is saved and what a launch sends (tests/appWiring.test.ts).
  const ownChoices: DeckOwnChoices = {
    hardwareTier,
    profile: activeProfile,
    overrides: settingsOverrides,
    touched: touchedSettings,
    hardwareFingerprint,
    overlay: overlayChoice,
  };
  // Every change to the user's own settings is kept for the next start.
  useEffect(() => {
    try {
      saveDeckChoices(choicesToSave(ownChoices), window.localStorage);
    } catch {
      // No storage (browser preview without it): the choices still apply to this session.
    }
    // ownChoices is rebuilt every render; its six parts are the real dependencies.
  }, [hardwareTier, activeProfile, settingsOverrides, touchedSettings, hardwareFingerprint, overlayChoice]);
  // Auto-Detect: the Compact Play Detect key opens All Settings and starts a detect there.
  const [autoDetectStart, setAutoDetectStart] = useState(false);
  // This PC's hardware differs from the last Auto-Detect: a banner offers a review, applies nothing.
  const [hardwareChangedNotice, setHardwareChangedNotice] = useState(false);
  const openAutoDetect = () => {
    setActiveTab('profiles');
    setAutoDetectStart(true);
  };

  const hardwareChangedBanner = hardwareChangedNotice ? (
    <div className="kd-panel" role="status">
      <div className="kd-panel-head">
        <div>
          <h2 className="kd-panel-title">{t('deck.hwChangedTitle')}</h2>
          <div className="kd-subtitle">{t('deck.hwChangedSubtitle')}</div>
        </div>
        <button type="button" className="kd-key" onClick={openAutoDetect}>
          {t('deck.hwChangedReview')}
        </button>
      </div>
    </div>
  ) : null;

  const [manualPaused, setManualPaused] = useState(false);
  const [hiddenPaused, setHiddenPaused] = useState(false);
  const [liveRuntimeConnected, setLiveRuntimeConnected] = useState(false);
  const [telemetrySessionMode, setTelemetrySessionMode] = useState<TelemetrySessionMode>(
    isLiveDesktop ? 'empty' : 'simulated'
  );
  const [lastRunAt, setLastRunAt] = useState<string | null>(null);
  const [telemetryError, setTelemetryError] = useState<string | null>(null);
  const [hostProbe, setHostProbe] = useState<HostProbeReport | null>(null);
  const [probePending, setProbePending] = useState<boolean>(isLiveDesktop);
  const [probeError, setProbeError] = useState<string | null>(null);
  const activeLaunchVars = planRuntimeEnv(launchSettingsFor(activeProfile, true, settingsOverrides)).set.filter(
    ([k]) => k === 'LARP_UPSCALER' || k.startsWith('LARP_FRAME_GENERAT')
  );
  const [preflightRunCount, setPreflightRunCount] = useState(0);
  const [persistenceMode, setPersistenceMode] = useState(false);
  const [simulatePreflightFault, setSimulatePreflightFault] = useState(false);
  const [lastPreflightState, setLastPreflightState] = useState<PreflightTimestampState>({ kind: 'initial' });
  const [selectedStall, setSelectedStall] = useState<StallDiagnostic | null>(null);
  const [selectedFrameIndex, setSelectedFrameIndex] = useState<number | null>(null);
  const [cacheResetMessage, setCacheResetMessage] = useState<string | null>(null);
  const [launchState, setLaunchState] = useState<'standby' | 'launching' | 'hidden-gaming'>('standby');
  const [stoppedByUser, setStoppedByUser] = useState(false);
  const stopRequestedRef = useRef(false);
  const setUserStopGuard = (value: boolean) => {
    stopRequestedRef.current = value;
    setStoppedByUser(value);
  };
  // Real Runtime launch: the title .exe the user picked (kept in app storage, never in the repo).
  const [titleExe, setTitleExe] = useState<string>(() => {
    try {
      return window.localStorage.getItem(TITLE_EXE_STORAGE_KEY) ?? '';
    } catch {
      return '';
    }
  });
  const [runtimeStatus, setRuntimeStatus] = useState<RuntimeProcessStatus | null>(null);
  const [launchError, setLaunchError] = useState<string | null>(null);
  // Settings the last launch refused (left out of the Runtime's environment), from the backend.
  const [launchWarnings, setLaunchWarnings] = useState<string[]>([]);
  // Manual update check: idle until the user clicks "Check Updates". No call on startup.
  const [updateCheck, setUpdateCheck] = useState<UpdateCheckResult | { status: 'idle' | 'checking' }>({ status: 'idle' });
  // The rail collapses to icons at <=1360px (deck.css); the update status then floats beside the rail.
  const [railCollapsed, setRailCollapsed] = useState(() => window.matchMedia('(max-width: 1360px)').matches);
  useEffect(() => {
    const query = window.matchMedia('(max-width: 1360px)');
    const onChange = () => setRailCollapsed(query.matches);
    query.addEventListener('change', onChange);
    return () => query.removeEventListener('change', onChange);
  }, []);

  // The live device badge: the Runtime's input report when fresh, else the backend's
  // non-locking probe (before a launch, or with telemetry off). ADR 0003: it polls only
  // while the Deck is visible and the title is not in front; otherwise no timer runs.
  const [deviceInputSource, setDeviceInputSource] = useState<{
    runtime?: RuntimeInput | null;
    probe?: InputDevices | null;
  }>({});
  const deviceBadge = useMemo(() => describeDeviceBadge(deviceInputSource, t), [deviceInputSource, t]);
  const [detectedInputFamily, setDetectedInputFamily] = useState<InputFamily | null>(initialDetectedFamily);
  const [deckVisible, setDeckVisible] = useState(() => typeof document === 'undefined' || !document.hidden);
  useEffect(() => {
    const onVisibility = () => setDeckVisible(!document.hidden);
    document.addEventListener('visibilitychange', onVisibility);
    return () => document.removeEventListener('visibilitychange', onVisibility);
  }, []);
  useEffect(() => {
    if (!isLiveDesktop || !shouldPollDeviceBadge({ documentHidden: !deckVisible, launchState })) return;
    let cancelled = false;
    let timer = 0;
    const tick = async () => {
      const { detectedFamily, runtime, probe } = await pollInputDeviceState();
      if (cancelled) return;
      setDeviceInputSource({ runtime, probe });
      setDetectedInputFamily(detectedFamily);
      timer = window.setTimeout(() => void tick(), DEVICE_BADGE_POLL_MS);
    };
    void tick();
    return () => {
      cancelled = true;
      window.clearTimeout(timer);
    };
  }, [isLiveDesktop, deckVisible, launchState]);

  const simRef = useRef<TelemetrySimulatorState | null>(null);
  const liveCursorRef = useRef<LivePollCursor>(createInitialLiveCursor());
  const pollEpochRef = useRef(0);
  if (simRef.current === null) {
    simRef.current = isLiveDesktop ? createEmptyTelemetryState() : createInitialTelemetryState(activeProfile);
  }
  const [tick, setTick] = useState(0);
  const [heroAvgMs, setHeroAvgMs] = useState<number | null>(() => {
    const initial = simRef.current!.samples.slice(-15);
    if (initial.length === 0) return null;
    return initial.reduce((a, s) => a + s.frame.frame_time_ms, 0) / initial.length;
  });

  const runtimeRunning = runtimeStatus?.running === true;

  // Automatically probe host environment on startup in Tauri desktop (never overwrite Auto-Detect fingerprint).
  useEffect(() => {
    if (!isLiveDesktop) return;
    let cancelled = false;
    setProbePending(true);
    setProbeError(null);
    void probeHostEnvironmentResult().then(({ report, error }) => {
      if (cancelled) return;
      setProbePending(false);
      if (error) {
        setProbeError(error);
        setLastPreflightState({ kind: 'error', time: new Date().toLocaleTimeString(), error });
        return;
      }
      setHostProbe(report);
      setPreflightRunCount((c) => c + 1);
      if (report) {
        setLastPreflightState({ kind: 'probed', time: new Date().toLocaleTimeString(), report });
        if (savedChoices?.hardwareFingerprint && hardwareChanged(savedChoices.hardwareFingerprint, report)) {
          setHardwareChangedNotice(true);
        }
      }
    });
    return () => {
      cancelled = true;
    };
  }, [isLiveDesktop, savedChoices]);

  // Auto-pause graph repaints when hidden and auto-resume when visible again.
  useEffect(() => {
    const onVisibility = () => {
      if (document.hidden && activeProfile.telemetryPauseWhenHidden) {
        setHiddenPaused(true);
      } else if (!document.hidden) {
        setHiddenPaused(false);
      }
    };
    const onKeys = (e: KeyboardEvent) => {
      if (e.ctrlKey && e.key === '1') {
        e.preventDefault();
        setDeckMode('compact');
        setActiveTab('deck');
      } else if (e.ctrlKey && e.key === '2') {
        e.preventDefault();
        setDeckMode('pitwall');
        setActiveTab('deck');
      }
    };
    document.addEventListener('visibilitychange', onVisibility);
    window.addEventListener('keydown', onKeys);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      window.removeEventListener('keydown', onKeys);
    };
  }, [activeProfile.telemetryPauseWhenHidden]);

  // Repaint immediately when returning from hidden or hidden-gaming so buffered live frames/stalls appear.
  useEffect(() => {
    if (!hiddenPaused && launchState !== 'hidden-gaming') {
      setTick((t) => (t + 1) % 1_000_000);
    }
  }, [hiddenPaused, launchState]);

  const hiddenPausedRef = useRef(hiddenPaused);
  const launchStateRef = useRef(launchState);
  hiddenPausedRef.current = hiddenPaused;
  launchStateRef.current = launchState;

  // Tauri desktop live telemetry polling (~4 Hz, matching Runtime writes). Continues while gaming!
  const pollActive = shouldPollLiveTelemetry({
    isDesktop: isLiveDesktop,
    manualPaused,
    hiddenPaused,
    launchState,
    runtimeRunning,
  });
  useEffect(() => {
    if (!pollActive) return;
    let cancelled = false;
    let inFlight = false;

    const pollOnce = () => {
      if (cancelled || inFlight || !simRef.current) return;
      const epoch = pollEpochRef.current;
      inFlight = true;
      void Promise.all([readTelemetryFeed(), readStallFeed()])
        .then(([tel, stall]) => {
          if (cancelled || !simRef.current || pollEpochRef.current !== epoch) return;
          const ipcErr = tel.status === 'error' ? tel.error : stall.status === 'error' ? stall.error : null;
          setTelemetryError(ipcErr);
          const res = applyLiveTelemetryPoll(simRef.current, tel, stall, liveCursorRef.current);
          liveCursorRef.current = res.cursor;
          setLiveRuntimeConnected(res.connected);
          setTelemetrySessionMode(res.sessionMode);
          if (res.resetSelectedStall) {
            setSelectedStall(null);
            setSelectedFrameIndex(null);
          }
          if (res.sessionMode === 'last-run') {
            const ts =
              res.lastRunAgeMs !== null ? new Date(Date.now() - res.lastRunAgeMs) : new Date();
            setLastRunAt((prev) => (res.changed || !prev ? ts.toLocaleTimeString() : prev));
          } else if (res.sessionMode === 'live') {
            setLastRunAt(null);
          }
          if (res.changed) {
            const recent = simRef.current.samples.slice(-15);
            setHeroAvgMs(
              recent.length > 0
                ? recent.reduce((a, s) => a + s.frame.frame_time_ms, 0) / recent.length
                : null
            );
            if (!hiddenPausedRef.current && launchStateRef.current !== 'hidden-gaming') {
              setTick((t) => (t + 1) % 1_000_000);
            }
          }
        })
        .finally(() => {
          inFlight = false;
        });
    };

    pollOnce();
    const id = window.setInterval(pollOnce, 250);
    return () => {
      cancelled = true;
      window.clearInterval(id);
    };
  }, [pollActive]);

  // Browser-preview-only simulated 60 Hz scope loop (NEVER runs inside Tauri desktop).
  useEffect(() => {
    if (isLiveDesktop || manualPaused || hiddenPaused || launchState === 'hidden-gaming') return;
    let rafId = 0;
    let lastTime = performance.now();
    let acc = 0;
    let heroAcc = 0;
    let cancelled = false;

    const frameLoop = (now: number) => {
      if (cancelled) return;
      const dt = Math.min(100, now - lastTime);
      lastTime = now;
      acc += dt;
      heroAcc += dt;

      let stepped = false;
      while (acc >= 16.6667) {
        acc -= 16.6667;
        if (simRef.current) {
          stepTelemetrySimulator(simRef.current, activeProfile);
          stepped = true;
        }
      }

      if (heroAcc >= 250 && simRef.current) {
        heroAcc = 0;
        const recent = simRef.current.samples.slice(-15);
        if (recent.length > 0) {
          setHeroAvgMs(recent.reduce((a, s) => a + s.frame.frame_time_ms, 0) / recent.length);
        }
      }

      if (stepped) {
        setTick((prev) => (prev + 1) % 1_000_000);
      }
      rafId = window.requestAnimationFrame(frameLoop);
    };

    rafId = window.requestAnimationFrame(frameLoop);
    return () => {
      cancelled = true;
      window.cancelAnimationFrame(rafId);
    };
  }, [manualPaused, hiddenPaused, launchState, activeProfile, isLiveDesktop]);

  const dismissWelcomeGuide = useCallback(() => {
    try {
      markQuickGuideSeen(window.localStorage);
    } catch {
      // Storage blocked: dismissal still applies to this session.
    }
    setShowWelcomeGuide(false);
  }, []);

  const recordDetectedHardware = (probe: Parameters<typeof fingerprintToSave>[0]) => {
    // A fallback probe (DXGI not read) is not this PC's hardware: keep the last real one.
    const fingerprint = fingerprintToSave(probe);
    if (fingerprint) setHardwareFingerprint(fingerprint);
    setHardwareChangedNotice(false);
  };

  const applyAutoDetectResult = (result: ApplyResult, probe?: HostProbeReport | null) => {
    setHardwareTier(result.vendor);
    setActiveProfile(result.state.profile);
    void persistTuningProfile(result.state.profile);
    setSettingsOverrides(result.state.overrides);
    setTouchedSettings(result.touched);
    if (probe) {
      recordDetectedHardware(probe);
    }
  };

  // Single host probe path used by Preflight Health and Quick Guide (never overwrites Auto-Detect hardwareFingerprint).
  const runRealHostProbe = async (): Promise<HostProbeReport | null> => {
    if (!isLiveDesktop) {
      setPreflightRunCount((c) => c + 1);
      setLastPreflightState({ kind: 'preview', time: new Date().toLocaleTimeString() });
      return null;
    }
    setProbePending(true);
    setProbeError(null);
    const { report, error } = await probeHostEnvironmentResult();
    setProbePending(false);
    setPreflightRunCount((c) => c + 1);
    if (error) {
      setProbeError(error);
      setLastPreflightState({ kind: 'error', time: new Date().toLocaleTimeString(), error });
      return null;
    }
    setHostProbe(report);
    setLastPreflightState({ kind: 'probed', time: new Date().toLocaleTimeString(), report });
    return report;
  };

  const lastPreflightAt =
    lastPreflightState.kind === 'initial'
      ? isLiveDesktop
        ? t('preflight.checkingHostShort')
        : t('preflight.browserPreviewNotProbed')
      : lastPreflightState.kind === 'preview'
        ? t('preflight.lastCheckedBrowserPreview', { time: lastPreflightState.time })
        : lastPreflightState.kind === 'error'
          ? t('preflight.lastCheckedProbeFailed', {
              time: lastPreflightState.time,
              error: tBackend(lastPreflightState.error),
            })
          : lastPreflightState.report
            ? t('preflight.lastCheckedAdapter', {
                time: lastPreflightState.time,
                adapter: lastPreflightState.report.adapter_name,
                cores: lastPreflightState.report.cpu_logical_cores,
              })
            : t('preflight.lastCheckedNoReport', { time: lastPreflightState.time });

  const sim = simRef.current;
  const latest = sim.samples[sim.samples.length - 1]?.frame;
  void tick;

  const preflight = useMemo(
    () =>
      evaluatePreflightChecks(
        shaderInventory.totalShaders,
        shaderInventory.precisionFaults,
        activeProfile,
        hardwareTier,
        showSimControls ? simulatePreflightFault : false,
        hostProbe,
        {
          isDesktop: isLiveDesktop,
          probePending,
          probeError,
          shaderBreakdown,
          t,
          tBackend,
        }
      ),
    [
      activeProfile,
      hardwareTier,
      showSimControls,
      simulatePreflightFault,
      hostProbe,
      isLiveDesktop,
      probePending,
      probeError,
      preflightRunCount,
      t,
      tBackend,
    ]
  );

  const unwiredProfileLabels = useMemo(
    () =>
      listUnwiredProfileFields()
        .map((f) => formatUnwiredProfileFieldLabel(f.field, f.label, t))
        .join(locale === 'ar' ? '، ' : ', '),
    [locale, t]
  );

  const handlePreflightAction = (check: PreflightCheck) => {
    switch (check.actionKind) {
      case 'open-settings':
        setActiveTab('profiles');
        break;
      case 'open-autodetect':
        openAutoDetect();
        break;
      case 'open-shaders':
        setActiveTab('shaders');
        break;
      case 'rerun-probe':
        runRealHostProbe();
        break;
      default:
        break;
    }
  };

  const applyProfileSafely = (candidate: TuningProfile, vendor: HardwareVendor = hardwareTier) => {
    const safe = clampProfileForHardware(candidate, vendor);
    setActiveProfile(safe);
    void persistTuningProfile(safe);
  };

  const handleHardwareChange = (tier: HardwareVendor) => {
    setHardwareTier(tier);
    if (tier !== 'nvidia-rtx') {
      setSettingsOverrides((prev) => {
        if (!('fg-floor' in prev)) return prev;
        const next = { ...prev };
        delete next['fg-floor'];
        return next;
      });
    }
    const safe = clampProfileForHardware(activeProfile, tier, true);
    setActiveProfile(safe);
    void persistTuningProfile(safe);
  };

  // Simulated incidents never enter a live Runtime capture.
  const injectDisabledReason = liveRuntimeConnected ? 'Not available while a live Runtime is attached' : null;

  const handleInject = (kind: 'gpu' | 'shader' | 'commit' | 'sleep') => {
    if (isLiveDesktop || !showSimControls || !simRef.current || liveRuntimeConnected) return;
    if (kind === 'gpu') simRef.current.pendingStallMs = 56.4;
    if (kind === 'shader') simRef.current.pendingBurstFrames = 14;
    if (kind === 'commit') simRef.current.pendingCommitSpikeFrames = 6;
    if (kind === 'sleep') simRef.current.pendingSleepFrames = 4;

    let capturedStall: StallDiagnostic | null = null;
    const steps = kind === 'shader' ? 8 : 1;
    for (let i = 0; i < steps; i += 1) {
      const entry = stepTelemetrySimulator(simRef.current, activeProfile);
      if (entry.stallFlag) {
        capturedStall = entry.stallFlag;
        setSelectedFrameIndex(entry.frame.frame_index);
      }
    }
    if (capturedStall) {
      setSelectedStall(capturedStall);
    }
    setTick((prev) => prev + 1);
  };

  const handleCheckUpdates = async () => {
    if (updateCheck.status === 'checking') return;
    setUpdateCheck({ status: 'checking' });
    setUpdateCheck(await checkForUpdates());
  };

  const updateStatusText =
    updateCheck.status === 'checking'
      ? t('nav.updateChecking')
      : updateCheck.status === 'up-to-date'
        ? t('nav.updateUpToDate', { version: CURRENT_APP_VERSION })
        : updateCheck.status === 'update-available'
          ? t('nav.updateAvailable', { version: updateCheck.latestVersion })
          : updateCheck.status === 'error'
            ? t('nav.updateError')
            : null;
  const updateErrorDetail =
    updateCheck.status === 'error' ? formatUpdateError(updateCheck.message, t) : null;
  const updateTone =
    updateCheck.status === 'up-to-date'
      ? 'var(--kd-flag-green)'
      : updateCheck.status === 'update-available'
        ? 'var(--kd-kerosene)'
        : updateCheck.status === 'error'
          ? 'var(--kd-flag-red)'
          : 'var(--kd-text-mid)';

  // Shader pre-compile: read on startup and when the game stops, polled while a run is active.
  const [prewarmStatus, setPrewarmStatus] = useState<PrewarmStatus | null>(null);
  const [prewarmError, setPrewarmError] = useState<string | null>(null);
  const prewarmReadInFlight = useRef(false);
  // Bumped by Start and Stop: a read that began before one of them is older than its answer and is dropped.
  const prewarmEpoch = useRef(0);
  const refreshPrewarm = useCallback(() => {
    if (prewarmReadInFlight.current) return;
    prewarmReadInFlight.current = true;
    const epoch = prewarmEpoch.current;
    void getPrewarmStatus()
      .then((st) => {
        if (st && epoch === prewarmEpoch.current) setPrewarmStatus(st);
      })
      .finally(() => {
        prewarmReadInFlight.current = false;
      });
  }, []);
  useEffect(() => {
    refreshPrewarm();
  }, [refreshPrewarm]);
  const wasRuntimeRunningRef = useRef(false);
  useEffect(() => {
    if (wasRuntimeRunningRef.current && !runtimeRunning) refreshPrewarm();
    wasRuntimeRunningRef.current = runtimeRunning;
  }, [runtimeRunning, refreshPrewarm]);
  const prewarmActive = prewarmStatus?.state === 'running' || prewarmStatus?.state === 'stopping';
  useEffect(() => {
    if (!prewarmActive) return;
    const id = window.setInterval(refreshPrewarm, 500);
    return () => window.clearInterval(id);
  }, [prewarmActive, refreshPrewarm]);

  const handleStartPrewarm = async () => {
    setPrewarmError(null);
    prewarmEpoch.current += 1;
    try {
      const st = await startPrewarm(activeProfile.compileWorkersCap, activeProfile.commitReserveGb);
      prewarmEpoch.current += 1;
      setPrewarmStatus(st);
    } catch (err) {
      setPrewarmError(err instanceof Error ? err.message : String(err));
    }
  };
  const handleStopPrewarm = async () => {
    prewarmEpoch.current += 1;
    const st = await stopPrewarm();
    prewarmEpoch.current += 1;
    if (st) setPrewarmStatus(st);
    else refreshPrewarm();
  };
  const rememberTitleExe = (path: string) => {
    setTitleExe(path);
    try {
      window.localStorage.setItem(TITLE_EXE_STORAGE_KEY, path);
    } catch {
      // Storage unavailable: the pick still works for this session.
    }
  };

  const handlePickTitle = async (): Promise<string | null> => {
    setLaunchError(null);
    if (!isLiveDesktop) {
      setLaunchError('Picking and launching a title works only in the NoHitch Control Deck desktop app.');
      return null;
    }
    const { path, error } = await pickTitleExeResult();
    if (error) {
      setLaunchError(`Could not open file picker: ${error}`);
      return null;
    }
    if (path) rememberTitleExe(path);
    return path;
  };

  const handleResumeDeck = () => {
    setLaunchState('standby');
    setTick((t) => (t + 1) % 1_000_000);
  };

  const handleStopRuntime = () =>
    executeUserStop({
      setStoppedByUser: setUserStopGuard,
      setLaunchError,
      setRuntimeStatus,
      setLaunchStateStandby: () => setLaunchState('standby'),
      stopRuntime: stopRuntimeResult,
    });

  const handleLaunchRuntime = async () => {
    if (launchState === 'launching' || runtimeRunning) return;
    if (preflight.verdict === 'BLOCKED') {
      setActiveTab('preflight');
      return;
    }
    setLaunchError(null);
    if (!isLiveDesktop) {
      setLaunchError('Launching works only in the NoHitch Control Deck desktop app (this is the web preview).');
      return;
    }
    let target = titleExe;
    if (validateTitleExePath(target)) {
      const picked = await handlePickTitle();
      if (!picked) return;
      target = picked;
    }
    setUserStopGuard(false);
    setLaunchState('launching');
    setLaunchWarnings([]);
    try {
      const st = await launchRuntime(deckLaunchRequest(ownChoices, target));
      setLaunchWarnings(st.warnings);
      setRuntimeStatus(st);
      if (st.running) {
        pollEpochRef.current += 1;
        resetLiveTelemetryForLaunch({
          setSimState: (s) => {
            simRef.current = s;
          },
          setCursor: (c) => {
            liveCursorRef.current = c;
          },
          clearSelectedStall: () => setSelectedStall(null),
          clearSelectedFrameIndex: () => setSelectedFrameIndex(null),
          setLiveConnected: setLiveRuntimeConnected,
          setSessionMode: setTelemetrySessionMode,
          clearLastRunAt: () => setLastRunAt(null),
          clearHeroAvgMs: () => setHeroAvgMs(null),
        });
        setTick((t) => (t + 1) % 1_000_000);
      }
      setLaunchState(st.running ? 'hidden-gaming' : 'standby');
    } catch (err) {
      setLaunchError(err instanceof Error ? err.message : String(err));
      setLaunchState('standby');
    }
  };

  const controls = resolvePrimaryControls({
    launchState,
    runtimeRunning,
    preflightVerdict: preflight.verdict,
  });
  const controlLabels = formatPrimaryControlLabels(
    {
      launchState,
      runtimeRunning,
      preflightVerdict: preflight.verdict,
    },
    t
  );

  const executePrimaryAction = (action: PrimaryControlAction) => {
    switch (action) {
      case 'resume-deck':
        handleResumeDeck();
        break;
      case 'stop-runtime':
        void handleStopRuntime();
        break;
      case 'inspect-block':
        setActiveTab('preflight');
        break;
      case 'launch':
        void handleLaunchRuntime();
        break;
      case 'none':
        break;
    }
  };

  // On open (or a webview reload), pick up a Runtime the backend is already tracking.
  useEffect(() => {
    if (!isLiveDesktop) return;
    void getRuntimeStatusResult().then(({ status, error }) => {
      if (error) {
        setLaunchError(`Could not read Runtime status: ${error}`);
        return;
      }
      if (status && status.pid !== null) setRuntimeStatus(status);
    });
  }, [isLiveDesktop]);

  // While the Runtime runs, read its real state once a second; drop out of gaming mode when it exits.
  useEffect(() => {
    if (!runtimeRunning) return;
    const id = window.setInterval(() => {
      void getRuntimeStatusResult().then(({ status, error }) => {
        if (error) {
          setLaunchError(`Could not read Runtime status: ${error}`);
          return;
        }
        if (!status) return;
        setRuntimeStatus(status);
        if (!status.running) setLaunchState('standby');
      });
    }, 1000);
    return () => window.clearInterval(id);
  }, [runtimeRunning]);

  const isAlarm = preflight.verdict === 'BLOCKED' || latest?.watchdog_state === 'stalled';
  const verdictColorClass =
    preflight.verdict === 'BLOCKED'
      ? 'is-blocked'
      : preflight.verdict === 'CHECK'
        ? 'is-check'
        : 'is-ready';

  const connectionBadge = describeConnectionBadge(
    {
      isDesktop: isLiveDesktop,
      liveRuntimeConnected,
      runtimeRunning,
      launchState,
    },
    t
  );
  const commitReadout = latest
    ? formatCommit(latest, t)
    : { value: '—', foot: t('deck.waitingForRuntime'), barPercent: 0, red: false };
  const vramReadout = formatVram(latest, t);
  const userStopped = stoppedByUser || stopRequestedRef.current;
  const runtimeStatusIsError = isRuntimeErrorStatus(runtimeStatus, { stoppedByUser: userStopped });
  const runtimeStatusText = formatRuntimeStatus(runtimeStatus, t, { stoppedByUser: userStopped });
  const latestStall = sim.stalls[0] ?? null;
  const latestStallLocalized = latestStall ? localizeStall(latestStall, t) : null;
  const selectedStallLocalized = selectedStall ? localizeStall(selectedStall, t) : null;
  const faultCount = shaderInventory.precisionFaults + (showSimControls && simulatePreflightFault ? 1 : 0);
  const notWiredLabel = t('launch.notWiredLabel');
  const sessionTag =
    telemetrySessionMode === 'live'
      ? t('deck.sessionLive')
      : telemetrySessionMode === 'last-run'
        ? lastRunAt
          ? t('deck.sessionLastRunAt', { time: lastRunAt })
          : t('deck.sessionLastRun')
        : telemetrySessionMode === 'simulated'
          ? t('deck.sessionSimulated')
          : t('deck.waitingForRuntime');

  return (
    <div className="kd-shell" dir={dir} lang={locale}>
      <header className={`kd-topbar ${isAlarm ? 'is-alarm' : ''}`}>
        <div className="kd-brand">
          <svg
            viewBox="0 0 128 128"
            width="28"
            height="28"
            aria-hidden="true"
            style={{ flexShrink: 0 }}
          >
            <rect x="4" y="4" width="120" height="120" rx="20" fill="#121417" stroke="#2A2F36" strokeWidth="4" />
            <path d="M 18 64 L 46 64 L 54 24 L 64 96 L 73 40 L 80 64 L 110 64" fill="none" stroke="#EF4444" strokeOpacity="0.34" strokeWidth="3" strokeDasharray="4 4" />
            <path d="M 32 94 L 32 34 L 45 34 L 83 78 L 83 34 L 96 34 L 96 94 L 83 94 L 45 50 L 45 94 Z" fill="#F3F4F6" />
            <line x1="18" y1="64" x2="110" y2="64" stroke="#0B0C0D" strokeWidth="10" strokeLinecap="round" />
            <line x1="18" y1="64" x2="110" y2="64" stroke="#F59E0B" strokeWidth="5" strokeLinecap="round" />
            <circle cx="18" cy="64" r="4" fill="#F59E0B" />
            <circle cx="110" cy="64" r="4" fill="#22C55E" />
          </svg>
          <span className="kd-brand-word">{t('topbar.brandWord')}</span>
          <span className="kd-brand-tag">{connectionBadge}</span>
        </div>

        <div className="kd-topbar-status">
          <div className="kd-detent-group" role="group" aria-label={t('topbar.operatingModeAria')}>
            <button
              type="button"
              className={`kd-detent-btn ${activeTab === 'deck' && deckMode === 'compact' ? 'is-active' : ''}`}
              onClick={() => {
                setDeckMode('compact');
                setActiveTab('deck');
              }}
            >
              {t('topbar.modeCompact')}
            </button>
            <button
              type="button"
              className={`kd-detent-btn ${activeTab === 'deck' && deckMode === 'pitwall' ? 'is-active' : ''}`}
              onClick={() => {
                setDeckMode('pitwall');
                setActiveTab('deck');
              }}
            >
              {t('topbar.modePitwall')}
            </button>
          </div>

          <div className="kd-status-item">
            <span
              className={`kd-lamp ${
                preflight.verdict === 'BLOCKED'
                  ? 'is-fault'
                  : preflight.verdict === 'CHECK'
                    ? 'is-live'
                    : ''
              }`}
            />
            <span>{t('topbar.preflightLabel')}</span>
            <span
              className={`kd-status-value ${
                preflight.verdict === 'BLOCKED'
                  ? 'is-red'
                  : preflight.verdict === 'CHECK'
                    ? 'is-amber'
                    : ''
              }`}
            >
              {formatVerdict(preflight.verdict, t)}
            </span>
          </div>

          <div className="kd-status-item">
            <span>{t('topbar.profileLabel')}</span>
            <span className="kd-status-value is-amber">{formatProfileName(activeProfile, t)}</span>
          </div>

          <LanguageSwitcher variant="topbar" />

          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className={`kd-key ${controls.topbarAction === 'stop-runtime' ? 'is-danger' : ''}`}
              disabled={controls.topbarAction === 'none'}
              onClick={() => executePrimaryAction(controls.topbarAction)}
            >
              {controlLabels.topbarLabel}
            </button>
            {controls.canResumeDeck && controls.canStop ? (
              <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                {t('topbar.launchStopRuntime')}
              </button>
            ) : null}
          </div>
        </div>
      </header>

      <aside className="kd-rail" aria-label={t('nav.ariaLabel')}>
        <nav className="kd-rail-nav">
          {(
            [
              ['deck', t('nav.deck'), <IconDeck key="i" />],
              ['controls', t('nav.controls'), <IconControls key="i" />],
              ['setup', t('nav.setup'), <IconSetup key="i" />],
              ['preflight', t('nav.preflight'), <IconPreflight key="i" />],
              ['profiles', t('nav.profiles'), <IconProfiles key="i" />],
              ['shaders', t('nav.shaders'), <IconShaders key="i" />],
              ['stalls', t('nav.stalls'), <IconStall key="i" />],
            ] as const
          ).map(([id, label, icon]) => (
            <button
              key={id}
              type="button"
              className={`kd-rail-btn ${activeTab === id ? 'is-active' : ''}`}
              onClick={() => setActiveTab(id)}
              title={label}
            >
              {icon}
              <span className="kd-rail-label">{label}</span>
            </button>
          ))}
        </nav>

        <div className="kd-rail-foot">
          <div className="kd-rail-brand-sub">{t('nav.schemaLabel')}</div>
          <div className="kd-rail-brand-sub">{t('nav.licenseLabel')}</div>
          <div style={{ position: 'relative', marginTop: 10, display: 'flex', flexDirection: 'column', gap: 6 }}>
            <button
              type="button"
              onClick={handleCheckUpdates}
              disabled={updateCheck.status === 'checking'}
              title={
                updateStatusText
                  ? t('nav.checkUpdatesStatusTitle', { status: updateErrorDetail ?? updateStatusText })
                  : t('nav.checkUpdatesTitle')
              }
              aria-label={
                updateStatusText
                  ? t('nav.checkUpdatesStatusAria', { status: updateStatusText })
                  : t('nav.checkUpdates')
              }
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                width: '100%',
                minWidth: 0,
                minHeight: 28,
                height: 'auto',
                padding: '4px 6px',
                background: 'transparent',
                border: 'var(--kd-rule)',
                borderInlineStart: `2px solid ${updateTone}`,
                color: 'var(--kd-text-mid)',
                fontSize: 'var(--kd-t-label)',
                fontWeight: 600,
                lineHeight: 1.25,
                textAlign: 'start',
                cursor: updateCheck.status === 'checking' ? 'progress' : 'pointer',
                whiteSpace: 'normal',
                overflow: 'hidden',
              }}
            >
              <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" style={{ flex: '0 0 12px', color: updateTone }}>
                <path d="M10 2.5V5H7.5M2 9.5V7h2.5" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="square" />
                <path d="M9.6 5A3.8 3.8 0 0 0 2.7 4M2.4 7a3.8 3.8 0 0 0 6.9 1" fill="none" stroke="currentColor" strokeWidth="1.4" />
              </svg>
              <span className="kd-rail-label">{t('nav.checkUpdates')}</span>
            </button>
            {updateStatusText && (
              <div
                aria-live="polite"
                style={
                  railCollapsed
                    ? {
                        // Collapsed 64px rail: float the status just beyond the rail, no reflow.
                        position: 'absolute',
                        insetInlineStart: 'calc(100% + 28px)',
                        bottom: 0,
                        zIndex: 20,
                        display: 'flex',
                        flexWrap: 'wrap',
                        alignItems: 'center',
                        gap: 10,
                        maxWidth: 280,
                        padding: '5px 10px',
                        whiteSpace: 'normal',
                        background: 'var(--kd-asphalt-950)',
                        border: 'var(--kd-rule)',
                        borderInlineStart: `2px solid ${updateTone}`,
                        color: updateTone,
                        fontSize: 'var(--kd-t-label)',
                        lineHeight: 1.3,
                      }
                    : { display: 'flex', flexDirection: 'column', gap: 6, color: updateTone, lineHeight: 1.3 }
                }
              >
                <span>{updateStatusText}</span>
                {updateCheck.status === 'update-available' && (
                  <a
                    href={updateCheck.releaseUrl || RELEASES_PAGE_URL}
                    target="_blank"
                    rel="noopener noreferrer"
                    title={t('nav.openReleasesTitle', { version: updateCheck.latestVersion })}
                    style={{ color: 'var(--kd-kerosene)', fontWeight: 600, textDecoration: 'none', whiteSpace: 'nowrap' }}
                  >
                    {(() => {
                      const label = t('nav.openReleases');
                      if (label.startsWith('↗')) {
                        return (
                          <>
                            <span className="kd-arrow-ext" aria-hidden="true">↗</span>
                            {label.slice(1)}
                          </>
                        );
                      }
                      return label;
                    })()}
                  </a>
                )}
              </div>
            )}
          </div>
        </div>
      </aside>

      <main className="kd-main">
        <div
          className="kd-panel"
          aria-label={t('launch.panelAria')}
          style={{
            borderColor: launchError || runtimeStatusIsError
              ? 'var(--kd-flag-red)'
              : runtimeRunning
                ? 'var(--kd-kerosene)'
                : undefined,
          }}
        >
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', flexWrap: 'wrap', justifyContent: 'space-between', alignItems: 'center', gap: 16 }}>
              <div style={{ minWidth: 0 }}>
                <div className="kd-label">{t('launch.titleToRun')}</div>
                <div
                  style={{ fontSize: 13, color: titleExe ? 'var(--kd-text-hi)' : 'var(--kd-text-mid)', overflowWrap: 'anywhere' }}
                >
                  {titleExe ? <bdi dir="ltr">{titleExe}</bdi> : t('launch.noTitlePicked')}
                </div>
                <div className="kd-subtitle" style={{ marginTop: 4 }}>
                  {launchState === 'hidden-gaming'
                    ? t('launch.hiddenGamingCollecting', { status: runtimeStatusText })
                    : runtimeStatusText}
                </div>
              </div>
              <div style={{ display: 'flex', flexWrap: 'wrap', gap: 8, flexShrink: 0 }}>
                <button
                  type="button"
                  className="kd-key is-muted"
                  disabled={runtimeRunning || launchState === 'launching'}
                  onClick={() => void handlePickTitle()}
                >
                  {titleExe ? t('launch.changeTitle') : t('launch.pickTitle')}
                </button>
                {runtimeRunning ? (
                  <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                    {t('launch.stopRuntime')}
                  </button>
                ) : null}
                {launchState === 'hidden-gaming' ? (
                  <button type="button" className="kd-key" onClick={handleResumeDeck}>
                    {t('launch.resumeDeck')}
                  </button>
                ) : null}
              </div>
            </div>
            <DeviceBadge badge={deviceBadge} onOpenControls={() => setActiveTab('controls')} />
            {launchError ? (
              <div role="alert" style={{ color: 'var(--kd-flag-red)', fontSize: 13 }}>
                {tBackend(launchError)}
              </div>
            ) : null}
            {telemetryError ? (
              <div role="alert" style={{ color: 'var(--kd-flag-red)', fontSize: 13 }}>
                {t('launch.telemetryFeedError', { error: tBackend(telemetryError) })}
              </div>
            ) : null}
            {launchWarnings.length > 0 ? (
              <div style={{ fontSize: 13, color: 'var(--kd-kerosene)' }}>
                <div className="kd-label">{t('launch.notSentHeading')}</div>
                {launchWarnings.map((w) => (
                  <div key={w}>{tBackend(w)}</div>
                ))}
              </div>
            ) : null}
            {runtimeStatus && !runtimeStatus.running && runtimeStatus.log_tail.length > 0 ? (
              <div>
                <div className="kd-label">
                  {t('launch.runtimeOutputHeading', { logPath: runtimeStatus.log_path })}
                </div>
                <pre
                  dir="ltr"
                  style={{
                    margin: 0,
                    border: 'var(--kd-rule)',
                    backgroundColor: 'var(--kd-asphalt-950)',
                    padding: 10,
                    fontSize: 12,
                    color: 'var(--kd-text-mid)',
                    whiteSpace: 'pre-wrap',
                    maxHeight: 180,
                    overflow: 'auto',
                  }}
                >
                  {runtimeStatus.log_tail.join('\n')}
                </pre>
              </div>
            ) : null}
          </div>
        </div>

        {deckMode === 'compact' && activeTab === 'deck' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('deck.compactTitle')}</h1>
                <p className="kd-subtitle">{t('deck.compactSubtitle')}</p>
              </div>
              <button type="button" className="kd-key is-muted" onClick={() => setDeckMode('pitwall')}>
                {t('deck.openPitwall')}
              </button>
            </div>

            {hardwareChangedBanner}

            <div className="kd-hero-strip">
              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.heroPreflightLabel')}</span>
                <div className={`kd-verdict-word ${verdictColorClass}`} style={{ marginTop: 12 }}>
                  {probePending ? t('preflight.verdictChecking') : formatVerdict(preflight.verdict, t)}
                </div>
                <span className="kd-metric-foot">
                  {probePending
                    ? t('preflight.checkingHostEnvironment')
                    : shaderInventory.totalShaders === 0
                      ? `No replacement shaders ship · every program runs as translated · ${faultCount} ${faultCount === 1 ? 'fault' : 'faults'}`
                      : t(
                          faultCount === 1
                            ? 'deck.heroBundledShadersFootSingular'
                            : 'deck.heroBundledShadersFootPlural',
                          {
                            total: shaderInventory.totalShaders,
                            verified: shaderBreakdown.verified,
                            faults: faultCount,
                          }
                        )}
                </span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.heroTargetPacingLabel')}</span>
                <div className="kd-metric-num is-amber">
                  {t('deck.heroTargetFpsValue', { fps: activeProfile.targetFps })}
                </div>
                <span className="kd-metric-foot">
                  {t('deck.heroTargetBudgetFoot', { ms: activeProfile.targetFrameMs })}
                </span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.hero1PctLowLabel')}</span>
                <div className="kd-metric-num">{formatMetricFps(latest?.fps_1pct_low)}</div>
                <span className="kd-metric-foot">{latest ? sessionTag : t('deck.waitingForRuntime')}</span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.heroCommitBudgetLabel')}</span>
                <div className="kd-metric-num">{commitReadout.value}</div>
                <span className="kd-metric-foot">{commitReadout.foot}</span>
              </div>
            </div>

            <div className="kd-panel">
              <div className="kd-panel-head">
                <div>
                  <h2 className="kd-panel-title">{t('deck.quickProfileTitle')}</h2>
                  <div className="kd-subtitle">
                    {t('deck.quickProfileSubtitle', {
                      notWiredLabel,
                      unwiredLabels: unwiredProfileLabels,
                    })}
                  </div>
                </div>
                <div className="kd-row-actions">
                  <button type="button" className="kd-key" onClick={openAutoDetect}>
                    {t('deck.detectMyHardware')}
                  </button>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('profiles')}>
                    {t('deck.allSettings')}
                  </button>
                </div>
              </div>
              <div className="kd-panel-body" style={{ display: 'flex', justifyContent: 'space-between', flexWrap: 'wrap', gap: 16, alignItems: 'center' }}>
                <div className="kd-detent-group">
                  {STOCK_PROFILES.map((p) => (
                    <button
                      key={p.id}
                      type="button"
                      className={`kd-detent-btn ${activeProfile.id === p.id ? 'is-active' : ''}`}
                      onClick={() => applyProfileSafely(p)}
                    >
                      {formatProfileName(p, t)}
                    </button>
                  ))}
                </div>
                <div style={{ display: 'flex', gap: 8 }}>
                  <button
                    type="button"
                    className={`kd-key ${controls.compactAction === 'stop-runtime' ? 'is-danger' : ''}`}
                    disabled={controls.compactAction === 'none'}
                    onClick={() => executePrimaryAction(controls.compactAction)}
                  >
                    {controlLabels.compactLabel}
                  </button>
                  {controls.compactAction === 'inspect-block' && controls.canStop ? (
                    <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                      {t('topbar.launchStopRuntime')}
                    </button>
                  ) : null}
                  {controls.compactAction === 'stop-runtime' && controls.canResumeDeck ? (
                    <button type="button" className="kd-key is-muted" onClick={handleResumeDeck}>
                      {t('launch.resumeDeck')}
                    </button>
                  ) : null}
                </div>
              </div>
            </div>

            <OverlayQuickPicker
              choice={overlayChoice}
              onChange={setOverlayChoice}
              onOpenAll={() => setActiveTab('profiles')}
            />

            {shouldShowCompactPrewarm(prewarmStatus) && (
              <div className="kd-prewarm-strip">
                <PrewarmControl
                  variant="compact"
                  status={prewarmStatus}
                  gameRunning={runtimeRunning}
                  desktop={isLiveDesktop}
                  onStart={() => void handleStartPrewarm()}
                  onStop={() => void handleStopPrewarm()}
                  error={prewarmError}
                />
              </div>
            )}

            <div className="kd-bay">
              <div className="kd-panel">
                <div className="kd-panel-head">
                  <h2 className="kd-panel-title">{t('deck.hwProfileTitle')}</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('setup')}>
                    {t('deck.guidedSetup')}
                  </button>
                </div>
                <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
                  <div className="kd-subtitle">{t('deck.hwVendorNote', { notWiredLabel })}</div>
                  <div className="kd-detent-group" role="group" aria-label={t('deck.hwSelectorAria')}>
                    {(
                      [
                        ['nvidia-rtx', t('deck.vendorNvidiaShort')],
                        ['amd-rdna', t('deck.vendorAmdShort')],
                        ['intel-arc', t('deck.vendorIntelShort')],
                      ] as const
                    ).map(([id, label]) => (
                      <button
                        key={id}
                        type="button"
                        className={`kd-detent-btn ${hardwareTier === id ? 'is-active' : ''}`}
                        onClick={() => handleHardwareChange(id)}
                      >
                        {label}
                      </button>
                    ))}
                  </div>
                  <div className="kd-subtitle">
                    {t('deck.activeUpscalerLabel')}{' '}
                    <strong>
                      <bdi dir="ltr">{activeProfile.upscalerMode}</bdi>
                    </strong>{' '}
                    · {t('deck.activePresentLabel')}{' '}
                    <strong>
                      <bdi dir="ltr">{activeProfile.presentMode}</bdi>
                    </strong>{' '}
                    ·{' '}
                    {activeLaunchVars.length > 0 ? (
                      t('deck.sentAsVars', {
                        vars: activeLaunchVars.map(([k, v]) => `${k}=${v}`).join(', '),
                      })
                    ) : (
                      t('deck.notSentVars', { notWiredLabel })
                    )}
                    {activeProfile.telemetryPauseWhenHidden ? ` · ${t('deck.graphsPauseNote')}` : ''}
                  </div>
                </div>
              </div>

              <div className="kd-panel">
                <div className="kd-panel-head">
                  <h2 className="kd-panel-title">{t('deck.pacingSummaryTitle')}</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('stalls')}>
                    {t('deck.stallsButton', { count: sim.stalls.length })}
                  </button>
                </div>
                <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {latest ? (
                    <>
                      <div className="kd-label">{sessionTag}</div>
                      <div style={{ fontWeight: 600, fontVariantNumeric: 'tabular-nums' }}>
                        {t('deck.pacingSummaryMetricsFormatted', {
                          mean: formatMetricMsLocalized(heroAvgMs, 1, t),
                          low1: formatMetricFps(latest.fps_1pct_low),
                          low01: formatMetricFps(latest.fps_01pct_low),
                        })}
                      </div>
                      <div className="kd-subtitle">
                        {latestStall && latestStallLocalized
                          ? t('deck.latestIncident', {
                              id: latestStall.incident_id,
                              duration: latestStall.duration_ms,
                              summary: latestStallLocalized.summary,
                            })
                          : t('deck.zeroStallsSession')}
                      </div>
                    </>
                  ) : (
                    <>
                      <div style={{ fontWeight: 600 }}>{t('deck.waitingForRuntime')}</div>
                      <div className="kd-subtitle">{t('deck.zeroFramesCaptured')}</div>
                    </>
                  )}
                </div>
              </div>
            </div>
          </section>
        )}

        {deckMode === 'pitwall' && activeTab === 'deck' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('deck.pitwallTitle')}</h1>
                <p className="kd-subtitle">
                  {isLiveDesktop
                    ? t('deck.pitwallSubtitleLive', { session: sessionTag })
                    : t('deck.pitwallSubtitlePreview')}
                </p>
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => setPersistenceMode((v) => !v)}
                >
                  {persistenceMode ? t('deck.persistenceOn') : t('deck.persistenceOff')}
                </button>
                <button type="button" className="kd-key is-muted" onClick={() => setManualPaused((p) => !p)}>
                  {manualPaused ? t('deck.resumeStreamPlain') : t('deck.pauseStream')}
                </button>
                {showSimControls ? (
                  <button
                    type="button"
                    className="kd-key"
                    onClick={() => handleInject('gpu')}
                    disabled={injectDisabledReason !== null}
                    title={injectDisabledReason ?? undefined}
                  >
                    {t('deck.testStallFlag')}
                  </button>
                ) : null}
              </div>
            </div>

            <div className="kd-hero-strip">
              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.meanFrameTimeLabel')}</span>
                <div className="kd-hero-num-row">
                  <span
                    className={`kd-hero-num ${
                      heroAvgMs !== null && heroAvgMs > activeProfile.targetFrameMs * 1.15 ? 'is-fault' : ''
                    }`}
                  >
                    {heroAvgMs !== null ? heroAvgMs.toFixed(1) : '—'}
                  </span>
                  {heroAvgMs !== null ? <span className="kd-hero-unit">{t('deck.unitMs')}</span> : null}
                </div>
                <span className="kd-metric-foot">
                  {latest
                    ? t('deck.instantAndTargetFoot', {
                        fps: formatMetricFps(latest.fps_instant),
                        targetMs: activeProfile.targetFrameMs,
                      })
                    : t('deck.waitingAndTargetFoot', { targetMs: activeProfile.targetFrameMs })}
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.lowsLabel')}</span>
                <div className="kd-metric-num is-amber">{formatMetricFps(latest?.fps_1pct_low)}</div>
                <span className="kd-metric-foot">
                  {latest
                    ? t('deck.lowsFootFormatted', {
                        low01: formatMetricFps(latest.fps_01pct_low),
                        jitter: formatMetricMsLocalized(latest.pacing_jitter_ms, 2, t),
                      })
                    : t('deck.waitingForRuntime')}
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.vramBudgetLabel')}</span>
                <div className="kd-metric-num" style={{ direction: dir }}>
                  <bdi dir="ltr">{vramReadout.primary}</bdi>
                  {vramReadout.unit ? (
                    <span className="kd-metric-unit" style={{ fontSize: 18, fontWeight: 300, color: 'var(--kd-text-mid)' }}>
                      {' '}{vramReadout.unit}
                    </span>
                  ) : null}
                </div>
                {vramReadout.foot ? (
                  <span className="kd-metric-foot">{vramReadout.foot}</span>
                ) : (
                  <div className="kd-bar-track" style={{ marginTop: 10 }}>
                    <div
                      className={`kd-bar-fill ${vramReadout.overTarget ? 'is-red' : 'is-green'}`}
                      style={{ width: `${vramReadout.barPercent}%` }}
                    />
                  </div>
                )}
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">{t('deck.windowsCommitBudgetLabel')}</span>
                <div className={`kd-metric-num ${commitReadout.red ? 'is-red' : ''}`} style={{ direction: dir }}>
                  <bdi dir="ltr">{commitReadout.value}</bdi>
                </div>
                <span className="kd-metric-foot">{commitReadout.foot}</span>
                {commitReadout.barPercent > 0 ? (
                  <div className="kd-bar-track" style={{ marginTop: 10 }}>
                    <div
                      className={`kd-bar-fill ${commitReadout.red ? 'is-red' : ''}`}
                      style={{ width: `${commitReadout.barPercent}%` }}
                    />
                  </div>
                ) : null}
              </div>
            </div>

            <div className="kd-bay">
              <div className="kd-panel">
                <div className="kd-panel-head">
                  <h2 className="kd-panel-title">{t('deck.scopePanelTitle')}</h2>
                  <span className="kd-label">
                    {latest
                      ? latest.shaders_compiled_total > 0
                        ? t('deck.scopeShadersCountSession', {
                            compiled: latest.shaders_compiled_total,
                            queue: latest.shader_queue_depth > 0 ? latest.shader_queue_depth : '—',
                            session: sessionTag,
                          })
                        : t('deck.scopeQueueSession', {
                            queue: latest.shader_queue_depth > 0 ? latest.shader_queue_depth : '—',
                            session: sessionTag,
                          })
                      : t('deck.waitingForRuntime')}
                  </span>
                </div>
                <TelemetryOscilloscope
                  samples={sim.samples}
                  targetFrameMs={activeProfile.targetFrameMs}
                  selectedFrameIndex={selectedFrameIndex}
                  persistenceMode={persistenceMode}
                  onSelectFrameIndex={setSelectedFrameIndex}
                  onSelectStall={(stall) => {
                    setSelectedStall(stall);
                    setSelectedFrameIndex(stall.frame_index);
                  }}
                />
              </div>

              <div className="kd-panel">
                <div className={`kd-panel-head ${sim.stalls.length > 0 ? 'is-alarm' : ''}`}>
                  <h2 className="kd-panel-title">{t('deck.stallFeedTitle')}</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('stalls')}>
                    {t('deck.openFullDiagnostics', { count: sim.stalls.length })}
                  </button>
                </div>
                {selectedStall && selectedStallLocalized && (
                  <div
                    style={{
                      padding: '12px 16px',
                      borderBottom: 'var(--kd-rule)',
                      backgroundColor: 'var(--kd-kerosene-wash)',
                    }}
                  >
                    <div className="kd-label" style={{ color: 'var(--kd-kerosene)' }}>
                      {t('deck.cursorLockedOn', {
                        id: selectedStall.incident_id,
                        duration: selectedStall.duration_ms,
                      })}
                    </div>
                    <div style={{ marginTop: 4, fontSize: 14 }}>{selectedStallLocalized.summary}</div>
                    <div className="kd-subtitle" style={{ marginTop: 4 }}>
                      {t('deck.stallFixPrefix', { remediation: selectedStallLocalized.remediation })}
                    </div>
                  </div>
                )}
                <div>
                  {sim.stalls.length === 0 ? (
                    <div className="kd-panel-body">
                      <div className="kd-subtitle">
                        {latest ? t('deck.zeroStallsSession') : t('deck.waitingForRuntimePeriod')}
                      </div>
                    </div>
                  ) : (
                    sim.stalls.slice(0, 5).map((stall) => {
                      const localized = localizeStall(stall, t);
                      return (
                        <div
                          key={stall.incident_id}
                          className="kd-check-row"
                          style={{ cursor: 'pointer', gridTemplateColumns: '10px 76px minmax(0, 1fr)' }}
                          onClick={() => {
                            setSelectedStall(stall);
                            setSelectedFrameIndex(stall.frame_index);
                          }}
                        >
                          <span className="kd-lamp is-fault" />
                          <strong style={{ color: 'var(--kd-flag-red)', fontVariantNumeric: 'tabular-nums' }}>
                            <bdi dir="ltr">
                              {stall.duration_ms} {t('deck.unitMs')}
                            </bdi>
                          </strong>
                          <div>
                            <div style={{ fontWeight: 600 }}>
                              <bdi dir="ltr">{stall.incident_id}</bdi>
                            </div>
                            <div className="kd-subtitle">{localized.summary}</div>
                          </div>
                        </div>
                      );
                    })
                  )}
                </div>
              </div>
            </div>
          </section>
        )}

        {activeTab === 'controls' && (
          <ControlsTab
            keymapState={keymapView}
            detectedFamily={detectedInputFamily ?? undefined}
            onSelectPromptProfile={handleSelectPromptProfile}
            onPatchKeymap={handlePatchKeymap}
            onResetKeymap={handleResetKeymap}
            liveInputTest={isLiveDesktop}
          />
        )}

        {activeTab === 'setup' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('quickGuide.pageTitle')}</h1>
                <p className="kd-subtitle">{t('quickGuide.pageSubtitle')}</p>
              </div>
            </div>
            <QuickGuidePanel
              nvidiaStatus={getNvidiaFrameGenStatus}
              variant="page"
              isLiveDesktop={isLiveDesktop}
              paused={hiddenPaused || launchState === 'hidden-gaming'}
              hostProbe={hostProbe}
              currentSettings={{ profile: activeProfile, overrides: settingsOverrides }}
              touchedSettings={touchedSettings}
              hardwareTier={hardwareTier}
              titleExe={titleExe}
              preflightVerdict={preflight.verdict}
              preflightChecks={preflight.checks}
              onRunProbe={runRealHostProbe}
              onApplyAutoDetect={applyAutoDetectResult}
              onPickTitle={handlePickTitle}
              onRunPreflight={runRealHostProbe}
              onOpenPreflightTab={() => setActiveTab('preflight')}
              onOpenAllSettingsTab={() => setActiveTab('profiles')}
              onOpenControlsTab={() => setActiveTab('controls')}
              onOpenCompactPlay={() => {
                setDeckMode('compact');
                setActiveTab('deck');
              }}
              onOpenPitWall={() => {
                setDeckMode('pitwall');
                setActiveTab('deck');
              }}
            />
          </section>
        )}

        {activeTab === 'preflight' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('preflight.pageTitle')}</h1>
                <p className="kd-subtitle">{t('preflight.pageSubtitle')}</p>
              </div>
            </div>
            <PreflightPanel
              verdict={preflight.verdict}
              checks={preflight.checks}
              simulateFault={showSimControls ? simulatePreflightFault : false}
              onToggleSimulateFault={
                showSimControls ? () => setSimulatePreflightFault((v) => !v) : undefined
              }
              onRerunPreflight={runRealHostProbe}
              onAction={handlePreflightAction}
              probePending={probePending}
              lastCheckedLabel={lastPreflightAt}
            />
          </section>
        )}

        {activeTab === 'profiles' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('profiles.pageTitle')}</h1>
                <p className="kd-subtitle">{t('profiles.pageSubtitle')}</p>
              </div>
            </div>
            {hardwareChangedBanner}
            <AutoDetectPanel
              current={{ profile: activeProfile, overrides: settingsOverrides }}
              touched={touchedSettings}
              vendor={hardwareTier}
              autoStart={autoDetectStart}
              detectProbe={probeHostEnvironment}
              nvidiaStatus={getNvidiaFrameGenStatus}
              getNvidiaFiles={isTauriDesktop() ? getNvidiaFrameGenFiles : undefined}
              onDetected={(probe) => {
                setAutoDetectStart(false);
                if (probe) {
                  recordDetectedHardware(probe);
                }
              }}
              onApply={(result) => applyAutoDetectResult(result)}
            />
            <ProfilesPanel
              prewarmStatus={prewarmStatus}
              gameRunning={runtimeRunning}
              onStartPrewarm={() => void handleStartPrewarm()}
              onStopPrewarm={() => void handleStopPrewarm()}
              onRefreshPrewarm={refreshPrewarm}
              prewarmError={prewarmError}
              activeProfile={activeProfile}
              hardwareTier={hardwareTier}
              overrides={settingsOverrides}
              touched={touchedSettings}
              autoDetectRecommended={recommendForHost(hostProbe, { t })}
              onResetSettingsTab={(tab: SettingsTabId) => {
                const rec = recommendForHost(hostProbe, { t });
                const next = resetSettingsTabToAutoDetect(
                  tab,
                  activeProfile,
                  settingsOverrides,
                  touchedSettings,
                  rec,
                  hardwareTier
                );
                setSettingsOverrides(next.overrides);
                setTouchedSettings(next.touched);
                applyProfileSafely(next.profile);
                if (next.resetInputMode && !inputModeReadOnly) {
                  handleChangeInputMode(INPUT_MODE_DEFAULT);
                }
              }}
              onOpenControlsTab={() => setActiveTab('controls')}
              inputMode={inputMode}
              inputModeReadOnly={inputModeReadOnly}
              inputModePath={inputModePath}
              inputModeError={inputModeError}
              onChangeInputMode={handleChangeInputMode}
              overlay={overlayChoice}
              onChangeOverlay={setOverlayChoice}
              onChangeOverrides={(next) => {
                setTouchedSettings((prev) =>
                  markTouched(prev, { profile: activeProfile, overrides: settingsOverrides }, { profile: activeProfile, overrides: next })
                );
                setSettingsOverrides(next);
              }}
              onSelectHardwareTier={handleHardwareChange}
              onChangeProfile={(p) => {
                // Compare what will really be kept (clamped to the card), so a preset whose
                // DLSS the card cannot run does not mark rows hand-set that did not change.
                const safe = clampProfileForHardware(p, hardwareTier);
                setTouchedSettings((prev) =>
                  markTouched(prev, { profile: activeProfile, overrides: settingsOverrides }, { profile: safe, overrides: settingsOverrides })
                );
                applyProfileSafely(safe);
              }}
              onRevertStock={() => {
                const reverted = revertedChoices();
                setSettingsOverrides(reverted.overrides);
                setTouchedSettings(reverted.touched);
                setOverlayChoice(reverted.overlay);
                applyProfileSafely(reverted.profile);
              }}
              onCacheReset={() => {
                void clearDerivedShaderCache().then((msg) => {
                  setCacheResetMessage(msg);
                  refreshPrewarm();
                });
              }}
              cacheResetMessage={cacheResetMessage}
            />
          </section>
        )}

        {activeTab === 'shaders' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('shaders.pageTitle')}</h1>
                <p className="kd-subtitle">
                  {shaderInventory.totalShaders === 0
                    ? `${t('shaders.pageSubtitle')} ${NO_REPLACEMENT_SHADERS_LABEL}`
                    : t('shaders.pageSubtitle')}
                </p>
              </div>
            </div>
            <ShaderInspectorPanel inventory={shaderInventory} />
          </section>
        )}

        {activeTab === 'stalls' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">{t('stalls.pageTitle')}</h1>
                <p className="kd-subtitle">{t('stalls.pageSubtitle')}</p>
              </div>
            </div>
            <StallDiagnosticsPanel
              stalls={sim.stalls}
              selectedStall={selectedStall}
              onSelectStall={(s) => {
                setSelectedStall(s);
                setSelectedFrameIndex(s.frame_index);
              }}
              onInjectStall={showSimControls ? handleInject : undefined}
              injectDisabledReason={injectDisabledReason}
            />
          </section>
        )}
      </main>

      {showWelcomeGuide && (
        <QuickGuidePanel
          nvidiaStatus={getNvidiaFrameGenStatus}
          variant="modal"
          isLiveDesktop={isLiveDesktop}
          paused={hiddenPaused || launchState === 'hidden-gaming'}
          hostProbe={hostProbe}
          currentSettings={{ profile: activeProfile, overrides: settingsOverrides }}
          touchedSettings={touchedSettings}
          hardwareTier={hardwareTier}
          titleExe={titleExe}
          preflightVerdict={preflight.verdict}
          preflightChecks={preflight.checks}
          onRunProbe={runRealHostProbe}
          onApplyAutoDetect={applyAutoDetectResult}
          onPickTitle={handlePickTitle}
          onRunPreflight={runRealHostProbe}
          onOpenPreflightTab={() => setActiveTab('preflight')}
          onOpenAllSettingsTab={() => setActiveTab('profiles')}
          onOpenControlsTab={() => setActiveTab('controls')}
          onOpenCompactPlay={() => {
            setDeckMode('compact');
            setActiveTab('deck');
          }}
          onOpenPitWall={() => {
            setDeckMode('pitwall');
            setActiveTab('deck');
          }}
          onDismiss={dismissWelcomeGuide}
        />
      )}
    </div>
  );
}
