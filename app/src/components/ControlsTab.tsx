import { useMemo, useState, type ReactNode } from 'react';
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
import { PlayStationGlyph } from './PlayStationGlyph';

export interface ControlsTabProps {
  keymapState: KeymapViewState;
  /** Detected active input family fed by Runtime telemetry or Deck probe (Ticket 03 / 06). */
  detectedFamily?: EffectivePromptProfile;
  /** Persists PromptProfile (`auto` | `playstation` | `xbox` | `pc`) into the per-user Keymap. */
  onSelectPromptProfile: (profile: PromptProfileValue) => void;
  /** UI language for the Controls tab (defaults to `'en'`; `'ar'` activates RTL layout). */
  locale?: ControlsLocale;
  /** Optional initial state for the "Optional keyboard look" toggle (defaults to `false`). */
  initialShowOptionalLook?: boolean;
  /** Slot at the top of the Controls tab reserved for Ticket 06's live input test strip. */
  testStripSlot?: ReactNode;
  /** Optional binding-slot renderer seam for Ticket 05's click-to-rebind editor. */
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

function psLabelKey(shape: CanonicalActionSpec['psShape']): ControlsStringKey {
  return `controls.ps.${shape}` as ControlsStringKey;
}

export function ControlsTab({
  keymapState,
  detectedFamily,
  onSelectPromptProfile,
  locale = 'en',
  initialShowOptionalLook = false,
  testStripSlot,
  renderPcBindingSlots,
}: ControlsTabProps) {
  const [showOptionalLook, setShowOptionalLook] = useState(initialShowOptionalLook);
  const rtl = isRtlLocale(locale);
  const effectiveProfile = resolveEffectiveProfile(keymapState.promptProfile, detectedFamily);
  const isLocked = keymapState.promptProfile !== 'auto';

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
        <div className="kd-controls-profile-status">
          <span className="kd-label">
            {isLocked
              ? tControls(locale, 'controls.profile.lockedSummary', { profile: activeProfileLabel })
              : tControls(locale, 'controls.profile.activeSummary', { profile: activeProfileLabel })}
          </span>
        </div>
      </div>

      {/* Reserved top slot for Ticket 06's live "Press any button to test" strip */}
      <div
        className="kd-panel kd-controls-test-slot"
        data-slot="input-test-strip"
        aria-label={tControls(locale, 'controls.testStrip.label')}
      >
        {testStripSlot ?? (
          <div className="kd-controls-test-standby">
            <span className="kd-lamp" aria-hidden="true" />
            <span className="kd-subtitle" style={{ margin: 0 }}>
              {tControls(locale, 'controls.testStrip.standby')}
            </span>
          </div>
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
              disabled={keymapState.readOnly}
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
                  disabled={keymapState.readOnly}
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
      {keymapState.readOnly && keymapState.keymapPath ? (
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
                          data-action={action.output}
                          data-optional={action.optional ? 'true' : undefined}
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
                                <span className="kd-controls-ps-name">{action.psAscii}</span>
                              </span>
                            ) : effectiveProfile === 'xbox' ? (
                              <span className="kd-controls-xbox-badge is-active" dir="ltr">
                                {action.xboxPrompt}
                              </span>
                            ) : renderPcBindingSlots ? (
                              renderPcBindingSlots(action, slots)
                            ) : (
                              <div className="kd-controls-slots">
                                <span
                                  className={`kd-controls-keycap ${slots.primary ? '' : 'is-unbound'}`}
                                  data-action={action.output}
                                  data-slot="primary"
                                  title={tControls(locale, 'controls.slot.primary')}
                                >
                                  {slots.primary
                                    ? formatKeyDisplay(slots.primary, locale)
                                    : tControls(locale, 'controls.slot.unbound')}
                                </span>
                                <span
                                  className={`kd-controls-keycap is-secondary ${slots.secondary ? '' : 'is-unbound'}`}
                                  data-action={action.output}
                                  data-slot="secondary"
                                  title={tControls(locale, 'controls.slot.secondary')}
                                >
                                  {slots.secondary
                                    ? formatKeyDisplay(slots.secondary, locale)
                                    : tControls(locale, 'controls.slot.unbound')}
                                </span>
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
