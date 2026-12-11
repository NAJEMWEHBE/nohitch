// The mouse and keyboard layout the release ships next to the Runtime (assets/bindings.ini).
// The Deck sends that file as LARP_MNK_BINDINGS at launch (launcher.rs `mnk_bindings`);
// this reads the same file so the key list on screen is the one the Runtime uses.
import shipped from '../../../assets/bindings.ini?raw';

export const SHIPPED_LAYOUT: string = shipped;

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
