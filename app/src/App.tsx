import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import rawShaderInventory from './data/shaderInventory.json';
import {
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
  getRuntimeStatusResult,
  isTauriDesktop,
  launchRuntime,
  getNvidiaFrameGenStatus,
  getNvidiaFrameGenFiles,
  getPrewarmStatus,
  startPrewarm,
  stopPrewarm,
  persistTuningProfile,
  pickTitleExeResult,
  probeHostEnvironment,
  probeHostEnvironmentResult,
  readStallFeed,
  readTelemetryFeed,
  stopRuntimeResult,
  type HostProbeReport,
} from './services/tauriBridge';
import { shouldShowCompactPrewarm, type PrewarmStatus } from './contracts/prewarm';
import { PrewarmControl } from './components/PrewarmControl';
import {
  deckLaunchRequest,
  describeCommit,
  describeRuntimeStatus,
  executeUserStop,
  isRuntimeErrorStatus,
  launchSettingsFor,
  listUnwiredProfileFields,
  NOT_WIRED_LABEL,
  planRuntimeEnv,
  resolvePrimaryControls,
  validateTitleExePath,
  type PrimaryControlAction,
  type RuntimeProcessStatus,
} from './contracts/launch';
import { formatMetricFps, formatMetricMs, formatVramReadout } from './contracts/runtimeFeed';

const TITLE_EXE_STORAGE_KEY = 'nohitch.titleExe';
import { TelemetryOscilloscope } from './components/TelemetryOscilloscope';
import { PreflightPanel } from './components/PreflightPanel';
import { ProfilesPanel } from './components/ProfilesPanel';
import {
  choicesToSave,
  loadDeckChoices,
  openingOverlay,
  revertedChoices,
  saveDeckChoices,
  type DeckChoices,
  type DeckOwnChoices,
} from './contracts/deckChoices';
import type { OverlayChoice } from './contracts/overlay';
import { OverlayQuickPicker } from './components/OverlaySection';
import { hardwareFingerprint as fingerprintOf, markTouched, type LaunchSettingId } from './contracts/settingOrigins';
import { hardwareChanged, type ApplyResult } from './contracts/setupSheet';
import { markQuickGuideSeen, shouldAutoOpenQuickGuide } from './contracts/quickGuide';
import { AutoDetectPanel } from './components/AutoDetectPanel';
import { ControlsList } from './components/ControlsList';
import { ShaderInspectorPanel } from './components/ShaderInspectorPanel';
import { StallDiagnosticsPanel } from './components/StallDiagnosticsPanel';
import { QuickGuidePanel } from './components/QuickGuidePanel';
import { IconDeck, IconPreflight, IconProfiles, IconSetup, IconShaders, IconStall } from './components/Icons';
import { CURRENT_APP_VERSION, RELEASES_PAGE_URL, checkForUpdates, type UpdateCheckResult } from './services/updateCheck';

type NavTab = 'deck' | 'setup' | 'preflight' | 'profiles' | 'shaders' | 'stalls';
type DeckMode = 'compact' | 'pitwall';

const shaderInventory = rawShaderInventory as ShaderInventory;
const shaderBreakdown = {
  verified: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'verified').length,
  guarded: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'guarded').length,
  standard: shaderInventory.items.filter((i) => i.precisionGuardStatus === 'standard').length,
};
/** Settings a preset changes that the Runtime does not read. */
const unwiredProfileLabels = listUnwiredProfileFields()
  .map((f) => f.label)
  .join(', ');

/** The user's saved Deck choices, read once when the Deck opens. */
function readSavedChoices(): DeckChoices | null {
  try {
    return loadDeckChoices(window.localStorage);
  } catch {
    return null;
  }
}

export function App() {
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
  const [activeTab, setActiveTab] = useState<NavTab>('deck');
  const [hardwareTier, setHardwareTier] = useState<HardwareVendor>(savedChoices?.hardwareTier ?? 'nvidia-rtx');
  const [activeProfile, setActiveProfile] = useState<TuningProfile>(() =>
    savedChoices
      ? clampProfileForHardware(savedChoices.profile, savedChoices.hardwareTier)
      : { ...STOCK_PROFILES[1] }
  );
  const [settingsOverrides, setSettingsOverrides] = useState<Record<string, string>>(savedChoices?.overrides ?? {});
  // Launch settings the user set by hand (Auto-Detect leaves them unticked) and the hardware
  // fingerprint of the last Auto-Detect.
  const [touchedSettings, setTouchedSettings] = useState<LaunchSettingId[]>(savedChoices?.touched ?? []);
  const [hardwareFingerprint, setHardwareFingerprint] = useState<string | null>(
    savedChoices?.hardwareFingerprint ?? null
  );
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
          <h2 className="kd-panel-title">Your hardware changed since the last Auto-Detect</h2>
          <div className="kd-subtitle">
            Review the recommendations for this PC. Nothing changes until you apply them.
          </div>
        </div>
        <button type="button" className="kd-key" onClick={openAutoDetect}>
          Review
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
  const [lastPreflightAt, setLastPreflightAt] = useState(
    isLiveDesktop ? 'Checking host…' : 'Browser preview (not probed)'
  );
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
        setLastPreflightAt(`${new Date().toLocaleTimeString()} (host probe failed: ${error})`);
        return;
      }
      setHostProbe(report);
      setPreflightRunCount((c) => c + 1);
      if (report) {
        setLastPreflightAt(
          `${new Date().toLocaleTimeString()} (${report.adapter_name}, ${report.cpu_logical_cores} logical cores)`
        );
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
          if (res.resetSelectedStall) setSelectedStall(null);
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
        setTick((t) => (t + 1) % 1_000_000);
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

  const recordDetectedHardware = (probe: Parameters<typeof fingerprintOf>[0]) => {
    setHardwareFingerprint(fingerprintOf(probe));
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

  const runProbeAndRecord = async (): Promise<HostProbeReport | null> => {
    const report = await probeHostEnvironment();
    setHostProbe(report);
    setPreflightRunCount((c) => c + 1);
    setLastPreflightAt(
      report
        ? `${new Date().toLocaleTimeString()} (${report.adapter_name}, ${report.cpu_logical_cores} logical cores)`
        : `${new Date().toLocaleTimeString()} (browser preview)`
    );
    if (report) {
      recordDetectedHardware(report);
    }
    return report;
  };

  // Runs host probe for Preflight Health only (never overwrites last Auto-Detect hardwareFingerprint).
  const runRealHostProbe = async (): Promise<HostProbeReport | null> => {
    if (!isLiveDesktop) {
      setPreflightRunCount((c) => c + 1);
      setLastPreflightAt(`${new Date().toLocaleTimeString()} (browser preview)`);
      return null;
    }
    setProbePending(true);
    setProbeError(null);
    const { report, error } = await probeHostEnvironmentResult();
    setProbePending(false);
    setPreflightRunCount((c) => c + 1);
    if (error) {
      setProbeError(error);
      setLastPreflightAt(`${new Date().toLocaleTimeString()} (host probe failed: ${error})`);
      return null;
    }
    setHostProbe(report);
    setLastPreflightAt(
      report
        ? `${new Date().toLocaleTimeString()} (${report.adapter_name}, ${report.cpu_logical_cores} logical cores)`
        : `${new Date().toLocaleTimeString()} (host probe returned no report)`
    );
    return report;
  };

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
    ]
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
      default:
        runRealHostProbe();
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

  const handleInject = (kind: 'gpu' | 'shader' | 'commit' | 'sleep') => {
    if (isLiveDesktop || !showSimControls || !simRef.current) return;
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
    setTick((t) => t + 1);
  };

  const handleCheckUpdates = async () => {
    if (updateCheck.status === 'checking') return;
    setUpdateCheck({ status: 'checking' });
    setUpdateCheck(await checkForUpdates());
  };

  const updateStatusText =
    updateCheck.status === 'checking'
      ? 'Checking…'
      : updateCheck.status === 'up-to-date'
        ? `Up to date (v${CURRENT_APP_VERSION})`
        : updateCheck.status === 'update-available'
          ? `Update v${updateCheck.latestVersion} available`
          : updateCheck.status === 'error'
            ? 'Offline / check failed'
            : null;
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

  const connectionBadge = describeConnectionBadge({
    isDesktop: isLiveDesktop,
    liveRuntimeConnected,
    runtimeRunning,
    launchState,
  });
  const commitReadout = latest
    ? describeCommit(latest)
    : { value: '—', foot: 'Waiting for game runtime', barPercent: 0, red: false };
  const vramReadout = formatVramReadout(latest);
  const userStopped = stoppedByUser || stopRequestedRef.current;
  const runtimeStatusIsError = isRuntimeErrorStatus(runtimeStatus, { stoppedByUser: userStopped });
  const sessionTag =
    telemetrySessionMode === 'live'
      ? 'Live session'
      : telemetrySessionMode === 'last-run'
        ? lastRunAt
          ? `Last run (idle · ${lastRunAt})`
          : 'Last run (idle)'
        : telemetrySessionMode === 'simulated'
          ? 'Browser preview (simulated)'
          : 'Waiting for game runtime';

  return (
    <div className="kd-shell">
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
          <span className="kd-brand-word">NOHITCH</span>
          <span className="kd-brand-tag">{connectionBadge}</span>
        </div>

        <div className="kd-topbar-status">
          <div className="kd-detent-group" role="group" aria-label="Operating mode">
            <button
              type="button"
              className={`kd-detent-btn ${activeTab === 'deck' && deckMode === 'compact' ? 'is-active' : ''}`}
              onClick={() => {
                setDeckMode('compact');
                setActiveTab('deck');
              }}
            >
              Compact Play
            </button>
            <button
              type="button"
              className={`kd-detent-btn ${activeTab === 'deck' && deckMode === 'pitwall' ? 'is-active' : ''}`}
              onClick={() => {
                setDeckMode('pitwall');
                setActiveTab('deck');
              }}
            >
              Pit-Wall Bay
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
            <span>Preflight</span>
            <span
              className={`kd-status-value ${
                preflight.verdict === 'BLOCKED'
                  ? 'is-red'
                  : preflight.verdict === 'CHECK'
                    ? 'is-amber'
                    : ''
              }`}
            >
              {preflight.verdict}
            </span>
          </div>

          <div className="kd-status-item">
            <span>Profile</span>
            <span className="kd-status-value is-amber">{activeProfile.name}</span>
          </div>

          <div style={{ display: 'flex', gap: 8 }}>
            <button
              type="button"
              className={`kd-key ${controls.topbarAction === 'stop-runtime' ? 'is-danger' : ''}`}
              disabled={controls.topbarAction === 'none'}
              onClick={() => executePrimaryAction(controls.topbarAction)}
            >
              {controls.topbarLabel}
            </button>
            {controls.canResumeDeck && controls.canStop ? (
              <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                Stop Runtime
              </button>
            ) : null}
          </div>
        </div>
      </header>

      <aside className="kd-rail" aria-label="Control Deck navigation">
        <nav className="kd-rail-nav">
          {(
            [
              ['deck', 'Control Deck', <IconDeck key="i" />],
              ['setup', 'Quick Guide', <IconSetup key="i" />],
              ['preflight', 'Preflight Health', <IconPreflight key="i" />],
              ['profiles', 'All Settings', <IconProfiles key="i" />],
              ['shaders', 'Shader Inspector', <IconShaders key="i" />],
              ['stalls', 'Stall Diagnostics', <IconStall key="i" />],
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
          <div className="kd-rail-brand-sub">Schema nohitch.telemetry.v1</div>
          <div className="kd-rail-brand-sub">Local-only · GPL-3.0-or-later</div>
          <div style={{ position: 'relative', marginTop: 10, display: 'flex', flexDirection: 'column', gap: 6 }}>
            <button
              type="button"
              onClick={handleCheckUpdates}
              disabled={updateCheck.status === 'checking'}
              title={updateStatusText ? `Check Updates · ${updateStatusText}` : 'Check Updates (contacts GitHub only when clicked)'}
              aria-label={updateStatusText ? `Check Updates. ${updateStatusText}` : 'Check Updates'}
              style={{
                display: 'flex',
                alignItems: 'center',
                gap: 8,
                width: '100%',
                minWidth: 0,
                height: 28,
                padding: '0 5px',
                background: 'transparent',
                border: 'var(--kd-rule)',
                borderLeft: `2px solid ${updateTone}`,
                color: 'var(--kd-text-mid)',
                fontSize: 'var(--kd-t-label)',
                fontWeight: 600,
                letterSpacing: '0.02em',
                cursor: updateCheck.status === 'checking' ? 'progress' : 'pointer',
                whiteSpace: 'nowrap',
                overflow: 'hidden',
              }}
            >
              <svg width="12" height="12" viewBox="0 0 12 12" aria-hidden="true" style={{ flex: '0 0 12px', color: updateTone }}>
                <path d="M10 2.5V5H7.5M2 9.5V7h2.5" fill="none" stroke="currentColor" strokeWidth="1.4" strokeLinecap="square" />
                <path d="M9.6 5A3.8 3.8 0 0 0 2.7 4M2.4 7a3.8 3.8 0 0 0 6.9 1" fill="none" stroke="currentColor" strokeWidth="1.4" />
              </svg>
              <span className="kd-rail-label">Check Updates</span>
            </button>
            {updateStatusText && (
              <div
                aria-live="polite"
                style={
                  railCollapsed
                    ? {
                        // Collapsed 64px rail: float the status just right of the rail, no reflow.
                        position: 'absolute',
                        left: 'calc(100% + 28px)',
                        bottom: 0,
                        zIndex: 20,
                        display: 'flex',
                        alignItems: 'center',
                        gap: 12,
                        padding: '5px 10px',
                        whiteSpace: 'nowrap',
                        background: 'var(--kd-asphalt-950)',
                        border: 'var(--kd-rule)',
                        borderLeft: `2px solid ${updateTone}`,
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
                    title={`Open the v${updateCheck.latestVersion} release on GitHub`}
                    style={{ color: 'var(--kd-kerosene)', fontWeight: 600, textDecoration: 'none', whiteSpace: 'nowrap' }}
                  >
                    ↗ Open Releases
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
          aria-label="Runtime launcher"
          style={{
            borderColor: launchError || runtimeStatusIsError
              ? 'var(--kd-flag-red)'
              : runtimeRunning
                ? 'var(--kd-kerosene)'
                : undefined,
          }}
        >
          <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
            <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center', gap: 16 }}>
              <div style={{ minWidth: 0 }}>
                <div className="kd-label">Title to run</div>
                <div
                  style={{ fontSize: 13, color: titleExe ? 'var(--kd-text-hi)' : 'var(--kd-text-mid)', overflowWrap: 'anywhere' }}
                >
                  {titleExe || 'None picked yet — Launch Runtime asks you to pick the title .exe.'}
                </div>
                <div className="kd-subtitle" style={{ marginTop: 4 }}>
                  {launchState === 'hidden-gaming'
                    ? `${describeRuntimeStatus(runtimeStatus, { stoppedByUser: userStopped })} Telemetry keeps collecting in the background; graphs pause while you play.`
                    : describeRuntimeStatus(runtimeStatus, { stoppedByUser: userStopped })}
                </div>
              </div>
              <div style={{ display: 'flex', gap: 8, flexShrink: 0 }}>
                <button
                  type="button"
                  className="kd-key is-muted"
                  disabled={runtimeRunning || launchState === 'launching'}
                  onClick={() => void handlePickTitle()}
                >
                  {titleExe ? 'Change title…' : 'Pick title…'}
                </button>
                {runtimeRunning ? (
                  <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                    Stop Runtime
                  </button>
                ) : null}
                {launchState === 'hidden-gaming' ? (
                  <button type="button" className="kd-key" onClick={handleResumeDeck}>
                    Resume Deck
                  </button>
                ) : null}
              </div>
            </div>
            <ControlsList />
            {launchError ? (
              <div role="alert" style={{ color: 'var(--kd-flag-red)', fontSize: 13 }}>
                {launchError}
              </div>
            ) : null}
            {telemetryError ? (
              <div role="alert" style={{ color: 'var(--kd-flag-red)', fontSize: 13 }}>
                Telemetry feed error: {telemetryError}
              </div>
            ) : null}
            {launchWarnings.length > 0 ? (
              <div style={{ fontSize: 13, color: 'var(--kd-kerosene)' }}>
                <div className="kd-label">Not sent to the Runtime at this launch</div>
                {launchWarnings.map((w) => (
                  <div key={w}>{w}</div>
                ))}
              </div>
            ) : null}
            {runtimeStatus && !runtimeStatus.running && runtimeStatus.log_tail.length > 0 ? (
              <div>
                <div className="kd-label">Runtime output (last lines · full log: {runtimeStatus.log_path})</div>
                <pre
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
                <h1 className="kd-title">Compact Play Deck</h1>
                <p className="kd-subtitle">
                  One-click setup, cross-vendor hardware profile, dark-cockpit Preflight Health, and clean launch.
                </p>
              </div>
              <button type="button" className="kd-key is-muted" onClick={() => setDeckMode('pitwall')}>
                Open Pit-Wall Telemetry Bay
              </button>
            </div>

            {hardwareChangedBanner}

            <div className="kd-hero-strip">
              <div className="kd-hero-cell">
                <span className="kd-label">Preflight Health</span>
                <div className={`kd-verdict-word ${verdictColorClass}`} style={{ marginTop: 12 }}>
                  {probePending ? 'CHECKING' : preflight.verdict}
                </div>
                <span className="kd-metric-foot">
                  {probePending
                    ? 'Checking host environment…'
                    : `${shaderInventory.totalShaders} bundled shaders (${shaderBreakdown.verified} RGB9E5-verified) · ${
                        shaderInventory.precisionFaults + (showSimControls && simulatePreflightFault ? 1 : 0)
                      } ${
                        shaderInventory.precisionFaults + (showSimControls && simulatePreflightFault ? 1 : 0) === 1
                          ? 'fault'
                          : 'faults'
                      }`}
                </span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">Target Frame Pacing</span>
                <div className="kd-metric-num is-amber">{activeProfile.targetFps} FPS</div>
                <span className="kd-metric-foot">{activeProfile.targetFrameMs} ms budget</span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">1% Low (CapFrameX 99th)</span>
                <div className="kd-metric-num">{formatMetricFps(latest?.fps_1pct_low)}</div>
                <span className="kd-metric-foot">{latest ? sessionTag : 'Waiting for game runtime'}</span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">Commit Budget</span>
                <div className="kd-metric-num">{commitReadout.value}</div>
                <span className="kd-metric-foot">{commitReadout.foot}</span>
              </div>
            </div>

            <div className="kd-panel">
              <div className="kd-panel-head">
                <div>
                  <h2 className="kd-panel-title">Quick Tuning Profile</h2>
                  <div className="kd-subtitle">
                    Sent to the Runtime at launch: compile workers, commit reserve, target FPS, upscaler, DLSS frame
                    generation and sub-render workers. <strong>{NOT_WIRED_LABEL}</strong>: presets also change{' '}
                    {unwiredProfileLabels}, which the Runtime does not read.
                  </div>
                </div>
                <div className="kd-row-actions">
                  <button type="button" className="kd-key" onClick={openAutoDetect}>
                    Detect my hardware
                  </button>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('profiles')}>
                    All settings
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
                      {p.name}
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
                    {controls.compactLabel}
                  </button>
                  {controls.compactAction === 'inspect-block' && controls.canStop ? (
                    <button type="button" className="kd-key is-danger" onClick={() => void handleStopRuntime()}>
                      Stop Runtime
                    </button>
                  ) : null}
                  {controls.compactAction === 'stop-runtime' && controls.canResumeDeck ? (
                    <button type="button" className="kd-key is-muted" onClick={handleResumeDeck}>
                      Resume Deck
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
                  <h2 className="kd-panel-title">Hardware profile &amp; cross-vendor coverage</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('setup')}>
                    Quick Guide
                  </button>
                </div>
                <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 12 }}>
                  <div className="kd-subtitle">
                    The vendor buttons pick the upscaler and present mode sent at launch (DLSS or FSR, and DLSS frame
                    generation). XeSS and DLSS Ray Reconstruction are <strong>{NOT_WIRED_LABEL}</strong>.
                  </div>
                  <div className="kd-detent-group" role="group" aria-label="Compact hardware selector">
                    {(
                      [
                        ['nvidia-rtx', 'NVIDIA RTX · DLSS/Reflex'],
                        ['amd-rdna', 'AMD RDNA · FSR 3.1'],
                        ['intel-arc', 'Intel Arc · FSR'],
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
                    Active upscaler: <strong>{activeProfile.upscalerMode}</strong> · Present:{' '}
                    <strong>{activeProfile.presentMode}</strong> ·{' '}
                    {activeLaunchVars.length > 0
                      ? `sent as ${activeLaunchVars.map(([k, v]) => `${k}=${v}`).join(', ')}`
                      : `not sent (${NOT_WIRED_LABEL})`}
                    {activeProfile.telemetryPauseWhenHidden ? ' · Graphs pause while the Deck is hidden.' : ''}
                  </div>
                </div>
              </div>

              <div className="kd-panel">
                <div className="kd-panel-head">
                  <h2 className="kd-panel-title">Session pacing summary</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('stalls')}>
                    Stalls ({sim.stalls.length})
                  </button>
                </div>
                <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 8 }}>
                  {latest ? (
                    <>
                      <div className="kd-label">{sessionTag}</div>
                      <div style={{ fontWeight: 600, fontVariantNumeric: 'tabular-nums' }}>
                        Mean {formatMetricMs(heroAvgMs, 1)} · 1% Low {formatMetricFps(latest.fps_1pct_low)} FPS · 0.1% Low{' '}
                        {formatMetricFps(latest.fps_01pct_low)} FPS
                      </div>
                      <div className="kd-subtitle">
                        {sim.stalls[0]
                          ? `Latest incident ${sim.stalls[0].incident_id} (${sim.stalls[0].duration_ms} ms): ${sim.stalls[0].summary}`
                          : 'Zero stalls recorded in this session.'}
                      </div>
                    </>
                  ) : (
                    <>
                      <div style={{ fontWeight: 600 }}>Waiting for game runtime</div>
                      <div className="kd-subtitle">
                        0 frames captured · Launch a title to record live frame pacing and stalls.
                      </div>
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
                <h1 className="kd-title">Pit-Wall Telemetry Deck</h1>
                <p className="kd-subtitle">
                  {isLiveDesktop
                    ? `Live telemetry feed (~4 Hz snapshots · ${sessionTag}), CapFrameX 1% / 0.1% lows, Windows Commit Budget, and Stall Diagnostics.`
                    : 'Browser preview simulated oscilloscope, CapFrameX 1% / 0.1% lows, Windows Commit Budget, and Stall Diagnostics.'}
                </p>
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => setPersistenceMode((v) => !v)}
                >
                  {persistenceMode ? 'Persistence: On' : 'Persistence: Off'}
                </button>
                <button type="button" className="kd-key is-muted" onClick={() => setManualPaused((p) => !p)}>
                  {manualPaused ? 'Resume stream' : 'Pause stream'}
                </button>
                {showSimControls ? (
                  <button type="button" className="kd-key" onClick={() => handleInject('gpu')}>
                    Test stall flag
                  </button>
                ) : null}
              </div>
            </div>

            <div className="kd-hero-strip">
              <div className="kd-hero-cell">
                <span className="kd-label">Mean frame time (250 ms / 4 Hz pit-board readout)</span>
                <div className="kd-hero-num-row">
                  <span
                    className={`kd-hero-num ${
                      heroAvgMs !== null && heroAvgMs > activeProfile.targetFrameMs * 1.15 ? 'is-fault' : ''
                    }`}
                  >
                    {heroAvgMs !== null ? heroAvgMs.toFixed(1) : '—'}
                  </span>
                  {heroAvgMs !== null ? <span className="kd-hero-unit">ms</span> : null}
                </div>
                <span className="kd-metric-foot">
                  {latest
                    ? `Instant ${formatMetricFps(latest.fps_instant)} FPS · Target ${activeProfile.targetFrameMs} ms`
                    : `Waiting for game runtime · Target ${activeProfile.targetFrameMs} ms`}
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">1% Low / 0.1% Low (CapFrameX)</span>
                <div className="kd-metric-num is-amber">{formatMetricFps(latest?.fps_1pct_low)}</div>
                <span className="kd-metric-foot">
                  {latest
                    ? `0.1% Low ${formatMetricFps(latest.fps_01pct_low)} FPS · P95 jitter ${formatMetricMs(latest.pacing_jitter_ms, 2)}`
                    : 'Waiting for game runtime'}
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">VRAM Budget (D3D12MA)</span>
                <div className="kd-metric-num">
                  {vramReadout.primary}
                  {vramReadout.unit ? (
                    <span style={{ fontSize: 18, fontWeight: 300, color: 'var(--kd-text-mid)' }}>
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
                <span className="kd-label">Windows Commit Budget</span>
                <div className={`kd-metric-num ${commitReadout.red ? 'is-red' : ''}`}>
                  {commitReadout.value}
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
                  <h2 className="kd-panel-title">Telemetry Frame oscilloscope (4 channels · shared cursor)</h2>
                  <span className="kd-label">
                    {latest
                      ? `${
                          latest.shaders_compiled_total > 0
                            ? `${latest.shaders_compiled_total} shaders compiled · `
                            : ''
                        }Queue ${latest.shader_queue_depth > 0 ? latest.shader_queue_depth : '—'} · ${sessionTag}`
                      : 'Waiting for game runtime'}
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
                  <h2 className="kd-panel-title">Stall Diagnostic feed</h2>
                  <button type="button" className="kd-key is-muted" onClick={() => setActiveTab('stalls')}>
                    Open full diagnostics ({sim.stalls.length})
                  </button>
                </div>
                {selectedStall && (
                  <div
                    style={{
                      padding: '12px 16px',
                      borderBottom: 'var(--kd-rule)',
                      backgroundColor: 'var(--kd-kerosene-wash)',
                    }}
                  >
                    <div className="kd-label" style={{ color: 'var(--kd-kerosene)' }}>
                      Cursor locked on {selectedStall.incident_id} ({selectedStall.duration_ms} ms)
                    </div>
                    <div style={{ marginTop: 4, fontSize: 14 }}>{selectedStall.summary}</div>
                    <div className="kd-subtitle" style={{ marginTop: 4 }}>
                      Fix: {selectedStall.remediation}
                    </div>
                  </div>
                )}
                <div>
                  {sim.stalls.length === 0 ? (
                    <div className="kd-panel-body">
                      <div className="kd-subtitle">
                        {latest ? 'No stalls recorded in this session.' : 'Waiting for game runtime.'}
                      </div>
                    </div>
                  ) : (
                    sim.stalls.slice(0, 5).map((stall) => (
                      <div
                        key={stall.incident_id}
                        className="kd-check-row"
                        style={{ cursor: 'pointer', gridTemplateColumns: '10px 76px 1fr' }}
                        onClick={() => {
                          setSelectedStall(stall);
                          setSelectedFrameIndex(stall.frame_index);
                        }}
                      >
                        <span className="kd-lamp is-fault" />
                        <strong style={{ color: 'var(--kd-flag-red)', fontVariantNumeric: 'tabular-nums' }}>
                          {stall.duration_ms} ms
                        </strong>
                        <div>
                          <div style={{ fontWeight: 600 }}>{stall.incident_id}</div>
                          <div className="kd-subtitle">{stall.summary}</div>
                        </div>
                      </div>
                    ))
                  )}
                </div>
              </div>
            </div>
          </section>
        )}

        {activeTab === 'setup' && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">Quick Guide</h1>
                <p className="kd-subtitle">
                  Five-step setup covering folder safety, live GPU Auto-Detect, clean-room title selection, Preflight lights, and deck modes.
                </p>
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
              onRunProbe={runProbeAndRecord}
              onApplyAutoDetect={applyAutoDetectResult}
              onPickTitle={handlePickTitle}
              onRunPreflight={runRealHostProbe}
              onOpenPreflightTab={() => setActiveTab('preflight')}
              onOpenAllSettingsTab={() => setActiveTab('profiles')}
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
                <h1 className="kd-title">Preflight Health</h1>
                <p className="kd-subtitle">
                  Launch readiness gate covering host folder safety, Precision Guards, vendor upscaler match, Commit Budget, and Independent Flip.
                </p>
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
                <h1 className="kd-title">Tuning Profiles &amp; All Settings</h1>
                <p className="kd-subtitle">
                  Cross-vendor hardware settings (NVIDIA, AMD, Intel) with single-click revert to Stock Baseline.
                </p>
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
              overlay={overlayChoice}
              onChangeOverlay={setOverlayChoice}
              onChangeOverrides={(next) => {
                setTouchedSettings((t) =>
                  markTouched(t, { profile: activeProfile, overrides: settingsOverrides }, { profile: activeProfile, overrides: next })
                );
                setSettingsOverrides(next);
              }}
              onSelectHardwareTier={handleHardwareChange}
              onChangeProfile={(p) => {
                // Compare what will really be kept (clamped to the card), so a preset whose
                // DLSS the card cannot run does not mark rows hand-set that did not change.
                const safe = clampProfileForHardware(p, hardwareTier);
                setTouchedSettings((t) =>
                  markTouched(t, { profile: activeProfile, overrides: settingsOverrides }, { profile: safe, overrides: settingsOverrides })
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
                <h1 className="kd-title">Shader &amp; Graphics Precision Inspector</h1>
                <p className="kd-subtitle">
                  Bundled shader manifest (static build-time snapshot of replacement shaders, Precision Guards, and Ray Structure Views).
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
                <h1 className="kd-title">Stall Diagnostics</h1>
                <p className="kd-subtitle">
                  Deterministic incident classifier (nohitch.stall.v1) with accurate DXGI error decoding and remediation.
                </p>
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
          onRunProbe={runProbeAndRecord}
          onApplyAutoDetect={applyAutoDetectResult}
          onPickTitle={handlePickTitle}
          onRunPreflight={runRealHostProbe}
          onOpenPreflightTab={() => setActiveTab('preflight')}
          onOpenAllSettingsTab={() => setActiveTab('profiles')}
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
