import type { PreflightCheck } from '../contracts/telemetry';

interface PreflightPanelProps {
  verdict: 'READY' | 'CHECK' | 'BLOCKED';
  checks: PreflightCheck[];
  simulateFault: boolean;
  onToggleSimulateFault?: () => void;
  onRerunPreflight: () => void;
  onAction?: (check: PreflightCheck) => void;
  probePending?: boolean;
  lastCheckedLabel: string;
}

export function PreflightPanel({
  verdict,
  checks,
  simulateFault,
  onToggleSimulateFault,
  onRerunPreflight,
  onAction,
  probePending = false,
  lastCheckedLabel,
}: PreflightPanelProps) {
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className={`kd-verdict-banner ${verdict === 'BLOCKED' ? 'is-blocked' : ''}`}>
        <div>
          <div className="kd-label">Preflight Health verdict (dark-cockpit rule: quiet when clean)</div>
          <div
            className={`kd-verdict-word ${
              verdict === 'BLOCKED' ? 'is-blocked' : verdict === 'CHECK' ? 'is-check' : 'is-ready'
            }`}
          >
            {probePending ? 'CHECKING' : verdict}
          </div>
          <div className="kd-subtitle">
            {probePending ? 'Checking host environment…' : `Last verified: ${lastCheckedLabel}`}
          </div>
        </div>
        <div className="kd-row-actions">
          {onToggleSimulateFault ? (
            <button type="button" className="kd-key is-muted" onClick={onToggleSimulateFault}>
              {simulateFault ? 'Clear simulated fault' : 'Test blocked state'}
            </button>
          ) : null}
          <button type="button" className="kd-key" disabled={probePending} onClick={onRerunPreflight}>
            {probePending ? 'Checking host…' : 'Run Preflight Health'}
          </button>
        </div>
      </div>

      <div className="kd-panel">
        <div className={`kd-panel-head ${verdict === 'BLOCKED' ? 'is-alarm' : ''}`}>
          <h2 className="kd-panel-title">System &amp; Runtime verification checks</h2>
          <span className="kd-label">
            {checks.filter((c) => c.status === 'pass').length} / {checks.length} clear
          </span>
        </div>
        <div>
          {checks.map((check) => (
            <div
              key={check.id}
              className={`kd-check-row ${check.status === 'blocked' ? 'is-fault' : ''}`}
            >
              <span
                className={`kd-lamp ${
                  check.status === 'blocked'
                    ? 'is-fault'
                    : check.status === 'check'
                      ? 'is-live'
                      : ''
                }`}
                title={check.status}
              />
              <strong style={{ fontWeight: 600 }}>{check.label}</strong>
              <span style={{ color: 'var(--kd-text-mid)' }}>{check.detail}</span>
              {check.status === 'pass' ? (
                <span style={{ fontWeight: 600, color: 'var(--kd-text-low)' }}>Clear</span>
              ) : check.status === 'unchecked' ? (
                <span style={{ fontWeight: 600, color: 'var(--kd-text-low)' }}>Not checked</span>
              ) : (
                <button
                  type="button"
                  className={`kd-key ${check.status === 'blocked' ? 'is-danger' : 'is-muted'}`}
                  onClick={() => onAction?.(check)}
                >
                  {check.action ?? check.status}
                </button>
              )}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
