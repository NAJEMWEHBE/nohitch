import { describe, expect, it } from 'vitest';
import { parseLayout, SHIPPED_LAYOUT } from '../src/contracts/controls';
import mnk from '../../crates/larp-hle/src/modules/gameinput/mnk.rs?raw';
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

  it('names only pad inputs the Runtime reads (mnk.rs BUTTONS, AXES, Sprint)', () => {
    const buttons = [...mnk.matchAll(/\("(\w+)", [A-Z_]+\)/g)].map((m) => m[1]);
    const axes = [...(/const AXES: \[&str; 10\] =\s*\[([^\]]+)\]/.exec(mnk)?.[1] ?? '').matchAll(/"(\w+)"/g)].map(
      (m) => m[1],
    );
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
});
