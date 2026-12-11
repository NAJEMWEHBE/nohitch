import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import {
  InputTestLoop,
  LIT_HOLD_MS,
  applyInputTestStatus,
  applyPcPress,
  emptyInputTestView,
  litActionOutputs,
  markInputTestStopped,
  pcTokenFromKeyEvent,
  pcTokenFromMouseButton,
  pcTokenFromWheel,
  pruneLit,
  shouldRunInputTest,
  type InputTestView,
} from '../contracts/inputTest';
import { pollInputTest, startInputTest, stopInputTest } from '../services/tauriBridge';
import { InputTestStrip } from './InputTestStrip';
import {
  ACTION_GROUPS,
  CANONICAL_ACTIONS,
  PROMPT_PROFILE_OPTIONS,
  formatKeyDisplay,
  resolveEffectiveProfile,
  type ActionBindingSlots,
  type ActionGroup,
  type CanonicalActionSpec,
  type EffectivePromptProfile,
  type KeymapViewState,
  type PromptProfileValue,
} from '../contracts/controls';
import {
  isRtlLocale,
  tControls,
  type ControlsLocale,
  type ControlsStringKey,
} from '../contracts/controlsStrings';
import {
  AIM_SENSITIVITY_MAX_PERCENT,
  AIM_SENSITIVITY_MIN_PERCENT,
  DEFAULT_AIM_SENSITIVITY,
  DEFAULT_WHEEL_SENSITIVITY,
  SPRINT_MODE_OPTIONS,
  WHEEL_SENSITIVITY_MAX_PERCENT,
  WHEEL_SENSITIVITY_MIN_PERCENT,
  aimSensitivityToPercent,
  bindActionSlot,
  buildSettingPatch,
  captureKeyEvent,
  captureMouseButtonEvent,
  captureWheelEvent,
  clearActionSlot,
  percentToAimSensitivity,
  percentToWheelSensitivity,
  wheelSensitivityToPercent,
  type BindingSlot,
  type KeymapPatchInput,
  type RefusalInfo,
  type SprintModeValue,
  type SwapNotice,
} from '../contracts/keymapEditor';
import { PlayStationGlyph } from './PlayStationGlyph';

export interface ActiveCaptureTarget {
  action: string;
  slot: BindingSlot;
}

export type KeymapEditorFeedback =
  | { kind: 'swapped'; swap: SwapNotice }
  | { kind: 'refused'; refusal: RefusalInfo }
  | { kind: 'reset' };

export interface ControlsTabProps {
  keymapState: KeymapViewState;
  /** Detected active input family fed by Runtime telemetry or Deck probe (Ticket 03 / 06). */
  detectedFamily?: EffectivePromptProfile;
  /** Persists PromptProfile (`auto` | `playstation` | `xbox` | `pc`) into the per-user Keymap. */
  onSelectPromptProfile: (profile: PromptProfileValue) => void;
  /** Persists Keymap action-slot and aim/feel setting patches via `write_keymap_lines`. */
  onPatchKeymap?: (patches: KeymapPatchInput[]) => void;
  /** Restores the per-user Keymap to shipped defaults via `reset_keymap`. */
  onResetKeymap?: () => void;
  /** True when running a diagnostics build (also reserves F7 and F8). */
  diagnosticsBuild?: boolean;
  /** UI language for the Controls tab (defaults to `'en'`; `'ar'` activates RTL layout). */
  locale?: ControlsLocale;
  /** Optional initial state for the "Optional keyboard look" toggle (defaults to `false`). */
  initialShowOptionalLook?: boolean;
  /** Optional initial capture state (used by tests to verify capture UI cleanly). */
  initialCapture?: ActiveCaptureTarget | null;
  /** Optional initial inline feedback state (used by tests to verify swap/refusal notices). */
  initialFeedback?: KeymapEditorFeedback | null;
  /** Slot at the top of the Controls tab reserved for Ticket 06's live input test strip. */
  testStripSlot?: ReactNode;
  /** The desktop backend's live pad test runs (start/poll/stop_input_test). */
  liveInputTest?: boolean;
  /** Optional initial test-strip state (used by tests to render fed presses and notices). */
  initialInputTestView?: InputTestView;
  /** Optional binding-slot renderer seam override. */
  renderPcBindingSlots?: (
    action: CanonicalActionSpec,
    slots: ActionBindingSlots
  ) => ReactNode;
}

const GROUP_TITLE_KEY: Record<ActionGroup, ControlsStringKey> = {
  movement: 'controls.group.movement',
  camera: 'controls.group.camera',
  actions: 'controls.group.actions',
  menus: 'controls.group.menus',
};

const PROFILE_LABEL_KEY: Record<PromptProfileValue, ControlsStringKey> = {
  auto: 'controls.profile.auto',
  playstation: 'controls.profile.playstation',
  xbox: 'controls.profile.xbox',
  pc: 'controls.profile.pc',
};

const ACTIVE_COL_KEY: Record<EffectivePromptProfile, ControlsStringKey> = {
  playstation: 'controls.col.activePlayStation',
  xbox: 'controls.col.activeXbox',
  pc: 'controls.col.activePc',
};

const SPRINT_LABEL_KEY: Record<SprintModeValue, ControlsStringKey> = {
  click: 'controls.feel.sprint.click',
  hold: 'controls.feel.sprint.hold',
  tap: 'controls.feel.sprint.tap',
  holda: 'controls.feel.sprint.holda',
};

function psLabelKey(shape: CanonicalActionSpec['psShape']): ControlsStringKey {
  return `controls.ps.${shape}` as ControlsStringKey;
}

function psVisibleLabel(locale: ControlsLocale, action: CanonicalActionSpec): string {
  if (locale === 'en') return action.psAscii;
  const full = tControls(locale, psLabelKey(action.psShape));
  const prefix = `${tControls(locale, 'controls.profile.playstation')} `;
  return full.startsWith(prefix) ? full.slice(prefix.length) : full;
}

function actionLabelFor(output: string, locale: ControlsLocale): string {
  const spec = CANONICAL_ACTIONS.find(
    (a) => a.output.toLowerCase() === output.toLowerCase()
  );
  return spec ? tControls(locale, spec.i18nKey) : output;
}

function slotLabelFor(slot: BindingSlot, locale: ControlsLocale): string {
  return tControls(locale, slot === 'primary' ? 'controls.slot.primary' : 'controls.slot.secondary');
}

export function ControlsTab({
  keymapState,
  detectedFamily,
  onSelectPromptProfile,
  onPatchKeymap,
  onResetKeymap,
  diagnosticsBuild = false,
  locale = 'en',
  initialShowOptionalLook = false,
  initialCapture = null,
  initialFeedback = null,
  testStripSlot,
  liveInputTest = false,
  initialInputTestView,
  renderPcBindingSlots,
}: ControlsTabProps) {
  const [showOptionalLook, setShowOptionalLook] = useState(initialShowOptionalLook);
  const [capturing, setCapturing] = useState<ActiveCaptureTarget | null>(initialCapture);
  const [feedback, setFeedback] = useState<KeymapEditorFeedback | null>(initialFeedback);

  // Live test strip (ADR 0007): pads are read only while this tab shows, the Deck is visible
  // and in front, and no key is being picked; leaving the tab unmounts this and stops it.
  const [testView, setTestView] = useState<InputTestView>(() => initialInputTestView ?? emptyInputTestView());
  const [documentHidden, setDocumentHidden] = useState(() => typeof document !== 'undefined' && document.hidden);
  const [windowFocused, setWindowFocused] = useState(
    () => typeof document === 'undefined' || typeof document.hasFocus !== 'function' || document.hasFocus()
  );
  useEffect(() => {
    if (typeof window === 'undefined' || typeof document === 'undefined') return;
    const onVisibility = () => setDocumentHidden(document.hidden);
    const onFocus = () => setWindowFocused(true);
    const onBlur = () => setWindowFocused(false);
    document.addEventListener('visibilitychange', onVisibility);
    window.addEventListener('focus', onFocus);
    window.addEventListener('blur', onBlur);
    return () => {
      document.removeEventListener('visibilitychange', onVisibility);
      window.removeEventListener('focus', onFocus);
      window.removeEventListener('blur', onBlur);
    };
  }, []);
  const testRuns = shouldRunInputTest({
    enabled: liveInputTest,
    documentHidden,
    windowFocused,
    capturing: capturing !== null,
  });
  const testLoopRef = useRef<InputTestLoop | null>(null);
  useEffect(() => {
    if (!liveInputTest) return;
    const loop = new InputTestLoop({
      start: startInputTest,
      poll: pollInputTest,
      stop: stopInputTest,
      onStatus: (status) => setTestView((prev) => applyInputTestStatus(prev, status, Date.now())),
    });
    testLoopRef.current = loop;
    return () => {
      loop.dispose();
      testLoopRef.current = null;
    };
  }, [liveInputTest]);
  useEffect(() => {
    testLoopRef.current?.setActive(testRuns);
    if (!testRuns) {
      setTestView((prev) => markInputTestStopped(prev));
    }
  }, [testRuns, liveInputTest]);

  // Live test strip: keyboard and mouse presses in the Deck's own window (never a game's).
  // Passive listeners: they only look, and are off while a key is being picked.
  useEffect(() => {
    if (capturing !== null || documentHidden || typeof window === 'undefined') return;
    const light = (token: string | null) => {
      if (token) setTestView((prev) => applyPcPress(prev, token, Date.now()));
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.repeat) light(pcTokenFromKeyEvent(event));
    };
    const onMouseDown = (event: MouseEvent) => light(pcTokenFromMouseButton(event.button));
    const onWheel = (event: WheelEvent) => light(pcTokenFromWheel(event.deltaY));
    window.addEventListener('keydown', onKeyDown, { passive: true });
    window.addEventListener('mousedown', onMouseDown, { passive: true });
    window.addEventListener('wheel', onWheel, { passive: true });
    return () => {
      window.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('mousedown', onMouseDown);
      window.removeEventListener('wheel', onWheel);
    };
  }, [capturing, documentHidden]);

  // A tap stays lit for a moment, then fades.
  useEffect(() => {
    if (testView.lit.length === 0) return;
    const oldest = Math.min(...testView.lit.map((l) => l.at));
    const wait = Math.max(16, oldest + LIT_HOLD_MS - Date.now());
    const timer = setTimeout(() => setTestView((prev) => pruneLit(prev, Date.now())), wait);
    return () => clearTimeout(timer);
  }, [testView.lit]);
  const rtl = isRtlLocale(locale);
  const effectiveProfile = resolveEffectiveProfile(keymapState.promptProfile, detectedFamily);
  const isLocked = keymapState.promptProfile !== 'auto';
  const readOnly = keymapState.readOnly;

  const aimSensitivityRaw = keymapState.aimSensitivity ?? DEFAULT_AIM_SENSITIVITY;
  const aimSensitivityPct = aimSensitivityToPercent(keymapState.aimSensitivity);
  const wheelSensitivityRaw = keymapState.sensitivity ?? DEFAULT_WHEEL_SENSITIVITY;
  const wheelSensitivityPct = wheelSensitivityToPercent(wheelSensitivityRaw);
  const invertY = keymapState.invertY ?? false;
  const sprintMode: SprintModeValue = keymapState.sprintMode ?? 'click';
  const nativeAim = keymapState.nativeAim ?? true;
  const profileIndicator = keymapState.profileIndicator ?? true;

  // Cancel capture automatically if the Keymap becomes read-only or switches away from PC prompts.
  useEffect(() => {
    if ((readOnly || effectiveProfile !== 'pc') && capturing !== null) {
      setCapturing(null);
    }
  }, [readOnly, effectiveProfile, capturing]);

  const commitCapturedToken = useCallback(
    (target: ActiveCaptureTarget, token: string) => {
      const res = bindActionSlot(
        keymapState.bindings,
        target.action,
        target.slot,
        token,
        { diagnosticsBuild }
      );
      setCapturing(null);
      if (!res.ok) {
        setFeedback({ kind: 'refused', refusal: res.refused });
        return;
      }
      if (res.swapped) {
        setFeedback({ kind: 'swapped', swap: res.swapped });
      } else {
        setFeedback(null);
      }
      if (res.patches.length > 0) {
        onPatchKeymap?.(res.patches);
      }
    },
    [keymapState.bindings, diagnosticsBuild, onPatchKeymap]
  );

  // Global keyboard, mouse-button, and wheel capture listeners while waiting for a binding.
  useEffect(() => {
    if (!capturing || readOnly || typeof window === 'undefined') return;

    const onKeyDown = (event: KeyboardEvent) => {
      event.preventDefault();
      event.stopPropagation();
      const captured = captureKeyEvent(event, { diagnosticsBuild });
      if (captured.kind === 'cancel') {
        setCapturing(null);
        return;
      }
      if (captured.kind === 'refused') {
        setCapturing(null);
        setFeedback({
          kind: 'refused',
          refusal: { reason: captured.reason, token: captured.token },
        });
        return;
      }
      if (captured.kind === 'captured') {
        commitCapturedToken(capturing, captured.token);
      }
    };

    const onMouseDown = (event: MouseEvent) => {
      const el = event.target as HTMLElement | null;
      if (el?.closest?.('[data-capture-cancel="true"]')) {
        event.preventDefault();
        event.stopPropagation();
        setCapturing(null);
        return;
      }
      const captured = captureMouseButtonEvent(event.button);
      if (captured.kind === 'captured') {
        event.preventDefault();
        event.stopPropagation();
        commitCapturedToken(capturing, captured.token);
      }
    };

    const onContextMenu = (event: MouseEvent) => {
      event.preventDefault();
      event.stopPropagation();
    };

    const onWheel = (event: WheelEvent) => {
      const captured = captureWheelEvent(event.deltaY);
      if (captured.kind === 'captured') {
        event.preventDefault();
        event.stopPropagation();
        commitCapturedToken(capturing, captured.token);
      }
    };

    window.addEventListener('keydown', onKeyDown, true);
    window.addEventListener('mousedown', onMouseDown, true);
    window.addEventListener('contextmenu', onContextMenu, true);
    window.addEventListener('wheel', onWheel, { capture: true, passive: false });
    return () => {
      window.removeEventListener('keydown', onKeyDown, true);
      window.removeEventListener('mousedown', onMouseDown, true);
      window.removeEventListener('contextmenu', onContextMenu, true);
      window.removeEventListener('wheel', onWheel, true);
    };
  }, [capturing, readOnly, diagnosticsBuild, commitCapturedToken]);

  const handleClearSlot = (action: string, slot: BindingSlot) => {
    if (readOnly) return;
    setCapturing(null);
    setFeedback(null);
    const res = clearActionSlot(keymapState.bindings, action, slot);
    if (res.patches.length > 0) {
      onPatchKeymap?.(res.patches);
    }
  };

  const handleResetDefaults = () => {
    if (readOnly) return;
    setCapturing(null);
    setFeedback({ kind: 'reset' });
    onResetKeymap?.();
  };

  const handlePatchSetting = (patch: KeymapPatchInput) => {
    if (readOnly) return;
    onPatchKeymap?.([patch]);
  };

  const litOutputs = useMemo(
    () => litActionOutputs(testView.lit, keymapState.bindings),
    [testView.lit, keymapState.bindings]
  );

  const bindingByOutput = useMemo(() => {
    const map = new Map<string, ActionBindingSlots>();
    for (const slot of keymapState.bindings) {
      map.set(slot.output.toLowerCase(), slot);
    }
    return map;
  }, [keymapState.bindings]);

  const actionsByGroup = useMemo(() => {
    const grouped = new Map<ActionGroup, CanonicalActionSpec[]>();
    for (const group of ACTION_GROUPS) {
      grouped.set(
        group,
        CANONICAL_ACTIONS.filter(
          (a) => a.group === group && (!a.optional || showOptionalLook)
        )
      );
    }
    return grouped;
  }, [showOptionalLook]);

  const activeProfileLabel = tControls(locale, PROFILE_LABEL_KEY[effectiveProfile]);

  const describeActiveControl = (
    action: CanonicalActionSpec,
    slots: ActionBindingSlots
  ): string => {
    if (effectiveProfile === 'playstation') {
      return tControls(locale, psLabelKey(action.psShape));
    }
    if (effectiveProfile === 'xbox') {
      return `Xbox ${action.xboxPrompt}`;
    }
    const parts: string[] = [];
    if (slots.primary) parts.push(formatKeyDisplay(slots.primary, locale));
    if (slots.secondary) parts.push(formatKeyDisplay(slots.secondary, locale));
    if (parts.length === 0) return tControls(locale, 'controls.slot.unbound');
    if (slots.extra_count > 0) {
      parts.push(tControls(locale, 'controls.slot.extraCount', { count: slots.extra_count }));
    }
    return parts.join(', ');
  };

  const renderRefusalText = (refusal: RefusalInfo): string => {
    if (refusal.reason === 'reserved-chord') {
      return tControls(locale, 'controls.editor.refusedChord');
    }
    if (refusal.reason === 'reserved-diagnostics') {
      return tControls(locale, 'controls.editor.refusedDiagnostics', { key: refusal.token });
    }
    if (refusal.reason === 'reserved-hotkey') {
      return tControls(locale, 'controls.editor.refusedHotkey', { key: refusal.token });
    }
    return tControls(locale, 'controls.editor.refusedInvalid');
  };

  const renderSwapText = (swap: SwapNotice): string => {
    const actionName = actionLabelFor(swap.targetAction, locale);
    const otherName = actionLabelFor(swap.otherAction, locale);
    const keyLabel = formatKeyDisplay(swap.boundKey, locale);
    if (swap.replacedWith) {
      return tControls(locale, 'controls.editor.swapped', {
        action: actionName,
        key: keyLabel,
        otherAction: otherName,
        replacedWith: formatKeyDisplay(swap.replacedWith, locale),
      });
    }
    return tControls(locale, 'controls.editor.swappedCleared', {
      action: actionName,
      key: keyLabel,
      otherAction: otherName,
    });
  };

  const renderInteractivePcSlots = (
    action: CanonicalActionSpec,
    slots: ActionBindingSlots
  ) => {
    const renderSlot = (slot: BindingSlot, token: string | null) => {
      const isCapturing =
        capturing !== null &&
        capturing.action.toLowerCase() === action.output.toLowerCase() &&
        capturing.slot === slot;
      const slotLabel = slotLabelFor(slot, locale);
      const actionLabel = tControls(locale, action.i18nKey);
      const displayText = isCapturing
        ? tControls(locale, 'controls.editor.capturingShort')
        : token
          ? formatKeyDisplay(token, locale)
          : tControls(locale, 'controls.slot.unbound');

      return (
        <span key={slot} className="kd-controls-slot-pair">
          <button
            type="button"
            className={`kd-controls-keycap ${slot === 'secondary' ? 'is-secondary' : ''} ${
              !token && !isCapturing ? 'is-unbound' : ''
            } ${isCapturing ? 'is-capturing' : ''}`}
            data-action={action.output}
            data-slot={slot}
            disabled={readOnly}
            aria-pressed={isCapturing}
            aria-label={tControls(locale, 'controls.editor.clickToBind', {
              slot: slotLabel,
              action: actionLabel,
            })}
            title={slotLabel}
            onClick={() => {
              if (readOnly) return;
              setFeedback(null);
              setCapturing(isCapturing ? null : { action: action.output, slot });
            }}
          >
            {displayText}
          </button>
          {token && !readOnly && !isCapturing ? (
            <button
              type="button"
              className="kd-controls-clear-btn"
              data-action={action.output}
              data-clear-slot={slot}
              aria-label={tControls(locale, 'controls.editor.clearSlot', {
                slot: slotLabel,
                action: actionLabel,
              })}
              title={tControls(locale, 'controls.editor.clearSlot', {
                slot: slotLabel,
                action: actionLabel,
              })}
              onClick={() => handleClearSlot(action.output, slot)}
            >
              ×
            </button>
          ) : null}
        </span>
      );
    };

    return (
      <div className="kd-controls-slots">
        {renderSlot('primary', slots.primary)}
        {renderSlot('secondary', slots.secondary)}
        {slots.extra_count > 0 ? (
          <span
            className="kd-controls-extra-tag"
            title={tControls(locale, 'controls.slot.extraCount', {
              count: slots.extra_count,
            })}
          >
            +{slots.extra_count}
          </span>
        ) : null}
      </div>
    );
  };

  return (
    <section
      className="kd-controls-root"
      dir={rtl ? 'rtl' : 'ltr'}
      lang={locale}
      aria-label={tControls(locale, 'controls.title')}
    >
      <div className="kd-section-head">
        <div>
          <h1 className="kd-title">{tControls(locale, 'controls.title')}</h1>
          <p className="kd-subtitle">{tControls(locale, 'controls.subtitle')}</p>
        </div>
        <div className="kd-controls-head-actions">
          <div className="kd-controls-profile-status">
            <span className="kd-label">
              {isLocked
                ? tControls(locale, 'controls.profile.lockedSummary', { profile: activeProfileLabel })
                : tControls(locale, 'controls.profile.activeSummary', { profile: activeProfileLabel })}
            </span>
          </div>
          <button
            type="button"
            className="kd-key is-muted kd-controls-reset-btn"
            disabled={readOnly}
            onClick={handleResetDefaults}
          >
            {tControls(locale, 'controls.editor.resetDefaults')}
          </button>
        </div>
      </div>

      {/* Reserved top slot for Ticket 06's live "Press any button to test" strip */}
      <div
        className="kd-panel kd-controls-test-slot"
        data-slot="input-test-strip"
        aria-label={tControls(locale, 'controls.testStrip.label')}
      >
        {testStripSlot ?? (
          <InputTestStrip
            view={testView}
            locale={locale}
            activeFamily={detectedFamily}
            capturing={capturing !== null}
          />
        )}
      </div>

      {/* Prompt Profile switcher + one-click Return to Auto */}
      <div className="kd-panel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">{tControls(locale, 'controls.profile.heading')}</h2>
            <div className="kd-subtitle">{tControls(locale, 'controls.profile.hint')}</div>
          </div>
          {isLocked ? (
            <button
              type="button"
              className="kd-key is-muted"
              disabled={readOnly}
              onClick={() => onSelectPromptProfile('auto')}
            >
              {tControls(locale, 'controls.profile.returnToAuto')}
            </button>
          ) : null}
        </div>
        <div className="kd-panel-body kd-controls-switcher-body">
          <div
            className="kd-detent-group kd-controls-detent-group"
            role="group"
            aria-label={tControls(locale, 'controls.profile.heading')}
          >
            {PROMPT_PROFILE_OPTIONS.map((option) => {
              const active = keymapState.promptProfile === option;
              return (
                <button
                  key={option}
                  type="button"
                  className={`kd-detent-btn kd-controls-detent-btn ${active ? 'is-active' : ''}`}
                  aria-pressed={active}
                  disabled={readOnly}
                  onClick={() => onSelectPromptProfile(option)}
                >
                  {tControls(locale, PROFILE_LABEL_KEY[option])}
                </button>
              );
            })}
          </div>
          {keymapState.menuMouse && effectiveProfile === 'pc' ? (
            <div className="kd-subtitle" style={{ margin: 0 }}>
              {tControls(locale, 'controls.menuMouse.note')}
            </div>
          ) : null}
        </div>
      </div>

      {/* Broken / invalid Keymap line diagnostic banner (last good bindings preserved) */}
      {keymapState.error ? (
        <div className="kd-panel kd-controls-alert" role="alert">
          <div className="kd-panel-head is-alarm">
            <h2 className="kd-panel-title">
              {keymapState.errorLine !== null
                ? tControls(locale, 'controls.error.brokenTitle', { line: keymapState.errorLine })
                : tControls(locale, 'controls.error.genericTitle')}
            </h2>
          </div>
          <div className="kd-panel-body">
            <div className="kd-controls-alert-body">
              {keymapState.errorLine !== null
                ? tControls(locale, 'controls.error.brokenBody', {
                    line: keymapState.errorLine,
                    text: keymapState.errorLineText ?? keymapState.error,
                  })
                : tControls(locale, 'controls.error.genericBody', { error: keymapState.error })}
            </div>
          </div>
        </div>
      ) : null}

      {/* Read-only player override (LARP_MNK_BINDINGS) notice */}
      {readOnly && keymapState.keymapPath ? (
        <div className="kd-panel kd-controls-notice" role="status">
          <div className="kd-panel-body">
            <div className="kd-label">{tControls(locale, 'controls.readOnly.title')}</div>
            <div className="kd-subtitle">
              {tControls(locale, 'controls.readOnly.body', { path: keymapState.keymapPath })}
            </div>
          </div>
        </div>
      ) : null}

      {/* No personal Keymap yet notice */}
      {!keymapState.exists && !keymapState.error ? (
        <div className="kd-panel kd-controls-notice" role="status">
          <div className="kd-panel-body">
            <div className="kd-subtitle" style={{ margin: 0 }}>
              {tControls(locale, 'controls.noFile.notice')}
            </div>
          </div>
        </div>
      ) : null}

      {/* Inline capture prompt banner (toastless, never steals focus) */}
      {capturing ? (
        <div className="kd-panel kd-controls-capture-banner" role="status" aria-live="polite">
          <div className="kd-panel-body kd-controls-capture-body">
            <span>
              {tControls(locale, 'controls.editor.capturingBanner', {
                action: actionLabelFor(capturing.action, locale),
                slot: slotLabelFor(capturing.slot, locale),
              })}
            </span>
            <button
              type="button"
              className="kd-key is-muted"
              data-capture-cancel="true"
              onClick={() => setCapturing(null)}
            >
              {tControls(locale, 'controls.editor.cancelCapture')}
            </button>
          </div>
        </div>
      ) : null}

      {/* Inline swap / refusal / reset feedback banner */}
      {feedback && !capturing ? (
        <div
          className={`kd-panel ${
            feedback.kind === 'refused' ? 'kd-controls-alert' : 'kd-controls-notice'
          }`}
          role={feedback.kind === 'refused' ? 'alert' : 'status'}
          aria-live="polite"
        >
          <div className="kd-panel-body kd-controls-feedback-body">
            {feedback.kind === 'refused'
              ? renderRefusalText(feedback.refusal)
              : feedback.kind === 'swapped'
                ? renderSwapText(feedback.swap)
                : tControls(locale, 'controls.editor.resetDone')}
          </div>
        </div>
      ) : null}

      {/* Mouse & Movement Feel panel (honest engine parameters, live reload) */}
      <div className="kd-panel" data-section="mouse-movement-feel">
        <div className="kd-panel-head">
          <div>
            <h2 className="kd-panel-title">{tControls(locale, 'controls.feel.heading')}</h2>
            <div className="kd-subtitle">{tControls(locale, 'controls.feel.subtitle')}</div>
          </div>
        </div>
        <div className="kd-panel-body kd-controls-feel-grid">
          {/* Mouse Look Sensitivity (AimSensitivity) */}
          <div className="kd-controls-feel-row">
            <div className="kd-controls-feel-copy">
              <label htmlFor="kd-aim-sensitivity" className="kd-label">
                {tControls(locale, 'controls.feel.aimSensitivity')}
              </label>
              <div className="kd-subtitle" style={{ margin: 0 }}>
                {tControls(locale, 'controls.feel.aimSensitivityHint')}
              </div>
            </div>
            <div className="kd-controls-slider-wrap">
              <input
                id="kd-aim-sensitivity"
                type="range"
                className="kd-controls-slider"
                aria-label={tControls(locale, 'controls.feel.aimSensitivity')}
                min={AIM_SENSITIVITY_MIN_PERCENT}
                max={AIM_SENSITIVITY_MAX_PERCENT}
                step={5}
                value={aimSensitivityPct}
                disabled={readOnly}
                title={tControls(locale, 'controls.feel.aimSensitivityRaw', {
                  raw: aimSensitivityRaw.toFixed(4),
                })}
                onChange={(e) => {
                  const next = percentToAimSensitivity(Number(e.target.value));
                  handlePatchSetting(buildSettingPatch('AimSensitivity', next));
                }}
              />
              <span
                className="kd-controls-slider-readout"
                dir="ltr"
                title={tControls(locale, 'controls.feel.aimSensitivityRaw', {
                  raw: aimSensitivityRaw.toFixed(4),
                })}
              >
                {aimSensitivityPct}% ({aimSensitivityRaw.toFixed(4)})
              </span>
            </div>
          </div>

          {/* Wheel / Stick Mouse Sensitivity (Sensitivity) */}
          <div className="kd-controls-feel-row">
            <div className="kd-controls-feel-copy">
              <label htmlFor="kd-wheel-sensitivity" className="kd-label">
                {tControls(locale, 'controls.feel.wheelSensitivity')}
              </label>
              <div className="kd-subtitle" style={{ margin: 0 }}>
                {tControls(locale, 'controls.feel.wheelSensitivityHint')}
              </div>
            </div>
            <div className="kd-controls-slider-wrap">
              <input
                id="kd-wheel-sensitivity"
                type="range"
                className="kd-controls-slider"
                aria-label={tControls(locale, 'controls.feel.wheelSensitivity')}
                min={WHEEL_SENSITIVITY_MIN_PERCENT}
                max={WHEEL_SENSITIVITY_MAX_PERCENT}
                step={5}
                value={wheelSensitivityPct}
                disabled={readOnly}
                title={tControls(locale, 'controls.feel.wheelSensitivityRaw', {
                  raw: wheelSensitivityRaw.toFixed(3),
                })}
                onChange={(e) => {
                  const next = percentToWheelSensitivity(Number(e.target.value));
                  handlePatchSetting(buildSettingPatch('Sensitivity', next));
                }}
              />
              <span
                className="kd-controls-slider-readout"
                dir="ltr"
                title={tControls(locale, 'controls.feel.wheelSensitivityRaw', {
                  raw: wheelSensitivityRaw.toFixed(3),
                })}
              >
                {wheelSensitivityPct}% ({wheelSensitivityRaw.toFixed(3)})
              </span>
            </div>
          </div>

          {/* Sprint Mode (4 real engine modes: click, hold, tap, holda) */}
          <div className="kd-controls-feel-row">
            <div className="kd-controls-feel-copy">
              <span className="kd-label">{tControls(locale, 'controls.feel.sprintMode')}</span>
              <div className="kd-subtitle" style={{ margin: 0 }}>
                {tControls(locale, 'controls.feel.sprintModeHint')}
              </div>
            </div>
            <div
              className="kd-detent-group kd-controls-detent-group"
              role="group"
              aria-label={tControls(locale, 'controls.feel.sprintMode')}
            >
              {SPRINT_MODE_OPTIONS.map((mode) => {
                const active = sprintMode === mode;
                return (
                  <button
                    key={mode}
                    type="button"
                    className={`kd-detent-btn kd-controls-detent-btn ${active ? 'is-active' : ''}`}
                    aria-pressed={active}
                    disabled={readOnly}
                    onClick={() => handlePatchSetting(buildSettingPatch('SprintMode', mode))}
                  >
                    {tControls(locale, SPRINT_LABEL_KEY[mode])}
                  </button>
                );
              })}
            </div>
          </div>

          {/* Toggles: Invert Y, Menu Mouse, Native Aim, Profile Indicator */}
          <div className="kd-controls-toggles-grid">
            <div className="kd-controls-toggle-item">
              <div className="kd-controls-feel-copy">
                <span className="kd-label">{tControls(locale, 'controls.feel.invertY')}</span>
                <div className="kd-subtitle" style={{ margin: 0 }}>
                  {tControls(locale, 'controls.feel.invertYHint')}
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={invertY}
                aria-label={tControls(locale, 'controls.feel.invertY')}
                disabled={readOnly}
                className={`kd-rocker ${invertY ? 'is-on' : ''}`}
                onClick={() => handlePatchSetting(buildSettingPatch('InvertY', !invertY))}
              >
                <span className="kd-rocker-block" />
              </button>
            </div>

            <div className="kd-controls-toggle-item">
              <div className="kd-controls-feel-copy">
                <span className="kd-label">{tControls(locale, 'controls.feel.menuMouse')}</span>
                <div className="kd-subtitle" style={{ margin: 0 }}>
                  {tControls(locale, 'controls.feel.menuMouseHint')}
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={keymapState.menuMouse}
                aria-label={tControls(locale, 'controls.feel.menuMouse')}
                disabled={readOnly}
                className={`kd-rocker ${keymapState.menuMouse ? 'is-on' : ''}`}
                onClick={() =>
                  handlePatchSetting(buildSettingPatch('MenuMouse', !keymapState.menuMouse))
                }
              >
                <span className="kd-rocker-block" />
              </button>
            </div>

            <div className="kd-controls-toggle-item">
              <div className="kd-controls-feel-copy">
                <span className="kd-label">{tControls(locale, 'controls.feel.nativeAim')}</span>
                <div className="kd-subtitle" style={{ margin: 0 }}>
                  {tControls(locale, 'controls.feel.nativeAimHint')}
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={nativeAim}
                aria-label={tControls(locale, 'controls.feel.nativeAim')}
                disabled={readOnly}
                className={`kd-rocker ${nativeAim ? 'is-on' : ''}`}
                onClick={() => handlePatchSetting(buildSettingPatch('NativeAim', !nativeAim))}
              >
                <span className="kd-rocker-block" />
              </button>
            </div>

            <div className="kd-controls-toggle-item">
              <div className="kd-controls-feel-copy">
                <span className="kd-label">
                  {tControls(locale, 'controls.feel.profileIndicator')}
                </span>
                <div className="kd-subtitle" style={{ margin: 0 }}>
                  {tControls(locale, 'controls.feel.profileIndicatorHint')}
                </div>
              </div>
              <button
                type="button"
                role="switch"
                aria-checked={profileIndicator}
                aria-label={tControls(locale, 'controls.feel.profileIndicator')}
                disabled={readOnly}
                className={`kd-rocker ${profileIndicator ? 'is-on' : ''}`}
                onClick={() =>
                  handlePatchSetting(buildSettingPatch('ProfileIndicator', !profileIndicator))
                }
              >
                <span className="kd-rocker-block" />
              </button>
            </div>
          </div>
        </div>
      </div>

      {/* Grouped Controls Guide: Movement, Camera / Aim, Actions, Menus / Map */}
      <div className="kd-controls-groups">
        {ACTION_GROUPS.map((group) => {
          const rows = actionsByGroup.get(group) ?? [];
          return (
            <div key={group} className="kd-panel" data-controls-group={group}>
              <div className="kd-panel-head">
                <h2 className="kd-panel-title">{tControls(locale, GROUP_TITLE_KEY[group])}</h2>
                {group === 'camera' ? (
                  <div className="kd-controls-optional-toggle">
                    <div className="kd-controls-optional-copy">
                      <span className="kd-label">
                        {tControls(locale, 'controls.optionalLook.label')}
                      </span>
                      <span className="kd-subtitle" style={{ margin: 0 }}>
                        {tControls(locale, 'controls.optionalLook.hint')}
                      </span>
                    </div>
                    <button
                      type="button"
                      role="switch"
                      aria-checked={showOptionalLook}
                      aria-label={tControls(locale, 'controls.optionalLook.label')}
                      className={`kd-rocker ${showOptionalLook ? 'is-on' : ''}`}
                      onClick={() => setShowOptionalLook((v) => !v)}
                    >
                      <span className="kd-rocker-block" />
                    </button>
                  </div>
                ) : null}
              </div>

              <div className="kd-controls-table-wrap">
                <table className="kd-table kd-controls-table">
                  <thead>
                    <tr>
                      <th scope="col">{tControls(locale, 'controls.col.action')}</th>
                      <th scope="col">{tControls(locale, 'controls.col.xboxRef')}</th>
                      <th scope="col">{tControls(locale, ACTIVE_COL_KEY[effectiveProfile])}</th>
                    </tr>
                  </thead>
                  <tbody>
                    {rows.map((action) => {
                      const slots: ActionBindingSlots = bindingByOutput.get(
                        action.output.toLowerCase()
                      ) ?? {
                        output: action.output,
                        primary: null,
                        secondary: null,
                        extra_count: 0,
                      };
                      const actionLabel = tControls(locale, action.i18nKey);
                      const activeSummary = describeActiveControl(action, slots);
                      const rowAria = tControls(locale, 'controls.row.aria', {
                        action: actionLabel,
                        xbox: action.xboxPrompt,
                        active: activeSummary,
                      });

                      return (
                        <tr
                          key={action.output}
                          className={litOutputs.has(action.output.toLowerCase()) ? 'is-test-lit' : undefined}
                          data-action={action.output}
                          data-optional={action.optional ? 'true' : undefined}
                          data-test-lit={litOutputs.has(action.output.toLowerCase()) ? 'true' : undefined}
                          aria-label={rowAria}
                        >
                          <th scope="row" className="kd-controls-action-cell">
                            <span className="kd-controls-action-name">{actionLabel}</span>
                            {action.linked ? (
                              <span className="kd-controls-linked-tag">
                                {tControls(locale, 'controls.badge.linked')}
                              </span>
                            ) : null}
                          </th>

                          <td className="kd-controls-xbox-cell">
                            <span className="kd-controls-xbox-badge" dir="ltr">
                              {action.xboxPrompt}
                            </span>
                          </td>

                          <td className="kd-controls-active-cell">
                            {effectiveProfile === 'playstation' ? (
                              <span className="kd-controls-ps-cell">
                                <PlayStationGlyph
                                  shape={action.psShape}
                                  label={tControls(locale, psLabelKey(action.psShape))}
                                />
                                <span className="kd-controls-ps-name">{psVisibleLabel(locale, action)}</span>
                              </span>
                            ) : effectiveProfile === 'xbox' ? (
                              <span className="kd-controls-xbox-badge is-active" dir="ltr">
                                {action.xboxPrompt}
                              </span>
                            ) : renderPcBindingSlots ? (
                              renderPcBindingSlots(action, slots)
                            ) : (
                              renderInteractivePcSlots(action, slots)
                            )}
                          </td>
                        </tr>
                      );
                    })}
                  </tbody>
                </table>
              </div>
            </div>
          );
        })}
      </div>
    </section>
  );
}
