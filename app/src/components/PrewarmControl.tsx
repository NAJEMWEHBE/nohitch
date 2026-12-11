import {
  canStartPrewarm,
  formatPrewarmSummary,
  prewarmProgressPercent,
  type PrewarmStatus,
} from '../contracts/prewarm';

export const PRECOMPILE_DESKTOP_ONLY_NOTE =
  'Pre-compiling shaders works only in the NoHitch Control Deck desktop app.';

export interface PrewarmControlProps {
  /** "settings" sits beside the cache controls in All settings; "compact" is the Compact Play bar. */
  variant: 'settings' | 'compact';
  status: PrewarmStatus | null;
  gameRunning: boolean;
  /** False in the browser preview, where nothing can be compiled. */
  desktop: boolean;
  onStart: () => void;
  onStop: () => void;
  /** The backend's reason when the last start was refused. */
  error?: string | null;
}

/**
 * Starts and stops the shader pre-compile and shows its progress. It holds no state of its
 * own: the Deck owns the status and polls it while a run is active.
 */
export function PrewarmControl({ variant, status, gameRunning, desktop, onStart, onStop, error }: PrewarmControlProps) {
  const active = status !== null && (status.state === 'running' || status.state === 'stopping');

  if (active) {
    const percent = prewarmProgressPercent(status);
    const stopping = status.state === 'stopping';
    return (
      <div className={`kd-prewarm is-${variant}`} role="group" aria-label="Shader pre-compile">
        <div className="kd-prewarm-head">
          <span className="kd-label">Pre-compiling shaders</span>
          <span className="kd-prewarm-percent">{Math.round(percent)}%</span>
        </div>
        <div
          className="kd-bar-track"
          role="progressbar"
          aria-label="Shader pre-compile progress"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(percent)}
        >
          <div className="kd-bar-fill" style={{ width: `${percent}%` }} />
        </div>
        <div className="kd-subtitle">{formatPrewarmSummary(status)}</div>
        <div>
          <button type="button" className="kd-key is-muted" disabled={stopping} onClick={onStop}>
            {stopping ? 'Stopping…' : variant === 'compact' ? 'Stop' : 'Stop (keeps finished shaders)'}
          </button>
        </div>
      </div>
    );
  }

  const start = canStartPrewarm(status, gameRunning);
  const allDone = status !== null && status.total > 0 && status.remaining === 0 && status.state !== 'error';
  const blocked = !desktop || !start.allowed;
  const leftText = status !== null && status.remaining > 0 ? ` (${status.remaining.toLocaleString('en-US')} left)` : '';
  const label = allDone
    ? 'All known shaders compiled'
    : variant === 'compact'
      ? `Pre-compile remaining shaders${leftText}`
      : 'Pre-compile remaining shaders';
  // The all-compiled reason repeats the button label, so that case shows the count instead.
  const summary = status ? formatPrewarmSummary(status) : null;
  const note = !desktop ? PRECOMPILE_DESKTOP_ONLY_NOTE : allDone ? summary : (start.reason ?? summary);

  return (
    <div className={`kd-prewarm is-${variant}`} role="group" aria-label="Shader pre-compile">
      <div>
        <button
          type="button"
          className="kd-key"
          disabled={blocked}
          title={blocked ? (note ?? undefined) : undefined}
          onClick={() => {
            if (!blocked) onStart();
          }}
        >
          {label}
        </button>
      </div>
      {note && <div className="kd-subtitle">{note}</div>}
      {error && (
        <div className="kd-subtitle" role="alert" style={{ color: 'var(--kd-flag-red)' }}>
          {error}
        </div>
      )}
    </div>
  );
}
