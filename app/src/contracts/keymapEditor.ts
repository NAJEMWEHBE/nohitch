import {
  CANONICAL_ACTIONS,
  DIAGNOSTICS_RESERVED_KEY_VKS,
  RESERVED_KEY_VKS,
  SHIPPED_LAYOUT,
  formatKeyToken,
  parseKeyToken,
  parseLayout,
  parsePromptProfile,
  parseShippedDefaultBindings,
  type ActionBindingSlots,
  type KeymapViewState,
  type PromptProfileValue,
} from './controls';

export type BindingSlot = 'primary' | 'secondary';

/** The four real Sprint Mode values accepted by the Runtime (`crates/larp-keymap`). Never `toggle`. */
export type SprintModeValue = 'click' | 'hold' | 'tap' | 'holda';

export const SPRINT_MODE_OPTIONS: readonly SprintModeValue[] = [
  'click',
  'hold',
  'tap',
  'holda',
] as const;

/** Engine default native 1:1 mouse look sensitivity (radians per mouse count, `mouselook::DEFAULT_SENS`). */
export const DEFAULT_AIM_SENSITIVITY = 0.0015;
/** Engine default stick/wheel mouse sensitivity (`bindings.ini` / `ParsedKeymap::default`). */
export const DEFAULT_WHEEL_SENSITIVITY = 0.045;

/** Valid finite bounds for `Sensitivity` (`crates/larp-keymap/src/lib.rs`). */
export const SENSITIVITY_MIN = 0.0001;
export const SENSITIVITY_MAX = 1.0;
/** Valid finite bounds for `AimSensitivity` (`crates/larp-keymap/src/lib.rs`). */
export const AIM_SENSITIVITY_MIN = 0.00005;
export const AIM_SENSITIVITY_MAX = 0.05;

export const AIM_SENSITIVITY_MIN_PERCENT = 20;
export const AIM_SENSITIVITY_MAX_PERCENT = 400;
export const WHEEL_SENSITIVITY_MIN_PERCENT = 20;
export const WHEEL_SENSITIVITY_MAX_PERCENT = 300;

/** Line patch sent to the backend `write_keymap_lines` Tauri command. */
export type KeymapPatchInput =
  | {
      kind: 'setting';
      key: string;
      value: string;
    }
  | {
      kind: 'action_slots';
      action: string;
      primary: string | null;
      secondary: string | null;
    };

export type RefusalReason =
  | 'reserved-hotkey'
  | 'reserved-chord'
  | 'reserved-diagnostics'
  | 'invalid-key';

export interface RefusalInfo {
  reason: RefusalReason;
  token: string;
}

export interface SwapNotice {
  targetAction: string;
  targetSlot: BindingSlot;
  otherAction: string;
  otherSlot: BindingSlot;
  boundKey: string;
  replacedWith: string | null;
}

export type BindResult =
  | {
      ok: true;
      patches: KeymapPatchInput[];
      nextBindings: ActionBindingSlots[];
      swapped?: SwapNotice;
    }
  | {
      ok: false;
      refused: RefusalInfo;
    };

export interface ClearResult {
  patches: KeymapPatchInput[];
  nextBindings: ActionBindingSlots[];
}

export interface BindOptions {
  diagnosticsBuild?: boolean;
}

export type CaptureResult =
  | { kind: 'captured'; token: string }
  | { kind: 'cancel' }
  | { kind: 'refused'; reason: RefusalReason; token: string }
  | { kind: 'ignored' };

export interface KeyEventLike {
  code?: string;
  key?: string;
  altKey?: boolean;
}

const ACTION_BY_LOWER = new Map(
  CANONICAL_ACTIONS.map((spec) => [spec.output.toLowerCase(), spec])
);

const RESERVED_ALWAYS = new Set<number>(RESERVED_KEY_VKS);
const RESERVED_DIAGNOSTICS = new Set<number>(DIAGNOSTICS_RESERVED_KEY_VKS);

const RESERVED_NAME_BY_VK: Record<number, string> = {
  0x70: 'F1',
  0x76: 'F7',
  0x77: 'F8',
  0x78: 'F9',
  0x79: 'F10',
};

const RESERVED_VK_BY_NAME: Record<string, number> = {
  f1: 0x70,
  f7: 0x76,
  f8: 0x77,
  f9: 0x78,
  f10: 0x79,
};

/** Maps DOM `KeyboardEvent.code` to Win32 virtual-key code (excluding Escape, which cancels capture). */
const DOM_CODE_TO_VK: Readonly<Record<string, number>> = {
  // Letters
  KeyA: 0x41,
  KeyB: 0x42,
  KeyC: 0x43,
  KeyD: 0x44,
  KeyE: 0x45,
  KeyF: 0x46,
  KeyG: 0x47,
  KeyH: 0x48,
  KeyI: 0x49,
  KeyJ: 0x4a,
  KeyK: 0x4b,
  KeyL: 0x4c,
  KeyM: 0x4d,
  KeyN: 0x4e,
  KeyO: 0x4f,
  KeyP: 0x50,
  KeyQ: 0x51,
  KeyR: 0x52,
  KeyS: 0x53,
  KeyT: 0x54,
  KeyU: 0x55,
  KeyV: 0x56,
  KeyW: 0x57,
  KeyX: 0x58,
  KeyY: 0x59,
  KeyZ: 0x5a,
  // Top-row digits
  Digit0: 0x30,
  Digit1: 0x31,
  Digit2: 0x32,
  Digit3: 0x33,
  Digit4: 0x34,
  Digit5: 0x35,
  Digit6: 0x36,
  Digit7: 0x37,
  Digit8: 0x38,
  Digit9: 0x39,
  // Control & navigation
  Backspace: 0x08,
  Tab: 0x09,
  Enter: 0x0d,
  NumpadEnter: 0x0d,
  ShiftLeft: 0x10,
  ShiftRight: 0x10,
  ControlLeft: 0x11,
  ControlRight: 0x11,
  AltLeft: 0x12,
  AltRight: 0x12,
  Pause: 0x13,
  CapsLock: 0x14,
  Space: 0x20,
  PageUp: 0x21,
  PageDown: 0x22,
  End: 0x23,
  Home: 0x24,
  ArrowLeft: 0x25,
  ArrowUp: 0x26,
  ArrowRight: 0x27,
  ArrowDown: 0x28,
  PrintScreen: 0x2c,
  Insert: 0x2d,
  Delete: 0x2e,
  // Numpad
  Numpad0: 0x60,
  Numpad1: 0x61,
  Numpad2: 0x62,
  Numpad3: 0x63,
  Numpad4: 0x64,
  Numpad5: 0x65,
  Numpad6: 0x66,
  Numpad7: 0x67,
  Numpad8: 0x68,
  Numpad9: 0x69,
  NumpadMultiply: 0x6a,
  NumpadAdd: 0x6b,
  NumpadSubtract: 0x6d,
  NumpadDecimal: 0x6e,
  NumpadDivide: 0x6f,
  // Function keys (F1/F9/F10 are always refused before emission; F7/F8 refused in diagnostics builds)
  F2: 0x71,
  F3: 0x72,
  F4: 0x73,
  F5: 0x74,
  F6: 0x75,
  F7: 0x76,
  F8: 0x77,
  F11: 0x7a,
  F12: 0x7b,
  // Locks & OEM punctuation
  NumLock: 0x90,
  ScrollLock: 0x91,
  Semicolon: 0xba,
  Equal: 0xbb,
  Comma: 0xbc,
  Minus: 0xbd,
  Period: 0xbe,
  Slash: 0xbf,
  Backquote: 0xc0,
  BracketLeft: 0xdb,
  Backslash: 0xdc,
  BracketRight: 0xdd,
  Quote: 0xde,
};

const MOUSE_BUTTON_TO_TOKEN: Readonly<Record<number, string>> = {
  0: 'Mouse1',
  2: 'Mouse2',
  1: 'Mouse3',
  3: 'Mouse4',
  4: 'Mouse5',
};

/**
 * Exhaustive list of every canonical token the Control Deck capture pipeline can emit.
 * Used by the shared key-token contract test to verify 100% parity with Rust `larp-keymap` / `mnk`.
 */
export const ALL_EMITTABLE_KEY_TOKENS: readonly string[] = (() => {
  const seen = new Set<string>();
  const tokens: string[] = [];
  const add = (tok: string | null) => {
    if (!tok || seen.has(tok)) return;
    seen.add(tok);
    tokens.push(tok);
  };
  for (const vk of Object.values(DOM_CODE_TO_VK)) {
    if (RESERVED_ALWAYS.has(vk)) continue;
    add(formatKeyToken(vk));
  }
  for (const tok of Object.values(MOUSE_BUTTON_TO_TOKEN)) {
    add(tok);
  }
  add('WheelUp');
  add('WheelDown');
  return tokens;
})();

function checkReservedVk(vk: number, options?: BindOptions): RefusalInfo | null {
  if (RESERVED_ALWAYS.has(vk)) {
    return { reason: 'reserved-hotkey', token: RESERVED_NAME_BY_VK[vk] ?? formatKeyToken(vk) ?? `0x${vk.toString(16).toUpperCase()}` };
  }
  if (options?.diagnosticsBuild && RESERVED_DIAGNOSTICS.has(vk)) {
    return { reason: 'reserved-diagnostics', token: RESERVED_NAME_BY_VK[vk] ?? `0x${vk.toString(16).toUpperCase()}` };
  }
  return null;
}

function resolveTokenToVk(raw: string): { vk: number; label: string } | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  const lower = trimmed.toLowerCase();
  if (lower in RESERVED_VK_BY_NAME) {
    const vk = RESERVED_VK_BY_NAME[lower];
    return { vk, label: RESERVED_NAME_BY_VK[vk] };
  }
  const vk = parseKeyToken(trimmed);
  if (vk === null) return null;
  return { vk, label: formatKeyToken(vk) ?? trimmed };
}

/** Captures a keyboard event during click-to-rebind capture mode. */
export function captureKeyEvent(event: KeyEventLike, options?: BindOptions): CaptureResult {
  const code = (event.code ?? '').trim();
  const key = (event.key ?? '').trim();

  if (code === 'Escape' || key === 'Escape') {
    return { kind: 'cancel' };
  }

  // Alt+Enter chord is reserved for fullscreen toggle; Alt alone and Enter alone stay bindable.
  if (event.altKey && (code === 'Enter' || code === 'NumpadEnter' || key === 'Enter')) {
    return { kind: 'refused', reason: 'reserved-chord', token: 'Alt+Enter' };
  }

  // Check reserved F-keys directly by code or key before normal mapping.
  const reservedProbe = (code || key).toLowerCase();
  if (reservedProbe in RESERVED_VK_BY_NAME) {
    const vk = RESERVED_VK_BY_NAME[reservedProbe];
    const refusal = checkReservedVk(vk, options);
    if (refusal) {
      return { kind: 'refused', reason: refusal.reason, token: refusal.token };
    }
  }

  let vk: number | null = null;
  if (code && code in DOM_CODE_TO_VK) {
    vk = DOM_CODE_TO_VK[code];
  } else if (key) {
    const keyLower = key.toLowerCase();
    if (key === ' ') vk = 0x20;
    else if (keyLower === 'shift') vk = 0x10;
    else if (keyLower === 'control' || keyLower === 'ctrl') vk = 0x11;
    else if (keyLower === 'alt') vk = 0x12;
    else if (keyLower === 'arrowup') vk = 0x26;
    else if (keyLower === 'arrowdown') vk = 0x28;
    else if (keyLower === 'arrowleft') vk = 0x25;
    else if (keyLower === 'arrowright') vk = 0x27;
    else if (key in DOM_CODE_TO_VK) vk = DOM_CODE_TO_VK[key];
    else {
      const parsed = resolveTokenToVk(key);
      vk = parsed?.vk ?? null;
    }
  }

  if (vk === null) {
    return { kind: 'ignored' };
  }

  const refusal = checkReservedVk(vk, options);
  if (refusal) {
    return { kind: 'refused', reason: refusal.reason, token: refusal.token };
  }

  const token = formatKeyToken(vk);
  if (!token) {
    return { kind: 'ignored' };
  }

  return { kind: 'captured', token };
}

/** Captures a mouse button press (`MouseEvent.button` 0..4) as `Mouse1`..`Mouse5`. */
export function captureMouseButtonEvent(button: number): CaptureResult {
  const token = MOUSE_BUTTON_TO_TOKEN[button];
  if (!token) return { kind: 'ignored' };
  return { kind: 'captured', token };
}

/** Captures a mouse wheel notch (`WheelEvent.deltaY`) as `WheelUp` or `WheelDown`. */
export function captureWheelEvent(deltaY: number): CaptureResult {
  if (!Number.isFinite(deltaY) || deltaY === 0) return { kind: 'ignored' };
  return { kind: 'captured', token: deltaY < 0 ? 'WheelUp' : 'WheelDown' };
}

function sameKey(a: string | null, b: string | null): boolean {
  if (!a || !b) return false;
  const vkA = parseKeyToken(a);
  const vkB = parseKeyToken(b);
  if (vkA !== null && vkB !== null) return vkA === vkB;
  return a.trim().toLowerCase() === b.trim().toLowerCase();
}

function normalizeSlotOrder(primary: string | null, secondary: string | null): {
  primary: string | null;
  secondary: string | null;
} {
  if (primary && secondary && sameKey(primary, secondary)) {
    return { primary, secondary: null };
  }
  if (!primary && secondary) {
    return { primary: secondary, secondary: null };
  }
  return { primary, secondary };
}

/**
 * Pure Keymap bind operation: validates reserved keys, preserves extra tokens past slot 2,
 * auto-swaps conflicting gameplay actions (ignoring linked pairs like `Sprint`/`LS` and `MenuMouse`),
 * and returns line patches ready for `write_keymap_lines`.
 */
export function bindActionSlot(
  bindings: readonly ActionBindingSlots[],
  action: string,
  slot: BindingSlot,
  rawKey: string,
  options?: BindOptions
): BindResult {
  const targetSpec = ACTION_BY_LOWER.get(action.trim().toLowerCase());
  if (!targetSpec) {
    return { ok: false, refused: { reason: 'invalid-key', token: rawKey } };
  }

  const trimmed = rawKey.trim();
  if (!trimmed) {
    return { ok: false, refused: { reason: 'invalid-key', token: rawKey } };
  }
  if (trimmed.toLowerCase() === 'alt+enter' || trimmed.includes('+')) {
    return { ok: false, refused: { reason: 'reserved-chord', token: 'Alt+Enter' } };
  }

  const resolved = resolveTokenToVk(trimmed);
  if (!resolved) {
    return { ok: false, refused: { reason: 'invalid-key', token: trimmed } };
  }

  const refusal = checkReservedVk(resolved.vk, options);
  if (refusal) {
    return { ok: false, refused: refusal };
  }

  const canonicalToken = formatKeyToken(resolved.vk);
  if (!canonicalToken) {
    return { ok: false, refused: { reason: 'invalid-key', token: trimmed } };
  }

  const nextBindings = bindings.map((row) => ({ ...row }));
  let targetRow = nextBindings.find(
    (row) => row.output.toLowerCase() === targetSpec.output.toLowerCase()
  );
  if (!targetRow) {
    targetRow = { output: targetSpec.output, primary: null, secondary: null, extra_count: 0 };
    nextBindings.push(targetRow);
  }

  const oldTargetValue = slot === 'primary' ? targetRow.primary : targetRow.secondary;

  // No-op if the slot already holds this exact key.
  if (sameKey(oldTargetValue, canonicalToken)) {
    return { ok: true, patches: [], nextBindings };
  }

  // If the same action already holds this key in its OTHER slot, swap Primary <-> Secondary cleanly.
  const otherSameSlot: BindingSlot = slot === 'primary' ? 'secondary' : 'primary';
  if (sameKey(targetRow[otherSameSlot], canonicalToken)) {
    const nextPri = slot === 'primary' ? canonicalToken : oldTargetValue;
    const nextSec = slot === 'secondary' ? canonicalToken : oldTargetValue;
    const normalized = normalizeSlotOrder(nextPri, nextSec);
    targetRow.primary = normalized.primary;
    targetRow.secondary = normalized.secondary;
    return {
      ok: true,
      patches: [
        {
          kind: 'action_slots',
          action: targetSpec.output,
          primary: targetRow.primary,
          secondary: targetRow.secondary,
        },
      ],
      nextBindings,
    };
  }

  // Apply the new token to the target slot.
  if (slot === 'primary') {
    targetRow.primary = canonicalToken;
  } else if (!targetRow.primary) {
    // Secondary clicked on an unbound action: fill Primary cleanly so there is no empty slot 0.
    targetRow.primary = canonicalToken;
    targetRow.secondary = null;
  } else {
    targetRow.secondary = canonicalToken;
  }

  const patches: KeymapPatchInput[] = [
    {
      kind: 'action_slots',
      action: targetSpec.output,
      primary: targetRow.primary,
      secondary: targetRow.secondary,
    },
  ];

  // Auto-swap any conflicting gameplay action (skipping intentional linked pairs like Sprint/LS).
  let swapped: SwapNotice | undefined;
  for (const row of nextBindings) {
    if (row.output.toLowerCase() === targetSpec.output.toLowerCase()) continue;
    const otherSpec = ACTION_BY_LOWER.get(row.output.toLowerCase());
    if (otherSpec && targetSpec.linked && otherSpec.linked) continue;

    let conflictSlot: BindingSlot | null = null;
    if (sameKey(row.primary, canonicalToken)) conflictSlot = 'primary';
    else if (sameKey(row.secondary, canonicalToken)) conflictSlot = 'secondary';
    if (!conflictSlot) continue;

    const canPlacePrevious =
      oldTargetValue !== null &&
      !nextBindings.some((holder) => {
        if (holder.output.toLowerCase() === row.output.toLowerCase()) return false;
        const holderSpec = ACTION_BY_LOWER.get(holder.output.toLowerCase());
        if (otherSpec?.linked && holderSpec?.linked) return false;
        return sameKey(holder.primary, oldTargetValue) || sameKey(holder.secondary, oldTargetValue);
      });
    const replacementValue = canPlacePrevious ? oldTargetValue : null;

    const patchPrimary = conflictSlot === 'primary' ? replacementValue : row.primary;
    const patchSecondary = conflictSlot === 'secondary' ? replacementValue : row.secondary;
    const dedupSecondary =
      patchPrimary && patchSecondary && sameKey(patchPrimary, patchSecondary)
        ? null
        : patchSecondary;

    patches.push({
      kind: 'action_slots',
      action: otherSpec?.output ?? row.output,
      primary: patchPrimary,
      secondary: dedupSecondary,
    });

    const normalized = normalizeSlotOrder(patchPrimary, dedupSecondary);
    row.primary = normalized.primary;
    row.secondary = normalized.secondary;

    if (!swapped) {
      swapped = {
        targetAction: targetSpec.output,
        targetSlot: slot,
        otherAction: otherSpec?.output ?? row.output,
        otherSlot: conflictSlot,
        boundKey: canonicalToken,
        replacedWith: replacementValue,
      };
    }
  }

  return { ok: true, patches, nextBindings, swapped };
}

/**
 * Pure Keymap clear operation: removes Primary or Secondary slot (leaving `Action =` when last token clears).
 */
export function clearActionSlot(
  bindings: readonly ActionBindingSlots[],
  action: string,
  slot: BindingSlot
): ClearResult {
  const targetSpec = ACTION_BY_LOWER.get(action.trim().toLowerCase());
  const nextBindings = bindings.map((row) => ({ ...row }));
  if (!targetSpec) {
    return { patches: [], nextBindings };
  }

  const targetRow = nextBindings.find(
    (row) => row.output.toLowerCase() === targetSpec.output.toLowerCase()
  );
  if (!targetRow) {
    return {
      patches: [
        { kind: 'action_slots', action: targetSpec.output, primary: null, secondary: null },
      ],
      nextBindings,
    };
  }

  const patchPrimary = slot === 'primary' ? null : targetRow.primary;
  const patchSecondary = slot === 'secondary' ? null : targetRow.secondary;

  const normalized = normalizeSlotOrder(patchPrimary, patchSecondary);
  targetRow.primary = normalized.primary;
  targetRow.secondary = normalized.secondary;

  return {
    patches: [
      {
        kind: 'action_slots',
        action: targetSpec.output,
        primary: patchPrimary,
        secondary: patchSecondary,
      },
    ],
    nextBindings,
  };
}

export function parseSprintMode(raw: string | null | undefined): SprintModeValue {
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

export function aimSensitivityToPercent(raw: number | null | undefined): number {
  const val = raw !== null && raw !== undefined && Number.isFinite(raw) && raw > 0 ? raw : DEFAULT_AIM_SENSITIVITY;
  const pct = Math.round((val / DEFAULT_AIM_SENSITIVITY) * 100);
  return Math.max(AIM_SENSITIVITY_MIN_PERCENT, Math.min(AIM_SENSITIVITY_MAX_PERCENT, pct));
}

export function percentToAimSensitivity(percent: number): number {
  const clamped = Math.max(AIM_SENSITIVITY_MIN_PERCENT, Math.min(AIM_SENSITIVITY_MAX_PERCENT, percent));
  return Number(((clamped / 100) * DEFAULT_AIM_SENSITIVITY).toFixed(5));
}

export function wheelSensitivityToPercent(raw: number | null | undefined): number {
  const val = raw !== null && raw !== undefined && Number.isFinite(raw) && raw > 0 ? raw : DEFAULT_WHEEL_SENSITIVITY;
  const pct = Math.round((val / DEFAULT_WHEEL_SENSITIVITY) * 100);
  return Math.max(WHEEL_SENSITIVITY_MIN_PERCENT, Math.min(WHEEL_SENSITIVITY_MAX_PERCENT, pct));
}

export function percentToWheelSensitivity(percent: number): number {
  const clamped = Math.max(WHEEL_SENSITIVITY_MIN_PERCENT, Math.min(WHEEL_SENSITIVITY_MAX_PERCENT, percent));
  return Number(((clamped / 100) * DEFAULT_WHEEL_SENSITIVITY).toFixed(4));
}

export type KeymapSettingKey =
  | 'AimSensitivity'
  | 'Sensitivity'
  | 'InvertY'
  | 'MenuMouse'
  | 'NativeAim'
  | 'ProfileIndicator'
  | 'SprintMode'
  | 'PromptProfile'
  | 'InputMode';

function formatTrimmedDecimal(value: number, places: number): string {
  return value
    .toFixed(places)
    .replace(/(\.\d*?[1-9])0+$/, '$1')
    .replace(/\.0+$/, '');
}

export function buildSettingPatch(
  key: 'AimSensitivity' | 'Sensitivity',
  value: number
): KeymapPatchInput;
export function buildSettingPatch(
  key: 'InvertY' | 'MenuMouse' | 'NativeAim' | 'ProfileIndicator',
  value: boolean
): KeymapPatchInput;
export function buildSettingPatch(key: 'SprintMode', value: SprintModeValue): KeymapPatchInput;
export function buildSettingPatch(
  key: 'PromptProfile',
  value: PromptProfileValue
): KeymapPatchInput;
export function buildSettingPatch(
  key: 'InputMode',
  value: 'auto' | 'controller' | 'kbm'
): KeymapPatchInput;
export function buildSettingPatch(
  key: KeymapSettingKey,
  value: number | boolean | string
): KeymapPatchInput {
  if (key === 'AimSensitivity' && typeof value === 'number') {
    return { kind: 'setting', key, value: formatTrimmedDecimal(value, 5) };
  }
  if (key === 'Sensitivity' && typeof value === 'number') {
    return { kind: 'setting', key, value: formatTrimmedDecimal(value, 4) };
  }
  if (typeof value === 'boolean') {
    return { kind: 'setting', key, value: value ? 'on' : 'off' };
  }
  return { kind: 'setting', key, value: String(value) };
}

/** Builds a clean shipped-default `KeymapViewState` (used by Reset to Defaults in preview & tests). */
export function createResetKeymapState(keymapPath: string | null = null): KeymapViewState {
  const layout = parseLayout(SHIPPED_LAYOUT);
  return {
    keymapPath,
    exists: true,
    readOnly: false,
    promptProfile: 'auto',
    menuMouse: layout.menuMouse,
    sensitivity: DEFAULT_WHEEL_SENSITIVITY,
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

/** Applies patches locally to a `KeymapViewState` (for instant optimistic UI & browser preview mode). */
export function applyPatchesToKeymapView(
  prev: KeymapViewState,
  patches: readonly KeymapPatchInput[]
): KeymapViewState {
  let next: KeymapViewState = {
    ...prev,
    bindings: prev.bindings.map((b) => ({ ...b })),
    error: null,
    errorLine: null,
    errorLineText: null,
  };

  for (const patch of patches) {
    if (patch.kind === 'action_slots') {
      const idx = next.bindings.findIndex(
        (b) => b.output.toLowerCase() === patch.action.toLowerCase()
      );
      const norm = normalizeSlotOrder(patch.primary, patch.secondary);
      if (idx >= 0) {
        next.bindings[idx] = {
          ...next.bindings[idx],
          primary: norm.primary,
          secondary: norm.secondary,
        };
      } else {
        next.bindings.push({
          output: patch.action,
          primary: norm.primary,
          secondary: norm.secondary,
          extra_count: 0,
        });
      }
      continue;
    }

    const k = patch.key.toLowerCase();
    const v = patch.value.trim().toLowerCase();
    const boolVal = v === 'on' || v === '1' || v === 'true' || v === 'yes';
    if (k === 'aimsensitivity') {
      const trimmed = patch.value.trim();
      const parsed = trimmed === '' ? Number.NaN : Number(trimmed);
      if (Number.isFinite(parsed) && parsed >= AIM_SENSITIVITY_MIN && parsed <= AIM_SENSITIVITY_MAX) {
        next = { ...next, aimSensitivity: parsed };
      }
    } else if (k === 'sensitivity') {
      const trimmed = patch.value.trim();
      const parsed = trimmed === '' ? Number.NaN : Number(trimmed);
      if (Number.isFinite(parsed) && parsed >= SENSITIVITY_MIN && parsed <= SENSITIVITY_MAX) {
        next = { ...next, sensitivity: parsed };
      }
    } else if (k === 'inverty') {
      next = { ...next, invertY: boolVal };
    } else if (k === 'menumouse') {
      next = { ...next, menuMouse: boolVal };
    } else if (k === 'nativeaim') {
      next = { ...next, nativeAim: boolVal };
    } else if (k === 'profileindicator') {
      next = { ...next, profileIndicator: boolVal };
    } else if (k === 'sprintmode') {
      next = { ...next, sprintMode: parseSprintMode(patch.value) };
    } else if (k === 'promptprofile') {
      next = { ...next, promptProfile: parsePromptProfile(patch.value) };
    }
  }

  return next;
}
