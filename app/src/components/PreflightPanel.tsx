import type { PreflightCheck } from '../contracts/telemetry';
import { useI18n } from '../i18n/context';
import { formatVerdict } from '../i18n/formatters';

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
  const { t } = useI18n();
  const statusLabel = (status: PreflightCheck['status']) =>
    status === 'blocked'
      ? t('preflight.statusBlocked')
      : status === 'check'
        ? t('preflight.statusCheck')
        : status === 'unchecked'
          ? t('preflight.statusNotChecked')
          : t('preflight.statusPass');

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className={`kd-verdict-banner ${verdict === 'BLOCKED' ? 'is-blocked' : ''}`}>
        <div>
          <div className="kd-label">{t('preflight.verdictLabel')}</div>
          <div
            className={`kd-verdict-word ${
              verdict === 'BLOCKED' ? 'is-blocked' : verdict === 'CHECK' ? 'is-check' : 'is-ready'
            }`}
          >
            {probePending ? t('preflight.verdictChecking') : formatVerdict(verdict, t)}
          </div>
          <div className="kd-subtitle">
            {probePending
              ? t('preflight.checkingHostEnvironment')
              : t('preflight.lastVerified', { label: lastCheckedLabel })}
          </div>
        </div>
        <div className="kd-row-actions">
          {onToggleSimulateFault ? (
            <button type="button" className="kd-key is-muted" onClick={onToggleSimulateFault}>
              {simulateFault ? t('preflight.clearSimulatedFault') : t('preflight.testBlockedState')}
            </button>
          ) : null}
          <button type="button" className="kd-key" disabled={probePending} onClick={onRerunPreflight}>
            {probePending ? t('preflight.checkingHostShort') : t('preflight.runPreflight')}
          </button>
        </div>
      </div>

      <div className="kd-panel">
        <div className={`kd-panel-head ${verdict === 'BLOCKED' ? 'is-alarm' : ''}`}>
          <h2 className="kd-panel-title">{t('preflight.checksTitle')}</h2>
          <span className="kd-label">
            {t('preflight.checksClearCount', {
              passed: checks.filter((c) => c.status === 'pass').length,
              total: checks.length,
            })}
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
                title={statusLabel(check.status)}
              />
              <strong style={{ fontWeight: 600 }}>{check.label}</strong>
              <span style={{ color: 'var(--kd-text-mid)' }}>
                {check.detail}
                {check.advice ? (
                  <span
                    style={{
                      display: 'block',
                      marginTop: 4,
                      fontWeight: 600,
                      color: check.status === 'blocked' ? 'var(--kd-flag-red)' : 'var(--kd-kerosene)',
                    }}
                  >
                    {check.advice}
                  </span>
                ) : null}
              </span>
              {check.status === 'pass' ? (
                <span style={{ fontWeight: 600, color: 'var(--kd-text-low)' }}>{t('preflight.statusClear')}</span>
              ) : check.status === 'unchecked' ? (
                <span style={{ fontWeight: 600, color: 'var(--kd-text-low)' }}>{t('preflight.statusNotChecked')}</span>
              ) : check.actionKind ? (
                <button
                  type="button"
                  className={`kd-key ${check.status === 'blocked' ? 'is-danger' : 'is-muted'}`}
                  onClick={() => onAction?.(check)}
                >
                  {check.action ?? statusLabel(check.status)}
                </button>
              ) : (
                <span
                  style={{
                    fontWeight: 600,
                    color: check.status === 'blocked' ? 'var(--kd-flag-red)' : 'var(--kd-kerosene)',
                  }}
                >
                  {check.action ?? statusLabel(check.status)}
                </span>
              )}
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
