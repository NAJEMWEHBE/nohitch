import type { StallDiagnostic } from '../contracts/telemetry';
import { describeCommit } from '../contracts/launch';
import { formatCpuGpuSplit } from '../contracts/runtimeFeed';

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

const CATEGORY_LABELS: Record<StallDiagnostic['category'], string> = {
  gpu_hang: 'GPU command stall',
  shader_compile_saturation: 'Shader compile saturation',
  dead_hwnd_sleep: 'Display sleep / occluded HWND',
  commit_budget_exhaustion: 'Commit Budget exhaustion',
  audio_hle_stall: 'Host CPU / Audio HLE stall',
  unclassified: 'Long frame (no single cause)',
};

export function StallDiagnosticsPanel({
  stalls,
  selectedStall,
  onSelectStall,
  onInjectStall,
  injectDisabledReason = null,
}: StallDiagnosticsPanelProps) {
  const injectDisabled = injectDisabledReason !== null;
  const active =
    (selectedStall
      ? (stalls.find((s) => s.incident_id === selectedStall.incident_id) ?? selectedStall)
      : stalls[0]) ?? null;

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      {onInjectStall ? (
        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">Inject diagnostic scenario (browser dev preview)</h2>
            <div className="kd-row-actions">
              {(
                [
                  ['gpu', 'GPU spike (56 ms)'],
                  ['shader', 'Shader burst (14f)'],
                  ['commit', 'Commit pressure (6f)'],
                  ['sleep', 'Display sleep (4f)'],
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
              {active ? `${active.incident_id} · ${CATEGORY_LABELS[active.category]}` : 'No stalls recorded'}
            </h2>
            {active && (
              <span className="kd-status-value is-red">
                {active.duration_ms.toFixed(1)} ms
                {(active.burst_frames ?? 1) > 1
                  ? ` peak · ${active.burst_frames} frames (${(active.burst_total_ms ?? active.duration_ms).toFixed(0)} ms burst)`
                  : ''}
              </span>
            )}
          </div>
          {active ? (
            <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
              <div>
                <div className="kd-label">Root-cause summary</div>
                <p style={{ margin: '6px 0 0' }}>{active.summary}</p>
              </div>

              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(3, 1fr)', gap: 12 }}>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">CPU vs GPU frame split</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    {formatCpuGpuSplit(active.cpu_ms, active.gpu_ms)}
                  </div>
                </div>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">Shader queue depth</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    {active.shader_queue_depth} pending
                  </div>
                </div>
                <div style={{ border: 'var(--kd-rule)', padding: 12, backgroundColor: 'var(--kd-asphalt-900)' }}>
                  <div className="kd-label">Commit Budget pressure</div>
                  <div style={{ fontWeight: 700, fontSize: 18, marginTop: 4, fontVariantNumeric: 'tabular-nums' }}>
                    {describeCommit(active).value}
                  </div>
                </div>
              </div>

              {active.dxgi_code && (
                <div style={{ border: '1px solid var(--kd-flag-red)', padding: 12, backgroundColor: 'var(--kd-flag-red-wash)' }}>
                  <div className="kd-label">DXGI status classification</div>
                  <div style={{ fontWeight: 600, marginTop: 4 }}>
                    {active.dxgi_code}: {active.dxgi_meaning}
                  </div>
                </div>
              )}

              <div style={{ borderLeft: '3px solid var(--kd-kerosene)', paddingLeft: 12 }}>
                <div className="kd-label">Recommended action</div>
                <div style={{ marginTop: 4, fontWeight: 600 }}>{active.remediation}</div>
              </div>
            </div>
          ) : (
            <div className="kd-panel-body">Frame pacing clean. Zero stalls captured in this session.</div>
          )}
        </div>

        <div className="kd-panel">
          <div className="kd-panel-head">
            <h2 className="kd-panel-title">Captured Stall Diagnostics ({stalls.length})</h2>
          </div>
          <div style={{ maxHeight: 360, overflowY: 'auto' }}>
            <table className="kd-table">
              <thead>
                <tr>
                  <th>Frame</th>
                  <th>Duration</th>
                  <th>Category</th>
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
                        #{stall.frame_index}
                      </button>
                    </td>
                    <td style={{ color: 'var(--kd-flag-red)', fontWeight: 600 }}>
                      {stall.duration_ms.toFixed(1)} ms
                      {(stall.burst_frames ?? 1) > 1 ? ` (${stall.burst_frames}f)` : ''}
                    </td>
                    <td>{CATEGORY_LABELS[stall.category]}</td>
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
