import type { StallDiagnostic } from '../contracts/telemetry';
import { formatCpuGpuSplit } from '../contracts/runtimeFeed';
import { useI18n } from '../i18n/context';
import { STALL_CATEGORY_KEYS, formatCommit, localizeStall } from '../i18n/formatters';

interface StallDiagnosticsPanelProps {
  stalls: StallDiagnostic[];
  selectedStall: StallDiagnostic | null;
  onSelectStall: (stall: StallDiagnostic) => void;
  onInjectStall?: (kind: 'gpu' | 'shader' | 'commit' | 'sleep') => void;
  /** Set while a live Runtime is attached: simulated incidents must not enter its capture. */
  injectDisabledReason?: string | null;
}

/** A plain-looking native button, so a keyboard can reach and pick each incident row. */
const ROW_BUTTON_STYLE = {
  background: 'transparent',
  border: 0,
  padding: 0,
  color: 'inherit',
  font: 'inherit',
  fontWeight: 600,
  cursor: 'pointer',
} as const;
export function StallDiagnosticsPanel({
  stalls,
  selectedStall,
  onSelectStall,
  onInjectStall,
  injectDisabledReason = null,
}: StallDiagnosticsPanelProps) {
  const { t } = useI18n();
  const injectDisabled = injectDisabledReason !== null;
  const active =
    (selectedStall
      ? (stalls.find((s) => s.incident_id === selectedStall.incident_id) ?? selectedStall)
      : stalls[0]) ?? null;
  const activeLocalized = active ? localizeStall(active, t) : null;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      {onInjectStall ? (
        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">{t('stalls.injectTitle')}</h2>
            <div className="kd-row-actions">
              {(
                [
                  ['gpu', t('stalls.injectGpu')],
                  ['shader', t('stalls.injectShader')],
                  ['commit', t('stalls.injectCommit')],
                  ['sleep', t('stalls.injectSleep')],
                ] as const
              ).map(([kind, label]) => (
                <button
                  key={kind}
                  type="button"
                  className="kd-key is-muted"
                  onClick={() => onInjectStall(kind)}
                  disabled={injectDisabled}
                >
                  {label}
                </button>
              ))}
            </div>
          </div>
          {injectDisabled && <div className="kd-panel-body">{injectDisabledReason}</div>}
        </div>
      ) : null}

      <div className="kd-bay">
        <div className="kd-panel">
          <div className={`kd-panel-head ${active ? 'is-alarm' : ''}`}>
            <h2 className="kd-panel-title">
              {active ? (
                <>
                  <bdi dir="ltr">{active.incident_id}</bdi> · {t(STALL_CATEGORY_KEYS[active.category])}
                </>
              ) : (
                t('stalls.noStallsRecorded')
              )}
            </h2>
            {active && (
              <span className="kd-status-value is-red">
                <bdi dir="ltr">
                  {active.duration_ms.toFixed(1)} {t('deck.unitMs')}
                </bdi>
                {(active.burst_frames ?? 1) > 1
                  ? t('stalls.burstSuffix', {
                      frames: active.burst_frames ?? 1,
                      totalMs: (active.burst_total_ms ?? active.duration_ms).toFixed(0),
                    })
                  : ''}
              </span>
            )}
          </div>
          {active && activeLocalized ? (
            <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
              <div>
                <div className="kd-label">{t('stalls.rootCauseSummary')}</div>
                <p style={{ margin: '6px 0 0' }}>{activeLocalized.summary}</p>
              </div>

              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, minmax(0, 1fr))', gap: 12 }}>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">{t('stalls.cpuGpuSplit')}</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    <bdi dir="ltr">
                      {active.cpu_ms > 0 || active.gpu_ms > 0
                        ? `${active.cpu_ms} ${t('deck.unitMs')} / ${active.gpu_ms} ${t('deck.unitMs')}`
                        : formatCpuGpuSplit(active.cpu_ms, active.gpu_ms)}
                    </bdi>
                  </div>
                </div>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">{t('stalls.shaderQueueDepth')}</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    {t('stalls.shaderQueuePending', { count: active.shader_queue_depth })}
                  </div>
                </div>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">{t('stalls.commitBudgetPressure')}</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    <bdi dir="ltr">{formatCommit(active, t).value}</bdi>
                  </div>
                </div>
              </div>

              {active.dxgi_code && (
                <div style={{ border: '1px solid var(--kd-flag-red)', padding: 12, backgroundColor: 'var(--kd-flag-red-wash)' }}>
                  <div className="kd-label">{t('stalls.dxgiClassification')}</div>
                  <div style={{ fontWeight: 600, marginTop: 4 }}>
                    <bdi dir="ltr">{active.dxgi_code}</bdi>: {activeLocalized.dxgiMeaning}
                  </div>
                </div>
              )}

              <div style={{ borderInlineStart: '3px solid var(--kd-kerosene)', paddingInlineStart: 12 }}>
                <div className="kd-label">{t('stalls.recommendedAction')}</div>
                <div style={{ marginTop: 4, fontWeight: 600 }}>{activeLocalized.remediation}</div>
              </div>
            </div>
          ) : (
            <div className="kd-panel-body">{t('stalls.cleanSessionMessage')}</div>
          )}
        </div>

        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">{t('stalls.capturedTitle', { count: stalls.length })}</h2>
          </div>
          <div style={{ maxHeight: 360, overflowY: 'auto' }}>
            <table className="kd-table">
              <thead>
                <tr>
                  <th>{t('stalls.colFrame')}</th>
                  <th>{t('stalls.colDuration')}</th>
                  <th>{t('stalls.colCategory')}</th>
                </tr>
              </thead>
              <tbody>
                {stalls.map((stall) => (
                  <tr
                    key={stall.incident_id}
                    className={active?.incident_id === stall.incident_id ? 'is-selected' : ''}
                    style={{ cursor: 'pointer' }}
                    onClick={() => onSelectStall(stall)}
                  >
                    <td>
                      <button
                        type="button"
                        style={ROW_BUTTON_STYLE}
                        aria-pressed={active?.incident_id === stall.incident_id}
                        onClick={(e) => {
                          e.stopPropagation();
                          onSelectStall(stall);
                        }}
                      >
                        <bdi dir="ltr">#{stall.frame_index}</bdi>
                      </button>
                    </td>
                    <td style={{ color: 'var(--kd-flag-red)', fontWeight: 600 }}>
                      <bdi dir="ltr">
                        {stall.duration_ms.toFixed(1)} {t('deck.unitMs')}
                      </bdi>
                      {(stall.burst_frames ?? 1) > 1
                        ? t('stalls.burstShortSuffix', { frames: stall.burst_frames ?? 1 })
                        : ''}
                    </td>
                    <td>{t(STALL_CATEGORY_KEYS[stall.category])}</td>
                  </tr>
                ))}
              </tbody>
            </table>
          </div>
        </div>
      </div>
    </div>
  );
}
