import {
  formatKeyDisplay,
  psLabelKey,
  psVisibleLabel,
  type EffectivePromptProfile,
} from '../contracts/controls';
import { tControls, type ControlsLocale, type ControlsStringKey } from '../contracts/controlsStrings';
import {
  EXTRA_PAD_INPUT_KEYS,
  hintStringKey,
  playStationPromptFor,
  type InputTestView,
  type LitInput,
} from '../contracts/inputTest';
import { PlayStationGlyph } from './PlayStationGlyph';

export interface InputTestStripProps {
  view: InputTestView;
  locale: ControlsLocale;
  /** The active device from the Runtime's live status (or the Deck's probe) while paused. */
  activeFamily?: EffectivePromptProfile;
  /** A key is being picked for a binding: the strip is off so it never fights the rebind. */
  capturing: boolean;
}

const FAMILY_LABEL_KEY: Record<EffectivePromptProfile, ControlsStringKey> = {
  playstation: 'controls.profile.playstation',
  xbox: 'controls.profile.xbox',
  pc: 'controls.profile.pc',
};

function Chip({ lit, locale }: { lit: LitInput; locale: ControlsLocale }) {
  const extraKey = EXTRA_PAD_INPUT_KEYS[lit.input];
  let content;
  let spoken: string;
  if (lit.family === 'pc') {
    spoken = formatKeyDisplay(lit.input, locale);
    content = (
      <span className="kd-controls-test-key" dir="ltr">
        {spoken}
      </span>
    );
  } else if (extraKey) {
    spoken = tControls(locale, extraKey);
    content = <span className="kd-controls-test-name">{spoken}</span>;
  } else if (lit.family === 'playstation') {
    const prompt = playStationPromptFor(lit.input);
    spoken = prompt ? tControls(locale, psLabelKey(prompt.shape)) : lit.input;
    content = prompt ? (
      <>
        <PlayStationGlyph shape={prompt.shape} label={spoken} size={20} />
        <span className="kd-controls-test-name" dir={locale === 'en' ? 'ltr' : undefined}>
          {psVisibleLabel(locale, { psShape: prompt.shape, psAscii: prompt.ascii })}
        </span>
      </>
    ) : (
      <span className="kd-controls-test-name">{lit.input}</span>
    );
  } else {
    spoken = `Xbox ${lit.input}`;
    content = (
      <span className="kd-controls-xbox-badge is-active" dir="ltr">
        {lit.input}
      </span>
    );
  }
  return (
    <li
      className={`kd-controls-test-chip is-${lit.family}`}
      data-test-family={lit.family}
      data-test-input={lit.input}
      title={spoken}
    >
      {content}
    </li>
  );
}

/**
 * The Controls tab's live "Press any button to test" strip. It only shows what it is given:
 * the polling lifecycle lives in `ControlsTab` (`InputTestLoop`), the rules in
 * `contracts/inputTest.ts`. No toast, no modal, no focus taken (ADR 0003).
 */
export function InputTestStrip({ view, locale, activeFamily, capturing }: InputTestStripProps) {
  const paused = view.state === 'paused_runtime_running';
  const live = view.state === 'live' && !capturing;
  const lit = paused ? view.lit.filter((l) => l.family === 'pc') : view.lit;

  let statusKey: ControlsStringKey;
  if (capturing) statusKey = 'controls.testStrip.captureOff';
  else if (paused) statusKey = 'controls.testStrip.paused';
  else if (view.state === 'live') {
    statusKey = view.backend === 'sdl3' ? 'controls.testStrip.liveSdl' : 'controls.testStrip.liveFallback';
  } else statusKey = 'controls.testStrip.idle';

  const lampClass = live ? 'is-live' : paused ? 'is-blue' : '';
  const showHint = !capturing && view.hint !== null && view.hint !== 'runtime_running';

  return (
    <div
      className={`kd-controls-test-strip is-${view.state}`}
      data-test-state={view.state}
      role="status"
      aria-live="polite"
    >
      <div className="kd-controls-test-head">
        <span className={`kd-lamp ${lampClass}`} aria-hidden="true" />
        <span className="kd-label kd-controls-test-title">{tControls(locale, 'controls.testStrip.title')}</span>
        <span className="kd-subtitle kd-controls-test-status" data-test-notice={paused ? 'paused' : capturing ? 'capture' : undefined}>
          {tControls(locale, statusKey)}
        </span>
      </div>

      {paused && activeFamily ? (
        <div className="kd-controls-test-notice">
          {tControls(locale, 'controls.testStrip.activeDevice', {
            device: tControls(locale, FAMILY_LABEL_KEY[activeFamily]),
          })}
        </div>
      ) : null}

      <ul className="kd-controls-test-chips" aria-label={tControls(locale, 'controls.testStrip.pressedLabel')}>
        {lit.map((l) => (
          <Chip key={`${l.family}:${l.input}`} lit={l} locale={locale} />
        ))}
      </ul>

      {showHint && view.hint ? (
        <div className="kd-controls-test-hint" data-test-hint={view.hint}>
          {tControls(locale, hintStringKey(view.hint))}
        </div>
      ) : null}
    </div>
  );
}
