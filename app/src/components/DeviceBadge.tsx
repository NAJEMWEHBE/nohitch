import type { DeviceBadgeView } from '../contracts/inputDevice';
import { defaultTranslate } from '../i18n/formatters';

/**
 * The compact live device badge on the main Deck (in place of the old read-only Controls
 * list). With `onOpenControls` it is a button that opens the Controls tab.
 */
export function DeviceBadge({ badge, onOpenControls }: { badge: DeviceBadgeView; onOpenControls?: () => void }) {
  const prefixLabel = badge.label ?? defaultTranslate('deviceBadge.label');
  const ariaLabel = badge.openControlsAria ?? defaultTranslate('deviceBadge.openControlsAria', { device: badge.text });
  const face = (
    <>
      <span className="kd-label" style={{ marginInlineEnd: 8 }}>
        {prefixLabel}
      </span>
      <span style={{ color: 'var(--kd-text-hi)', fontWeight: 600 }}>{badge.text}</span>
      {badge.detail ? (
        <span className="kd-subtitle" style={{ marginInlineStart: 8 }}>
          {badge.detail}
        </span>
      ) : null}
    </>
  );
  return (
    <div style={{ fontSize: 13, color: 'var(--kd-text-mid)', display: 'flex', flexDirection: 'column', gap: 4 }}>
      {onOpenControls ? (
        <button
          type="button"
          className="kd-key is-muted"
          style={{ alignSelf: 'flex-start', textAlign: 'start' }}
          aria-label={ariaLabel}
          onClick={onOpenControls}
        >
          {face}
        </button>
      ) : (
        <div aria-live="polite">{face}</div>
      )}
      {badge.notice ? (
        <div role="status" style={{ color: 'var(--kd-flag-blue)' }}>
          {badge.notice}
        </div>
      ) : null}
      {badge.hint ? <div className="kd-subtitle">{badge.hint}</div> : null}
    </div>
  );
}
