import { useMemo, useState } from 'react';
import { NO_REPLACEMENT_SHADERS_LABEL, type ShaderInventory } from '../contracts/telemetry';

interface ShaderInspectorPanelProps {
  inventory: ShaderInventory;
}

export function ShaderInspectorPanel({ inventory }: ShaderInspectorPanelProps) {
  const [filter, setFilter] = useState<'all' | 'rayquery' | 'rgb9e5' | 'pixel'>('all');
  const [query, setQuery] = useState('');

  const filtered = useMemo(() => {
    return inventory.items.filter((item) => {
      if (filter === 'rayquery' && item.rayQueries === 0) return false;
      if (filter === 'rgb9e5' && !item.hasRgb9e5) return false;
      if (filter === 'pixel' && item.stage !== 'pixel') return false;
      if (query.trim() && !item.file.toLowerCase().includes(query.trim().toLowerCase())) {
        return false;
      }
      return true;
    });
  }, [inventory.items, filter, query]);

  const verifiedCount = useMemo(
    () => inventory.items.filter((i) => i.precisionGuardStatus === 'verified').length,
    [inventory.items]
  );
  const guardedCount = useMemo(
    () => inventory.items.filter((i) => i.precisionGuardStatus === 'guarded').length,
    [inventory.items]
  );
  const standardCount = useMemo(
    () => inventory.items.filter((i) => i.precisionGuardStatus === 'standard').length,
    [inventory.items]
  );

  if (inventory.totalShaders === 0) {
    // None ship today: a plain statement, not an empty table of zero counts.
    return (
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">Bundled shader manifest (static snapshot)</h2>
            <div className="kd-subtitle">{NO_REPLACEMENT_SHADERS_LABEL}</div>
          </div>
        </div>
        <div className="kd-panel-body">
          <p className="kd-metric-foot">
            The Runtime still reads its shader-replace folder at launch; it ships empty, so the Runtime uses the
            translator&apos;s own code for every title program.
          </p>
        </div>
      </div>
    );
  }

  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 20 }}>
      <div className="kd-hero-strip">
        <div className="kd-hero-cell">
          <span className="kd-label">Bundled shader manifest (static snapshot)</span>
          <div className="kd-hero-num-row">
            <span className="kd-hero-num">{inventory.totalShaders}</span>
            <span className="kd-hero-unit">HLSL</span>
          </div>
          <span className="kd-metric-foot">
            {verifiedCount} RGB9E5-verified · {guardedCount} guarded · {standardCount} standard · base {inventory.sourceBase}
          </span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">Precision Guard qualifiers</span>
          <div className="kd-metric-num is-amber">{inventory.totalPreciseQualifiers.toLocaleString()}</div>
          <span className="kd-metric-foot">{inventory.precisionFaults} RGB9E5 faults detected</span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">Ray Structure Views (.views)</span>
          <div className="kd-metric-num">{inventory.withViews}</div>
          <span className="kd-metric-foot">{inventory.withRayQuery} inline TraceRayInline shaders</span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">Untranslated interfaces</span>
          <div className="kd-metric-num">{inventory.withInterface}</div>
          <span className="kd-metric-foot">Explicit .interface contracts</span>
        </div>
      </div>

      <div className="kd-panel">
        <div className="kd-panel-head">
          <div className="kd-detent-group" role="group" aria-label="Shader filter">
            {(
              [
                ['all', `All (${inventory.totalShaders})`],
                ['rayquery', `RayQuery (${inventory.withRayQuery})`],
                ['rgb9e5', 'RGB9E5 Guarded'],
                ['pixel', `Pixel (${inventory.byStage.pixel ?? 0})`],
              ] as const
            ).map(([id, label]) => (
              <button
                key={id}
                type="button"
                className={`kd-detent-btn ${filter === id ? 'is-active' : ''}`}
                onClick={() => setFilter(id)}
              >
                {label}
              </button>
            ))}
          </div>

          <input
            type="search"
            className="kd-input"
            placeholder="Filter by shader hash..."
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            aria-label="Filter shaders by hash"
          />
        </div>

        <div style={{ maxHeight: 440, overflowY: 'auto' }}>
          <table className="kd-table">
            <thead>
              <tr>
                <th>Shader file</th>
                <th>Stage</th>
                <th>Lines</th>
                <th>precise count</th>
                <th>RayQuery</th>
                <th>Contracts</th>
                <th>Precision Guard</th>
              </tr>
            </thead>
            <tbody>
              {filtered.map((item) => (
                <tr key={item.file}>
                  <td style={{ fontWeight: 600 }}>{item.file}</td>
                  <td>{item.stage}</td>
                  <td>{item.lines.toLocaleString()}</td>
                  <td>{item.preciseCount.toLocaleString()}</td>
                  <td>{item.rayQueries}</td>
                  <td>
                    {[
                      item.hasViews ? '.views' : null,
                      item.hasPositions ? '+positions' : null,
                      item.hasHeap ? '+heap' : null,
                      item.hasInterface ? '.interface' : null,
                    ]
                      .filter(Boolean)
                      .join(' ') || 'Standard'}
                  </td>
                  <td
                    style={{
                      fontWeight: 600,
                      color:
                        item.precisionGuardStatus === 'fault'
                          ? 'var(--kd-flag-red)'
                          : item.precisionGuardStatus === 'verified'
                            ? 'var(--kd-flag-green)'
                            : 'var(--kd-text-mid)',
                    }}
                  >
                    {item.precisionGuardStatus}
                  </td>
                </tr>
              ))}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
