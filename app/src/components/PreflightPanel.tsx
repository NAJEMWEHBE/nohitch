import type { PreflightCheck } from '../contracts/telemetry';

interface PreflightPanelProps {
  verdict: 'READY' | 'CHECK' | 'BLOCKED';
  checks: PreflightCheck[];
  simulateFault: boolean;
  onToggleSimulateFault: () => void;
  onRerunPreflight: () => void;
  lastCheckedLabel: string;
}

export function PreflightPanel({
  verdict,
  checks,
  simulateFault,
  onToggleSimulateFault,
  onRerunPreflight,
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
            {verdict}
          </div>
          <div className="kd-subtitle">Last verified: {lastCheckedLabel}</div>
        </div>
        <div className="kd-row-actions">
          <button type="button" className="kd-key is-muted" onClick={onToggleSimulateFault}>
            {simulateFault ? 'Clear simulated fault' : 'Test blocked state'}
          </button>
          <button type="button" className="kd-key" onClick={onRerunPreflight}>
            Run Preflight Health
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
              <span
                style={{
                  fontWeight: 600,
                  color:
                    check.status === 'blocked'
                      ? 'var(--kd-flag-red)'
                      : check.status === 'check'
                        ? 'var(--kd-kerosene)'
                        : 'var(--kd-text-low)',
                }}
              >
                {check.status === 'pass'
                  ? 'Clear'
                  : check.status === 'unchecked'
                    ? 'Not checked'
                    : check.action ?? check.status}
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
