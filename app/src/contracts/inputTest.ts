/**
 * The Controls tab's live "Press any button to test" strip (ADR 0007).
 *
 * The backend (`app/src-tauri/src/input_test.rs`) opens pads only while no Runtime runs, the
 * Deck is visible and this strip is on screen; it pauses and opens nothing while the game
 * runs. The UI pulls its state with `start_input_test`, `poll_input_test` and
 * `stop_input_test` (the Deck's bridge is invoke-only). Keyboard keys and mouse buttons are
 * read from the Deck's own window, so they never reach a game.
 *
 * Pad inputs arrive as the title's Xbox prompt names (`A`, `LB`, `LS Up`, `D-Pad Left`), so
 * a press lights every Controls Guide row with that prompt. PC presses are Keymap tokens and
 * light every row bound to that key.
 */
import {
  CANONICAL_ACTIONS,
  parseKeyToken,
  type ActionBindingSlots,
  type PlayStationShapeId,
} from './controls';
import type { ControlsStringKey } from './controlsStrings';
import type { InputFamily } from './inputDevice';
import {
  captureKeyEvent,
  captureMouseButtonEvent,
  captureWheelEvent,
  type KeyEventLike,
} from './keymapEditor';

/** One input that is down (Rust `input_test::InputTestPress`). */
export interface InputTestPress {
  family: string;
  input: string;
}

/** What the strip's commands return (Rust `input_test::InputTestStatus`). */
export interface InputTestStatus {
  state: string;
  backend: string;
  pads_open: boolean;
  held: InputTestPress[];
  pressed: InputTestPress[];
  pads: { family: string; name: string }[];
  hint: string | null;
}

export type InputTestState = 'stopped' | 'live' | 'paused_runtime_running';
export type InputTestHint = 'not_detected' | 'remote_desktop' | 'sdl_missing' | 'runtime_running';

/** An input the strip shows lit: a pad's Xbox prompt name, or a PC Keymap token. */
export interface LitInput {
  family: InputFamily;
  input: string;
  /** When it was last seen down (ms). */
  at: number;
}

export interface InputTestView {
  state: InputTestState;
  backend: string;
  hint: InputTestHint | null;
  pads: { family: string; name: string }[];
  lit: LitInput[];
}

/** Poll period while pads are live (about 30 reads a second). */
export const INPUT_TEST_LIVE_POLL_MS = 33;
/** Poll period while paused for a running game, or after a failed read. */
export const INPUT_TEST_PAUSED_POLL_MS = 1000;
/** A quick press stays lit this long after release, so a tap is seen. */
export const LIT_HOLD_MS = 600;

const STATES: readonly InputTestState[] = ['stopped', 'live', 'paused_runtime_running'];
const HINTS: readonly InputTestHint[] = ['not_detected', 'remote_desktop', 'sdl_missing', 'runtime_running'];

export function emptyInputTestView(): InputTestView {
  return { state: 'stopped', backend: 'none', hint: null, pads: [], lit: [] };
}

function padFamily(family: string): InputFamily {
  return family === 'playstation' ? 'playstation' : 'xbox';
}

/** Drops lit inputs older than [`LIT_HOLD_MS`]. */
export function pruneLit(view: InputTestView, now: number): InputTestView {
  const lit = view.lit.filter((l) => now - l.at < LIT_HOLD_MS);
  return lit.length === view.lit.length ? view : { ...view, lit };
}

/** The view after one backend status: held and new presses lit now, older ones fading. */
export function applyInputTestStatus(view: InputTestView, status: InputTestStatus, now: number): InputTestView {
  const state = (STATES as readonly string[]).includes(status.state) ? (status.state as InputTestState) : 'stopped';
  const hint = (HINTS as readonly string[]).includes(status.hint ?? '') ? (status.hint as InputTestHint) : null;
  const fresh: LitInput[] = [];
  if (state === 'live') {
    for (const p of [...status.held, ...status.pressed]) {
      const lit = { family: padFamily(p.family), input: p.input, at: now };
      if (!fresh.some((f) => f.family === lit.family && f.input === lit.input)) fresh.push(lit);
    }
  }
  const older = view.lit.filter(
    (l) =>
      now - l.at < LIT_HOLD_MS &&
      // A paused strip shows no pad as pressed: no pad is read while the game runs.
      (l.family === 'pc' || state === 'live') &&
      !fresh.some((f) => f.family === l.family && f.input === l.input)
  );
  // Nothing changed (an idle poll): the same view, so the tab does not re-render 30 times a second.
  if (
    fresh.length === 0 &&
    older.length === view.lit.length &&
    state === view.state &&
    status.backend === view.backend &&
    hint === view.hint &&
    samePads(status.pads, view.pads)
  ) {
    return view;
  }
  return { state, backend: status.backend, hint, pads: status.pads, lit: [...fresh, ...older] };
}

function samePads(a: InputTestView['pads'], b: InputTestView['pads']): boolean {
  return a.length === b.length && a.every((p, i) => p.family === b[i].family && p.name === b[i].name);
}

/** The strip stopped reading pads (tab hidden, Deck blurred, a key being picked). */
export function markInputTestStopped(view: InputTestView): InputTestView {
  return {
    state: 'stopped',
    backend: 'none',
    hint: null,
    pads: [],
    lit: view.lit.filter((l) => l.family === 'pc'),
  };
}

/** The view after a key or mouse button went down in the Deck's window. */
export function applyPcPress(view: InputTestView, token: string, now: number): InputTestView {
  const others = view.lit.filter((l) => !(l.family === 'pc' && l.input === token));
  return { ...view, lit: [{ family: 'pc', input: token, at: now }, ...others] };
}

/** The Keymap token of a key event, for display only (Escape shows as `Esc`; reserved keys show too). */
export function pcTokenFromKeyEvent(event: KeyEventLike): string | null {
  const captured = captureKeyEvent(event, { diagnosticsBuild: true });
  if (captured.kind === 'captured') return captured.token;
  if (captured.kind === 'cancel') return 'Esc';
  if (captured.kind === 'refused') return captured.token;
  return null;
}

/** The Keymap token of a mouse button. */
export function pcTokenFromMouseButton(button: number): string | null {
  const captured = captureMouseButtonEvent(button);
  return captured.kind === 'captured' ? captured.token : null;
}

/** The Keymap token of a wheel notch. */
export function pcTokenFromWheel(deltaY: number): string | null {
  const captured = captureWheelEvent(deltaY);
  return captured.kind === 'captured' ? captured.token : null;
}

function sameToken(a: string | null, b: string): boolean {
  if (!a) return false;
  if (a.trim().toLowerCase() === b.trim().toLowerCase()) return true;
  const vkA = parseKeyToken(a);
  const vkB = parseKeyToken(b);
  return vkA !== null && vkA === vkB;
}

/** The Controls Guide rows (lower-case outputs) the lit inputs light. */
export function litActionOutputs(lit: readonly LitInput[], bindings: readonly ActionBindingSlots[]): Set<string> {
  const out = new Set<string>();
  for (const l of lit) {
    if (l.family === 'pc') {
      for (const b of bindings) {
        if (sameToken(b.primary, l.input) || sameToken(b.secondary, l.input)) out.add(b.output.toLowerCase());
      }
    } else {
      for (const a of CANONICAL_ACTIONS) {
        if (a.xboxPrompt === l.input) out.add(a.output.toLowerCase());
      }
    }
  }
  return out;
}

/** A pad input's PlayStation shape and printable name, from the action table. */
export function playStationPromptFor(input: string): { shape: PlayStationShapeId; ascii: string } | null {
  const action = CANONICAL_ACTIONS.find((a) => a.xboxPrompt === input);
  return action ? { shape: action.psShape, ascii: action.psAscii } : null;
}

/** Names of the pad buttons no Controls Guide row has. */
export const EXTRA_PAD_INPUT_KEYS: Readonly<Record<string, ControlsStringKey>> = {
  Guide: 'controls.testStrip.input.guide',
  Touchpad: 'controls.testStrip.input.touchpad',
};

/** The hint line's string key. */
export function hintStringKey(hint: InputTestHint): ControlsStringKey {
  switch (hint) {
    case 'not_detected':
      return 'controls.testStrip.hint.notDetected';
    case 'remote_desktop':
      return 'controls.testStrip.hint.remoteDesktop';
    case 'sdl_missing':
      return 'controls.testStrip.hint.sdlMissing';
    case 'runtime_running':
      return 'controls.testStrip.paused';
  }
}

/**
 * ADR 0003 / 0007: the strip reads pads only while it is on screen, the Deck is visible and
 * in front, and no key is being picked for a binding (so it never fights a rebind).
 */
export function shouldRunInputTest(state: {
  enabled: boolean;
  documentHidden: boolean;
  windowFocused: boolean;
  capturing: boolean;
}): boolean {
  return state.enabled && !state.documentHidden && state.windowFocused && !state.capturing;
}

export interface InputTestLoopDeps {
  start: () => Promise<InputTestStatus | null>;
  poll: () => Promise<InputTestStatus | null>;
  stop: () => Promise<InputTestStatus | null>;
  onStatus: (status: InputTestStatus) => void;
}

/**
 * Starts, polls and stops the backend's strip. `setActive(false)` clears the timer and stops
 * the backend at once; a reply that comes back after that is never polled again (and a late
 * start is stopped again, so no pad stays open).
 */
export class InputTestLoop {
  private active = false;
  private generation = 0;
  private timer: ReturnType<typeof setTimeout> | null = null;

  constructor(private readonly deps: InputTestLoopDeps) {}

  setActive(next: boolean): void {
    if (next === this.active) return;
    this.active = next;
    this.generation += 1;
    this.clearTimer();
    if (next) {
      const generation = this.generation;
      void this.deps.start().then(
        (status) => this.handle(generation, status),
        () => this.handle(generation, null)
      );
    } else {
      void this.deps.stop().catch(() => null);
    }
  }

  dispose(): void {
    this.setActive(false);
  }

  private clearTimer(): void {
    if (this.timer !== null) {
      clearTimeout(this.timer);
      this.timer = null;
    }
  }

  private handle(generation: number, status: InputTestStatus | null): void {
    if (generation !== this.generation || !this.active) {
      // Stopped meanwhile: whatever this late answer opened is closed again.
      if (!this.active && status && status.state !== 'stopped') {
        void this.deps.stop().catch(() => null);
      }
      return;
    }
    if (status) this.deps.onStatus(status);
    // Still on screen but the backend is not running the strip (a stop that overtook this
    // start, the Deck's blur, the stale-poll watchdog, a failed call): start it again, slowly.
    const restart = status === null || status.state === 'stopped';
    const wait = status?.state === 'live' ? INPUT_TEST_LIVE_POLL_MS : INPUT_TEST_PAUSED_POLL_MS;
    this.timer = setTimeout(() => {
      this.timer = null;
      const call = restart ? this.deps.start : this.deps.poll;
      void call().then(
        (next) => this.handle(generation, next),
        () => this.handle(generation, null)
      );
    }, wait);
  }
}
