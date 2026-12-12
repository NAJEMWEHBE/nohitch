// The mouse and keyboard layout the release ships next to the Runtime (assets/bindings.ini),
// plus the canonical action table and key-token contract shared with `crates/larp-keymap`.
import shipped from '../../../assets/bindings.ini?raw';
import { translate } from '../i18n/index';
import type { TranslationKey } from '../i18n/types';
import { tControls, type ControlsLocale, type ControlsStringKey } from './controlsStrings';

export const SHIPPED_LAYOUT: string = shipped;

export type ActionGroup = 'movement' | 'camera' | 'actions' | 'menus';

export const ACTION_GROUPS: readonly ActionGroup[] = ['movement', 'camera', 'actions', 'menus'] as const;

export type PromptProfileValue = 'auto' | 'playstation' | 'xbox' | 'pc';
export type EffectivePromptProfile = 'playstation' | 'xbox' | 'pc';

export const PROMPT_PROFILE_OPTIONS: readonly PromptProfileValue[] = [
  'auto',
  'playstation',
  'xbox',
  'pc',
] as const;

export type PlayStationShapeId =
  | 'cross'
  | 'circle'
  | 'square'
  | 'triangle'
  | 'l1'
  | 'r1'
  | 'l2'
  | 'r2'
  | 'l3'
  | 'r3'
  | 'options'
  | 'create'
  | 'dpad-up'
  | 'dpad-down'
  | 'dpad-left'
  | 'dpad-right'
  | 'l-stick-up'
  | 'l-stick-down'
  | 'l-stick-left'
  | 'l-stick-right'
  | 'r-stick-up'
  | 'r-stick-down'
  | 'r-stick-left'
  | 'r-stick-right';

export interface CanonicalActionSpec {
  readonly output: string;
  readonly group: ActionGroup;
  readonly xboxPrompt: string;
  readonly psAscii: string;
  readonly psShape: PlayStationShapeId;
  readonly i18nKey: ControlsStringKey;
  readonly linked: boolean;
  readonly optional: boolean;
}

/**
 * Single canonical action table in Controls Guide display order.
 * Must stay 100% identical to `CANONICAL_ACTIONS` in `crates/larp-keymap/src/lib.rs`
 * (enforced by `tests/controls.test.ts`).
 */
export const CANONICAL_ACTIONS: readonly CanonicalActionSpec[] = [
  // Movement
  {
    output: 'MoveUp',
    group: 'movement',
    xboxPrompt: 'LS Up',
    psAscii: 'L Stick Up',
    psShape: 'l-stick-up',
    i18nKey: 'controls.action.moveUp',
    linked: false,
    optional: false,
  },
  {
    output: 'MoveDown',
    group: 'movement',
    xboxPrompt: 'LS Down',
    psAscii: 'L Stick Down',
    psShape: 'l-stick-down',
    i18nKey: 'controls.action.moveDown',
    linked: false,
    optional: false,
  },
  {
    output: 'MoveLeft',
    group: 'movement',
    xboxPrompt: 'LS Left',
    psAscii: 'L Stick Left',
    psShape: 'l-stick-left',
    i18nKey: 'controls.action.moveLeft',
    linked: false,
    optional: false,
  },
  {
    output: 'MoveRight',
    group: 'movement',
    xboxPrompt: 'LS Right',
    psAscii: 'L Stick Right',
    psShape: 'l-stick-right',
    i18nKey: 'controls.action.moveRight',
    linked: false,
    optional: false,
  },
  {
    output: 'Sprint',
    group: 'movement',
    xboxPrompt: 'LS',
    psAscii: 'L3',
    psShape: 'l3',
    i18nKey: 'controls.action.sprint',
    linked: true,
    optional: false,
  },
  {
    output: 'LS',
    group: 'movement',
    xboxPrompt: 'LS',
    psAscii: 'L3',
    psShape: 'l3',
    i18nKey: 'controls.action.ls',
    linked: true,
    optional: false,
  },
  // Camera / Aim
  {
    output: 'LT',
    group: 'camera',
    xboxPrompt: 'LT',
    psAscii: 'L2',
    psShape: 'l2',
    i18nKey: 'controls.action.lt',
    linked: false,
    optional: false,
  },
  {
    output: 'RT',
    group: 'camera',
    xboxPrompt: 'RT',
    psAscii: 'R2',
    psShape: 'r2',
    i18nKey: 'controls.action.rt',
    linked: false,
    optional: false,
  },
  {
    output: 'RS',
    group: 'camera',
    xboxPrompt: 'RS',
    psAscii: 'R3',
    psShape: 'r3',
    i18nKey: 'controls.action.rs',
    linked: false,
    optional: false,
  },
  {
    output: 'LookUp',
    group: 'camera',
    xboxPrompt: 'RS Up',
    psAscii: 'R Stick Up',
    psShape: 'r-stick-up',
    i18nKey: 'controls.action.lookUp',
    linked: false,
    optional: true,
  },
  {
    output: 'LookDown',
    group: 'camera',
    xboxPrompt: 'RS Down',
    psAscii: 'R Stick Down',
    psShape: 'r-stick-down',
    i18nKey: 'controls.action.lookDown',
    linked: false,
    optional: true,
  },
  {
    output: 'LookLeft',
    group: 'camera',
    xboxPrompt: 'RS Left',
    psAscii: 'R Stick Left',
    psShape: 'r-stick-left',
    i18nKey: 'controls.action.lookLeft',
    linked: false,
    optional: true,
  },
  {
    output: 'LookRight',
    group: 'camera',
    xboxPrompt: 'RS Right',
    psAscii: 'R Stick Right',
    psShape: 'r-stick-right',
    i18nKey: 'controls.action.lookRight',
    linked: false,
    optional: true,
  },
  // Actions
  {
    output: 'A',
    group: 'actions',
    xboxPrompt: 'A',
    psAscii: 'Cross',
    psShape: 'cross',
    i18nKey: 'controls.action.a',
    linked: false,
    optional: false,
  },
  {
    output: 'B',
    group: 'actions',
    xboxPrompt: 'B',
    psAscii: 'Circle',
    psShape: 'circle',
    i18nKey: 'controls.action.b',
    linked: false,
    optional: false,
  },
  {
    output: 'X',
    group: 'actions',
    xboxPrompt: 'X',
    psAscii: 'Square',
    psShape: 'square',
    i18nKey: 'controls.action.x',
    linked: false,
    optional: false,
  },
  {
    output: 'Y',
    group: 'actions',
    xboxPrompt: 'Y',
    psAscii: 'Triangle',
    psShape: 'triangle',
    i18nKey: 'controls.action.y',
    linked: false,
    optional: false,
  },
  {
    output: 'LB',
    group: 'actions',
    xboxPrompt: 'LB',
    psAscii: 'L1',
    psShape: 'l1',
    i18nKey: 'controls.action.lb',
    linked: false,
    optional: false,
  },
  {
    output: 'RB',
    group: 'actions',
    xboxPrompt: 'RB',
    psAscii: 'R1',
    psShape: 'r1',
    i18nKey: 'controls.action.rb',
    linked: false,
    optional: false,
  },
  // Menus / Map
  {
    output: 'Menu',
    group: 'menus',
    xboxPrompt: 'Menu',
    psAscii: 'Options',
    psShape: 'options',
    i18nKey: 'controls.action.menu',
    linked: false,
    optional: false,
  },
  {
    output: 'View',
    group: 'menus',
    xboxPrompt: 'View',
    psAscii: 'Create',
    psShape: 'create',
    i18nKey: 'controls.action.view',
    linked: false,
    optional: false,
  },
  {
    output: 'DpadUp',
    group: 'menus',
    xboxPrompt: 'D-Pad Up',
    psAscii: 'D-Pad Up',
    psShape: 'dpad-up',
    i18nKey: 'controls.action.dpadUp',
    linked: false,
    optional: false,
  },
  {
    output: 'DpadDown',
    group: 'menus',
    xboxPrompt: 'D-Pad Down',
    psAscii: 'D-Pad Down',
    psShape: 'dpad-down',
    i18nKey: 'controls.action.dpadDown',
    linked: false,
    optional: false,
  },
  {
    output: 'DpadLeft',
    group: 'menus',
    xboxPrompt: 'D-Pad Left',
    psAscii: 'D-Pad Left',
    psShape: 'dpad-left',
    i18nKey: 'controls.action.dpadLeft',
    linked: false,
    optional: false,
  },
  {
    output: 'DpadRight',
    group: 'menus',
    xboxPrompt: 'D-Pad Right',
    psAscii: 'D-Pad Right',
    psShape: 'dpad-right',
    i18nKey: 'controls.action.dpadRight',
    linked: false,
    optional: false,
  },
];

/**
 * Canonical named non-alphanumeric key tokens.
 * Must stay 100% identical to `NAMED_KEYS` in `crates/larp-keymap/src/lib.rs`
 * (enforced by `tests/controls.test.ts`).
 */
export const NAMED_KEY_TOKENS: readonly (readonly [string, number])[] = [
  ['Mouse1', 1],
  ['Mouse2', 2],
  ['Mouse3', 4],
  ['Mouse4', 5],
  ['Mouse5', 6],
  ['WheelUp', 0x0e],
  ['WheelDown', 0x0f],
  ['Backspace', 0x08],
  ['Tab', 0x09],
  ['Enter', 0x0d],
  ['Shift', 0x10],
  ['Ctrl', 0x11],
  ['Alt', 0x12],
  ['CapsLock', 0x14],
  ['Esc', 0x1b],
  ['Space', 0x20],
  ['PageUp', 0x21],
  ['PageDown', 0x22],
  ['End', 0x23],
  ['Home', 0x24],
  ['Left', 0x25],
  ['Up', 0x26],
  ['Right', 0x27],
  ['Down', 0x28],
  ['Insert', 0x2d],
  ['Delete', 0x2e],
  ['Numpad0', 0x60],
  ['Numpad1', 0x61],
  ['Numpad2', 0x62],
  ['Numpad3', 0x63],
  ['Numpad4', 0x64],
  ['Numpad5', 0x65],
  ['Numpad6', 0x66],
  ['Numpad7', 0x67],
  ['Numpad8', 0x68],
  ['Numpad9', 0x69],
  ['F2', 0x71],
  ['F3', 0x72],
  ['F4', 0x73],
  ['F5', 0x74],
  ['F6', 0x75],
  ['F11', 0x7a],
  ['F12', 0x7b],
] as const;

/** Always reserved for NoHitch hotkeys (F1, F9, F10). Matches `RESERVED_KEY_VKS` in Rust. */
export const RESERVED_KEY_VKS: readonly number[] = [0x70, 0x78, 0x79] as const;

/** Reserved in diagnostics builds (F7, F8). Matches `DIAGNOSTICS_RESERVED_KEY_VKS` in Rust. */
export const DIAGNOSTICS_RESERVED_KEY_VKS: readonly number[] = [0x76, 0x77] as const;

const NAMED_BY_LOWER = new Map<string, number>(
  NAMED_KEY_TOKENS.map(([name, vk]) => [name.toLowerCase(), vk])
);
const NAMED_BY_VK = new Map<number, string>(
  NAMED_KEY_TOKENS.map(([name, vk]) => [vk, name])
);

/** Parses a `bindings.ini` key token into its Win32 virtual-key code (mirrors `larp_keymap::parse_key_token`). */
export function parseKeyToken(raw: string): number | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.length === 1 && /^[A-Za-z0-9]$/.test(trimmed)) {
    return trimmed.toUpperCase().charCodeAt(0);
  }
  const hexMatch = /^0[xX]([0-9A-Fa-f]{1,2})$/.exec(trimmed);
  if (hexMatch) {
    const vk = Number.parseInt(hexMatch[1], 16);
    return vk > 0 && vk < 255 ? vk : null;
  }
  return NAMED_BY_LOWER.get(trimmed.toLowerCase()) ?? null;
}

/**
 * Formats a virtual-key code into its canonical Keymap token (mirrors `larp_keymap::format_key_token`).
 * Always emits a named token when one exists (never `0x0E`/`0x0F` for wheel notches).
 */
export function formatKeyToken(vk: number): string | null {
  if (!Number.isInteger(vk) || vk <= 0 || vk >= 255) return null;
  const named = NAMED_BY_VK.get(vk);
  if (named) return named;
  if ((vk >= 0x41 && vk <= 0x5a) || (vk >= 0x30 && vk <= 0x39)) {
    return String.fromCharCode(vk);
  }
  return `0x${vk.toString(16).toUpperCase().padStart(2, '0')}`;
}

const DISPLAY_NAMES_EN: Record<string, string> = {
  CAPSLOCK: 'Caps Lock',
  PAGEUP: 'Page Up',
  PAGEDOWN: 'Page Down',
  NUMPAD0: 'Numpad 0',
  NUMPAD1: 'Numpad 1',
  NUMPAD2: 'Numpad 2',
  NUMPAD3: 'Numpad 3',
  NUMPAD4: 'Numpad 4',
  NUMPAD5: 'Numpad 5',
  NUMPAD6: 'Numpad 6',
  NUMPAD7: 'Numpad 7',
  NUMPAD8: 'Numpad 8',
  NUMPAD9: 'Numpad 9',
};

const LOCALIZED_KEY_TOKENS: Readonly<Record<string, TranslationKey>> = {
  MOUSE1: 'controls.key.MOUSE1',
  MOUSE2: 'controls.key.MOUSE2',
  MOUSE3: 'controls.key.MOUSE3',
  MOUSE4: 'controls.key.mouse4Short',
  MOUSE5: 'controls.key.mouse5Short',
  WHEELUP: 'controls.key.WHEELUP',
  WHEELDOWN: 'controls.key.WHEELDOWN',
  SPACE: 'controls.key.SPACE',
  UP: 'controls.key.UP',
  DOWN: 'controls.key.DOWN',
  LEFT: 'controls.key.LEFT',
  RIGHT: 'controls.key.RIGHT',
};

const OEM_VK_DISPLAY: Record<number, string> = {
  0x13: 'Pause',
  0x2c: 'Print Screen',
  0x6a: 'Numpad *',
  0x6b: 'Numpad +',
  0x6d: 'Numpad -',
  0x6e: 'Numpad .',
  0x6f: 'Numpad /',
  0x70: 'F1',
  0x76: 'F7',
  0x77: 'F8',
  0x78: 'F9',
  0x79: 'F10',
  0x90: 'Num Lock',
  0x91: 'Scroll Lock',
  0xa0: 'Left Shift',
  0xa1: 'Right Shift',
  0xa2: 'Left Ctrl',
  0xa3: 'Right Ctrl',
  0xa4: 'Left Alt',
  0xa5: 'Right Alt',
  0xba: ';',
  0xbb: '=',
  0xbc: ',',
  0xbd: '-',
  0xbe: '.',
  0xbf: '/',
  0xc0: '`',
  0xdb: '[',
  0xdc: '\\',
  0xdd: ']',
  0xde: "'",
};

/** Decodes any canonical key token or `0xNN` virtual-key code into a player-readable label. */
export function formatKeyDisplay(token: string, locale: ControlsLocale = 'en'): string {
  const trimmed = token.trim();
  if (!trimmed) return '';

  const vk = parseKeyToken(trimmed);
  if (vk !== null) {
    const canonical = formatKeyToken(vk);
    if (canonical && !canonical.startsWith('0x')) {
      const upper = canonical.toUpperCase();
      if (Object.hasOwn(LOCALIZED_KEY_TOKENS, upper)) {
        return translate(locale, LOCALIZED_KEY_TOKENS[upper]);
      }
      return DISPLAY_NAMES_EN[upper] ?? canonical;
    }
    if (OEM_VK_DISPLAY[vk]) return OEM_VK_DISPLAY[vk];
    return translate(locale, 'controls.key.hexFallback', {
      hex: vk.toString(16).toUpperCase().padStart(2, '0'),
    });
  }

  const upper = trimmed.toUpperCase();
  if (Object.hasOwn(LOCALIZED_KEY_TOKENS, upper)) {
    return translate(locale, LOCALIZED_KEY_TOKENS[upper]);
  }
  return DISPLAY_NAMES_EN[upper] ?? trimmed;
}

/** Binding slots for one canonical action (matches Rust `ActionBindingSlots`). */
export interface ActionBindingSlots {
  output: string;
  primary: string | null;
  secondary: string | null;
  extra_count: number;
}

/** Backend Keymap payload (matches Rust `KeymapState` in `app/src-tauri/src/lib.rs`). */
export interface KeymapState {
  keymap_path: string;
  exists: boolean;
  read_only: boolean;
  input_mode: string;
  prompt_profile: string;
  profile_indicator: boolean;
  menu_mouse: boolean;
  sensitivity: number;
  aim_sensitivity: number | null;
  native_aim: boolean;
  invert_y: boolean;
  sprint_mode: string;
  bindings: ActionBindingSlots[];
  error_line: number | null;
  error_line_text: string | null;
  error: string | null;
}

/** UI state for the Controls tab, preserving last good bindings across transient parse errors. */
export interface KeymapViewState {
  keymapPath: string | null;
  exists: boolean;
  readOnly: boolean;
  promptProfile: PromptProfileValue;
  menuMouse: boolean;
  sensitivity?: number;
  aimSensitivity?: number | null;
  nativeAim?: boolean;
  invertY?: boolean;
  sprintMode?: 'click' | 'hold' | 'tap' | 'holda';
  profileIndicator?: boolean;
  bindings: ActionBindingSlots[];
  errorLine: number | null;
  errorLineText: string | null;
  error: string | null;
}

export function parsePromptProfile(raw: string | null | undefined): PromptProfileValue {
  switch ((raw ?? '').trim().toLowerCase()) {
    case 'playstation':
      return 'playstation';
    case 'xbox':
      return 'xbox';
    case 'pc':
      return 'pc';
    default:
      return 'auto';
  }
}

export function resolveEffectiveProfile(
  selected: PromptProfileValue,
  detectedFamily?: EffectivePromptProfile
): EffectivePromptProfile {
  if (selected !== 'auto') return selected;
  return detectedFamily ?? 'pc';
}

/** Builds canonical `ActionBindingSlots[]` from raw `bindings.ini` text (defaulting to the shipped layout). */
export function parseShippedDefaultBindings(text: string = SHIPPED_LAYOUT): ActionBindingSlots[] {
  const byOutput = new Map<string, string[]>();
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.split('#')[0].trim();
    const eq = line.indexOf('=');
    if (!line || eq < 0) continue;
    const key = line.slice(0, eq).trim().toLowerCase();
    if (SETTINGS.has(key)) continue;
    const rawTokens = line
      .slice(eq + 1)
      .split(',')
      .map((t) => t.trim())
      .filter(Boolean);
    const prev = byOutput.get(key) ?? [];
    for (const tok of rawTokens) {
      const vk = parseKeyToken(tok);
      prev.push(vk !== null ? (formatKeyToken(vk) ?? tok) : tok);
    }
    byOutput.set(key, prev);
  }

  return CANONICAL_ACTIONS.map((action) => {
    const tokens = byOutput.get(action.output.toLowerCase()) ?? [];
    return {
      output: action.output,
      primary: tokens[0] ?? null,
      secondary: tokens[1] ?? null,
      extra_count: Math.max(0, tokens.length - 2),
    };
  });
}

export function createDefaultKeymapViewState(): KeymapViewState {
  const layout = parseLayout(SHIPPED_LAYOUT);
  return {
    keymapPath: null,
    exists: true,
    readOnly: false,
    promptProfile: 'auto',
    menuMouse: layout.menuMouse,
    sensitivity: 0.045,
    aimSensitivity: null,
    nativeAim: true,
    invertY: false,
    sprintMode: 'click',
    profileIndicator: true,
    bindings: parseShippedDefaultBindings(SHIPPED_LAYOUT),
    errorLine: null,
    errorLineText: null,
    error: null,
  };
}

function normalizeSprintModeValue(raw: string | undefined): 'click' | 'hold' | 'tap' | 'holda' {
  switch ((raw ?? '').trim().toLowerCase()) {
    case 'hold':
    case 'holdls':
      return 'hold';
    case 'tap':
    case 'tapa':
      return 'tap';
    case 'holda':
      return 'holda';
    default:
      return 'click';
  }
}

/**
 * Merges a backend `KeymapState` response into the UI state.
 * When the file contains a broken/invalid line (`error` is set and `bindings` is empty),
 * keeps the previous valid bindings and profile while surfacing the exact line diagnostic.
 */
export function mergeKeymapUpdate(prev: KeymapViewState, incoming: KeymapState): KeymapViewState {
  const hasDiagnosticError = Boolean(incoming.error || incoming.error_line !== null);
  const keepPreviousBindings = hasDiagnosticError && incoming.bindings.length === 0;
  return {
    keymapPath: incoming.keymap_path || prev.keymapPath,
    exists: incoming.exists,
    readOnly: incoming.read_only,
    promptProfile: keepPreviousBindings ? prev.promptProfile : parsePromptProfile(incoming.prompt_profile),
    menuMouse: keepPreviousBindings ? prev.menuMouse : incoming.menu_mouse,
    sensitivity: keepPreviousBindings ? (prev.sensitivity ?? 0.045) : incoming.sensitivity,
    aimSensitivity: keepPreviousBindings ? (prev.aimSensitivity ?? null) : incoming.aim_sensitivity,
    nativeAim: keepPreviousBindings ? (prev.nativeAim ?? true) : incoming.native_aim,
    invertY: keepPreviousBindings ? (prev.invertY ?? false) : incoming.invert_y,
    sprintMode: keepPreviousBindings
      ? (prev.sprintMode ?? 'click')
      : normalizeSprintModeValue(incoming.sprint_mode),
    profileIndicator: keepPreviousBindings
      ? (prev.profileIndicator ?? true)
      : incoming.profile_indicator,
    bindings: keepPreviousBindings
      ? prev.bindings
      : incoming.bindings.length > 0
        ? incoming.bindings
        : prev.bindings,
    errorLine: incoming.error_line,
    errorLineText: incoming.error_line_text,
    error: incoming.error,
  };
}

// ---------------------------------------------------------------------------
// Legacy shipped-layout helper (kept intact for ControlsList on the main Deck)
// ---------------------------------------------------------------------------

export interface ControlRow {
  /** The pad input the file names (`A`, `RT`, `MoveUp`). */
  input: string;
  /** What a player reads for it. */
  label: string;
  /** The keys and mouse buttons bound to it, as a player reads them. */
  keys: string[];
}

export interface Layout {
  /** The mouse points and clicks on the title's menus. */
  menuMouse: boolean;
  rows: ControlRow[];
}

const LABELS: Record<string, string> = {
  A: 'A (confirm)',
  B: 'B (back)',
  X: 'X',
  Y: 'Y',
  LB: 'Left bumper',
  RB: 'Right bumper',
  LS: 'Left stick click',
  RS: 'Right stick click',
  LT: 'Left trigger (aim)',
  RT: 'Right trigger (fire)',
  Menu: 'Menu (pause)',
  View: 'View (map)',
  DpadUp: 'D-pad up',
  DpadDown: 'D-pad down',
  DpadLeft: 'D-pad left',
  DpadRight: 'D-pad right',
  MoveUp: 'Move forward',
  MoveDown: 'Move back',
  MoveLeft: 'Move left',
  MoveRight: 'Move right',
  LookUp: 'Look up',
  LookDown: 'Look down',
  LookLeft: 'Look left',
  LookRight: 'Look right',
  Sprint: 'Sprint',
};

const KEY_NAMES: Record<string, string> = {
  MOUSE1: 'Left click',
  MOUSE2: 'Right click',
  MOUSE3: 'Middle click',
  MOUSE4: 'Mouse side button 1',
  MOUSE5: 'Mouse side button 2',
  WHEELUP: 'Wheel up',
  WHEELDOWN: 'Wheel down',
};

const SETTINGS = new Set([
  'sensitivity',
  'aimsensitivity',
  'nativeaim',
  'menumouse',
  'sprintmode',
  'inverty',
  'inputmode',
  'promptprofile',
  'profileindicator',
  'rumbleintensity',
  'leftdeadzone',
  'rightdeadzone',
  'triggerdeadzone',
  'padinverty',
  'swapsticks',
  'swapbumperstriggers',
]);

/** Each input by its name in lower case: the Runtime matches names in any case. */
const INPUT_BY_LOWER = new Map(Object.keys(LABELS).map((name) => [name.toLowerCase(), name]));

function onOff(value: string): boolean | null {
  const v = value.trim().toLowerCase();
  if (['1', 'on', 'true', 'yes'].includes(v)) return true;
  if (['0', 'off', 'false', 'no'].includes(v)) return false;
  return null;
}

/** Reads a bindings.ini the way the Runtime does (`#` starts a comment, `<input> = <keys>`). */
export function parseLayout(text: string): Layout {
  const layout: Layout = { menuMouse: true, rows: [] };
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.split('#')[0].trim();
    const eq = line.indexOf('=');
    if (!line || eq < 0) continue;
    const named = line.slice(0, eq).trim();
    const input = INPUT_BY_LOWER.get(named.toLowerCase()) ?? named;
    const value = line.slice(eq + 1);
    if (input.toLowerCase() === 'menumouse') {
      layout.menuMouse = onOff(value) ?? layout.menuMouse;
      continue;
    }
    if (SETTINGS.has(input.toLowerCase())) continue;
    const keys = value
      .split(',')
      .map((k) => k.trim())
      .filter(Boolean)
      .map((k) => KEY_NAMES[k.toUpperCase()] ?? k);
    // An input given twice gets the keys of both lines (the Runtime binds them all).
    const row = layout.rows.find((r) => r.input === input);
    if (row) row.keys.push(...keys);
    else layout.rows.push({ input, label: LABELS[input] ?? input, keys });
  }
  return layout;
}

export function psLabelKey(shape: PlayStationShapeId): ControlsStringKey {
  return `controls.ps.${shape}` as ControlsStringKey;
}

/** Visible short label for a PlayStation button/stick next to its glyph, localized for Arabic. */
export function psVisibleLabel(
  locale: ControlsLocale,
  prompt: { psShape: PlayStationShapeId; psAscii: string }
): string {
  if (locale === 'en') return prompt.psAscii;
  const full = tControls(locale, psLabelKey(prompt.psShape));
  const prefix = `${tControls(locale, 'controls.profile.playstation')} `;
  return full.startsWith(prefix) ? full.slice(prefix.length) : full;
}
