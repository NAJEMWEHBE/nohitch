import { useState } from 'react';
import {
  NOT_BUILT_LABEL,
  SETUP_PREVIEW_LABEL,
  SETUP_STEPS,
  setupStepStatus,
  type HostProbeRunState,
  type SetupStep,
} from '../contracts/setupWizard';
import { NO_REPLACEMENT_SHADERS_LABEL } from '../contracts/telemetry';

interface SetupWizardPanelProps {
  shaderCount: number;
  hardwareLabel: string;
  hostProbeSummary: string | null;
  onRunHostProbe: () => void;
  onComplete: () => void;
}

const CHECKSUM_RECOVERY_PREVIEW =
  'If a download did not match its checksum, it would be discarded and nothing installed. The Deck downloads nothing today, so this card is a preview.';
const CRASH_ROLLBACK_PREVIEW =
  'After a crash, the Deck would restore your last working Tuning Profile. It does not do this today, so this card is a preview.';

export function SetupWizardPanel({
  shaderCount,
  hardwareLabel,
  hostProbeSummary,
  onRunHostProbe,
  onComplete,
}: SetupWizardPanelProps) {
  // Only the real host probe runs; there is no timer and no simulated progress.
  const [probeRun, setProbeRun] = useState<HostProbeRunState>('not-run');
  const [recoveryPreview, setRecoveryPreview] = useState<string | null>(null);

  const performedSteps = SETUP_STEPS.filter((s) => s.performed);
  const previewSteps = SETUP_STEPS.filter((s) => !s.performed);

  const runProbe = () => {
    setRecoveryPreview(null);
    setProbeRun('requested');
    onRunHostProbe();
  };

  const stepRow = (step: SetupStep) => {
    const status = setupStepStatus(step, probeRun, hostProbeSummary);
    return (
      <div key={step.id} className="kd-check-row">
        <span className={`kd-lamp ${step.performed && hostProbeSummary ? 'is-live' : ''}`} />
        <strong style={{ fontWeight: 600 }}>{step.title}</strong>
        <span style={{ color: 'var(--kd-text-mid)' }}>{step.detail}</span>
        <span style={{ color: status === 'Checked' ? 'var(--kd-text-hi)' : 'var(--kd-text-low)', fontWeight: 600 }}>
          {status}
        </span>
      </div>
    );
  };

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">Guided setup</h2>
            <div className="kd-subtitle">
              Clean-room promise: NoHitch never touches DRM, keys, decryption, or game dumps.
            </div>
          </div>
          <div className="kd-row-actions">
            <button type="button" className="kd-key" onClick={runProbe}>
              {probeRun === 'requested' ? 'Run host probe again' : 'Run host probe'}
            </button>
            <button type="button" className="kd-key is-muted" onClick={onComplete}>
              Continue to Compact Play
            </button>
          </div>
        </div>

        <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
          <span className="kd-label">
            {hostProbeSummary ? `Measured host: ${hostProbeSummary}` : `Selected profile preview: ${hardwareLabel}`} ·{' '}
            {shaderCount === 0 ? NO_REPLACEMENT_SHADERS_LABEL : `${shaderCount} shaders in the bundled inventory`}
          </span>

          <div style={{ border: 'var(--kd-rule)' }}>{performedSteps.map(stepRow)}</div>

          <div className="kd-label">{SETUP_PREVIEW_LABEL}</div>
          <div style={{ border: 'var(--kd-rule)', opacity: 0.75 }}>{previewSteps.map(stepRow)}</div>
        </div>
      </div>

      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">Plain-English recovery cards</h2>
            <div className="kd-subtitle">
              {NOT_BUILT_LABEL}: these cards show planned messages; no code behind them runs today.
            </div>
          </div>
          <div className="kd-row-actions">
            <button
              type="button"
              className="kd-key is-muted"
              onClick={() => setRecoveryPreview(CHECKSUM_RECOVERY_PREVIEW)}
            >
              Preview checksum recovery ({NOT_BUILT_LABEL})
            </button>
            <button type="button" className="kd-key is-muted" onClick={() => setRecoveryPreview(CRASH_ROLLBACK_PREVIEW)}>
              Preview crash rollback ({NOT_BUILT_LABEL})
            </button>
          </div>
        </div>
        <div className="kd-panel-body">
          {recoveryPreview ? (
            <div style={{ borderLeft: '3px solid var(--kd-kerosene)', paddingLeft: 14 }}>
              <div style={{ fontWeight: 600 }}>{recoveryPreview}</div>
            </div>
          ) : (
            <div className="kd-subtitle">
              Portable ZIP mode (portable.flag beside the executable) and offline dependency bundles: {NOT_BUILT_LABEL}.
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
