import type { PreflightCheck } from '../contracts/telemetry';
import { useI18n } from '../i18n/context';
import { formatVerdict } from '../i18n/formatters';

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
            {formatVerdict(verdict, t)}
          </div>
          <div className="kd-subtitle">{t('preflight.lastVerified', { label: lastCheckedLabel })}</div>
        </div>
        <div className="kd-row-actions">
          <button type="button" className="kd-key is-muted" onClick={onToggleSimulateFault}>
            {simulateFault ? t('preflight.clearSimulatedFault') : t('preflight.testBlockedState')}
          </button>
          <button type="button" className="kd-key" onClick={onRerunPreflight}>
            {t('preflight.runPreflight')}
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
                  ? t('preflight.statusClear')
                  : check.status === 'unchecked'
                    ? t('preflight.statusNotChecked')
                    : check.action ?? statusLabel(check.status)}
              </span>
            </div>
          ))}
        </div>
      </div>
    </div>
  );
}
