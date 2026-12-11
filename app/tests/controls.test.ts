import { describe, expect, it } from 'vitest';
import {
  ACTION_GROUPS,
  CANONICAL_ACTIONS,
  DIAGNOSTICS_RESERVED_KEY_VKS,
  NAMED_KEY_TOKENS,
  RESERVED_KEY_VKS,
  SHIPPED_LAYOUT,
  formatKeyDisplay,
  formatKeyToken,
  mergeKeymapUpdate,
  parseKeyToken,
  parseLayout,
  parseShippedDefaultBindings,
  resolveEffectiveProfile,
} from '../src/contracts/controls';
import keymap from '../../crates/larp-keymap/src/lib.rs?raw';
import shippedFile from '../../assets/bindings.ini?raw';

describe('controls: the shipped mouse and keyboard layout', () => {
  it('is the file the release ships', () => {
    expect(SHIPPED_LAYOUT).toBe(shippedFile);
    expect(shippedFile).toMatch(/^A = Enter, Space$/m);
    expect(shippedFile).not.toMatch(/Delete the file to turn mouse and keyboard off/i);
    expect(shippedFile).toMatch(/per-user Keymap/i);
    expect(shippedFile).toMatch(/Reset to Defaults/i);
    expect(shippedFile).toMatch(/Controls tab/i);
    expect(shippedFile).toMatch(/F10/);
  });

  it('lists each pad input with its keys, in the file order', () => {
    const layout = parseLayout(SHIPPED_LAYOUT);
    expect(layout.menuMouse).toBe(true);
    const a = layout.rows.find((r) => r.input === 'A');
    expect(a?.keys).toEqual(['Enter', 'Space']);
    expect(a?.label).toBe('A (confirm)');
    expect(layout.rows.find((r) => r.input === 'RT')?.keys).toEqual(['Left click']);
    expect(layout.rows.find((r) => r.input === 'LT')?.keys).toEqual(['Right click']);
    expect(layout.rows[0].input).toBe('MoveUp');
  });

  it('names only pad inputs the Runtime reads (larp-keymap BUTTON_NAMES, AXIS_NAMES, Sprint)', () => {
    const buttons = [
      ...(/const BUTTON_NAMES: \[&str; 14\] =\s*\[([^\]]+)\]/.exec(keymap)?.[1] ?? '').matchAll(/"(\w+)"/g),
    ].map((m) => m[1]);
    const axes = [
      ...(/const AXIS_NAMES: \[&str; 10\] =\s*\[([^\]]+)\]/.exec(keymap)?.[1] ?? '').matchAll(/"(\w+)"/g),
    ].map((m) => m[1]);
    expect(buttons.length).toBeGreaterThan(10);
    expect(axes).toHaveLength(10);
    const known = new Set([...buttons, ...axes, 'Sprint']);
    for (const row of parseLayout(SHIPPED_LAYOUT).rows) expect(known, row.input).toContain(row.input);
  });

  it('skips comments, settings and blank lines', () => {
    const layout = parseLayout('# hi\nSensitivity = 0.05\nMenuMouse = off\n\nB = Esc # back\n');
    expect(layout.menuMouse).toBe(false);
    expect(layout.rows).toEqual([{ input: 'B', label: 'B (back)', keys: ['Esc'] }]);
  });

  it('skips every setting the Runtime reads, not only the ones known today', () => {
    // Each `out.eq_ignore_ascii_case("Name")` in larp-keymap's parse_keymap() except Sprint is a setting line.
    const parse = keymap.slice(keymap.indexOf('pub fn parse_keymap('), keymap.indexOf('struct SplitLine'));
    const settings = [...parse.matchAll(/out\.eq_ignore_ascii_case\("([A-Za-z]+)"\)/g)]
      .map((m) => m[1])
      .filter((name) => name !== 'Sprint');
    expect(settings).toContain('InvertY');
    expect(settings).toContain('InputMode');
    expect(settings).toContain('PromptProfile');
    expect(settings).toContain('ProfileIndicator');
    for (const name of settings) {
      expect(parseLayout(`${name} = 1\nB = Esc\n`).rows.map((r) => r.input), name).toEqual(['B']);
    }
  });

  it('reads input names in any case and joins an input given twice, as the Runtime does', () => {
    const layout = parseLayout('a = Enter\nA = Space\n');
    expect(layout.rows).toEqual([{ input: 'A', label: 'A (confirm)', keys: ['Enter', 'Space'] }]);
  });
});

function parseRustCanonicalActions(source: string) {
  const start = source.indexOf('pub const CANONICAL_ACTIONS: &[ActionSpec] = &[');
  const end = source.indexOf('];', start);
  expect(start, 'CANONICAL_ACTIONS start in larp-keymap').toBeGreaterThan(-1);
  expect(end, 'CANONICAL_ACTIONS end in larp-keymap').toBeGreaterThan(start);
  const block = source.slice(start, end);
  const entryRe =
    /ActionSpec\s*\{\s*output:\s*"([^"]+)",\s*group:\s*ActionGroup::(Movement|Camera|Actions|Menus),\s*xbox_prompt:\s*"([^"]+)",\s*ps_ascii:\s*"([^"]+)",\s*ps_shape:\s*"([^"]+)",\s*i18n_key:\s*"([^"]+)",\s*linked:\s*(true|false),\s*optional:\s*(true|false),?\s*\}/g;
  return [...block.matchAll(entryRe)].map((m) => ({
    output: m[1],
    group: m[2].toLowerCase(),
    xboxPrompt: m[3],
    psAscii: m[4],
    psShape: m[5],
    i18nKey: m[6],
    linked: m[7] === 'true',
    optional: m[8] === 'true',
  }));
}

function parseRustNamedKeys(source: string): [string, number][] {
  const start = source.indexOf('pub const NAMED_KEYS: &[(&str, u8)] = &[');
  const end = source.indexOf('];', start);
  expect(start, 'NAMED_KEYS start in larp-keymap').toBeGreaterThan(-1);
  expect(end, 'NAMED_KEYS end in larp-keymap').toBeGreaterThan(start);
  const block = source.slice(start, end);
  const entryRe = /\("([^"]+)",\s*(WHEEL_UP_VK|WHEEL_DOWN_VK|0x[0-9A-Fa-f]+|\d+)\)/g;
  return [...block.matchAll(entryRe)].map((m) => {
    const raw = m[2];
    const vk =
      raw === 'WHEEL_UP_VK'
        ? 0x0e
        : raw === 'WHEEL_DOWN_VK'
          ? 0x0f
          : raw.startsWith('0x')
            ? Number.parseInt(raw.slice(2), 16)
            : Number.parseInt(raw, 10);
    return [m[1], vk];
  });
}

function parseRustByteArray(source: string, constName: string): number[] {
  const re = new RegExp(`pub const ${constName}:\\s*\\[u8;\\s*\\d+\\]\\s*=\\s*\\[([^\\]]+)\\]`);
  const m = re.exec(source);
  expect(m, `${constName} in larp-keymap`).not.toBeNull();
  return m![1]
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
    .map((s) => (s.startsWith('0x') ? Number.parseInt(s.slice(2), 16) : Number.parseInt(s, 10)));
}

describe('controls contract: 100% parity with Rust larp-keymap', () => {
  it('matches Rust CANONICAL_ACTIONS field-for-field and in exact order', () => {
    const rustActions = parseRustCanonicalActions(keymap);
    expect(rustActions.length).toBe(25);
    expect(CANONICAL_ACTIONS).toEqual(rustActions);
    expect(ACTION_GROUPS).toEqual(['movement', 'camera', 'actions', 'menus']);
  });

  it('matches Rust NAMED_KEYS and reserved VK constants identically', () => {
    const rustNamed = parseRustNamedKeys(keymap);
    expect(rustNamed.length).toBeGreaterThanOrEqual(40);
    expect(NAMED_KEY_TOKENS).toEqual(rustNamed);
    expect(RESERVED_KEY_VKS).toEqual(parseRustByteArray(keymap, 'RESERVED_KEY_VKS'));
    expect(DIAGNOSTICS_RESERVED_KEY_VKS).toEqual(parseRustByteArray(keymap, 'DIAGNOSTICS_RESERVED_KEY_VKS'));
  });

  it('round-trips every named token, alphanumeric key, and OEM 0xNN code without emitting 0x0E/0x0F', () => {
    for (const [name, vk] of NAMED_KEY_TOKENS) {
      expect(parseKeyToken(name)).toBe(vk);
      expect(parseKeyToken(name.toLowerCase())).toBe(vk);
      expect(formatKeyToken(vk)).toBe(name);
    }
    expect(formatKeyToken(0x0e)).toBe('WheelUp');
    expect(formatKeyToken(0x0f)).toBe('WheelDown');
    expect(parseKeyToken('0xBA')).toBe(0xba);
    expect(formatKeyToken(0xba)).toBe('0xBA');
    expect(parseKeyToken('w')).toBe(0x57);
    expect(formatKeyToken(0x57)).toBe('W');
    expect(formatKeyToken(0)).toBeNull();
    expect(formatKeyToken(255)).toBeNull();
  });

  it('decodes named tokens and 0xNN virtual key codes to readable labels (EN + AR)', () => {
    expect(formatKeyDisplay('Mouse1')).toBe('Left click');
    expect(formatKeyDisplay('Mouse2')).toBe('Right click');
    expect(formatKeyDisplay('Mouse4')).toBe('Mouse 4');
    expect(formatKeyDisplay('WheelUp')).toBe('Wheel up');
    expect(formatKeyDisplay('PageUp')).toBe('Page Up');
    expect(formatKeyDisplay('CapsLock')).toBe('Caps Lock');
    expect(formatKeyDisplay('Numpad7')).toBe('Numpad 7');
    expect(formatKeyDisplay('F12')).toBe('F12');
    expect(formatKeyDisplay('0xBA')).toBe(';');
    expect(formatKeyDisplay('0x6B')).toBe('Numpad +');
    expect(formatKeyDisplay('0xDC')).toBe('\\');
    expect(formatKeyDisplay('0x20')).toBe('Space');
    expect(formatKeyDisplay('0xE8')).toBe('Key 0xE8');
    // Arabic localization for named mouse/wheel tokens
    expect(formatKeyDisplay('Mouse1', 'ar')).not.toBe('Left click');
    expect(formatKeyDisplay('WheelDown', 'ar')).not.toBe('Wheel down');
    // Every shipped bindings.ini token decodes cleanly
    const shippedBindings = parseShippedDefaultBindings();
    expect(shippedBindings).toHaveLength(CANONICAL_ACTIONS.length);
    for (const slot of shippedBindings) {
      if (slot.primary) expect(formatKeyDisplay(slot.primary).length).toBeGreaterThan(0);
      if (slot.secondary) expect(formatKeyDisplay(slot.secondary).length).toBeGreaterThan(0);
    }
    // Optional LookUp..LookRight start unbound in shipped defaults
    for (const output of ['LookUp', 'LookDown', 'LookLeft', 'LookRight']) {
      const slot = shippedBindings.find((b) => b.output === output);
      expect(slot?.primary).toBeNull();
      expect(slot?.secondary).toBeNull();
    }
  });

  it('preserves last good bindings when an incoming KeymapState reports a broken line', () => {
    const goodBindings = parseShippedDefaultBindings();
    const initial = {
      keymapPath: 'D:\\NoHitchState\\bindings.ini',
      exists: true,
      readOnly: false,
      promptProfile: 'pc' as const,
      menuMouse: true,
      bindings: goodBindings,
      errorLine: null,
      errorLineText: null,
      error: null,
    };

    const afterBroken = mergeKeymapUpdate(initial, {
      keymap_path: 'D:\\NoHitchState\\bindings.ini',
      exists: true,
      read_only: false,
      input_mode: 'auto',
      prompt_profile: 'auto',
      profile_indicator: true,
      menu_mouse: true,
      sensitivity: 0.045,
      aim_sensitivity: null,
      native_aim: true,
      invert_y: false,
      sprint_mode: 'click',
      bindings: [],
      error_line: 4,
      error_line_text: 'BadKey = ???',
      error: 'Keymap line 4 is invalid: BadKey = ???',
    });

    expect(afterBroken.bindings).toEqual(goodBindings);
    expect(afterBroken.promptProfile).toBe('pc');
    expect(afterBroken.errorLine).toBe(4);
    expect(afterBroken.errorLineText).toBe('BadKey = ???');
    expect(afterBroken.error).toContain('line 4');
  });

  it('resolves effective Prompt Profile from Auto + detected family or manual lock', () => {
    expect(resolveEffectiveProfile('auto', 'playstation')).toBe('playstation');
    expect(resolveEffectiveProfile('auto', 'xbox')).toBe('xbox');
    expect(resolveEffectiveProfile('auto', undefined)).toBe('pc');
    expect(resolveEffectiveProfile('playstation', 'xbox')).toBe('playstation');
    expect(resolveEffectiveProfile('xbox', 'pc')).toBe('xbox');
    expect(resolveEffectiveProfile('pc', 'playstation')).toBe('pc');
  });
});
