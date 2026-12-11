import { useEffect, useState } from 'react';

interface SetupWizardPanelProps {
  shaderCount: number;
  hardwareLabel: string;
  hostProbeSummary: string | null;
  onRunHostProbe: () => void;
  onComplete: () => void;
}

interface SetupStep {
  id: string;
  title: string;
  detail: string;
  eta: string;
}

const SETUP_STEPS: SetupStep[] = [
  {
    id: 'probe',
    title: 'Host OS & thread probe (read-only)',
    detail: 'Checks host OS, CPU architecture, logical threads, and writable state folder (GPU D3D12 probe runs when Runtime attaches).',
    eta: '0–10 s',
  },
  {
    id: 'bootstrap',
    title: 'Verified runtime bootstrap (SHA-256)',
    detail: 'Verifies D3D12 Agility SDK, vendor-matched upscaler runtime, and DXC validator into side-by-side folder.',
    eta: '10–40 s',
  },
  {
    id: 'shaders',
    title: 'Shader Precision Guard validation',
    detail: 'Audits replacement shader inventory for intact RGB9E5 precise qualifiers and valid .views contracts.',
    eta: '40–50 s',
  },
  {
    id: 'folders',
    title: 'Cache & save isolation',
    detail: 'Verifies the shader cache and save folders are separate, so clearing the cache cannot touch saves.',
    eta: '50–58 s',
  },
];

export function SetupWizardPanel({
  shaderCount,
  hardwareLabel,
  hostProbeSummary,
  onRunHostProbe,
  onComplete,
}: SetupWizardPanelProps) {
  // Start honestly unverified until the operator runs the setup probe.
  const [stepIndex, setStepIndex] = useState(0);
  const [running, setRunning] = useState(false);
  const [recoveryPreview, setRecoveryPreview] = useState<string | null>(null);

  useEffect(() => {
    if (!running) return;
    if (stepIndex >= SETUP_STEPS.length) {
      setRunning(false);
      return;
    }
    const id = window.setTimeout(() => {
      setStepIndex((i) => i + 1);
    }, 380);
    return () => window.clearTimeout(id);
  }, [running, stepIndex]);

  const startRun = () => {
    setRecoveryPreview(null);
    setStepIndex(0);
    setRunning(true);
    onRunHostProbe();
  };

  const progressPct = Math.round((Math.min(stepIndex, SETUP_STEPS.length) / SETUP_STEPS.length) * 100);

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">60-second guided setup &amp; dependency verification</h2>
            <div className="kd-subtitle">
              Clean-room promise: NoHitch never touches DRM, keys, decryption, or game dumps. It prepares only open-source runtime components.
            </div>
          </div>
          <div className="kd-row-actions">
            <button type="button" className="kd-key" onClick={startRun}>
              {running ? 'Running setup...' : stepIndex >= SETUP_STEPS.length ? 'Re-run 60 s probe' : 'Run 60 s setup probe'}
            </button>
            <button type="button" className="kd-key is-muted" onClick={onComplete}>
              Continue to Compact Play
            </button>
          </div>
        </div>

        <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
          <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
            <span className="kd-label">
              {hostProbeSummary
                ? `Measured host: ${hostProbeSummary}`
                : `Selected profile preview: ${hardwareLabel}`}{' '}
              · {shaderCount} shaders in repo
            </span>
            <span className="kd-status-value is-amber">{progressPct}%</span>
          </div>
          <div className="kd-bar-track">
            <div className="kd-bar-fill" style={{ width: `${progressPct}%` }} />
          </div>

          <div style={{ border: 'var(--kd-rule)' }}>
            {SETUP_STEPS.map((step, idx) => {
              const done = idx < stepIndex;
              const active = running && idx === stepIndex;
              return (
                <div key={step.id} className="kd-check-row">
                  <span className={`kd-lamp ${active ? 'is-live' : ''}`} />
                  <strong style={{ fontWeight: 600 }}>{step.title}</strong>
                  <span style={{ color: 'var(--kd-text-mid)' }}>{step.detail}</span>
                  <span style={{ color: done ? 'var(--kd-text-hi)' : 'var(--kd-text-low)', fontWeight: 600 }}>
                    {done
                      ? hostProbeSummary && (step.id === 'probe' || step.id === 'folders')
                        ? 'Host checked'
                        : 'Preview step done'
                      : active
                        ? 'Checking...'
                        : step.eta}
                  </span>
                </div>
              );
            })}
          </div>
        </div>
      </div>

      <div className="kd-panel">
        <div className="kd-panel-head">
          <h2 className="kd-panel-title">Plain-English recovery cards (zero cryptic hex codes)</h2>
          <div className="kd-row-actions">
            <button
              type="button"
              className="kd-key is-muted"
              onClick={() =>
                setRecoveryPreview(
                  'A download did not match its SHA-256 fingerprint, so it was discarded and nothing was installed. Select Download again to switch mirrors cleanly.'
                )
              }
            >
              Preview checksum recovery
            </button>
            <button
              type="button"
              className="kd-key is-muted"
              onClick={() =>
                setRecoveryPreview(
                  'Last session closed unexpectedly. NoHitch restored your last working Tuning Profile automatically so you can launch safely.'
                )
              }
            >
              Preview crash rollback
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
              Portable ZIP mode (portable.flag beside executable) and offline dependency bundles are supported without admin prompts.
            </div>
          )}
        </div>
      </div>
    </div>
  );
}
