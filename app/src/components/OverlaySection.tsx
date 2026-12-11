import { useId, type CSSProperties } from 'react';
import {
  OVERLAY_ITEMS,
  OVERLAY_LEVELS,
  OVERLAY_POSITIONS,
  OVERLAY_SAMPLE_GRAPH,
  OVERLAY_SCALES,
  overlayPreviewLines,
  overlayPreviewPanel,
  overlayPreviewZoom,
  planOverlayEnv,
  toggleOverlayItem,
  type OverlayChoice,
  type OverlayItemId,
  type OverlayPanelRow,
  type OverlayPreviewOptions,
  type OverlayScale,
} from '../contracts/overlay';
import { overlayText, type OverlayStringKey } from '../strings/overlay';
import { useI18n } from '../i18n/context';

function useOverlayText() {
  const { locale, t } = useI18n();
  return (key: OverlayStringKey, params: Record<string, string | number> = {}) =>
    locale === 'en' ? overlayText(key, params) : t(key, params);
}

/** The frame-time graph line: sample frame times, one spike, across the panel as the Runtime draws it. */
function SampleGraph() {
  const w = 120;
  const h = 22;
  const max = Math.max(...OVERLAY_SAMPLE_GRAPH);
  const step = w / (OVERLAY_SAMPLE_GRAPH.length - 1);
  const points = OVERLAY_SAMPLE_GRAPH.map((v, i) => `${(i * step).toFixed(1)},${(h - (v / max) * (h - 2)).toFixed(1)}`).join(' ');
  return (
    <svg className="kd-ov-graph" viewBox={`0 0 ${w} ${h}`} width="100%" height={h} preserveAspectRatio="none" aria-hidden="true">
      <polyline points={points} fill="none" stroke="currentColor" strokeWidth="1.2" vectorEffect="non-scaling-stroke" />
    </svg>
  );
}

/**
 * One row of the panel, placed as the Runtime places it: the head row on the character grid (the
 * rate at twice the size); a label at the left and its value at the right edge; a value on a row
 * of its own at the right; the level's name on its band.
 */
function PanelRow({
  row,
  noteId,
  onlyWhileText,
}: {
  row: OverlayPanelRow;
  noteId: string;
  onlyWhileText: (id: OverlayItemId) => string;
}) {
  const onlyWhile = row.item !== undefined && OVERLAY_ITEMS.find((i) => i.id === row.item)?.onlyWhile;
  const note = onlyWhile ? { title: onlyWhileText(row.item!), 'aria-describedby': `${noteId}-${row.item}` } : {};
  if (row.band === 'graph') {
    return (
      <div className="kd-ov-line">
        <SampleGraph />
      </div>
    );
  }
  if (row.band === 'title') {
    return (
      <div className="kd-ov-line kd-ov-title">
        <span className="kd-ov-value">{row.spans[0]?.text}</span>
      </div>
    );
  }
  if (row.band === 'head') {
    return (
      <div className="kd-ov-line kd-ov-head">
        {row.spans.map((s, n) => {
          const width = s.text.length * (n === 0 ? 2 : 1);
          return (
            <span
              key={n}
              className={`kd-ov-span is-${s.tone}${n === 0 ? ' kd-ov-big' : ''}`}
              style={{ gridColumn: `${s.column + 1} / span ${width}` }}
            >
              {s.text}
            </span>
          );
        })}
      </div>
    );
  }
  const [first, second] = row.spans;
  if (second) {
    return (
      <div className={`kd-ov-line is-${second.tone}`} {...note}>
        <span className="kd-ov-label">{first.text}</span> <span className="kd-ov-value">{second.text}</span>
      </div>
    );
  }
  if (row.item) {
    return (
      <div className={`kd-ov-line is-${first.tone}`} {...note}>
        <span className="kd-ov-label">{first.text}</span>
      </div>
    );
  }
  const atRight = first.column > 0;
  const tone = first.tone === 'text' ? '' : ` is-${first.tone}`;
  return (
    <div className={`kd-ov-line${atRight ? ' kd-ov-sub' : ''}${tone}`}>
      <span className="kd-ov-value">{first.text}</span>
    </div>
  );
}

/** The overlay panel as the Runtime draws it, with sample figures, in the chosen corner. */
export function OverlayPreview({
  choice,
  targetFps,
  preview,
}: {
  choice: OverlayChoice;
  targetFps: number;
  preview?: OverlayPreviewOptions;
}) {
  const tr = useOverlayText();
  const sizeName = (s: OverlayScale) => (s === 'auto' ? tr('overlay.size.auto') : tr('overlay.size.percent', { n: s }));
  const onlyWhileNote = (id: OverlayItemId) => tr(`overlay.item.${id}.onlyWhile` as OverlayStringKey);
  const noteId = useId();
  const partTime = overlayPreviewLines(choice, targetFps, preview).filter((l) => l.onlyWhile);
  const panel = overlayPreviewPanel(choice, targetFps, preview);
  const zoom = overlayPreviewZoom(choice.scale);
  return (
    <div className="kd-ov-preview">
      <div className="kd-label">{tr('overlay.preview')}</div>
      <div className="kd-ov-screen" data-corner={choice.position} role="group" aria-label={tr('overlay.preview')}>
        {!panel ? (
          <div className="kd-ov-off">{tr('overlay.previewOff')}</div>
        ) : (
          <div className="kd-ov-panel" style={{ transform: `scale(${zoom})` }} data-columns={panel.columns}>
            <div className="kd-ov-grid" style={{ '--kd-ov-columns': panel.columns } as CSSProperties}>
              {panel.rows.map((row, i) => (
                <PanelRow key={i} row={row} noteId={noteId} onlyWhileText={onlyWhileNote} />
              ))}
            </div>
          </div>
        )}
      </div>
      {partTime.map((l) => (
        <div key={l.id} id={`${noteId}-${l.id}`} className="kd-subtitle">
          {tr('overlay.onlyWhileNote', { line: l.label, note: onlyWhileNote(l.id) })}
        </div>
      ))}
      <div className="kd-subtitle">
        {tr('overlay.previewHint')} {tr('overlay.previewScale', { size: sizeName(choice.scale) })}{' '}
        {tr('overlay.fpsRule', { target: targetFps, half: Number((targetFps / 2).toFixed(1)) })}
      </div>
    </div>
  );
}

/**
 * "Sent at launch" for the overlay: the variables that differ from the Runtime defaults. The
 * values go where the text's {vars} sits, so a translation can move them.
 */
function SentLine({ choice }: { choice: OverlayChoice }) {
  const tr = useOverlayText();
  const set = planOverlayEnv(choice).set;
  if (set.length === 0) return <div className="kd-subtitle">{tr('overlay.sentNone')}</div>;
  const [before, after = ''] = tr('overlay.sent').split('{vars}');
  return (
    <div className="kd-subtitle">
      {before}
      <span className="kd-ov-changed">
        <bdi dir="ltr">{set.map(([k, v]) => `${k}=${v}`).join(' · ')}</bdi>
      </span>
      {after}
    </div>
  );
}

function LevelPicker({ choice, onChange }: { choice: OverlayChoice; onChange: (next: OverlayChoice) => void }) {
  const tr = useOverlayText();
  return (
    <div className="kd-detent-group" role="group" aria-label={tr('overlay.level')}>
      {OVERLAY_LEVELS.map((l) => (
        <button
          key={l}
          type="button"
          className={`kd-detent-btn ${choice.level === l ? 'is-active' : ''}`}
          aria-pressed={choice.level === l}
          onClick={() => onChange({ ...choice, level: l })}
        >
          {tr(`overlay.level.${l}` as OverlayStringKey)}
        </button>
      ))}
    </div>
  );
}

interface OverlaySectionProps {
  choice: OverlayChoice;
  targetFps: number;
  /** The upscaler and frame generator the launch sends, which the preview names as in game. */
  preview?: OverlayPreviewOptions;
  onChange: (next: OverlayChoice) => void;
}

/** The full section (All settings): level, custom lines, corner, size, hotkeys and the preview. */
export function OverlaySection({ choice, targetFps, preview, onChange }: OverlaySectionProps) {
  const tr = useOverlayText();
  const sizeName = (s: OverlayScale) => (s === 'auto' ? tr('overlay.size.auto') : tr('overlay.size.percent', { n: s }));
  const itemName = (id: OverlayItemId) => tr(`overlay.item.${id}` as OverlayStringKey);
  const onlyWhileNote = (id: OverlayItemId) => tr(`overlay.item.${id}.onlyWhile` as OverlayStringKey);
  const hintId = useId();
  return (
    <div className="kd-panel">
      <div className="kd-panel-head">
        <div>
          <h2 className="kd-panel-title">{tr('overlay.title')}</h2>
          <div className="kd-subtitle">{tr('overlay.subtitle')}</div>
        </div>
      </div>
      <div className="kd-panel-body kd-ov-body">
        <div className="kd-ov-controls">
          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {tr('overlay.level')}
            </div>
            <LevelPicker choice={choice} onChange={onChange} />
            <div className="kd-subtitle" style={{ marginTop: 8 }}>
              {tr(`overlay.levelHint.${choice.level}` as OverlayStringKey)}{' '}
              {tr('overlay.levelStart')}
            </div>
          </div>

          {choice.level === 'custom' && (
            <fieldset className="kd-ov-items">
              <legend className="kd-label">{tr('overlay.items')}</legend>
              {OVERLAY_ITEMS.map((item) => {
                const on = choice.items.includes(item.id);
                const last = on && choice.items.length <= 1;
                return (
                  <label key={item.id} className="kd-ov-tick">
                    <input
                      type="checkbox"
                      checked={on}
                      disabled={last}
                      aria-describedby={last ? hintId : undefined}
                      onChange={() => onChange(toggleOverlayItem(choice, item.id))}
                    />
                    <span>
                      {itemName(item.id)}
                      {item.onlyWhile ? ` (${onlyWhileNote(item.id)})` : ''}
                    </span>
                  </label>
                );
              })}
              <div id={hintId} className="kd-subtitle">
                {tr('overlay.itemsHint')}
              </div>
            </fieldset>
          )}

          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {tr('overlay.position')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={tr('overlay.position')}>
              {OVERLAY_POSITIONS.map((p) => (
                <button
                  key={p}
                  type="button"
                  className={`kd-detent-btn ${choice.position === p ? 'is-active' : ''}`}
                  aria-pressed={choice.position === p}
                  onClick={() => onChange({ ...choice, position: p })}
                >
                  {tr(`overlay.position.${p}` as OverlayStringKey)}
                </button>
              ))}
            </div>
          </div>

          <div>
            <div className="kd-label" style={{ marginBottom: 8 }}>
              {tr('overlay.size')}
            </div>
            <div className="kd-detent-group" role="group" aria-label={tr('overlay.size')}>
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
              {tr('overlay.sizeHint')}
            </div>
          </div>

          <div>
            <div className="kd-label" style={{ marginBottom: 6 }}>
              {tr('overlay.keys')}
            </div>
            <div className="kd-ov-keys">{tr('overlay.keysText')}</div>
            <div className="kd-subtitle" style={{ marginTop: 6 }}>
              {tr('overlay.keysClash')}
            </div>
          </div>

          <SentLine choice={choice} />
        </div>

        <OverlayPreview choice={choice} targetFps={targetFps} preview={preview} />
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
  const tr = useOverlayText();
  return (
    <div className="kd-panel">
      <div className="kd-panel-head">
        <h2 className="kd-panel-title">{tr('overlay.title')}</h2>
        <button type="button" className="kd-key is-muted" onClick={onOpenAll}>
          {tr('overlay.openAll')}
        </button>
      </div>
      <div className="kd-panel-body" style={{ display: 'flex', flexDirection: 'column', gap: 10 }}>
        <LevelPicker choice={choice} onChange={onChange} />
        <div className="kd-ov-keys">{tr('overlay.keysText')}</div>
        <SentLine choice={choice} />
      </div>
    </div>
  );
}
