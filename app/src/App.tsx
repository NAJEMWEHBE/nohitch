import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import rawShaderInventory from './data/shaderInventory.json';
import {
  STOCK_PROFILES,
  clampProfileForHardware,
  type HardwareVendor,
  type ShaderInventory,
  type StallDiagnostic,
  type TuningProfile,
} from './contracts/telemetry';
import {
  createInitialTelemetryState,
  evaluatePreflightChecks,
  stepTelemetrySimulator,
  type TelemetrySimulatorState,
} from './services/telemetryFeed';
import {
  clearDerivedShaderCache,
  isTauriDesktop,
  persistTuningProfile,
  probeHostEnvironment,
  readInputMode,
  readKeymap,
  readLiveStallSnapshot,
  readLiveTelemetrySnapshot,
  resetKeymap,
  pickTitleExe,
  launchRuntime,
  listInputDevices,
  readLiveInputSnapshot,
  getRuntimeStatus,
  stopRuntime,
  writeInputMode,
  writeKeymapLines,
  writePromptProfile,
  getNvidiaFrameGenStatus,
  getNvidiaFrameGenFiles,
  getPrewarmStatus,
  startPrewarm,
  stopPrewarm,
  type HostProbeReport,
  type InputModeState,
} from './services/tauriBridge';
import { shouldShowCompactPrewarm, type PrewarmStatus } from './contracts/prewarm';
import { PrewarmControl } from './components/PrewarmControl';
import {
  barWidthPercent,
  describeCommit,
  deckLaunchRequest,
  describeRuntimeStatus,
  INPUT_MODE_DEFAULT,
  listUnwiredProfileFields,
  NOT_WIRED_LABEL,
  parseInputModeLabel,
  validateTitleExePath,
  type InputModeValue,
  type RuntimeProcessStatus,
  planRuntimeEnv,
  launchSettingsFor,
} from './contracts/launch';

const TITLE_EXE_STORAGE_KEY = 'nohitch.titleExe';
import { TelemetryOscilloscope } from './components/TelemetryOscilloscope';
import { PreflightPanel } from './components/PreflightPanel';
import { ProfilesPanel } from './components/ProfilesPanel';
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
import { hardwareFingerprint as fingerprintOf, markTouched, type LaunchSettingId } from './contracts/settingOrigins';
import { hardwareChanged, type ApplyResult } from './contracts/setupSheet';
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
  type InputFamily,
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

type NavTab = 'deck' | 'controls' | 'setup' | 'preflight' | 'profiles' | 'shaders' | 'stalls';
type DeckMode = 'compact' | 'pitwall';

const shaderInventory = rawShaderInventory as ShaderInventory;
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

/** Polls live Runtime input telemetry first, falling back to the local Deck device probe. */
export async function pollInputDeviceState(): Promise<{
  badge: DeviceBadgeView;
  detectedFamily: InputFamily | null;
}> {
  const runtime = await readLiveInputSnapshot();
  const probe = runtime ? null : await listInputDevices();
  return {
    badge: describeDeviceBadge({ runtime, probe }),
    detectedFamily: resolveDetectedInputFamily({ runtime, probe }),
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
  const isLiveDesktop = isTauriDesktop();
  // Read before saveDeckChoices runs so only a brand-new install auto-opens the Quick Guide modal.
  const [showWelcomeGuide, setShowWelcomeGuide] = useState<boolean>(() => {
    try {
      return shouldAutoOpenQuickGuide(window.localStorage);
    } catch {
      return false;
    }
  });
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
  useEffect(() => {
    if (!isTauriDesktop() || !savedChoices?.hardwareFingerprint) return;
    let cancelled = false;
    void probeHostEnvironment().then((report) => {
      if (!cancelled && hardwareChanged(savedChoices.hardwareFingerprint, report)) setHardwareChangedNotice(true);
    });
    return () => {
      cancelled = true;
    };
  }, [savedChoices]);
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
  const [hostProbe, setHostProbe] = useState<HostProbeReport | null>(null);
  const activeLaunchVars = planRuntimeEnv(launchSettingsFor(activeProfile, true, settingsOverrides)).set.filter(
    ([k]) => k === 'LARP_UPSCALER' || k.startsWith('LARP_FRAME_GENERAT')
  );
  const [preflightRunCount, setPreflightRunCount] = useState(0);
  const [persistenceMode, setPersistenceMode] = useState(false);
  const [simulatePreflightFault, setSimulatePreflightFault] = useState(false);
  const [lastPreflightAt, setLastPreflightAt] = useState('Not run yet');
  const [selectedStall, setSelectedStall] = useState<StallDiagnostic | null>(null);
  const [selectedFrameIndex, setSelectedFrameIndex] = useState<number | null>(null);
  const [cacheResetMessage, setCacheResetMessage] = useState<string | null>(null);
  const [launchState, setLaunchState] = useState<'standby' | 'launching' | 'hidden-gaming'>('standby');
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
  const [deviceBadge, setDeviceBadge] = useState<DeviceBadgeView>(() => describeDeviceBadge({}));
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
      const { badge, detectedFamily } = await pollInputDeviceState();
      if (cancelled) return;
      setDeviceBadge(badge);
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
  const lastLiveFrameRef = useRef<number>(-1);
  const lastLivePidRef = useRef<number>(-1);
  const wasLiveRef = useRef<boolean>(false);
  if (simRef.current === null) {
    simRef.current = createInitialTelemetryState(activeProfile);
  }
  const [tick, setTick] = useState(0);
  const [heroAvgMs, setHeroAvgMs] = useState<number>(() => {
    const initial = simRef.current!.samples.slice(-15);
    return initial.reduce((a, s) => a + s.frame.frame_time_ms, 0) / Math.max(1, initial.length);
  });

  // Auto-pause when hidden (0 Hz gameplay protection) and auto-resume when visible again.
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

  // True 60 Hz scope update loop (16.67 ms cadence) + 60 Hz deduplicated Tauri IPC poll when attached.
  useEffect(() => {
    if (manualPaused || hiddenPaused || launchState === 'hidden-gaming') return;
    let rafId = 0;
    let lastTime = performance.now();
    let acc = 0;
    let heroAcc = 0;
    let ipcAcc = 0;
    let ipcInFlight = false;
    let cancelled = false;

    const frameLoop = (now: number) => {
      if (cancelled) return;
      const dt = Math.min(100, now - lastTime);
      lastTime = now;
      acc += dt;
      heroAcc += dt;
      ipcAcc += dt;

      if (isLiveDesktop && !ipcInFlight && ipcAcc >= 16.6667) {
        // Carry remainder over instead of resetting to 0 so exact 60 Hz displays sustain 60 Hz polling.
        ipcAcc = Math.min(ipcAcc - 16.6667, 16.6667);
        ipcInFlight = true;
        void Promise.all([readLiveTelemetrySnapshot(), readLiveStallSnapshot()])
          .then(([liveFrame, liveStall]) => {
            if (cancelled || !simRef.current) return;
            if (liveFrame) {
              const restarted =
                wasLiveRef.current &&
                (liveFrame.pid !== lastLivePidRef.current || liveFrame.frame_index < lastLiveFrameRef.current);
              // Clear buffers on initial connect OR Runtime restart so stale/simulated data never mixes.
              if (!wasLiveRef.current || restarted) {
                wasLiveRef.current = true;
                lastLivePidRef.current = liveFrame.pid;
                lastLiveFrameRef.current = -1;
                simRef.current.samples = [];
                simRef.current.historyMs = [];
                simRef.current.stalls = [];
                setSelectedStall(null);
                setLiveRuntimeConnected(true);
              }
              if (liveFrame.frame_index > lastLiveFrameRef.current) {
                lastLiveFrameRef.current = liveFrame.frame_index;
                simRef.current.historyMs.push(liveFrame.frame_time_ms);
                if (simRef.current.historyMs.length > 1000) simRef.current.historyMs.shift();
                simRef.current.samples = [
                  ...simRef.current.samples,
                  { frame: liveFrame, stallFlag: null, shaderEvent: liveFrame.shader_queue_depth > 0 },
                ].slice(-600);
                setTick((t) => (t + 1) % 1_000_000);
              }
              if (liveStall && !simRef.current.stalls.some((s) => s.incident_id === liveStall.incident_id)) {
                simRef.current.stalls = [liveStall, ...simRef.current.stalls].slice(0, 24);
                setTick((t) => (t + 1) % 1_000_000);
              }
            } else if (wasLiveRef.current) {
              // On live disconnect, re-seed cleanly so simulated frames never mix into live captures.
              wasLiveRef.current = false;
              lastLiveFrameRef.current = -1;
              lastLivePidRef.current = -1;
              simRef.current = createInitialTelemetryState(activeProfile);
              setLiveRuntimeConnected(false);
              setTick((t) => (t + 1) % 1_000_000);
            }
          })
          .finally(() => {
            ipcInFlight = false;
          });
      }

      let stepped = false;
      while (acc >= 16.6667) {
        acc -= 16.6667;
        if (simRef.current && !wasLiveRef.current) {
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

  const applyAutoDetectResult = (result: ApplyResult, probe?: HostProbeReport | null) => {
    setHardwareTier(result.vendor);
    setActiveProfile(result.state.profile);
    void persistTuningProfile(result.state.profile);
    setSettingsOverrides(result.state.overrides);
    setTouchedSettings(result.touched);
    if (probe) {
      setHardwareFingerprint(fingerprintOf(probe));
      setHardwareChangedNotice(false);
    }
  };

  const runProbeAndRecord = async (): Promise<HostProbeReport | null> => {
    const report = await probeHostEnvironment();
    setHostProbe(report);
    setPreflightRunCount((c) => c + 1);
    setLastPreflightAt(
      report
        ? `${new Date().toLocaleTimeString()} (host probe: ${report.os}/${report.arch}, ${report.cpu_logical_cores} logical cores)`
        : `${new Date().toLocaleTimeString()} (preview check)`
    );
    if (report) {
      setHardwareFingerprint(fingerprintOf(report));
      setHardwareChangedNotice(false);
    }
    return report;
  };

  const runRealHostProbe = (): Promise<HostProbeReport | null> => runProbeAndRecord();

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
        simulatePreflightFault,
        hostProbe
      ),
    [activeProfile, hardwareTier, simulatePreflightFault, hostProbe, preflightRunCount]
  );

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
    if (!simRef.current) return;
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

  const runtimeRunning = runtimeStatus?.running === true;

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
    const picked = await pickTitleExe();
    if (picked) rememberTitleExe(picked);
    return picked;
  };

  const handleStopRuntime = async () => {
    const st = await stopRuntime();
    if (st) setRuntimeStatus(st);
    setLaunchState('standby');
  };

  const handleLaunchClick = async () => {
    if (launchState === 'hidden-gaming') {
      setLaunchState('standby');
      return;
    }
    if (launchState === 'launching') return;
    // A running Runtime can always be stopped, even when Preflight shows a block.
    if (runtimeRunning) {
      await handleStopRuntime();
      return;
    }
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
    setLaunchState('launching');
    setLaunchWarnings([]);
    try {
      const st = await launchRuntime(deckLaunchRequest(ownChoices, target));
      setLaunchWarnings(st.warnings);
      setRuntimeStatus(st);
      setLaunchState(st.running ? 'hidden-gaming' : 'standby');
    } catch (err) {
      setLaunchError(err instanceof Error ? err.message : String(err));
      setLaunchState('standby');
    }
  };

  // On open (or a webview reload), pick up a Runtime the backend is already tracking.
  useEffect(() => {
    void getRuntimeStatus().then((st) => {
      if (st && st.pid !== null) setRuntimeStatus(st);
    });
  }, []);

  // While the Runtime runs, read its real state once a second; drop out of gaming mode when it exits.
  useEffect(() => {
    if (!runtimeRunning) return;
    const id = window.setInterval(() => {
      void getRuntimeStatus().then((st) => {
        if (!st) return;
        setRuntimeStatus(st);
        if (!st.running) setLaunchState('standby');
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
          <span className="kd-brand-tag">
            {liveRuntimeConnected
              ? 'Live Runtime Telemetry'
              : 'Simulated Replay · Attach Tauri Runtime for live host'}
          </span>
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

          <button type="button" className="kd-key" onClick={() => void handleLaunchClick()}>
            {launchState === 'hidden-gaming'
              ? 'Resume Deck (graphs paused)'
              : launchState === 'launching'
                ? 'Starting…'
                : runtimeRunning
                  ? 'Stop Runtime'
                  : preflight.verdict === 'BLOCKED'
                    ? 'Inspect Block'
                    : 'Launch Runtime'}
          </button>
        </div>
      </header>

      <aside className="kd-rail" aria-label="Control Deck navigation">
        <nav className="kd-rail-nav">
          {(
            [
              ['deck', 'Control Deck', <IconDeck key="i" />],
              ['controls', 'Controls', <IconControls key="i" />],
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
            borderColor: launchError || (runtimeStatus && !runtimeStatus.running && runtimeStatus.exit_code !== 0)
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
                    ? `${describeRuntimeStatus(runtimeStatus)} Graphs paused; the Deck checks the Runtime once a second.`
                    : describeRuntimeStatus(runtimeStatus)}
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
                  <button type="button" className="kd-key" onClick={() => setLaunchState('standby')}>
                    Return to live deck
                  </button>
                ) : null}
              </div>
            </div>
            <DeviceBadge badge={deviceBadge} onOpenControls={() => setActiveTab('controls')} />
            {launchError ? (
              <div role="alert" style={{ color: 'var(--kd-flag-red)', fontSize: 13 }}>
                {launchError}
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

        {deckMode === 'compact' && activeTab === 'deck' && latest && (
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
                  {preflight.verdict}
                </div>
                <span className="kd-metric-foot">
                  {shaderInventory.totalShaders} replacement shaders ·{' '}
                  {shaderInventory.precisionFaults + (simulatePreflightFault ? 1 : 0)}{' '}
                  {shaderInventory.precisionFaults + (simulatePreflightFault ? 1 : 0) === 1
                    ? 'fault'
                    : 'faults'}
                  {simulatePreflightFault ? ' (test fault)' : ''}
                </span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">Target Frame Pacing</span>
                <div className="kd-metric-num is-amber">{activeProfile.targetFps} FPS</div>
                <span className="kd-metric-foot">{activeProfile.targetFrameMs} ms budget</span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">1% Low (CapFrameX 99th)</span>
                <div className="kd-metric-num">{latest.fps_1pct_low.toFixed(1)}</div>
                <span className="kd-metric-foot">FPS exceeded 99% of time</span>
              </div>
              <div className="kd-hero-cell">
                <span className="kd-label">Commit Budget</span>
                <div className="kd-metric-num">{describeCommit(latest).value}</div>
                <span className="kd-metric-foot">{describeCommit(latest).foot}</span>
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
                <div style={{ display: 'flex', gap: 8 }}>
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
                <button type="button" className="kd-key" onClick={() => void handleLaunchClick()}>
                  {preflight.verdict === 'BLOCKED'
                    ? 'Fix Preflight Block'
                    : runtimeRunning
                      ? 'Stop Runtime'
                      : 'Launch Runtime cleanly'}
                </button>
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
                  <div style={{ fontWeight: 600, fontVariantNumeric: 'tabular-nums' }}>
                    Mean {heroAvgMs.toFixed(1)} ms · 1% Low {latest.fps_1pct_low.toFixed(1)} FPS · 0.1% Low {latest.fps_01pct_low.toFixed(1)} FPS
                  </div>
                  <div className="kd-subtitle">
                    {sim.stalls[0]
                      ? `Latest incident ${sim.stalls[0].incident_id} (${sim.stalls[0].duration_ms} ms): ${sim.stalls[0].summary}`
                      : 'Zero stalls recorded in the active session.'}
                  </div>
                </div>
              </div>
            </div>
          </section>
        )}

        {deckMode === 'pitwall' && activeTab === 'deck' && latest && (
          <section style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
            <div className="kd-section-head">
              <div>
                <h1 className="kd-title">Pit-Wall Telemetry Deck</h1>
                <p className="kd-subtitle">
                  60 Hz Frame Pacing oscilloscope, CapFrameX 1% / 0.1% lows, Windows Commit Budget, and Stall Diagnostics.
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
                  {manualPaused ? 'Resume 60 Hz stream' : 'Pause stream'}
                </button>
                <button type="button" className="kd-key" onClick={() => handleInject('gpu')}>
                  Test stall flag
                </button>
              </div>
            </div>

            <div className="kd-hero-strip">
              <div className="kd-hero-cell">
                <span className="kd-label">Mean frame time (250 ms / 4 Hz pit-board readout)</span>
                <div className="kd-hero-num-row">
                  <span className={`kd-hero-num ${heroAvgMs > activeProfile.targetFrameMs * 1.15 ? 'is-fault' : ''}`}>
                    {heroAvgMs.toFixed(1)}
                  </span>
                  <span className="kd-hero-unit">ms</span>
                </div>
                <span className="kd-metric-foot">
                  Instant {latest.fps_instant.toFixed(1)} FPS · Target {activeProfile.targetFrameMs} ms
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">1% Low / 0.1% Low (CapFrameX)</span>
                <div className="kd-metric-num is-amber">{latest.fps_1pct_low.toFixed(1)}</div>
                <span className="kd-metric-foot">
                  0.1% Low {latest.fps_01pct_low.toFixed(1)} FPS · P95 jitter {latest.pacing_jitter_ms.toFixed(2)} ms
                </span>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">VRAM Budget (D3D12MA)</span>
                <div className="kd-metric-num">
                  {(latest.vram_used_mb / 1024).toFixed(1)}
                  <span style={{ fontSize: 18, fontWeight: 300, color: 'var(--kd-text-mid)' }}>
                    {' '}/ {(latest.vram_budget_mb / 1024).toFixed(1)} GiB
                  </span>
                </div>
                <div className="kd-bar-track" style={{ marginTop: 10 }}>
                  <div
                    className={`kd-bar-fill ${barWidthPercent(latest.vram_used_mb, latest.vram_budget_mb) > 85 ? 'is-red' : 'is-green'}`}
                    style={{ width: `${barWidthPercent(latest.vram_used_mb, latest.vram_budget_mb)}%` }}
                  />
                </div>
              </div>

              <div className="kd-hero-cell">
                <span className="kd-label">Windows Commit Budget</span>
                <div className={`kd-metric-num ${describeCommit(latest).red ? 'is-red' : ''}`}>
                  {describeCommit(latest).value}
                  <span style={{ fontSize: 18, fontWeight: 300, color: 'var(--kd-text-mid)' }}>
                    {' '}{describeCommit(latest).foot}
                  </span>
                </div>
                <div className="kd-bar-track" style={{ marginTop: 10 }}>
                  <div
                    className={`kd-bar-fill ${describeCommit(latest).red ? 'is-red' : ''}`}
                    style={{ width: `${describeCommit(latest).barPercent}%` }}
                  />
                </div>
              </div>
            </div>

            <div className="kd-bay">
              <div className="kd-panel">
                <div className="kd-panel-head">
                  <h2 className="kd-panel-title">Telemetry Frame oscilloscope (4 channels · shared cursor)</h2>
                  <span className="kd-label">
                    {latest.shaders_compiled_total} shaders compiled · Queue {latest.shader_queue_depth}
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
                  {sim.stalls.slice(0, 5).map((stall) => (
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
                  ))}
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
                <h1 className="kd-title">Quick Guide</h1>
                <p className="kd-subtitle">
                  Six-step setup covering folder safety, live GPU Auto-Detect, clean-room title selection, Preflight lights, deck modes, and your controls.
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
                <h1 className="kd-title">Preflight Health</h1>
                <p className="kd-subtitle">
                  Launch readiness gate covering host folder safety, Precision Guards, vendor upscaler match, Commit Budget, and Independent Flip.
                </p>
              </div>
            </div>
            <PreflightPanel
              verdict={preflight.verdict}
              checks={preflight.checks}
              simulateFault={simulatePreflightFault}
              onToggleSimulateFault={() => setSimulatePreflightFault((v) => !v)}
              onRerunPreflight={runRealHostProbe}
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
                  setHardwareFingerprint(fingerprintOf(probe));
                  setHardwareChangedNotice(false);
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
              inputMode={inputMode}
              inputModeReadOnly={inputModeReadOnly}
              inputModePath={inputModePath}
              inputModeError={inputModeError}
              onChangeInputMode={handleChangeInputMode}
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
                  Live audit of NoHitch&apos;s pure original replacement shaders, Precision Guards, and Ray Structure Views.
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
              onInjectStall={handleInject}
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
