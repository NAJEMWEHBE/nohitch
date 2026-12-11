import {
  OVERLAY_ITEMS,
  OVERLAY_LEVELS,
  OVERLAY_POSITIONS,
  OVERLAY_SAMPLE_GRAPH,
  OVERLAY_SCALES,
  orderItems,
  overlayPreviewLines,
  planOverlayEnv,
  type OverlayChoice,
  type OverlayItemId,
  type OverlayLevel,
  type OverlayScale,
} from '../contracts/overlay';
import { overlayText, type OverlayStringKey } from '../strings/overlay';

const levelName = (l: OverlayLevel) => overlayText(`overlay.level.${l}` as OverlayStringKey);
const sizeName = (s: OverlayScale) => (s === 'auto' ? overlayText('overlay.size.auto') : overlayText('overlay.size.percent', { n: s }));

/** The frame-time graph line: sample frame times, one spike, drawn as the Runtime draws it. */
function SampleGraph() {
  const w = 120;
  const h = 22;
  const max = Math.max(...OVERLAY_SAMPLE_GRAPH);
  const step = w / (OVERLAY_SAMPLE_GRAPH.length - 1);
  const points = OVERLAY_SAMPLE_GRAPH.map((v, i) => `${(i * step).toFixed(1)},${(h - (v / max) * (h - 2)).toFixed(1)}`).join(' ');
  return (
    <svg className="kd-ov-graph" viewBox={`0 0 ${w} ${h}`} width={w} height={h} aria-hidden="true">
      <polyline points={points} fill="none" stroke="currentColor" strokeWidth="1.2" />
    </svg>
  );
}

/** The overlay panel as the Runtime draws it, with sample figures, in the chosen corner. */
export function OverlayPreview({
  choice,
  targetFps,
  frameGen = false,
}: {
  choice: OverlayChoice;
  targetFps: number;
  frameGen?: boolean;
}) {
  const lines = overlayPreviewLines(choice, targetFps, { frameGen });
  const zoom = choice.scale === 'auto' ? 1 : Number(choice.scale) / 100;
  return (
    <div className="kd-ov-preview">
      <div className="kd-label">{overlayText('overlay.preview')}</div>
      <div className="kd-ov-screen" data-corner={choice.position} aria-label={overlayText('overlay.preview')}>
        {lines.length === 0 ? (
          <div className="kd-ov-off">{overlayText('overlay.previewOff')}</div>
        ) : (
          <div className="kd-ov-panel" style={{ transform: `scale(${zoom})` }}>
            {lines.map((l) =>
              l.id === 'graph' ? (
                <div key={l.id} className="kd-ov-line">
                  <SampleGraph />
                </div>
              ) : (
                <div key={l.id} className={`kd-ov-line is-${l.tone}`} title={l.onlyWhile}>
                  <span className="kd-ov-label">{l.label}</span> <span className="kd-ov-value">{l.value}</span>
                </div>
              )
            )}
          </div>
        )}
      </div>
      <div className="kd-subtitle">
        {overlayText('overlay.previewHint')} {overlayText('overlay.previewScale', { size: sizeName(choice.scale) })}{' '}
        {overlayText('overlay.fpsRule', { target: targetFps, half: Number((targetFps / 2).toFixed(1)) })}
      </div>
    </div>
  );
}

/** "Sent at launch" for the overlay: the variables that differ from the Runtime defaults. */
function SentLine({ choice }: { choice: OverlayChoice }) {
  const set = planOverlayEnv(choice).set;
  if (set.length === 0) return <div className="kd-subtitle">{overlayText('overlay.sentNone')}</div>;
  return (
    <div className="kd-subtitle">
      {overlayText('overlay.sent', { vars: '' })}
      <span className="kd-ov-changed">{set.map(([k, v]) => `${k}=${v}`).join(' · ')}</span>
    </div>
  );
}

function LevelPicker({ choice, onChange }: { choice: OverlayChoice; onChange: (next: OverlayChoice) => void }) {
  return (
    <div className="kd-detent-group" role="group" aria-label={overlayText('overlay.level')}>
      {OVERLAY_LEVELS.map((l) => (
        <button
          key={l}
          type="button"
          className={`kd-detent-btn ${choice.level === l ? 'is-active' : ''}`}
          aria-pressed={choice.level === l}
          onClick={() => onChange({ ...choice, level: l })}
        >
          {levelName(l)}
        </button>
      ))}
    </div>
  );
}

interface OverlaySectionProps {
  choice: OverlayChoice;
  targetFps: number;
  /** The launch turns frame generation on (the preview's FPS line shows the base FPS too). */
  frameGen?: boolean;
  onChange: (next: OverlayChoice) => void;
}

/** The full section (All settings): level, custom lines, corner, size, hotkeys and the preview. */
export function OverlaySection({ choice, targetFps, frameGen = false, onChange }: OverlaySectionProps) {
  const toggle = (id: OverlayItemId) => {
    const on = choice.items.includes(id);
    if (on && choice.items.length <= 1) return;
    onChange({ ...choice, items: orderItems(on ? choice.items.filter((i) => i !== id) : [...choice.items, id]) });
  };
  return (
    <div className="kd-panel">
      <div className="kd-panel-head">
        <div>
          <h2 className="kd-panel-title">{overlayText('overlay.title')}</h2>
          <div className="kd-subtitle">{overlayText('overlay.subtitle')}</div>
        </div>
      </div>
      <div className="kd-panel-body kd-ov-body">
        <div className="kd-ov-controls">
          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {overlayText('overlay.level')}
            </div>
            <LevelPicker choice={choice} onChange={onChange} />
            <div className="kd-subtitle" style={{ marginTop: 8 }}>
              {overlayText(`overlay.levelHint.${choice.level}` as OverlayStringKey)}{' '}
              {overlayText('overlay.levelStart')}
            </div>
          </div>

          {choice.level === 'custom' && (
            <fieldset className="kd-ov-items">
              <legend className="kd-label">{overlayText('overlay.items')}</legend>
              {OVERLAY_ITEMS.map((item) => {
                const on = choice.items.includes(item.id);
                return (
                  <label key={item.id} className="kd-ov-tick">
                    <input
                      type="checkbox"
                      checked={on}
                      disabled={on && choice.items.length <= 1}
                      onChange={() => toggle(item.id)}
                    />
                    <span>{item.name}</span>
                  </label>
                );
              })}
              <div className="kd-subtitle">{overlayText('overlay.itemsHint')}</div>
            </fieldset>
          )}

          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {overlayText('overlay.position')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={overlayText('overlay.position')}>
              {OVERLAY_POSITIONS.map((p) => (
                <button
                  key={p}
                  type="button"
                  className={`kd-detent-btn ${choice.position === p ? 'is-active' : ''}`}
                  aria-pressed={choice.position === p}
                  onClick={() => onChange({ ...choice, position: p })}
                >
                  {overlayText(`overlay.position.${p}` as OverlayStringKey)}
                </button>
              ))}
            </div>
          </div>

          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {overlayText('overlay.size')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={overlayText('overlay.size')}>
              {OVERLAY_SCALES.map((s) => (
                <button
                  key={s}
                  type="button"
                  className={`kd-detent-btn ${choice.scale === s ? 'is-active' : ''}`}
                  aria-pressed={choice.scale === s}
                  onClick={() => onChange({ ...choice, scale: s })}
                >
                  {sizeName(s)}
                </button>
              ))}
            </div>
            <div className="kd-subtitle" style={{ marginTop: 8 }}>
              {overlayText('overlay.sizeHint')}
            </div>
          </div>

          <div>
            <div className="kd-label" style={{ marginBottom: 6 }}>
              {overlayText('overlay.keys')}
            </div>
            <div className="kd-ov-keys">{overlayText('overlay.keysText')}</div>
            <div className="kd-subtitle" style={{ marginTop: 6 }}>
              {overlayText('overlay.keysClash')}
            </div>
          </div>

          <SentLine choice={choice} />
        </div>

        <OverlayPreview choice={choice} targetFps={targetFps} frameGen={frameGen} />
      </div>
    </div>
  );
}

/** Compact Play: the level picker and the hotkeys; the rest lives in All settings. */
export function OverlayQuickPicker({
  choice,
  onChange,
  onOpenAll,
}: {
  choice: OverlayChoice;
  onChange: (next: OverlayChoice) => void;
  onOpenAll: () => void;
}) {
  return (
    <div className="kd-panel">
      <div className="kd-panel-head">
        <h2 className="kd-panel-title">{overlayText('overlay.title')}</h2>
        <button type="button" className="kd-key is-muted" onClick={onOpenAll}>
          {overlayText('overlay.openAll')}
        </button>
      </div>
      <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <LevelPicker choice={choice} onChange={onChange} />
        <div className="kd-ov-keys">{overlayText('overlay.keysText')}</div>
        <SentLine choice={choice} />
      </div>
    </div>
  );
}
