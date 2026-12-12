import { useEffect, useMemo, useRef, useState, type RefObject } from 'react';
import {
  QUICK_GUIDE_STEPS,
  assessFolderStatus,
  computeQuickGuideRecommendation,
  formatHardwareSnapshot,
  formatQuickGuideRowValue,
  getQuickGuideFixes,
  getQuickGuideSteps,
  type FolderStatusView,
  type QuickGuideRecommendationBundle,
} from '../contracts/quickGuide';
import type { LaunchSettingId, SettingsState } from '../contracts/settingOrigins';
import type { ApplyResult } from '../contracts/setupSheet';
import type { HardwareVendor, PreflightCheck } from '../contracts/telemetry';
import type { NvidiaFilesStatus } from '../contracts/nvidiaFiles';
import type { HostProbeReport } from '../services/tauriBridge';
import { QuickGuideIllustration } from './QuickGuideIllustrations';
import { useI18n } from '../i18n/context';
import { defaultTranslate, formatVerdict, type TranslateFn } from '../i18n/formatters';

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
  t?: TranslateFn;
}

export function QuickGuideView(p: QuickGuideViewProps) {
  const t = p.t ?? defaultTranslate;
  const steps = getQuickGuideSteps(t);
  const fixes = getQuickGuideFixes(t);
  const step = steps[p.stepIndex];
  const isFirst = p.stepIndex === 0;
  const isLast = p.stepIndex === steps.length - 1;
  const passCount = p.preflightChecks.filter((c) => c.status === 'pass').length;
  const checkCount = p.preflightChecks.filter((c) => c.status === 'check').length;
  const blockedCount = p.preflightChecks.filter((c) => c.status === 'blocked').length;

  const detectedHz =
    p.activeProbe && p.activeProbe.display_refresh_hz > 0 ? p.activeProbe.display_refresh_hz : null;

  const hasHardwareView = p.hwSnapshot !== null || p.gpuChecked;
  const deferredLabels = p.recommendation.deferredRows.map((row) => row.label).join(t('common.listSeparator'));
  const deferredMentionsVrr =
    p.recommendation.vrrMatters && p.recommendation.deferredRows.some((row) => row.id === 'target-fps');
  const applyButtonLabel =
    hasHardwareView && p.recommendation.tickedRows.length === 0
      ? p.recommendation.deferredRows.length === 0
        ? t('quickGuide.gpu.applyAlreadyMatch')
        : t('quickGuide.gpu.applyReviewRemaining')
      : t('quickGuide.gpu.applyButton');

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
            <span>{t('quickGuide.eyebrow')}</span>
            <span className="qg-eyebrow-sep">·</span>
            <span>{t('quickGuide.stepOf', { step: step.stepNumber, total: steps.length })}</span>
          </div>
          <h2 id="qg-step-heading" className="qg-title">
            {step.title} — {step.headline}
          </h2>
        </div>
        {p.variant === 'modal' && p.onDismiss && (
          <button
            type="button"
            className="qg-close-btn"
            aria-label={t('quickGuide.closeAria')}
            onClick={p.onDismiss}
          >
            ×
          </button>
        )}
      </div>

      <div className="qg-rail" role="tablist" aria-label={t('quickGuide.stepsAria')}>
        {steps.map((item, idx) => (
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
                    ? t('quickGuide.folder.badgeSafe')
                    : p.folderStatus.state === 'warning'
                      ? t('quickGuide.folder.badgeWarning')
                      : t('quickGuide.folder.badgePreview')}
                </span>
                <span className="qg-status-head">{p.folderStatus.headline}</span>
              </div>
              {p.folderStatus.path && (
                <div className="qg-path-line">
                  <bdi dir="ltr">{p.folderStatus.path}</bdi>
                </div>
              )}
              <div className="kd-subtitle" style={{ marginTop: 0 }}>
                {p.folderChecked && !p.activeProbe
                  ? t('quickGuide.folder.previewChecked')
                  : p.folderStatus.detail}
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={p.probing}
                  onClick={p.onCheckFolder}
                >
                  {p.probing ? t('quickGuide.folder.checking') : t('quickGuide.folder.checkButton')}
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
                    <span className="kd-label">{t('quickGuide.gpu.labelGpu')}</span>
                    <strong>
                      <bdi dir="ltr">{p.hwSnapshot.gpu}</bdi>
                    </strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">{t('quickGuide.gpu.labelVram')}</span>
                    <strong>{p.hwSnapshot.vram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">{t('quickGuide.gpu.labelRam')}</span>
                    <strong>{p.hwSnapshot.ram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">{t('quickGuide.gpu.labelDisplay')}</span>
                    <strong>{p.hwSnapshot.display}</strong>
                  </div>
                </div>
              ) : (
                <div className="kd-subtitle" style={{ marginTop: 0 }}>
                  {p.gpuChecked
                    ? t('quickGuide.gpu.previewChecked')
                    : t('quickGuide.gpu.clickPrompt')}
                </div>
              )}

              {hasHardwareView && (
                <div className="qg-rec-line">
                  {p.recommendation.tickedRows.length > 0 ? (
                    <>
                      <span className="kd-label">{t('quickGuide.gpu.willUpdate')}</span>
                      <ul className="qg-rec-list">
                        {p.recommendation.tickedRows.map((row) => (
                          <li key={row.id}>
                            <strong>{row.label}:</strong> {formatQuickGuideRowValue(row, 'now', t)}{' '}
                            <span className="kd-arrow-dir" aria-hidden="true">→</span>{' '}
                            <strong>{formatQuickGuideRowValue(row, 'recommended', t)}</strong>
                          </li>
                        ))}
                      </ul>
                      {p.recommendation.deferredRows.length > 0 && (
                        <div className="qg-rec-note">
                          {deferredMentionsVrr
                            ? t('quickGuide.gpu.untouchedVrr', { labels: deferredLabels })
                            : t('quickGuide.gpu.untouchedGeneric', { labels: deferredLabels })}
                        </div>
                      )}
                    </>
                  ) : p.recommendation.deferredRows.length === 0 ? (
                    <span>{t('quickGuide.gpu.allMatch')}</span>
                  ) : (
                    <span>
                      {deferredMentionsVrr
                        ? t('quickGuide.gpu.remainingVrr', { labels: deferredLabels })
                        : t('quickGuide.gpu.remainingGeneric', { labels: deferredLabels })}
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
                  {p.probing
                    ? t('quickGuide.gpu.detecting')
                    : p.hwSnapshot
                      ? t('quickGuide.gpu.detectAgain')
                      : t('quickGuide.gpu.detectButton')}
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
                  {t('quickGuide.gpu.openAllSettings')}
                </button>
              </div>
            </div>
          )}

          {/* Card 3: Pick Title .exe */}
          {step.id === 'title' && (
            <div className="qg-action-box">
              <div className="qg-status-row">
                <span className={`qg-badge ${p.titleExe ? 'is-green' : 'is-amber'}`}>
                  {p.titleExe ? t('quickGuide.title.badgeSet') : t('quickGuide.title.badgeEmpty')}
                </span>
                <span className="qg-status-head">
                  {p.titleExe ? t('quickGuide.title.headSet') : t('quickGuide.title.headEmpty')}
                </span>
              </div>
              <div className="qg-path-line">
                {p.titleExe ? <bdi dir="ltr">{p.titleExe}</bdi> : t('quickGuide.title.examplePath')}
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
                  {p.titleExe ? t('quickGuide.title.changeButton') : t('quickGuide.title.pickButton')}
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
                  <strong>{formatVerdict('READY', t)}</strong>
                  <span>{t('quickGuide.preflight.clearCount', { count: passCount })}</span>
                </div>
                <div className={`qg-light-pill ${p.preflightVerdict === 'CHECK' ? 'is-amber' : ''}`}>
                  <span className="qg-light-dot is-amber" />
                  <strong>{formatVerdict('CHECK', t)}</strong>
                  <span>{t('quickGuide.preflight.checkCount', { count: checkCount })}</span>
                </div>
                <div className={`qg-light-pill ${p.preflightVerdict === 'BLOCKED' ? 'is-red' : ''}`}>
                  <span className="qg-light-dot is-red" />
                  <strong>{formatVerdict('BLOCKED', t)}</strong>
                  <span>{t('quickGuide.preflight.blockedCount', { count: blockedCount })}</span>
                </div>
              </div>
              {p.preflightFeedback === 'checked' && (
                <div role="status" className="qg-feedback">
                  {t('quickGuide.preflight.checkedFeedback', {
                    verdict: formatVerdict(p.preflightVerdict, t),
                    pass: passCount,
                    check: checkCount,
                    blocked: blockedCount,
                  })}
                </div>
              )}
              {p.preflightFeedback === 'preview' && (
                <div role="status" className="qg-feedback">
                  {t('quickGuide.preflight.previewFeedback')}
                </div>
              )}
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={p.preflightRunning}
                  onClick={p.onRunPreflight}
                >
                  {p.preflightRunning ? t('quickGuide.preflight.checkingButton') : t('quickGuide.preflight.runButton')}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={p.onOpenPreflightTab}
                >
                  {t('quickGuide.preflight.inspectButton')}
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
                  {t('quickGuide.modes.openCompact')}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={p.onOpenPitWall}
                >
                  {t('quickGuide.modes.openPitwall')}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  aria-expanded={p.fixesOpen}
                  aria-controls="qg-quick-fixes-drawer"
                  onClick={p.onToggleFixes}
                >
                  {p.fixesOpen ? t('quickGuide.fixes.hideButton') : t('quickGuide.fixes.showButton')}
                </button>
              </div>
            </div>
          )}

          {/* Card 6: Your Controls (PS5, Xbox & PC) */}
          {step.id === 'controls' && (
            <div className="qg-action-box">
              <div className="qg-status-row">
                <span className="qg-badge is-green">{t('quickGuide.controls.badge')}</span>
                <span className="qg-status-head">{t('quickGuide.controls.statusHead')}</span>
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  onClick={p.onOpenControlsTab}
                >
                  {t('quickGuide.controls.cta')}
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
            <span className="kd-label">{t('quickGuide.fixes.heading')}</span>
            <button
              type="button"
              className="qg-link-btn"
              onClick={p.onCloseFixes}
            >
              {t('quickGuide.fixes.closeButton')}
            </button>
          </div>
          <div className="qg-fixes-grid">
            {fixes.map((item) => (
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
            {t('quickGuide.nav.back')}
          </button>
          {step.id !== 'modes' && (
            <button
              type="button"
              className="qg-link-btn"
              aria-expanded={p.fixesOpen}
              aria-controls="qg-quick-fixes-drawer"
              onClick={p.onToggleFixes}
            >
              {p.fixesOpen ? t('quickGuide.fixes.hideButton') : t('quickGuide.fixes.showButton')}
            </button>
          )}
        </div>

        <div className="kd-row-actions">
          {p.variant === 'modal' && p.onDismiss ? (
            <button type="button" className="kd-key is-muted" onClick={p.onDismiss}>
              {t('quickGuide.nav.skip')}
            </button>
          ) : (
            !isLast && (
              <button
                type="button"
                className="kd-key is-muted"
                onClick={p.onOpenCompactPlay}
              >
                {t('quickGuide.nav.skipToCompact')}
              </button>
            )
          )}
          {!isLast ? (
            <button type="button" className="kd-key" onClick={p.onNext}>
              {t('quickGuide.nav.next')}
            </button>
          ) : (
            <button
              type="button"
              className="kd-key"
              onClick={p.onOpenCompactPlay}
            >
              {t('quickGuide.nav.startCompact')}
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
  const { t, tBackend } = useI18n();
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

  const folderStatus = useMemo(() => assessFolderStatus(activeProbe, t, tBackend), [activeProbe, t, tBackend]);
  const hwSnapshot = useMemo(
    () => (activeProbe ? formatHardwareSnapshot(activeProbe, t) : null),
    [activeProbe, t]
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
        nvidiaFiles,
        t
      ),
    [activeProbe, props.currentSettings, props.touchedSettings, props.hardwareTier, nvidiaFiles, t]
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
      setTitleFeedback(t('quickGuide.title.savedFeedback', { path: picked }));
    } else if (!props.isLiveDesktop) {
      setTitleFeedback(t('quickGuide.title.previewFeedback'));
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
      t={t}
    />
  );
}
