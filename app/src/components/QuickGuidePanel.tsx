import { useEffect, useMemo, useState } from 'react';
import {
  QUICK_GUIDE_FIXES,
  QUICK_GUIDE_STEPS,
  assessFolderStatus,
  computeQuickGuideRecommendation,
  formatHardwareSnapshot,
} from '../contracts/quickGuide';
import type { LaunchSettingId, SettingsState } from '../contracts/settingOrigins';
import type { ApplyResult } from '../contracts/setupSheet';
import type { HardwareVendor, PreflightCheck } from '../contracts/telemetry';
import type { HostProbeReport } from '../services/tauriBridge';
import { QuickGuideIllustration } from './QuickGuideIllustrations';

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
  onRunPreflight: () => void;
  onOpenPreflightTab: () => void;
  onOpenAllSettingsTab: () => void;
  onOpenCompactPlay: () => void;
  onOpenPitWall: () => void;
  onDismiss?: () => void;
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
  const [preflightRefreshed, setPreflightRefreshed] = useState(false);
  const [fixesOpen, setFixesOpen] = useState(false);

  const activeProbe = props.hostProbe ?? localProbe;
  const step = QUICK_GUIDE_STEPS[stepIndex];
  const isFirst = stepIndex === 0;
  const isLast = stepIndex === QUICK_GUIDE_STEPS.length - 1;

  // Escape closes the first-run modal cleanly.
  useEffect(() => {
    if (props.variant !== 'modal' || !props.onDismiss) return;
    const onKeyDown = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        props.onDismiss?.();
      }
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [props.variant, props.onDismiss]);

  const folderStatus = useMemo(() => assessFolderStatus(activeProbe), [activeProbe]);
  const hwSnapshot = useMemo(
    () => (activeProbe ? formatHardwareSnapshot(activeProbe) : null),
    [activeProbe]
  );
  const recommendation = useMemo(
    () =>
      computeQuickGuideRecommendation(
        activeProbe,
        props.currentSettings,
        props.touchedSettings,
        props.hardwareTier
      ),
    [activeProbe, props.currentSettings, props.touchedSettings, props.hardwareTier]
  );

  const passCount = props.preflightChecks.filter((c) => c.status === 'pass').length;
  const checkCount = props.preflightChecks.filter((c) => c.status === 'check').length;
  const blockedCount = props.preflightChecks.filter((c) => c.status === 'blocked').length;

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
    const result = recommendation.apply();
    props.onApplyAutoDetect(result, activeProbe);
    setApplyFeedback(result.summary);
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

  const handleRunPreflightClick = () => {
    props.onRunPreflight();
    setPreflightRefreshed(true);
  };

  const handleJump = (action: () => void) => {
    action();
    if (props.variant === 'modal') props.onDismiss?.();
  };

  const content = (
    <div
      className={`qg-card ${props.variant === 'modal' ? 'is-modal' : 'is-page'}`}
      role={props.variant === 'modal' ? 'dialog' : undefined}
      aria-modal={props.variant === 'modal' ? true : undefined}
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
        {props.variant === 'modal' && props.onDismiss && (
          <button
            type="button"
            className="qg-close-btn"
            aria-label="Close Quick Guide"
            onClick={props.onDismiss}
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
            aria-selected={idx === stepIndex}
            className={`qg-rail-step ${idx === stepIndex ? 'is-active' : ''} ${idx < stepIndex ? 'is-visited' : ''}`}
            onClick={() => setStepIndex(idx)}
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
            paused={props.paused}
            folderState={folderStatus.state}
            gpuDetected={activeProbe !== null}
            gpuLabel={hwSnapshot?.gpu}
            gpuMeta={hwSnapshot ? `${hwSnapshot.vram} · ${hwSnapshot.display}` : undefined}
            titlePicked={props.titleExe.trim().length > 0}
            preflightVerdict={props.preflightVerdict}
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
                    folderStatus.state === 'safe'
                      ? 'is-green'
                      : folderStatus.state === 'warning'
                        ? 'is-red'
                        : 'is-amber'
                  }`}
                >
                  {folderStatus.state === 'safe'
                    ? 'SAFE FOLDER'
                    : folderStatus.state === 'warning'
                      ? 'ACTION NEEDED'
                      : 'DESKTOP CHECK'}
                </span>
                <span className="qg-status-head">{folderStatus.headline}</span>
              </div>
              {folderStatus.path && <div className="qg-path-line">{folderStatus.path}</div>}
              <div className="kd-subtitle" style={{ marginTop: 0 }}>
                {folderChecked && !activeProbe
                  ? 'Preview mode — live folder inspection runs inside the Windows desktop app.'
                  : folderStatus.detail}
              </div>
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={probing}
                  onClick={() => void runLiveProbe('folder')}
                >
                  {probing ? 'Checking folder…' : 'Check my folder'}
                </button>
              </div>
            </div>
          )}

          {/* Card 2: Detect GPU + Real Balanced Apply */}
          {step.id === 'gpu' && (
            <div className="qg-action-box">
              {hwSnapshot ? (
                <div className="qg-hw-grid">
                  <div className="qg-hw-cell">
                    <span className="kd-label">GPU</span>
                    <strong>{hwSnapshot.gpu}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">VRAM</span>
                    <strong>{hwSnapshot.vram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">System RAM</span>
                    <strong>{hwSnapshot.ram}</strong>
                  </div>
                  <div className="qg-hw-cell">
                    <span className="kd-label">Display</span>
                    <strong>{hwSnapshot.display}</strong>
                  </div>
                </div>
              ) : (
                <div className="kd-subtitle" style={{ marginTop: 0 }}>
                  {gpuChecked
                    ? 'Preview mode — live DXGI hardware probing runs in the Windows desktop app. Safe fallback values are shown below.'
                    : 'Click Detect my hardware to read your GPU, VRAM, RAM, and display refresh rate.'}
                </div>
              )}

              {(hwSnapshot || gpuChecked) && (
                <div className="qg-rec-line">
                  <span className="kd-label">Balanced recommendation:</span>{' '}
                  <strong>
                    {recommendation.rec.profile.upscalerMode} · {recommendation.rec.profile.targetFps} FPS ·{' '}
                    {recommendation.rec.profile.compileWorkersCap} compile workers
                  </strong>
                </div>
              )}

              {applyFeedback && (
                <div role="status" className="qg-feedback is-green">
                  {applyFeedback}
                </div>
              )}

              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  disabled={probing}
                  onClick={() => void runLiveProbe('gpu')}
                >
                  {probing ? 'Detecting…' : hwSnapshot ? 'Detect again' : 'Detect my hardware'}
                </button>
                <button
                  type="button"
                  className="kd-key"
                  disabled={(!hwSnapshot && !gpuChecked) || recommendation.ticked.length === 0}
                  onClick={handleApplyRecommended}
                >
                  {recommendation.ticked.length === 0 && (hwSnapshot || gpuChecked)
                    ? 'Settings already match'
                    : 'Apply recommended settings'}
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => handleJump(props.onOpenAllSettingsTab)}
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
                <span className={`qg-badge ${props.titleExe ? 'is-green' : 'is-amber'}`}>
                  {props.titleExe ? 'TITLE SET' : 'CLEAN-ROOM'}
                </span>
                <span className="qg-status-head">
                  {props.titleExe ? 'Ready to launch your selected title' : 'No title .exe selected yet'}
                </span>
              </div>
              <div className="qg-path-line">
                {props.titleExe || 'Example: C:\\Games\\MyTitle\\title.exe'}
              </div>
              {titleFeedback && (
                <div role="status" className="qg-feedback">
                  {titleFeedback}
                </div>
              )}
              <div className="kd-row-actions">
                <button
                  type="button"
                  className="kd-key"
                  onClick={() => void handlePickTitleClick()}
                >
                  {props.titleExe ? 'Change title .exe…' : 'Pick title .exe…'}
                </button>
              </div>
            </div>
          )}

          {/* Card 4: Live Preflight Lights */}
          {step.id === 'preflight' && (
            <div className="qg-action-box">
              <div className="qg-lights-row">
                <div className={`qg-light-pill ${props.preflightVerdict === 'READY' ? 'is-green' : ''}`}>
                  <span className="qg-light-dot is-green" />
                  <strong>READY</strong>
                  <span>{passCount} clear</span>
                </div>
                <div className={`qg-light-pill ${props.preflightVerdict === 'CHECK' ? 'is-amber' : ''}`}>
                  <span className="qg-light-dot is-amber" />
                  <strong>CHECK</strong>
                  <span>{checkCount} check</span>
                </div>
                <div className={`qg-light-pill ${props.preflightVerdict === 'BLOCKED' ? 'is-red' : ''}`}>
                  <span className="qg-light-dot is-red" />
                  <strong>BLOCKED</strong>
                  <span>{blockedCount} blocked</span>
                </div>
              </div>
              {preflightRefreshed && (
                <div role="status" className="qg-feedback">
                  {`Preflight checked — verdict ${props.preflightVerdict} (${passCount} clear, ${checkCount} check, ${blockedCount} blocked).`}
                </div>
              )}
              <div className="kd-row-actions">
                <button type="button" className="kd-key" onClick={handleRunPreflightClick}>
                  Run Preflight check
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => handleJump(props.onOpenPreflightTab)}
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
                  onClick={() => handleJump(props.onOpenCompactPlay)}
                >
                  Open Compact Play
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => handleJump(props.onOpenPitWall)}
                >
                  Open Pit-Wall Bay
                </button>
                <button
                  type="button"
                  className="kd-key is-muted"
                  aria-expanded={fixesOpen}
                  aria-controls="qg-quick-fixes-drawer"
                  onClick={() => setFixesOpen((open) => !open)}
                >
                  {fixesOpen ? 'Hide Quick fixes' : 'Stuck? Quick fixes'}
                </button>
              </div>
            </div>
          )}
        </div>
      </div>

      {/* Expandable Stuck? Quick fixes drawer */}
      {fixesOpen && (
        <div id="qg-quick-fixes-drawer" className="qg-fixes-drawer">
          <div className="qg-fixes-head">
            <span className="kd-label">COMMON WINDOWS FIXES</span>
            <button
              type="button"
              className="qg-link-btn"
              onClick={() => setFixesOpen(false)}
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
            onClick={() => setStepIndex((i) => Math.max(0, i - 1))}
          >
            Back
          </button>
          {step.id !== 'modes' && (
            <button
              type="button"
              className="qg-link-btn"
              aria-expanded={fixesOpen}
              aria-controls="qg-quick-fixes-drawer"
              onClick={() => setFixesOpen((open) => !open)}
            >
              {fixesOpen ? 'Hide Quick fixes' : 'Stuck? Quick fixes'}
            </button>
          )}
        </div>

        <div className="kd-row-actions">
          {props.variant === 'modal' && props.onDismiss && (
            <button type="button" className="kd-key is-muted" onClick={props.onDismiss}>
              Skip
            </button>
          )}
          {!isLast ? (
            <button
              type="button"
              className="kd-key"
              onClick={() => setStepIndex((i) => Math.min(QUICK_GUIDE_STEPS.length - 1, i + 1))}
            >
              Next
            </button>
          ) : (
            <button
              type="button"
              className="kd-key"
              onClick={() => handleJump(props.onOpenCompactPlay)}
            >
              Start in Compact Play
            </button>
          )}
        </div>
      </div>
    </div>
  );

  if (props.variant === 'modal') {
    return (
      <div className="qg-modal-backdrop">
        {content}
      </div>
    );
  }

  return content;
}
