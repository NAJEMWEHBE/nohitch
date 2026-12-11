import {
  canStartPrewarm,
  formatPrewarmSummary,
  prewarmProgressPercent,
  type PrewarmStatus,
} from '../contracts/prewarm';
import { translateBackendMessage } from '../i18n/backendMessages';
import { useI18n } from '../i18n/context';
import { defaultTranslate, type TranslateFn } from '../i18n/formatters';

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

export interface PrewarmControlViewProps extends PrewarmControlProps {
  t?: TranslateFn;
  tBackend?: (rawMessage: string) => string;
}

const defaultTranslateBackend = (rawMessage: string): string => translateBackendMessage('en', rawMessage);

/**
 * Pure, hook-free view for shader pre-compile controls. Takes `t` / `tBackend`
 * directly so unit tests can inspect element props without calling React hooks.
 */
export function PrewarmControlView({
  variant,
  status,
  gameRunning,
  desktop,
  onStart,
  onStop,
  error,
  t = defaultTranslate,
  tBackend = defaultTranslateBackend,
}: PrewarmControlViewProps) {
  const active = status !== null && (status.state === 'running' || status.state === 'stopping');

  if (active) {
    const percent = prewarmProgressPercent(status);
    const stopping = status.state === 'stopping';
    return (
      <div className={`kd-prewarm is-${variant}`} role="group" aria-label={t('prewarm.ariaLabel')}>
        <div className="kd-prewarm-head">
          <span className="kd-label">{t('prewarm.headingRunning')}</span>
          <span className="kd-prewarm-percent">
            <bdi dir="ltr">{Math.round(percent)}%</bdi>
          </span>
        </div>
        <div
          className="kd-bar-track"
          role="progressbar"
          aria-label={t('prewarm.progressAria')}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={Math.round(percent)}
        >
          <div className="kd-bar-fill" style={{ width: `${percent}%` }} />
        </div>
        <div className="kd-subtitle">{formatPrewarmSummary(status, t)}</div>
        <div>
          <button type="button" className="kd-key is-muted" disabled={stopping} onClick={onStop}>
            {stopping ? t('prewarm.stopping') : variant === 'compact' ? t('prewarm.stopShort') : t('prewarm.stopFull')}
          </button>
        </div>
      </div>
    );
  }

  const start = canStartPrewarm(status, gameRunning, t);
  const allDone = status !== null && status.total > 0 && status.remaining === 0 && status.state !== 'error';
  const blocked = !desktop || !start.allowed;
  const label = allDone
    ? t('prewarm.allCompiledButton')
    : variant === 'compact' && status !== null && status.remaining > 0
      ? t('prewarm.startButtonWithLeft', { count: status.remaining.toLocaleString('en-US') })
      : t('prewarm.startButton');
  // The all-compiled reason repeats the button label, so that case shows the count instead.
  const summary = status ? formatPrewarmSummary(status, t) : null;
  const note = !desktop ? t('prewarm.desktopOnlyNote') : allDone ? summary : (start.reason ?? summary);

  return (
    <div className={`kd-prewarm is-${variant}`} role="group" aria-label={t('prewarm.ariaLabel')}>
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
          {tBackend(error)}
        </div>
      )}
    </div>
  );
}

/**
 * Starts and stops the shader pre-compile and shows its progress. It holds no state of its
 * own: the Deck owns the status and polls it while a run is active.
 */
export function PrewarmControl(props: PrewarmControlProps) {
  const { t, tBackend } = useI18n();
  return <PrewarmControlView {...props} t={t} tBackend={tBackend} />;
}
