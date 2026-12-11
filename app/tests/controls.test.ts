import { describe, expect, it } from 'vitest';
import { parseLayout, SHIPPED_LAYOUT } from '../src/contracts/controls';
import keymap from '../../crates/larp-keymap/src/lib.rs?raw';
import shippedFile from '../../assets/bindings.ini?raw';

describe('controls: the shipped mouse and keyboard layout', () => {
  it('is the file the release ships', () => {
    expect(SHIPPED_LAYOUT).toBe(shippedFile);
    expect(shippedFile).toMatch(/^A = Enter, Space$/m);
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
