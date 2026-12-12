/// <reference types="vite/client" />
import { afterEach, describe, expect, it, vi } from 'vitest';
import {
  ALL_EMITTABLE_KEY_TOKENS,
  AIM_SENSITIVITY_MAX_PERCENT,
  AIM_SENSITIVITY_MIN_PERCENT,
  DEFAULT_AIM_SENSITIVITY,
  DEFAULT_WHEEL_SENSITIVITY,
  SPRINT_MODE_OPTIONS,
  WHEEL_SENSITIVITY_MAX_PERCENT,
  WHEEL_SENSITIVITY_MIN_PERCENT,
  aimSensitivityToPercent,
  applyPatchesToKeymapView,
  bindActionSlot,
  buildSettingPatch,
  captureKeyEvent,
  captureMouseButtonEvent,
  captureWheelEvent,
  clearActionSlot,
  createResetKeymapState,
  percentToAimSensitivity,
  percentToWheelSensitivity,
  wheelSensitivityToPercent,
  type KeymapPatchInput,
} from '../src/contracts/keymapEditor';
import {
  CANONICAL_ACTIONS,
  DIAGNOSTICS_RESERVED_KEY_VKS,
  NAMED_KEY_TOKENS,
  RESERVED_KEY_VKS,
  SHIPPED_LAYOUT,
  formatKeyDisplay,
  formatKeyToken,
  parseKeyToken,
  parseShippedDefaultBindings,
} from '../src/contracts/controls';
import { readKeymap, resetKeymap, writeKeymapLines } from '../src/services/tauriBridge';
import rustKeymapSource from '../../crates/larp-keymap/src/lib.rs?raw';
import keymapStateFixture from './fixtures/ipc/KeymapState.json';
import keymapSwapCases from './fixtures/keymap-swap-cases.json';

describe('keymapEditor: pure bind, auto-swap, linked pairs, reserved keys, clear, reset', () => {
  it('binds a Primary or Secondary slot and preserves extra tokens past slot 2', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT).map((b) =>
      b.output === 'A' ? { ...b, extra_count: 2 } : b
    );

    const res = bindActionSlot(base, 'A', 'primary', 'G');
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.swapped).toBeUndefined();
    expect(res.patches).toEqual([
      { kind: 'action_slots', action: 'A', primary: 'G', secondary: 'Space' },
    ]);
    const updatedA = res.nextBindings.find((b) => b.output === 'A');
    expect(updatedA).toEqual({ output: 'A', primary: 'G', secondary: 'Space', extra_count: 2 });

    const sec = bindActionSlot(res.nextBindings, 'X', 'secondary', 'V');
    expect(sec.ok).toBe(true);
    if (!sec.ok) return;
    expect(sec.patches).toEqual([
      { kind: 'action_slots', action: 'X', primary: 'R', secondary: 'V' },
    ]);
  });

  it('auto-swaps conflicting gameplay action slots and returns a clear swap notice', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);
    // Shipped defaults: A = Enter, Space; X = R
    const res = bindActionSlot(base, 'A', 'primary', 'R');
    expect(res.ok).toBe(true);
    if (!res.ok) return;

    expect(res.swapped).toEqual({
      targetAction: 'A',
      targetSlot: 'primary',
      otherAction: 'X',
      otherSlot: 'primary',
      boundKey: 'R',
      replacedWith: 'Enter',
    });
    expect(res.patches).toEqual([
      { kind: 'action_slots', action: 'A', primary: 'R', secondary: 'Space' },
      { kind: 'action_slots', action: 'X', primary: 'Enter', secondary: null },
    ]);
    expect(res.nextBindings.find((b) => b.output === 'A')).toMatchObject({
      primary: 'R',
      secondary: 'Space',
    });
    expect(res.nextBindings.find((b) => b.output === 'X')).toMatchObject({
      primary: 'Enter',
      secondary: null,
    });
  });

  it('clears the conflicting slot cleanly when the target slot was previously unbound', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);
    // LookUp is unbound; X = R
    const res = bindActionSlot(base, 'LookUp', 'primary', 'R');
    expect(res.ok).toBe(true);
    if (!res.ok) return;

    expect(res.swapped).toEqual({
      targetAction: 'LookUp',
      targetSlot: 'primary',
      otherAction: 'X',
      otherSlot: 'primary',
      boundKey: 'R',
      replacedWith: null,
    });
    expect(res.patches).toEqual([
      { kind: 'action_slots', action: 'LookUp', primary: 'R', secondary: null },
      { kind: 'action_slots', action: 'X', primary: null, secondary: null },
    ]);
  });

  it('does NOT trigger a clash swap between intentional linked pairs (Sprint and LS)', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);
    // Both Sprint and LS default to Shift. Rebinding Sprint to G then LS to G must never clash.
    const step1 = bindActionSlot(base, 'Sprint', 'primary', 'G');
    expect(step1.ok).toBe(true);
    if (!step1.ok) return;
    expect(step1.swapped).toBeUndefined();

    const step2 = bindActionSlot(step1.nextBindings, 'LS', 'primary', 'G');
    expect(step2.ok).toBe(true);
    if (!step2.ok) return;
    expect(step2.swapped).toBeUndefined();
    expect(step2.nextBindings.find((b) => b.output === 'Sprint')?.primary).toBe('G');
    expect(step2.nextBindings.find((b) => b.output === 'LS')?.primary).toBe('G');
  });

  it('clears the displaced action instead of creating an unlinked collision when rebinding Sprint to a key held by X', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);
    // Shipped defaults: Sprint = Shift, LS = Shift, X = R.
    // Rebinding Sprint to R must NOT assign Shift to X while LS still holds Shift.
    const res = bindActionSlot(base, 'Sprint', 'primary', 'R');
    expect(res.ok).toBe(true);
    if (!res.ok) return;

    expect(res.nextBindings.find((b) => b.output === 'Sprint')?.primary).toBe('R');
    expect(res.nextBindings.find((b) => b.output === 'LS')?.primary).toBe('Shift');
    expect(res.nextBindings.find((b) => b.output === 'X')).toMatchObject({
      primary: null,
      secondary: null,
    });
    expect(res.swapped).toEqual({
      targetAction: 'Sprint',
      targetSlot: 'primary',
      otherAction: 'X',
      otherSlot: 'primary',
      boundKey: 'R',
      replacedWith: null,
    });
    expect(res.patches).toEqual([
      { kind: 'action_slots', action: 'Sprint', primary: 'R', secondary: null },
      { kind: 'action_slots', action: 'X', primary: null, secondary: null },
    ]);
  });

  it('does NOT treat MenuMouse as a world binding clash (WheelUp/Mouse4 bind freely)', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);
    const res = bindActionSlot(base, 'Y', 'secondary', 'WheelUp');
    expect(res.ok).toBe(true);
    if (!res.ok) return;
    expect(res.swapped).toBeUndefined();
    expect(res.patches).toEqual([
      { kind: 'action_slots', action: 'Y', primary: 'F', secondary: 'WheelUp' },
    ]);
  });

  it('refuses reserved NoHitch hotkeys (F1, F9, F10, Alt+Enter, and F7/F8 in diagnostics) while allowing Alt and Enter alone', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);

    for (const token of ['F1', '0x70', 'F9', '0x78', 'F10', '0x79']) {
      const res = bindActionSlot(base, 'X', 'primary', token);
      expect(res.ok, token).toBe(false);
      if (!res.ok) {
        expect(res.refused.reason).toBe('reserved-hotkey');
      }
    }

    const chord = bindActionSlot(base, 'X', 'primary', 'Alt+Enter');
    expect(chord.ok).toBe(false);
    if (!chord.ok) {
      expect(chord.refused.reason).toBe('reserved-chord');
    }

    // Alt alone and Enter alone remain bindable!
    expect(bindActionSlot(base, 'X', 'primary', 'Alt').ok).toBe(true);
    expect(bindActionSlot(base, 'X', 'secondary', 'Enter').ok).toBe(true);

    // F7 and F8 are refused when diagnosticsBuild is true, allowed when false.
    const f7Diag = bindActionSlot(base, 'X', 'primary', '0x76', { diagnosticsBuild: true });
    expect(f7Diag.ok).toBe(false);
    if (!f7Diag.ok) expect(f7Diag.refused.reason).toBe('reserved-diagnostics');

    const f8Diag = bindActionSlot(base, 'X', 'primary', 'F8', { diagnosticsBuild: true });
    expect(f8Diag.ok).toBe(false);
    if (!f8Diag.ok) expect(f8Diag.refused.reason).toBe('reserved-diagnostics');

    const f7Release = bindActionSlot(base, 'X', 'primary', '0x76', { diagnosticsBuild: false });
    expect(f7Release.ok).toBe(true);
  });

  it('clears a Primary, Secondary, or final slot so Action = stays unbound', () => {
    const base = parseShippedDefaultBindings(SHIPPED_LAYOUT);

    // Clear Secondary on A (Enter, Space) -> Enter, null
    const clearSec = clearActionSlot(base, 'A', 'secondary');
    expect(clearSec.patches).toEqual([
      { kind: 'action_slots', action: 'A', primary: 'Enter', secondary: null },
    ]);
    expect(clearSec.nextBindings.find((b) => b.output === 'A')).toMatchObject({
      primary: 'Enter',
      secondary: null,
    });

    // Clear Primary on A (Enter, Space) -> patch removes slot 0, keeping Space
    const clearPri = clearActionSlot(base, 'A', 'primary');
    expect(clearPri.patches).toEqual([
      { kind: 'action_slots', action: 'A', primary: null, secondary: 'Space' },
    ]);
    expect(clearPri.nextBindings.find((b) => b.output === 'A')).toMatchObject({
      primary: 'Space',
      secondary: null,
    });

    // Clear last slot on X (R, null) -> primary: null, secondary: null (`X =`)
    const clearLast = clearActionSlot(base, 'X', 'primary');
    expect(clearLast.patches).toEqual([
      { kind: 'action_slots', action: 'X', primary: null, secondary: null },
    ]);
    expect(clearLast.nextBindings.find((b) => b.output === 'X')).toMatchObject({
      primary: null,
      secondary: null,
    });
  });

  it('creates a full default reset view state matching shipped bindings.ini and engine defaults', () => {
    const reset = createResetKeymapState('D:\\NoHitchState\\bindings.ini');
    expect(reset.bindings).toHaveLength(CANONICAL_ACTIONS.length);
    expect(reset.bindings.find((b) => b.output === 'MoveUp')?.primary).toBe('W');
    expect(reset.bindings.find((b) => b.output === 'RT')?.primary).toBe('Mouse1');
    expect(reset.sensitivity).toBe(DEFAULT_WHEEL_SENSITIVITY);
    expect(reset.aimSensitivity).toBeNull();
    expect(reset.invertY).toBe(false);
    expect(reset.sprintMode).toBe('click');
    expect(reset.menuMouse).toBe(true);
    expect(reset.nativeAim).toBe(true);
    expect(reset.profileIndicator).toBe(true);
  });
});

describe('keymapEditor: DOM key, mouse button, and wheel capture', () => {
  it('cancels capture on Escape and refuses Alt+Enter and reserved function keys', () => {
    expect(captureKeyEvent({ code: 'Escape', key: 'Escape', altKey: false })).toEqual({ kind: 'cancel' });
    expect(captureKeyEvent({ code: 'Enter', key: 'Enter', altKey: true })).toEqual({
      kind: 'refused',
      reason: 'reserved-chord',
      token: 'Alt+Enter',
    });
    expect(captureKeyEvent({ code: 'F1', key: 'F1', altKey: false })).toEqual({
      kind: 'refused',
      reason: 'reserved-hotkey',
      token: 'F1',
    });
    expect(captureKeyEvent({ code: 'F9', key: 'F9', altKey: false })).toEqual({
      kind: 'refused',
      reason: 'reserved-hotkey',
      token: 'F9',
    });
    expect(captureKeyEvent({ code: 'F10', key: 'F10', altKey: false })).toEqual({
      kind: 'refused',
      reason: 'reserved-hotkey',
      token: 'F10',
    });
    expect(captureKeyEvent({ code: 'F7', key: 'F7', altKey: false }, { diagnosticsBuild: true })).toEqual({
      kind: 'refused',
      reason: 'reserved-diagnostics',
      token: 'F7',
    });
    // Alt alone and Enter alone succeed!
    expect(captureKeyEvent({ code: 'AltLeft', key: 'Alt', altKey: true })).toEqual({
      kind: 'captured',
      token: 'Alt',
    });
    expect(captureKeyEvent({ code: 'Enter', key: 'Enter', altKey: false })).toEqual({
      kind: 'captured',
      token: 'Enter',
    });
  });

  it('captures letters, digits, function keys, navigation, numpad, modifiers, OEM punctuation, mouse buttons, and wheel', () => {
    const keyCases: [string, string, string][] = [
      ['KeyG', 'g', 'G'],
      ['Digit4', '4', '4'],
      ['F2', 'F2', 'F2'],
      ['F6', 'F6', 'F6'],
      ['F11', 'F11', 'F11'],
      ['F12', 'F12', 'F12'],
      ['CapsLock', 'CapsLock', 'CapsLock'],
      ['Delete', 'Delete', 'Delete'],
      ['Insert', 'Insert', 'Insert'],
      ['Home', 'Home', 'Home'],
      ['End', 'End', 'End'],
      ['PageUp', 'PageUp', 'PageUp'],
      ['PageDown', 'PageDown', 'PageDown'],
      ['Numpad0', '0', 'Numpad0'],
      ['Numpad9', '9', 'Numpad9'],
      ['ArrowUp', 'ArrowUp', 'Up'],
      ['ShiftLeft', 'Shift', 'Shift'],
      ['ControlRight', 'Control', 'Ctrl'],
      ['Space', ' ', 'Space'],
      ['Semicolon', ';', '0xBA'],
      ['BracketLeft', '[', '0xDB'],
      ['NumpadAdd', '+', '0x6B'],
    ];
    for (const [code, key, expected] of keyCases) {
      expect(captureKeyEvent({ code, key, altKey: false }), code).toEqual({
        kind: 'captured',
        token: expected,
      });
    }

    expect(captureMouseButtonEvent(0)).toEqual({ kind: 'captured', token: 'Mouse1' });
    expect(captureMouseButtonEvent(2)).toEqual({ kind: 'captured', token: 'Mouse2' });
    expect(captureMouseButtonEvent(1)).toEqual({ kind: 'captured', token: 'Mouse3' });
    expect(captureMouseButtonEvent(3)).toEqual({ kind: 'captured', token: 'Mouse4' });
    expect(captureMouseButtonEvent(4)).toEqual({ kind: 'captured', token: 'Mouse5' });
    expect(captureWheelEvent(-120)).toEqual({ kind: 'captured', token: 'WheelUp' });
    expect(captureWheelEvent(120)).toEqual({ kind: 'captured', token: 'WheelDown' });
  });
});

describe('shared key-token contract: Deck emitter <-> Rust larp-keymap/mnk parser', () => {
  // Re-implement Rust `larp_keymap::parse_key_token` directly from the Rust source table
  // to verify every token the Deck can emit parses identically on both sides.
  function parseLikeRustMnk(token: string): number | null {
    const start = rustKeymapSource.indexOf('pub const NAMED_KEYS: &[(&str, u8)] = &[');
    const end = rustKeymapSource.indexOf('];', start);
    const block = rustKeymapSource.slice(start, end);
    const rustNamed = new Map<string, number>();
    for (const m of block.matchAll(/\("([^"]+)",\s*(WHEEL_UP_VK|WHEEL_DOWN_VK|0x[0-9A-Fa-f]+|\d+)\)/g)) {
      const vk =
        m[2] === 'WHEEL_UP_VK'
          ? 0x0e
          : m[2] === 'WHEEL_DOWN_VK'
            ? 0x0f
            : m[2].startsWith('0x')
              ? Number.parseInt(m[2].slice(2), 16)
              : Number.parseInt(m[2], 10);
      rustNamed.set(m[1].toLowerCase(), vk);
    }

    const trimmed = token.trim();
    if (trimmed.length === 1 && /^[A-Za-z0-9]$/.test(trimmed)) {
      return trimmed.toUpperCase().charCodeAt(0);
    }
    if (trimmed.startsWith('0x') || trimmed.startsWith('0X')) {
      const hex = trimmed.slice(2);
      if (!/^[0-9A-Fa-f]{1,2}$/.test(hex)) return null;
      const v = Number.parseInt(hex, 16);
      return v > 0 && v < 255 ? v : null;
    }
    return rustNamed.get(trimmed.toLowerCase()) ?? null;
  }

  it('every token the Deck can emit parses identically in mnk, never emits 0x0E/0x0F or reserved keys, and decodes cleanly', () => {
    expect(ALL_EMITTABLE_KEY_TOKENS.length).toBeGreaterThan(80);
    const alwaysReserved = new Set<number>(RESERVED_KEY_VKS);
    const diagReserved = new Set<number>(DIAGNOSTICS_RESERVED_KEY_VKS);

    for (const token of ALL_EMITTABLE_KEY_TOKENS) {
      expect(token, 'never emit raw hex wheel pseudo-codes').not.toMatch(/^0x0[EF]$/i);
      const tsVk = parseKeyToken(token);
      const rustVk = parseLikeRustMnk(token);
      expect(tsVk, `TS parse ${token}`).not.toBeNull();
      expect(rustVk, `Rust parse ${token}`).toBe(tsVk);
      expect(alwaysReserved.has(tsVk!), `reserved VK emitted: ${token}`).toBe(false);
      // Canonical formatting invariant: named tokens are always emitted by name, never hex
      expect(formatKeyToken(tsVk!), `canonical form ${token}`).toBe(token);
      expect(formatKeyDisplay(token, 'en').length, `EN display ${token}`).toBeGreaterThan(0);
      expect(formatKeyDisplay(token, 'ar').length, `AR display ${token}`).toBeGreaterThan(0);
    }

    // Ensure every NAMED_KEY_TOKENS entry (except Esc which cancels capture) is emittable
    for (const [name, vk] of NAMED_KEY_TOKENS) {
      if (name === 'Esc') continue;
      expect(ALL_EMITTABLE_KEY_TOKENS, name).toContain(name);
      expect(alwaysReserved.has(vk)).toBe(false);
      expect(diagReserved.has(vk)).toBe(false);
    }
  });
});

describe('keymapEditor: sensitivity, Sprint Mode, and Tauri IPC bridge', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('maps Mouse Look Sensitivity (AimSensitivity) and Wheel / Stick Sensitivity (Sensitivity) honestly', () => {
    expect(DEFAULT_AIM_SENSITIVITY).toBeCloseTo(0.0015, 6);
    expect(DEFAULT_WHEEL_SENSITIVITY).toBeCloseTo(0.045, 6);

    expect(aimSensitivityToPercent(null)).toBe(100);
    expect(aimSensitivityToPercent(0.0015)).toBe(100);
    expect(percentToAimSensitivity(200)).toBeCloseTo(0.003, 5);
    expect(percentToAimSensitivity(50)).toBeCloseTo(0.00075, 6);

    expect(wheelSensitivityToPercent(0.045)).toBe(100);
    expect(percentToWheelSensitivity(200)).toBeCloseTo(0.09, 4);

    expect(buildSettingPatch('AimSensitivity', 0.003)).toEqual({
      kind: 'setting',
      key: 'AimSensitivity',
      value: '0.003',
    });
    expect(buildSettingPatch('Sensitivity', 0.06)).toEqual({
      kind: 'setting',
      key: 'Sensitivity',
      value: '0.06',
    });
    expect(buildSettingPatch('InvertY', true)).toEqual({
      kind: 'setting',
      key: 'InvertY',
      value: 'on',
    });
    expect(buildSettingPatch('MenuMouse', false)).toEqual({
      kind: 'setting',
      key: 'MenuMouse',
      value: 'off',
    });
    expect(buildSettingPatch('NativeAim', false)).toEqual({
      kind: 'setting',
      key: 'NativeAim',
      value: 'off',
    });
    expect(buildSettingPatch('ProfileIndicator', false)).toEqual({
      kind: 'setting',
      key: 'ProfileIndicator',
      value: 'off',
    });
  });

  it('writes a distinct AimSensitivity value for every 5% slider step from 20% to 400%', () => {
    const values: string[] = [];
    for (let pct = AIM_SENSITIVITY_MIN_PERCENT; pct <= AIM_SENSITIVITY_MAX_PERCENT; pct += 5) {
      const patch = buildSettingPatch('AimSensitivity', percentToAimSensitivity(pct));
      expect(patch.kind).toBe('setting');
      if (patch.kind !== 'setting') continue;
      expect(Number.parseFloat(patch.value)).toBeGreaterThan(0);
      expect(patch.value).not.toMatch(/0$/);
      values.push(patch.value);
    }
    const unique = new Set(values);
    expect(unique.size).toBe(values.length);
  });

  it('round-trips all 57 Sensitivity slider steps (20%..300% by 5%) and preserves SENSITIVITY_MIN 0.0001', () => {
    const base = createResetKeymapState();
    const values: string[] = [];
    let steps = 0;
    for (let pct = WHEEL_SENSITIVITY_MIN_PERCENT; pct <= WHEEL_SENSITIVITY_MAX_PERCENT; pct += 5) {
      steps += 1;
      const raw = percentToWheelSensitivity(pct);
      const patch = buildSettingPatch('Sensitivity', raw);
      expect(patch.kind).toBe('setting');
      if (patch.kind !== 'setting') continue;
      expect(patch.value, `${pct}% should not have trailing zero`).not.toMatch(/\.\d*0$/);
      const applied = applyPatchesToKeymapView(base, [patch]);
      expect(wheelSensitivityToPercent(applied.sensitivity), `${pct}% (${patch.value})`).toBe(pct);
      values.push(patch.value);
    }
    expect(steps).toBe(57);
    expect(new Set(values).size).toBe(57);

    // Rust SENSITIVITY_MIN (0.0001) must serialize as "0.0001", never "0.000".
    const minPatch = buildSettingPatch('Sensitivity', 0.0001);
    expect(minPatch).toEqual({ kind: 'setting', key: 'Sensitivity', value: '0.0001' });
  });

  it('enforces Rust bounds for Sensitivity [0.0001, 1.0] and AimSensitivity [0.00005, 0.05] in applyPatchesToKeymapView', () => {
    const base = createResetKeymapState();

    // Valid Sensitivity boundaries apply cleanly.
    expect(
      applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'Sensitivity', value: '0.0001' }]).sensitivity
    ).toBe(0.0001);
    expect(
      applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'Sensitivity', value: '1' }]).sensitivity
    ).toBe(1.0);

    // Out-of-bounds or malformed Sensitivity patches are ignored (previous value preserved).
    for (const bad of ['0', '-0.01', '0.00009', '1.0001', 'NaN', 'Infinity', '', '0.05abc']) {
      expect(
        applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'Sensitivity', value: bad }]).sensitivity,
        `Sensitivity=${bad}`
      ).toBe(base.sensitivity);
    }

    // Valid AimSensitivity boundaries apply cleanly.
    expect(
      applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'AimSensitivity', value: '0.00005' }]).aimSensitivity
    ).toBe(0.00005);
    expect(
      applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'AimSensitivity', value: '0.05' }]).aimSensitivity
    ).toBe(0.05);

    // Out-of-bounds or malformed AimSensitivity patches are ignored (previous value preserved).
    for (const bad of ['0', '-0.001', '0.00004', '0.0501', 'NaN', 'Infinity', '', '0.002abc']) {
      expect(
        applyPatchesToKeymapView(base, [{ kind: 'setting', key: 'AimSensitivity', value: bad }]).aimSensitivity,
        `AimSensitivity=${bad}`
      ).toBe(base.aimSensitivity);
    }
  });

  it('maps Sprint Mode strictly to the 4 real engine modes and never emits toggle', () => {
    expect(SPRINT_MODE_OPTIONS).toEqual(['click', 'hold', 'tap', 'holda']);
    expect(SPRINT_MODE_OPTIONS as readonly string[]).not.toContain('toggle');
    for (const mode of SPRINT_MODE_OPTIONS) {
      expect(buildSettingPatch('SprintMode', mode)).toEqual({
        kind: 'setting',
        key: 'SprintMode',
        value: mode,
      });
    }
  });

  it('calls read_keymap, write_keymap_lines, and reset_keymap via Tauri bridge', async () => {
    const invoke = vi.fn(async (cmd: string, _args?: Record<string, unknown>) => {
      if (cmd === 'read_keymap' || cmd === 'write_keymap_lines' || cmd === 'reset_keymap') {
        return { ...keymapStateFixture, error: null, error_line: null, error_line_text: null };
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });

    const patches: KeymapPatchInput[] = [
      { kind: 'action_slots', action: 'A', primary: 'G', secondary: 'Space' },
      { kind: 'setting', key: 'InvertY', value: 'on' },
    ];

    const readRes = await readKeymap();
    expect(invoke).toHaveBeenCalledWith('read_keymap');
    expect(readRes?.keymap_path).toBe(keymapStateFixture.keymap_path);

    const writeRes = await writeKeymapLines(patches);
    expect(invoke).toHaveBeenCalledWith('write_keymap_lines', { patches });
    expect(writeRes?.keymap_path).toBe(keymapStateFixture.keymap_path);

    const resetRes = await resetKeymap();
    expect(invoke).toHaveBeenCalledWith('reset_keymap');
    expect(resetRes?.keymap_path).toBe(keymapStateFixture.keymap_path);
  });

  it('matches the shared backend/frontend auto-swap fixture cases (including Sprint/LS linked pair)', () => {
    for (const c of keymapSwapCases) {
      const base = parseShippedDefaultBindings(c.ini);
      const res = bindActionSlot(base, c.action, c.slot as 'primary' | 'secondary', c.key);
      expect(res.ok, c.name).toBe(true);
      if (!res.ok) continue;
      for (const [actName, expectedSlots] of Object.entries(c.expected)) {
        const row = res.nextBindings.find((b) => b.output.toLowerCase() === actName.toLowerCase());
        expect([row?.primary ?? null, row?.secondary ?? null], `${c.name}:${actName}`).toEqual(expectedSlots);
      }
    }
  });
});
