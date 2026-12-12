import { useMemo, useState } from 'react';
import { NO_REPLACEMENT_SHADERS_LABEL, type ShaderInventory, type ShaderInventoryItem } from '../contracts/telemetry';
import { useI18n } from '../i18n/context';
import type { TranslationKey } from '../i18n/types';

interface ShaderInspectorPanelProps {
  inventory: ShaderInventory;
}

const GUARD_STATUS_KEYS: Readonly<Record<ShaderInventoryItem['precisionGuardStatus'], TranslationKey>> = {
  verified: 'shaders.guardStatus.verified',
  guarded: 'shaders.guardStatus.guarded',
  standard: 'shaders.guardStatus.standard',
  fault: 'shaders.guardStatus.fault',
};

const STAGE_KEYS: Readonly<Record<string, TranslationKey>> = {
  compute: 'shaders.stage.compute',
  pixel: 'shaders.stage.pixel',
};

export function ShaderInspectorPanel({ inventory }: ShaderInspectorPanelProps) {
  const { t } = useI18n();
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
          <span className="kd-label">{t('shaders.heroTotalLabel')}</span>
          <div className="kd-hero-num-row">
            <span className="kd-hero-num">{inventory.totalShaders}</span>
            <span className="kd-hero-unit">HLSL</span>
          </div>
          <span className="kd-metric-foot">
            {t('shaders.heroBreakdown', {
              verified: verifiedCount,
              guarded: guardedCount,
              standard: standardCount,
            })}{' '}
            · {t('shaders.heroSourceBase', { sourceBase: inventory.sourceBase })}
          </span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">{t('shaders.heroPreciseLabel')}</span>
          <div className="kd-metric-num is-amber">{inventory.totalPreciseQualifiers.toLocaleString('en-US')}</div>
          <span className="kd-metric-foot">
            {t('shaders.heroFaultsFoot', { count: inventory.precisionFaults })}
          </span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">{t('shaders.heroViewsLabel')}</span>
          <div className="kd-metric-num">{inventory.withViews}</div>
          <span className="kd-metric-foot">
            {t('shaders.heroRayQueryFoot', { count: inventory.withRayQuery })}
          </span>
        </div>
        <div className="kd-hero-cell">
          <span className="kd-label">{t('shaders.heroInterfacesLabel')}</span>
          <div className="kd-metric-num">{inventory.withInterface}</div>
          <span className="kd-metric-foot">{t('shaders.heroInterfacesFoot')}</span>
        </div>
      </div>

      <div className="kd-panel">
        <div className="kd-panel-head">
          <div className="kd-detent-group" role="group" aria-label={t('shaders.filterAria')}>
            {(
              [
                ['all', t('shaders.filterAll', { count: inventory.totalShaders })],
                ['rayquery', t('shaders.filterRayQuery', { count: inventory.withRayQuery })],
                ['rgb9e5', t('shaders.filterRgb9e5')],
                ['pixel', t('shaders.filterPixel', { count: inventory.byStage.pixel ?? 0 })],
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
            style={{ minWidth: 230 }}
            placeholder={t('shaders.searchPlaceholder')}
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            aria-label={t('shaders.searchAria')}
          />
        </div>

        <div style={{ maxHeight: 440, overflowY: 'auto' }}>
          <table className="kd-table">
            <thead>
              <tr>
                <th>{t('shaders.colFile')}</th>
                <th>{t('shaders.colStage')}</th>
                <th>{t('shaders.colLines')}</th>
                <th>{t('shaders.colPreciseCount')}</th>
                <th>{t('shaders.colRayQuery')}</th>
                <th>{t('shaders.colContracts')}</th>
                <th>{t('shaders.colPrecisionGuard')}</th>
              </tr>
            </thead>
            <tbody>
              {filtered.map((item) => {
                const contracts = [
                  item.hasViews ? '.views' : null,
                  item.hasPositions ? '+positions' : null,
                  item.hasHeap ? '+heap' : null,
                  item.hasInterface ? '.interface' : null,
                ]
                  .filter(Boolean)
                  .join(' ');
                return (
                  <tr key={item.file}>
                    <td style={{ fontWeight: 600 }}>
                      <bdi dir="ltr">{item.file}</bdi>
                    </td>
                    <td>{Object.hasOwn(STAGE_KEYS, item.stage) ? t(STAGE_KEYS[item.stage]) : item.stage}</td>
                    <td>
                      <bdi dir="ltr">{item.lines.toLocaleString('en-US')}</bdi>
                    </td>
                    <td>
                      <bdi dir="ltr">{item.preciseCount.toLocaleString('en-US')}</bdi>
                    </td>
                    <td>
                      <bdi dir="ltr">{item.rayQueries}</bdi>
                    </td>
                    <td>
                      {contracts ? <bdi dir="ltr">{contracts}</bdi> : t('shaders.contractStandard')}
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
                      {t(GUARD_STATUS_KEYS[item.precisionGuardStatus])}
                    </td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </div>
      </div>
    </div>
  );
}
