import { useMemo } from 'react';
import { parseLayout, SHIPPED_LAYOUT } from '../contracts/controls';
import { useI18n } from '../i18n/context';
import type { TranslationKey } from '../i18n/types';

const INPUT_LABEL_KEYS: Readonly<Record<string, TranslationKey>> = {
  A: 'controls.input.A',
  B: 'controls.input.B',
  X: 'controls.input.X',
  Y: 'controls.input.Y',
  LB: 'controls.input.LB',
  RB: 'controls.input.RB',
  LS: 'controls.input.LS',
  RS: 'controls.input.RS',
  LT: 'controls.input.LT',
  RT: 'controls.input.RT',
  Menu: 'controls.input.Menu',
  View: 'controls.input.View',
  DpadUp: 'controls.input.DpadUp',
  DpadDown: 'controls.input.DpadDown',
  DpadLeft: 'controls.input.DpadLeft',
  DpadRight: 'controls.input.DpadRight',
  MoveUp: 'controls.input.MoveUp',
  MoveDown: 'controls.input.MoveDown',
  MoveLeft: 'controls.input.MoveLeft',
  MoveRight: 'controls.input.MoveRight',
  LookUp: 'controls.input.LookUp',
  LookDown: 'controls.input.LookDown',
  LookLeft: 'controls.input.LookLeft',
  LookRight: 'controls.input.LookRight',
  Sprint: 'controls.input.Sprint',
};

const MOUSE_KEY_LABEL_KEYS: Readonly<Record<string, TranslationKey>> = {
  'Left click': 'controls.key.MOUSE1',
  'Right click': 'controls.key.MOUSE2',
  'Middle click': 'controls.key.MOUSE3',
  'Mouse side button 1': 'controls.key.MOUSE4',
  'Mouse side button 2': 'controls.key.MOUSE5',
  'Wheel up': 'controls.key.WHEELUP',
  'Wheel down': 'controls.key.WHEELDOWN',
};

/** The keys the Runtime turns into controller presses (the shipped bindings.ini). */
export function ControlsList() {
  const { t } = useI18n();
  const layout = useMemo(() => parseLayout(SHIPPED_LAYOUT), []);
  const keyJoinOr = t('controls.keyJoinOr');

  return (
    <details style={{ fontSize: 13, color: 'var(--kd-text-mid)' }}>
      <summary style={{ cursor: 'pointer', color: 'var(--kd-text-hi)' }}>
        <span className="kd-label" style={{ marginInlineEnd: 8 }}>
          {t('controls.label')}
        </span>
        {t('controls.summaryIntro', {
          menuMouse: layout.menuMouse ? t('controls.summaryMenuMouse') : '',
        })}
        {t('controls.showAllKeys')}
      </summary>
      <div style={{ marginTop: 8, display: 'grid', gridTemplateColumns: 'minmax(160px, max-content) 1fr', gap: '4px 16px' }}>
        {layout.rows.map((row) => {
          const label = Object.hasOwn(INPUT_LABEL_KEYS, row.input) ? t(INPUT_LABEL_KEYS[row.input]) : row.label;
          const localizedKeys = row.keys.map((key) =>
            Object.hasOwn(MOUSE_KEY_LABEL_KEYS, key) ? t(MOUSE_KEY_LABEL_KEYS[key]) : key
          );
          return (
            <div key={row.input} style={{ display: 'contents' }}>
              <div>{label}</div>
              <div style={{ color: 'var(--kd-text-hi)' }}>{localizedKeys.join(keyJoinOr)}</div>
            </div>
          );
        })}
      </div>
      <div className="kd-subtitle" style={{ marginTop: 8 }}>
        {t('controls.footnote')}
      </div>
    </details>
  );
}
