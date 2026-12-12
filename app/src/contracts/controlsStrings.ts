/**
 * Bridge exposing the Controls tab, Controls Guide, PlayStation accessible glyph
 * labels, and Quick Guide Controls card contract over the 10-language Control Deck
 * i18n dictionaries (`app/src/i18n/locales/*.ts`).
 */
import { getLocaleMeta, LOCALE_DICTIONARIES, translate } from '../i18n/index';
import type { LocaleCode, TranslationDictionary } from '../i18n/types';

export type ControlsLocale = LocaleCode;

export const CONTROLS_STRING_KEYS = [
  // Rail & tab header
  'controls.tabLabel',
  'controls.title',
  'controls.subtitle',

  // Prompt Profile switcher
  'controls.profile.heading',
  'controls.profile.hint',
  'controls.profile.auto',
  'controls.profile.playstation',
  'controls.profile.xbox',
  'controls.profile.pc',
  'controls.profile.returnToAuto',
  'controls.profile.activeSummary',
  'controls.profile.lockedSummary',

  // Test strip slot
  'controls.testStrip.label',
  'controls.testStrip.standby',
  'controls.testStrip.title',
  'controls.testStrip.liveSdl',
  'controls.testStrip.liveFallback',
  'controls.testStrip.idle',
  'controls.testStrip.paused',
  'controls.testStrip.activeDevice',
  'controls.testStrip.captureOff',
  'controls.testStrip.pressedLabel',
  'controls.testStrip.hint.notDetected',
  'controls.testStrip.hint.remoteDesktop',
  'controls.testStrip.hint.sdlMissing',
  'controls.testStrip.input.guide',
  'controls.testStrip.input.touchpad',

  // Diagnostics & banners
  'controls.error.brokenTitle',
  'controls.error.brokenBody',
  'controls.error.genericTitle',
  'controls.error.genericBody',
  'controls.readOnly.title',
  'controls.readOnly.body',
  'controls.noFile.notice',

  // Groups
  'controls.group.movement',
  'controls.group.camera',
  'controls.group.actions',
  'controls.group.menus',

  // Table headers & slot labels
  'controls.col.action',
  'controls.col.xboxRef',
  'controls.col.activePlayStation',
  'controls.col.activeXbox',
  'controls.col.activePc',
  'controls.slot.primary',
  'controls.slot.secondary',
  'controls.slot.unbound',
  'controls.slot.extraCount',
  'controls.badge.linked',
  'controls.menuMouse.note',

  // Optional keyboard look toggle
  'controls.optionalLook.label',
  'controls.optionalLook.hint',

  // Canonical action labels
  'controls.action.moveUp',
  'controls.action.moveDown',
  'controls.action.moveLeft',
  'controls.action.moveRight',
  'controls.action.sprint',
  'controls.action.ls',
  'controls.action.lt',
  'controls.action.rt',
  'controls.action.rs',
  'controls.action.lookUp',
  'controls.action.lookDown',
  'controls.action.lookLeft',
  'controls.action.lookRight',
  'controls.action.a',
  'controls.action.b',
  'controls.action.x',
  'controls.action.y',
  'controls.action.lb',
  'controls.action.rb',
  'controls.action.menu',
  'controls.action.view',
  'controls.action.dpadUp',
  'controls.action.dpadDown',
  'controls.action.dpadLeft',
  'controls.action.dpadRight',

  // PlayStation accessible glyph labels
  'controls.ps.cross',
  'controls.ps.circle',
  'controls.ps.square',
  'controls.ps.triangle',
  'controls.ps.l1',
  'controls.ps.r1',
  'controls.ps.l2',
  'controls.ps.r2',
  'controls.ps.l3',
  'controls.ps.r3',
  'controls.ps.options',
  'controls.ps.create',
  'controls.ps.dpad-up',
  'controls.ps.dpad-down',
  'controls.ps.dpad-left',
  'controls.ps.dpad-right',
  'controls.ps.l-stick-up',
  'controls.ps.l-stick-down',
  'controls.ps.l-stick-left',
  'controls.ps.l-stick-right',
  'controls.ps.r-stick-up',
  'controls.ps.r-stick-down',
  'controls.ps.r-stick-left',
  'controls.ps.r-stick-right',

  // Screen-reader row summary template
  'controls.row.aria',

  // PC Keymap editor
  'controls.editor.resetDefaults',
  'controls.editor.resetDone',
  'controls.editor.clickToBind',
  'controls.editor.clearSlot',
  'controls.editor.capturingShort',
  'controls.editor.capturingBanner',
  'controls.editor.cancelCapture',
  'controls.editor.swapped',
  'controls.editor.swappedCleared',
  'controls.editor.refusedHotkey',
  'controls.editor.refusedChord',
  'controls.editor.refusedDiagnostics',
  'controls.editor.refusedInvalid',

  // Mouse & Movement Feel panel
  'controls.feel.heading',
  'controls.feel.subtitle',
  'controls.feel.aimSensitivity',
  'controls.feel.aimSensitivityHint',
  'controls.feel.aimSensitivityRaw',
  'controls.feel.wheelSensitivity',
  'controls.feel.wheelSensitivityHint',
  'controls.feel.wheelSensitivityRaw',
  'controls.feel.invertY',
  'controls.feel.invertYHint',
  'controls.feel.sprintMode',
  'controls.feel.sprintModeHint',
  'controls.feel.sprint.click',
  'controls.feel.sprint.hold',
  'controls.feel.sprint.tap',
  'controls.feel.sprint.holda',
  'controls.feel.menuMouse',
  'controls.feel.menuMouseHint',
  'controls.feel.nativeAim',
  'controls.feel.nativeAimHint',
  'controls.feel.profileIndicator',
  'controls.feel.profileIndicatorHint',

  // Quick Guide Controls card contract
  'quickGuide.controls.title',
  'quickGuide.controls.headline',
  'quickGuide.controls.summary',
  'quickGuide.controls.cta',
  'quickGuide.controls.highlight1',
  'quickGuide.controls.highlight2',
  'quickGuide.controls.highlight3',
] as const;

export type ControlsStringKey = (typeof CONTROLS_STRING_KEYS)[number];

function pickControlsDictionary(dict: TranslationDictionary): Record<ControlsStringKey, string> {
  const out = {} as Record<ControlsStringKey, string>;
  for (const key of CONTROLS_STRING_KEYS) {
    out[key] = dict[key];
  }
  return out;
}

/** Per-locale view of the Controls namespace backed by the canonical 10-language i18n tables. */
export const CONTROLS_STRINGS: Readonly<Record<LocaleCode, Readonly<Record<ControlsStringKey, string>>>> = {
  en: pickControlsDictionary(LOCALE_DICTIONARIES.en),
  ar: pickControlsDictionary(LOCALE_DICTIONARIES.ar),
  es: pickControlsDictionary(LOCALE_DICTIONARIES.es),
  fr: pickControlsDictionary(LOCALE_DICTIONARIES.fr),
  de: pickControlsDictionary(LOCALE_DICTIONARIES.de),
  'pt-BR': pickControlsDictionary(LOCALE_DICTIONARIES['pt-BR']),
  ru: pickControlsDictionary(LOCALE_DICTIONARIES.ru),
  ja: pickControlsDictionary(LOCALE_DICTIONARIES.ja),
  ko: pickControlsDictionary(LOCALE_DICTIONARIES.ko),
  'zh-CN': pickControlsDictionary(LOCALE_DICTIONARIES['zh-CN']),
};

export function isRtlLocale(locale: ControlsLocale): boolean {
  return getLocaleMeta(locale).dir === 'rtl';
}

export function tControls(
  locale: ControlsLocale,
  key: ControlsStringKey,
  params?: Record<string, string | number>
): string {
  return translate(locale, key, params);
}

/**
 * Quick Guide Controls card descriptor wired to the canonical `quickGuide.controls.*` keys.
 */
export interface QuickGuideCardDescriptor {
  readonly id: 'controls';
  readonly tab: 'controls';
  readonly titleKey: ControlsStringKey;
  readonly headlineKey: ControlsStringKey;
  readonly summaryKey: ControlsStringKey;
  readonly ctaKey: ControlsStringKey;
  readonly highlightKeys: readonly ControlsStringKey[];
}

export const QUICK_GUIDE_CONTROLS_CARD: QuickGuideCardDescriptor = {
  id: 'controls',
  tab: 'controls',
  titleKey: 'quickGuide.controls.title',
  headlineKey: 'quickGuide.controls.headline',
  summaryKey: 'quickGuide.controls.summary',
  ctaKey: 'quickGuide.controls.cta',
  highlightKeys: [
    'quickGuide.controls.highlight1',
    'quickGuide.controls.highlight2',
    'quickGuide.controls.highlight3',
  ],
};

export interface LocalizedQuickGuideCard {
  id: 'controls';
  tab: 'controls';
  dir: 'ltr' | 'rtl';
  title: string;
  headline: string;
  summary: string;
  cta: string;
  highlights: string[];
}

export function getQuickGuideControlsCard(locale: ControlsLocale = 'en'): LocalizedQuickGuideCard {
  return {
    id: QUICK_GUIDE_CONTROLS_CARD.id,
    tab: QUICK_GUIDE_CONTROLS_CARD.tab,
    dir: isRtlLocale(locale) ? 'rtl' : 'ltr',
    title: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.titleKey),
    headline: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.headlineKey),
    summary: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.summaryKey),
    cta: tControls(locale, QUICK_GUIDE_CONTROLS_CARD.ctaKey),
    highlights: QUICK_GUIDE_CONTROLS_CARD.highlightKeys.map((k) => tControls(locale, k)),
  };
}
