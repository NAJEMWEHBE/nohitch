import { DEVICE_BADGE_TEXT, type DeviceBadgeView } from '../contracts/inputDevice';

/**
 * The compact live device badge on the main Deck (in place of the old read-only Controls
 * list). With `onOpenControls` it is a button that opens the Controls tab.
 */
export function DeviceBadge({ badge, onOpenControls }: { badge: DeviceBadgeView; onOpenControls?: () => void }) {
  const face = (
    <>
      <span className="kd-label" style={{ marginRight: 8 }}>
        Input device
      </span>
      <span style={{ color: 'var(--kd-text-hi)', fontWeight: 600 }}>{badge.text}</span>
      {badge.detail ? (
        <span className="kd-subtitle" style={{ marginLeft: 8 }}>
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
          style={{ alignSelf: 'flex-start', textAlign: 'left' }}
          aria-label={`Input device: ${badge.text}. ${DEVICE_BADGE_TEXT.openControls}`}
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
