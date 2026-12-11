import { useMemo } from 'react';
import { parseLayout, SHIPPED_LAYOUT } from '../contracts/controls';

/** The keys the Runtime turns into controller presses (the shipped bindings.ini). */
export function ControlsList() {
  const layout = useMemo(() => parseLayout(SHIPPED_LAYOUT), []);
  return (
    <details style={{ fontSize: 13, color: 'var(--kd-text-mid)' }}>
      <summary style={{ cursor: 'pointer', color: 'var(--kd-text-hi)' }}>
        <span className="kd-label" style={{ marginRight: 8 }}>
          Controls
        </span>
        With bindings.ini next to nohitch-runtime.exe (the release zip has it), keyboard and mouse play as an Xbox
        controller: click the game window first, then press Enter to confirm
        {layout.menuMouse ? ' or click menu items' : ''}. Show all keys
      </summary>
      <div style={{ marginTop: 8, display: 'grid', gridTemplateColumns: 'minmax(160px, max-content) 1fr', gap: '4px 16px' }}>
        {layout.rows.map((row) => (
          <div key={row.input} style={{ display: 'contents' }}>
            <div>{row.label}</div>
            <div style={{ color: 'var(--kd-text-hi)' }}>{row.keys.join(' or ')}</div>
          </div>
        ))}
      </div>
      <div className="kd-subtitle" style={{ marginTop: 8 }}>
        The mouse turns the camera in the world. An Xbox controller works as it is; a PlayStation controller needs
        SDL3.dll next to nohitch-runtime.exe (the release zip has it too). This list is the release's layout: edit
        bindings.ini to change a key.
      </div>
    </details>
  );
}
