import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import {
  QUICK_GUIDE_CONTROLS_CTA,
  QUICK_GUIDE_FIXES,
  QUICK_GUIDE_STEPS,
  assessFolderStatus,
  computeQuickGuideRecommendation,
  formatHardwareSnapshot,
  formatQuickGuideRowValue,
  type FolderStatusView,
  type QuickGuideRecommendationBundle,
} from '../contracts/quickGuide';
import type { LaunchSettingId, SettingsState } from '../contracts/settingOrigins';
import type { ApplyResult } from '../contracts/setupSheet';
import type { HardwareVendor, PreflightCheck } from '../contracts/telemetry';
import type { NvidiaFilesStatus } from '../contracts/nvidiaFiles';
import type { HostProbeReport } from '../services/tauriBridge';
import { QuickGuideIllustration } from './QuickGuideIllustrations';

export const PREFLIGHT_PREVIEW_MESSAGE =
  'Preview mode — desktop host checks run only in the NoHitch Control Deck desktop app.';

export interface QuickGuidePanelProps {
  variant: 'modal' | 'page';
  initialStep?: number;
  isLiveDesktop: boolean;
  paused: boolean;
  hostProbe: HostProbeReport | null;
  currentSettings: SettingsState;
  touchedSettings: readonly LaunchSettingId[];
  hardwareTier: HardwareVendor;
  titleExe: string;
  preflightVerdict: 'READY' | 'CHECK' | 'BLOCKED';
  preflightChecks: readonly PreflightCheck[];
  onRunProbe: () => Promise<HostProbeReport | null>;
  onApplyAutoDetect: (result: ApplyResult, probe: HostProbeReport | null) => void;
  onPickTitle: () => Promise<string | null>;
  onRunPreflight: () => Promise<HostProbeReport | null>;
  /** Whether NVIDIA's files are in place; without them RTX cards are recommended FSR. */
  nvidiaStatus?: () => Promise<NvidiaFilesStatus | null>;
  onOpenPreflightTab: () => void;
  onOpenAllSettingsTab: () => void;
  onOpenControlsTab: () => void;
  onOpenCompactPlay: () => void;
  onOpenPitWall: () => void;
  onDismiss?: () => void;
}

export type PreflightFeedbackState = 'none' | 'checked' | 'preview';

export interface ModalKeyEvent {
  key: string;
  preventDefault(): void;
}

export interface ModalEventTarget {
  addEventListener(type: 'keydown', listener: (e: ModalKeyEvent) => void): void;
  removeEventListener(type: 'keydown', listener: (e: ModalKeyEvent) => void): void;
}

export interface FocusableElement {
  focus(): void;
}

/**
 * Moves keyboard focus into the modal dialog container once when opened.
 */
export function focusQuickGuideModal(dialogEl: FocusableElement | null): void {
  dialogEl?.focus();
}

/**
 * Attaches an Escape keydown listener backed by a ref getter so 60 Hz parent re-renders
 * never detach/re-attach the listener or steal focus back to the dialog container.
 */
export function attachQuickGuideEscapeListener(
  targetWindow: ModalEventTarget | null,
  getOnDismiss: () => (() => void) | undefined
): () => void {
  if (!targetWindow) return () => {};
  const onKeyDown = (e: ModalKeyEvent) => {
    if (e.key === 'Escape') {
      const dismiss = getOnDismiss();
      if (!dismiss) return;
      e.preventDefault();
      dismiss();
    }
  };
  targetWindow.addEventListener('keydown', onKeyDown);
  return () => targetWindow.removeEventListener('keydown', onKeyDown);
}

/**
 * Runs Card 2's balanced recommendation apply pipeline, notifies the parent, and returns the summary.
 */
export function applyQuickGuideRecommendation(
  recommendation: Pick<QuickGuideRecommendationBundle, 'apply'>,
  activeProbe: HostProbeReport | null,
  onApplyAutoDetect: (result: ApplyResult, probe: HostProbeReport | null) => void
): string {
  const result = recommendation.apply();
  onApplyAutoDetect(result, activeProbe);
  return result.summary;
}

/**
 * Awaits the real host probe behind Card 4's "Run Preflight check" button before returning
 * whether desktop checks ran (`checked`) or the app is in web preview (`preview`).
 */
export async function executeQuickGuidePreflightCheck(
  onRunPreflight: () => Promise<HostProbeReport | null>
): Promise<{ report: HostProbeReport | null; feedback: 'checked' | 'preview' }> {
  const report = await onRunPreflight();
  return {
    report,
    feedback: report ? 'checked' : 'preview',
  };
}

export interface QuickGuideViewProps {
  variant: 'modal' | 'page';
  stepIndex: number;
  paused: boolean;
  activeProbe: HostProbeReport | null;
  folderStatus: FolderStatusView;
  hwSnapshot: ReturnType<typeof formatHardwareSnapshot> | null;
  recommendation: QuickGuideRecommendationBundle;
  probing: boolean;
  folderChecked: boolean;
  gpuChecked: boolean;
  applyFeedback: string | null;
  titleExe: string;
  titleFeedback: string | null;
  preflightVerdict: 'READY' | 'CHECK' | 'BLOCKED';
  preflightChecks: readonly PreflightCheck[];
  preflightRunning: boolean;
  preflightFeedback: PreflightFeedbackState;
  fixesOpen: boolean;
  dialogRef?: RefObject<HTMLDivElement | null>;
  onSelectStep: (idx: number) => void;
  onBack: () => void;
  onNext: () => void;
  onCheckFolder: () => void;
  onDetectHardware: () => void;
  onApplyRecommended: () => void;
  onPickTitle: () => void;
  onRunPreflight: () => void;
  onOpenPreflightTab: () => void;
  onOpenAllSettingsTab: () => void;
  onOpenControlsTab: () => void;
  onOpenCompactPlay: () => void;
  onOpenPitWall: () => void;
  onToggleFixes: () => void;
  onCloseFixes: () => void;
  onDismiss?: () => void;
}

export function QuickGuideView(p: QuickGuideViewProps) {
  const step = QUICK_GUIDE_STEPS[p.stepIndex];
  const isFirst = p.stepIndex === 0;
  const isLast = p.stepIndex === QUICK_GUIDE_STEPS.length - 1;
  const passCount = p.preflightChecks.filter((c) => c.status === 'pass').length;
  const checkCount = p.preflightChecks.filter((c) => c.status === 'check').length;
  const blockedCount = p.preflightChecks.filter((c) => c.status === 'blocked').length;

  const detectedHz =
    p.activeProbe && p.activeProbe.display_refresh_hz > 0 ? p.activeProbe.display_refresh_hz : null;

  const hasHardwareView = p.hwSnapshot !== null || p.gpuChecked;
  const deferredLabels = p.recommendation.deferredRows.map((row) => row.label).join(', ');
  const deferredMentionsVrr =
    p.recommendation.vrrMatters && p.recommendation.deferredRows.some((row) => row.id === 'target-fps');
  const applyButtonLabel =
    hasHardwareView && p.recommendation.tickedRows.length === 0
      ? p.recommendation.deferredRows.length === 0
        ? 'Settings already match'
        : 'Review remaining in All Settings'
      : 'Apply recommended settings';

  const content = (
    <div
      ref={p.variant === 'modal' ? p.dialogRef : undefined}
      tabIndex={p.variant === 'modal' ? -1 : undefined}
      className={`qg-card ${p.variant === 'modal' ? 'is-modal' : 'is-page'}`}
      role={p.variant === 'modal' ? 'dialog' : undefined}
      aria-modal={p.variant === 'modal' ? true : undefined}
      aria-labelledby="qg-step-heading"
    >
      <div className="qg-header">
        <div>
          <div className="qg-eyebrow">
            <span className="kd-lamp is-live" />
            <span>NOHITCH QUICK GUIDE</span>
            <span className="qg-eyebrow-sep">·</span>
            <span>{`Step ${step.stepNumber} of ${QUICK_GUIDE_STEPS.length}`}</span>
          </div>
          <h2 id="qg-step-heading" className="qg-title">
            {step.title} — {step.headline}
          </h2>
        </div>
        {p.variant === 'modal' && p.onDismiss && (
          <button
            type="button"
            className="qg-close-btn"
            aria-label="Close Quick Guide"
            onClick={p.onDismiss}
          >
            ×
          </button>
        )}
      </div>

      <div className="qg-rail" role="tablist" aria-label="Quick Guide steps">
        {QUICK_GUIDE_STEPS.map((item, idx) => (
          <button
            key={item.id}
            type="button"
            role="tab"
            aria-selected={idx === p.stepIndex}
            className={`qg-rail-step ${idx === p.stepIndex ? 'is-active' : ''} ${idx < p.stepIndex ? 'is-visited' : ''}`}
            onClick={() => p.onSelectStep(idx)}
          >
            <span className="qg-rail-num">{item.stepNumber}</span>
            <span className="qg-rail-name">{item.title}</span>
          </button>
        ))}
      </div>

      <div className="qg-body">
        <div className="qg-visual-col">
          <QuickGuideIllustration
            stepId={step.id}
            paused={p.paused}
            folderState={p.folderStatus.state}
            gpuDetected={p.activeProbe !== null}
            gpuLabel={p.hwSnapshot?.gpu}
            gpuMeta={p.hwSnapshot ? `${p.hwSnapshot.vram} · ${p.hwSnapshot.display}` : undefined}
            detectedHz={detectedHz}
            titlePicked={p.titleExe.trim().length > 0}
            preflightVerdict={p.preflightVerdict}
          />
        </div>

        <div className="qg-copy-col">
          <p className="qg-summary">{step.summary}</p>
          <ul className="qg-bullets">
            {step.bullets.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>

          {/* Card 1: Live Folder Check */}
          {step.id === 'folder' && (
            <div className="qg-action-box">
              <div className="qg-status-row">
                <span
                  className={`qg-badge ${
                    p.folderStatus.state === 'safe'
                      ? 'is-green'
                      : p.folderStatus.state === 'warning'
                        ? 'is-red'
                        : 'is-amber'
                  }`}
                >
                  {p.folderStatus.state === 'safe'
                    ? 'SAFE FOLDER'
                    : p.folderStatus.state === 'warning'
                      ? 'ACTION NEEDED'
                      : 'DESKTOP CHECK'}
                </span>
                <span className="qg-status-head">{p.folderStatus.headline}</span>
              </div>
              {p.folderStatus.path && <div className="qg-path-line">{p.folderStatus.path}</div>}
              <div className="kd-subtitle" style={{ marginTop: 0 }}>
                {p.folderChecked && !p.activeProbe
                  ? 'Preview mode — live folder inspection runs inside the Windows desktop app.'
                  : p.folderStatus.detail}
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={p.probing}
                  onClick={p.onCheckFolder}
                >
                  {p.probing ? 'Checking folder…' : 'Check my folder'}
                </button>
              </div>
            </div>
          )}

          {/* Card 2: Detect GPU + Real Balanced Apply */}
          {step.id === 'gpu' && (
            <div className="qg-action-box">
              {p.hwSnapshot ? (
                <div className="qg-hw-grid">
                  <div className="qg-hw-cell">
                    <span className="kd-label">GPU</span>
                    <strong>{p.hwSnapshot.gpu}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">VRAM</span>
                    <strong>{p.hwSnapshot.vram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">System RAM</span>
                    <strong>{p.hwSnapshot.ram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">Display</span>
                    <strong>{p.hwSnapshot.display}</strong>
                  </div>
                </div>
              ) : (
                <div className="kd-subtitle" style={{ marginTop: 0 }}>
                  {p.gpuChecked
                    ? 'Preview mode — live DXGI hardware probing runs in the Windows desktop app. Safe fallback values are shown below.'
                    : 'Click Detect my hardware to read your GPU, VRAM, RAM, and display refresh rate.'}
                </div>
              )}

              {hasHardwareView && (
                <div className="qg-rec-line">
                  {p.recommendation.tickedRows.length > 0 ? (
                    <>
                      <span className="kd-label">Apply will update these balanced settings:</span>
                      <ul className="qg-rec-list">
                        {p.recommendation.tickedRows.map((row) => (
                          <li key={row.id}>
                            <strong>{row.label}:</strong> {formatQuickGuideRowValue(row, 'now')} →{' '}
                            <strong>{formatQuickGuideRowValue(row, 'recommended')}</strong>
                          </li>
                        ))}
                      </ul>
                      {p.recommendation.deferredRows.length > 0 && (
                        <div className="qg-rec-note">
                          {deferredMentionsVrr
                            ? `Untouched here (${deferredLabels}): confirm G-SYNC / FreeSync in All Settings to review or apply them.`
                            : `Untouched here (${deferredLabels}): review in All Settings.`}
                        </div>
                      )}
                    </>
                  ) : p.recommendation.deferredRows.length === 0 ? (
                    <span>All balanced settings already match your hardware.</span>
                  ) : (
                    <span>
                      {deferredMentionsVrr
                        ? `Remaining settings untouched here: ${deferredLabels}. Open All Settings to confirm G-SYNC / FreeSync and review or apply them.`
                        : `Remaining settings untouched here: ${deferredLabels}. Open All Settings to review or apply them.`}
                    </span>
                  )}
                </div>
              )}

              {p.applyFeedback && (
                <div role="status" className="qg-feedback is-green">
                  {p.applyFeedback}
                </div>
              )}

              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={p.probing}
                  onClick={p.onDetectHardware}
                >
                  {p.probing ? 'Detecting…' : p.hwSnapshot ? 'Detect again' : 'Detect my hardware'}
                </button>
                <button
                  type="button"
                  className="kd-key"
                  disabled={!hasHardwareView || p.recommendation.ticked.length === 0}
                  onClick={p.onApplyRecommended}
                >
                  {applyButtonLabel}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={p.onOpenAllSettingsTab}
                >
                  Open All Settings
                </button>
              </div>
            </div>
          )}

          {/* Card 3: Pick Title .exe */}
          {step.id === 'title' && (
            <div className="qg-action-box">
              <div className="qg-status-row">
                <span className={`qg-badge ${p.titleExe ? 'is-green' : 'is-amber'}`}>
                  {p.titleExe ? 'TITLE SET' : 'CLEAN-ROOM'}
                </span>
                <span className="qg-status-head">
                  {p.titleExe ? 'Ready to launch your selected title' : 'No title .exe selected yet'}
                </span>
              </div>
              <div className="qg-path-line">
                {p.titleExe || 'Example: C:\\Games\\MyTitle\\title.exe'}
              </div>
              {p.titleFeedback && (
                <div role="status" className="qg-feedback">
                  {p.titleFeedback}
                </div>
              )}
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  onClick={p.onPickTitle}
                >
                  {p.titleExe ? 'Change title .exe…' : 'Pick title .exe…'}
                </button>
              </div>
            </div>
          )}

          {/* Card 4: Live Preflight Lights */}
          {step.id === 'preflight' && (
            <div className="qg-action-box">
              <div className="qg-lights-row">
                <div className={`qg-light-pill ${p.preflightVerdict === 'READY' ? 'is-green' : ''}`}>
                  <span className="qg-light-dot is-green" />
                  <strong>READY</strong>
                  <span>{passCount} clear</span>
                </div>
                <div className={`qg-light-pill ${p.preflightVerdict === 'CHECK' ? 'is-amber' : ''}`}>
                  <span className="qg-light-dot is-amber" />
                  <strong>CHECK</strong>
                  <span>{checkCount} check</span>
                </div>
                <div className={`qg-light-pill ${p.preflightVerdict === 'BLOCKED' ? 'is-red' : ''}`}>
                  <span className="qg-light-dot is-red" />
                  <strong>BLOCKED</strong>
                  <span>{blockedCount} blocked</span>
                </div>
              </div>
              {p.preflightFeedback === 'checked' && (
                <div role="status" className="qg-feedback">
                  {`Preflight checked — verdict ${p.preflightVerdict} (${passCount} clear, ${checkCount} check, ${blockedCount} blocked).`}
                </div>
              )}
              {p.preflightFeedback === 'preview' && (
                <div role="status" className="qg-feedback">
                  {PREFLIGHT_PREVIEW_MESSAGE}
                </div>
              )}
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={p.preflightRunning}
                  onClick={p.onRunPreflight}
                >
                  {p.preflightRunning ? 'Checking Preflight…' : 'Run Preflight check'}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={p.onOpenPreflightTab}
                >
                  Inspect Preflight Health
                </button>
              </div>
            </div>
          )}

          {/* Card 5: Play vs Tune + Quick Fixes Drawer */}
          {step.id === 'modes' && (
            <div className="qg-action-box">
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  onClick={p.onOpenCompactPlay}
                >
                  Open Compact Play
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={p.onOpenPitWall}
                >
                  Open Pit-Wall Bay
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  aria-expanded={p.fixesOpen}
                  aria-controls="qg-quick-fixes-drawer"
                  onClick={p.onToggleFixes}
                >
                  {p.fixesOpen ? 'Hide Quick fixes' : 'Stuck? Quick fixes'}
                </button>
              </div>
            </div>
          )}

          {/* Card 6: Your Controls (PS5, Xbox & PC) */}
          {step.id === 'controls' && (
            <div className="qg-action-box">
              <div className="qg-status-row">
                <span className="qg-badge is-green">AUTO · LOCKABLE</span>
                <span className="qg-status-head">
                  PlayStation, Xbox &amp; PC prompts · F1 in-game peek · Live button tester
                </span>
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  onClick={p.onOpenControlsTab}
                >
                  {QUICK_GUIDE_CONTROLS_CTA}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Expandable Stuck? Quick fixes drawer */}
      {p.fixesOpen && (
        <div id="qg-quick-fixes-drawer" className="qg-fixes-drawer">
          <div className="qg-fixes-head">
            <span className="kd-label">COMMON WINDOWS FIXES</span>
            <button
              type="button"
              className="qg-link-btn"
              onClick={p.onCloseFixes}
            >
              Close fixes
            </button>
          </div>
          <div className="qg-fixes-grid">
            {QUICK_GUIDE_FIXES.map((item) => (
              <div key={item.id} className="qg-fix-item">
                <div className="qg-fix-title">{item.title}</div>
                <div className="qg-fix-symptom">{item.symptom}</div>
                <div className="qg-fix-answer">{item.fix}</div>
              </div>
            ))}
          </div>
        </div>
      )}

      <div className="qg-footer">
        <div className="kd-row-actions">
          <button
            type="button"
            className="kd-key is-muted"
            disabled={isFirst}
            onClick={p.onBack}
          >
            Back
          </button>
          {step.id !== 'modes' && (
            <button
              type="button"
              className="qg-link-btn"
              aria-expanded={p.fixesOpen}
              aria-controls="qg-quick-fixes-drawer"
              onClick={p.onToggleFixes}
            >
              {p.fixesOpen ? 'Hide Quick fixes' : 'Stuck? Quick fixes'}
            </button>
          )}
        </div>

        <div className="kd-row-actions">
          {p.variant === 'modal' && p.onDismiss ? (
            <button type="button" className="kd-key is-muted" onClick={p.onDismiss}>
              Skip
            </button>
          ) : (
            !isLast && (
              <button
                type="button"
                className="kd-key is-muted"
                onClick={p.onOpenCompactPlay}
              >
                Skip to Compact Play
              </button>
            )
          )}
          {!isLast ? (
            <button type="button" className="kd-key" onClick={p.onNext}>
              Next
            </button>
          ) : (
            <button
              type="button"
              className="kd-key"
              onClick={p.onOpenCompactPlay}
            >
              Start in Compact Play
            </button>
          )}
        </div>
      </div>
    </div>
  );

  if (p.variant === 'modal') {
    return <div className="qg-modal-backdrop">{content}</div>;
  }

  return content;
}

export function QuickGuidePanel(props: QuickGuidePanelProps) {
  const safeInitial = Math.max(0, Math.min(QUICK_GUIDE_STEPS.length - 1, props.initialStep ?? 0));
  const [stepIndex, setStepIndex] = useState(safeInitial);
  const [localProbe, setLocalProbe] = useState<HostProbeReport | null>(null);
  const [probing, setProbing] = useState(false);
  const [folderChecked, setFolderChecked] = useState(false);
  const [gpuChecked, setGpuChecked] = useState(false);
  const [applyFeedback, setApplyFeedback] = useState<string | null>(null);
  const [titleFeedback, setTitleFeedback] = useState<string | null>(null);
  const [preflightRunning, setPreflightRunning] = useState(false);
  const [preflightFeedback, setPreflightFeedback] = useState<PreflightFeedbackState>('none');
  const [fixesOpen, setFixesOpen] = useState(false);
  const [nvidiaFiles, setNvidiaFiles] = useState(false);
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const onDismissRef = useRef(props.onDismiss);
  onDismissRef.current = props.onDismiss;

  const activeProbe = props.hostProbe ?? localProbe;

  // Focus the modal dialog ONCE when opened — never on subsequent 60 Hz parent re-renders.
  useEffect(() => {
    if (props.variant !== 'modal') return;
    focusQuickGuideModal(dialogRef.current);
  }, [props.variant]);

  // Attach Escape dismissal once while modal is open, always calling the latest onDismiss ref.
  useEffect(() => {
    if (props.variant !== 'modal') return;
    return attachQuickGuideEscapeListener(
      typeof window !== 'undefined' ? window : null,
      () => onDismissRef.current
    );
  }, [props.variant]);

  const folderStatus = useMemo(() => assessFolderStatus(activeProbe), [activeProbe]);
  const hwSnapshot = useMemo(
    () => (activeProbe ? formatHardwareSnapshot(activeProbe) : null),
    [activeProbe]
  );
  // NVIDIA's files decide DLSS or FSR on RTX cards: read whenever the probe changes.
  useEffect(() => {
    if (!props.nvidiaStatus) return;
    let live = true;
    props
      .nvidiaStatus()
      .then((status) => {
        if (live) setNvidiaFiles(status?.ready === true);
      })
      .catch(() => {
        if (live) setNvidiaFiles(false);
      });
    return () => {
      live = false;
    };
  }, [activeProbe, props.nvidiaStatus]);

  const recommendation = useMemo(
    () =>
      computeQuickGuideRecommendation(
        activeProbe,
        props.currentSettings,
        props.touchedSettings,
        props.hardwareTier,
        nvidiaFiles
      ),
    [activeProbe, props.currentSettings, props.touchedSettings, props.hardwareTier, nvidiaFiles]
  );

  const runLiveProbe = async (origin: 'folder' | 'gpu') => {
    if (probing) return;
    setProbing(true);
    try {
      const result = await props.onRunProbe();
      if (result) setLocalProbe(result);
      if (origin === 'folder') setFolderChecked(true);
      if (origin === 'gpu') {
        setGpuChecked(true);
        setApplyFeedback(null);
      }
    } finally {
      setProbing(false);
    }
  };

  const handleApplyRecommended = () => {
    setApplyFeedback(
      applyQuickGuideRecommendation(recommendation, activeProbe, props.onApplyAutoDetect)
    );
  };

  const handlePickTitleClick = async () => {
    setTitleFeedback(null);
    const picked = await props.onPickTitle();
    if (picked) {
      setTitleFeedback(`Saved title path: ${picked}`);
    } else if (!props.isLiveDesktop) {
      setTitleFeedback('Preview mode — picking a title .exe runs in the NoHitch desktop app.');
    }
  };

  const handleRunPreflightClick = async () => {
    if (preflightRunning) return;
    setPreflightRunning(true);
    setPreflightFeedback('none');
    try {
      const { report, feedback } = await executeQuickGuidePreflightCheck(props.onRunPreflight);
      if (report) setLocalProbe(report);
      setPreflightFeedback(feedback);
    } finally {
      setPreflightRunning(false);
    }
  };

  const handleJump = (action: () => void) => {
    action();
    if (props.variant === 'modal') props.onDismiss?.();
  };

  return (
    <QuickGuideView
      variant={props.variant}
      stepIndex={stepIndex}
      paused={props.paused}
      activeProbe={activeProbe}
      folderStatus={folderStatus}
      hwSnapshot={hwSnapshot}
      recommendation={recommendation}
      probing={probing}
      folderChecked={folderChecked}
      gpuChecked={gpuChecked}
      applyFeedback={applyFeedback}
      titleExe={props.titleExe}
      titleFeedback={titleFeedback}
      preflightVerdict={props.preflightVerdict}
      preflightChecks={props.preflightChecks}
      preflightRunning={preflightRunning}
      preflightFeedback={preflightFeedback}
      fixesOpen={fixesOpen}
      dialogRef={dialogRef}
      onSelectStep={setStepIndex}
      onBack={() => setStepIndex((i) => Math.max(0, i - 1))}
      onNext={() => setStepIndex((i) => Math.min(QUICK_GUIDE_STEPS.length - 1, i + 1))}
      onCheckFolder={() => void runLiveProbe('folder')}
      onDetectHardware={() => void runLiveProbe('gpu')}
      onApplyRecommended={handleApplyRecommended}
      onPickTitle={() => void handlePickTitleClick()}
      onRunPreflight={() => void handleRunPreflightClick()}
      onOpenPreflightTab={() => handleJump(props.onOpenPreflightTab)}
      onOpenAllSettingsTab={() => handleJump(props.onOpenAllSettingsTab)}
      onOpenControlsTab={() => handleJump(props.onOpenControlsTab)}
      onOpenCompactPlay={() => handleJump(props.onOpenCompactPlay)}
      onOpenPitWall={() => handleJump(props.onOpenPitWall)}
      onToggleFixes={() => setFixesOpen((open) => !open)}
      onCloseFixes={() => setFixesOpen(false)}
      onDismiss={props.onDismiss}
    />
  );
}
