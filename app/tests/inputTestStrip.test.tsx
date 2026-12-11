/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { ControlsTab, type ControlsTabProps } from '../src/components/ControlsTab';
import { createDefaultKeymapViewState, type KeymapViewState } from '../src/contracts/controls';
import { CONTROLS_STRINGS, tControls } from '../src/contracts/controlsStrings';
import {
  INPUT_TEST_LIVE_POLL_MS,
  INPUT_TEST_PAUSED_POLL_MS,
  LIT_HOLD_MS,
  InputTestLoop,
  applyInputTestStatus,
  applyPcPress,
  emptyInputTestView,
  litActionOutputs,
  markInputTestStopped,
  pcTokenFromKeyEvent,
  pruneLit,
  shouldRunInputTest,
  type InputTestStatus,
  type InputTestView,
} from '../src/contracts/inputTest';
import { pollInputTest, startInputTest, stopInputTest } from '../src/services/tauriBridge';
import controlsTabSource from '../src/components/ControlsTab.tsx?raw';
import appSource from '../src/App.tsx?raw';
import statusFixture from './fixtures/ipc/InputTestStatus.json';

const noop = () => {};
const T0 = 1_000_000;

function status(over: Partial<InputTestStatus> = {}): InputTestStatus {
  return {
    state: 'live',
    backend: 'sdl3',
    pads_open: true,
    held: [],
    pressed: [],
    pads: [{ family: 'playstation', name: 'PlayStation controller' }],
    hint: null,
    ...over,
  };
}

function viewFrom(s: InputTestStatus, now = T0): InputTestView {
  return applyInputTestStatus(emptyInputTestView(), s, now);
}

function renderTab(view: InputTestView, over: Partial<ControlsTabProps> = {}, keymap: Partial<KeymapViewState> = {}): string {
  const props: ControlsTabProps = {
    keymapState: { ...createDefaultKeymapViewState(), ...keymap },
    onSelectPromptProfile: noop,
    initialInputTestView: view,
    ...over,
  };
  return renderToStaticMarkup(createElement(ControlsTab, props));
}

/** The `<tr>` of one Controls Guide row. */
function row(html: string, action: string): string {
  const m = html.match(new RegExp(`<tr[^>]*data-action="${action}"[^>]*>`));
  expect(m, `row ${action}`).not.toBeNull();
  return m![0];
}

/** The test strip's markup only. */
function strip(html: string): string {
  const start = html.indexOf('data-slot="input-test-strip"');
  expect(start).toBeGreaterThan(-1);
  const end = html.indexOf('</div></div>', start);
  return html.slice(start, end > start ? end : undefined);
}

describe('Live test strip: presses light the strip and the matching Controls Guide rows', () => {
  it('a PlayStation Cross press shows the vector glyph and lights the Confirm (A) row', () => {
    const view = viewFrom(status({ held: [{ family: 'playstation', input: 'A' }], pressed: [{ family: 'playstation', input: 'A' }] }));
    const html = renderTab(view, {}, { promptProfile: 'playstation' });
    const s = strip(html);
    expect(s).toContain('aria-label="PlayStation Cross"');
    expect(s).toContain('data-test-input="A"');
    expect(s).toContain('data-test-family="playstation"');
    expect(row(html, 'A')).toContain('data-test-lit="true"');
    expect(row(html, 'B')).not.toContain('data-test-lit');
  });

  it('a PlayStation stick push and L3 light Move Up, and both linked L3 rows (Sprint and LS)', () => {
    const view = viewFrom(
      status({
        held: [
          { family: 'playstation', input: 'LS Up' },
          { family: 'playstation', input: 'LS' },
        ],
      })
    );
    const html = renderTab(view, {}, { promptProfile: 'playstation' });
    expect(strip(html)).toContain('aria-label="PlayStation Left Stick Up"');
    expect(strip(html)).toContain('aria-label="PlayStation L3"');
    expect(row(html, 'MoveUp')).toContain('data-test-lit="true"');
    expect(row(html, 'Sprint')).toContain('data-test-lit="true"');
    expect(row(html, 'LS')).toContain('data-test-lit="true"');
    expect(row(html, 'MoveDown')).not.toContain('data-test-lit');
  });

  it('an Xbox RB press shows the Xbox name and lights the RB row', () => {
    const view = viewFrom(status({ backend: 'raw_input+xinput', pads_open: false, held: [{ family: 'xbox', input: 'RB' }] }));
    const html = renderTab(view, {}, { promptProfile: 'xbox' });
    const s = strip(html);
    expect(s).toContain('data-test-family="xbox"');
    expect(s).toMatch(/dir="ltr"[^>]*>RB</);
    expect(s).not.toContain('aria-label="PlayStation');
    expect(row(html, 'RB')).toContain('data-test-lit="true"');
  });

  it('a PC key and a mouse button light the strip and the actions bound to them', () => {
    let view = applyPcPress(emptyInputTestView(), 'Space', T0);
    view = applyPcPress(view, 'Mouse1', T0);
    const html = renderTab(view, {}, { promptProfile: 'pc' });
    const s = strip(html);
    expect(s).toContain('data-test-family="pc"');
    expect(s).toContain('data-test-input="Space"');
    expect(s).toContain('data-test-input="Mouse1"');
    expect(s).toContain('Left click');
    // Shipped layout: A = Enter, Space; RT = Mouse1.
    expect(row(html, 'A')).toContain('data-test-lit="true"');
    expect(row(html, 'RT')).toContain('data-test-lit="true"');
    expect(row(html, 'B')).not.toContain('data-test-lit');
  });

  it('maps pad inputs by Xbox prompt and PC tokens by the live Keymap (case-insensitive)', () => {
    const bindings = createDefaultKeymapViewState().bindings;
    const lit = (view: InputTestView) => [...litActionOutputs(view.lit, bindings)].sort();
    expect(lit(viewFrom(status({ held: [{ family: 'xbox', input: 'D-Pad Left' }] })))).toEqual(['dpadleft']);
    expect(lit(viewFrom(status({ held: [{ family: 'playstation', input: 'Guide' }] })))).toEqual([]);
    expect(lit(applyPcPress(emptyInputTestView(), 'space', T0))).toEqual(['a']);
    expect(lit(applyPcPress(emptyInputTestView(), 'F9', T0))).toEqual([]);
  });

  it('keeps a quick press lit for a moment after release, then lets it fade', () => {
    let view = viewFrom(status({ pressed: [{ family: 'playstation', input: 'Y' }] }), T0);
    view = applyInputTestStatus(view, status(), T0 + 100);
    expect(view.lit.map((l) => l.input)).toEqual(['Y']);
    view = applyInputTestStatus(view, status(), T0 + LIT_HOLD_MS + 1);
    expect(view.lit).toEqual([]);
    const pc = pruneLit(applyPcPress(emptyInputTestView(), 'W', T0), T0 + LIT_HOLD_MS + 1);
    expect(pc.lit).toEqual([]);
  });

  it('reads key, mouse and wheel tokens without claiming Escape or reserved keys for anything', () => {
    expect(pcTokenFromKeyEvent({ code: 'KeyW', key: 'w' })).toBe('W');
    expect(pcTokenFromKeyEvent({ code: 'Space', key: ' ' })).toBe('Space');
    expect(pcTokenFromKeyEvent({ code: 'Escape', key: 'Escape' })).toBe('Esc');
    expect(pcTokenFromKeyEvent({ code: 'F10', key: 'F10' })).toBe('F10');
    expect(pcTokenFromKeyEvent({ code: '', key: 'Dead' })).toBeNull();
  });
});

describe('Live test strip: paused, hints, and Arabic', () => {
  it('shows the calm paused notice and the active device from live status while the game runs', () => {
    const view = viewFrom(status({ state: 'paused_runtime_running', backend: 'none', pads_open: false, pads: [], hint: 'runtime_running' }));
    const html = renderTab(view, { detectedFamily: 'playstation' });
    const s = strip(html);
    expect(s).toContain('data-test-state="paused_runtime_running"');
    expect(s).toContain('Paused while game is running — active device shown from live status');
    expect(s).toContain('Active device: PlayStation');
    expect(s).not.toContain('data-test-family="playstation"');
  });

  it('a pad press that arrives with a paused status is dropped (no lit pad while the game runs)', () => {
    let view = viewFrom(status({ held: [{ family: 'playstation', input: 'A' }] }));
    view = applyInputTestStatus(view, status({ state: 'paused_runtime_running', held: [], hint: 'runtime_running' }), T0 + 10);
    expect(view.lit.filter((l) => l.family !== 'pc')).toEqual([]);
  });

  it.each([
    ['sdl_missing', 'Copy SDL3.dll beside NoHitch to test PlayStation pads'],
    ['not_detected', 'No controller detected'],
    ['remote_desktop', 'Remote Desktop'],
  ])('shows the one-line %s hint', (hint, text) => {
    const html = renderTab(viewFrom(status({ hint, pads: [] })));
    const s = strip(html);
    expect(s).toContain(`data-test-hint="${hint}"`);
    expect(s).toContain(text);
  });

  it('says the test is off while a key is being picked for a binding', () => {
    const html = renderTab(viewFrom(status()), { initialCapture: { action: 'A', slot: 'primary' } }, { promptProfile: 'pc' });
    expect(strip(html)).toContain(tControls('en', 'controls.testStrip.captureOff'));
  });

  it('renders the strip right to left in Arabic with translated notice and hint', () => {
    const paused = renderTab(
      viewFrom(status({ state: 'paused_runtime_running', backend: 'none', pads: [], hint: 'runtime_running' })),
      { locale: 'ar', detectedFamily: 'xbox' }
    );
    expect(paused).toContain('dir="rtl"');
    expect(strip(paused)).toContain(CONTROLS_STRINGS.ar['controls.testStrip.paused']);
    expect(strip(paused)).toContain('إكس بوكس');
    const missing = renderTab(viewFrom(status({ hint: 'sdl_missing', pads: [] })), { locale: 'ar' });
    expect(strip(missing)).toContain(CONTROLS_STRINGS.ar['controls.testStrip.hint.sdlMissing']);
    expect(strip(missing)).toContain(CONTROLS_STRINGS.ar['controls.testStrip.title']);
  });

  it('renders localized Arabic labels for PlayStation chips without hard dir="ltr"', () => {
    const view = viewFrom(
      status({
        held: [
          { family: 'playstation', input: 'A' },
          { family: 'playstation', input: 'B' },
        ],
      })
    );
    const html = renderTab(view, { locale: 'ar' }, { promptProfile: 'playstation' });
    const s = strip(html);
    expect(s).toContain('aria-label="بلايستيشن علامة \u2066X\u2069"');
    expect(s).toContain('aria-label="بلايستيشن الدائرة"');
    expect(s).toContain('<span class="kd-controls-test-name">علامة \u2066X\u2069</span>');
    expect(s).toContain('<span class="kd-controls-test-name">الدائرة</span>');
    expect(s).not.toContain('>Cross<');
    expect(s).not.toContain('>Circle<');
    expect(s).not.toMatch(/class="kd-controls-test-name"[^>]*dir="ltr"/);
  });

  it('every new strip string exists in English and Arabic', () => {
    const keys = Object.keys(CONTROLS_STRINGS.en).filter((k) => k.startsWith('controls.testStrip.'));
    expect(keys.length).toBeGreaterThanOrEqual(10);
    for (const key of keys) {
      expect((CONTROLS_STRINGS.ar as Record<string, string>)[key], key).toBeTruthy();
    }
  });
});

describe('Live test strip: polling lifecycle', () => {
  afterEach(() => {
    vi.useRealTimers();
    vi.unstubAllGlobals();
  });

  it('runs only while enabled, visible, focused and not capturing a key', () => {
    const ok = { enabled: true, documentHidden: false, windowFocused: true, capturing: false };
    expect(shouldRunInputTest(ok)).toBe(true);
    expect(shouldRunInputTest({ ...ok, enabled: false })).toBe(false);
    expect(shouldRunInputTest({ ...ok, documentHidden: true })).toBe(false);
    expect(shouldRunInputTest({ ...ok, windowFocused: false })).toBe(false);
    expect(shouldRunInputTest({ ...ok, capturing: true })).toBe(false);
  });

  function harness(reply: () => InputTestStatus | null) {
    vi.useFakeTimers();
    const calls: string[] = [];
    const seen: InputTestStatus[] = [];
    const loop = new InputTestLoop({
      start: async () => {
        calls.push('start');
        return reply();
      },
      poll: async () => {
        calls.push('poll');
        return reply();
      },
      stop: async () => {
        calls.push('stop');
        return null;
      },
      onStatus: (s) => seen.push(s),
    });
    return { loop, calls, seen };
  }

  it('starts, polls fast while live, and stops at once when it should no longer run', async () => {
    const { loop, calls, seen } = harness(() => status());
    loop.setActive(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual(['start']);
    expect(seen).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(INPUT_TEST_LIVE_POLL_MS * 3);
    expect(calls.filter((c) => c === 'poll').length).toBe(3);

    loop.setActive(false); // tab left, window hidden or a key capture began
    await vi.advanceTimersByTimeAsync(0);
    expect(calls.at(-1)).toBe('stop');
    const after = calls.length;
    await vi.advanceTimersByTimeAsync(INPUT_TEST_PAUSED_POLL_MS * 3);
    expect(calls.length).toBe(after);
  });

  it('polls once a second while paused for a running game', async () => {
    const { loop, calls } = harness(() => status({ state: 'paused_runtime_running', hint: 'runtime_running' }));
    loop.setActive(true);
    await vi.advanceTimersByTimeAsync(INPUT_TEST_PAUSED_POLL_MS - 1);
    expect(calls.filter((c) => c === 'poll').length).toBe(0);
    await vi.advanceTimersByTimeAsync(1);
    expect(calls.filter((c) => c === 'poll').length).toBe(1);
    loop.dispose();
  });

  it('a start answered after the strip stopped is closed again and never polled', async () => {
    vi.useFakeTimers();
    const calls: string[] = [];
    let answerStart: (s: InputTestStatus) => void = () => {};
    const loop = new InputTestLoop({
      start: () => {
        calls.push('start');
        return new Promise((resolve) => {
          answerStart = resolve;
        });
      },
      poll: async () => {
        calls.push('poll');
        return status();
      },
      stop: async () => {
        calls.push('stop');
        return null;
      },
      onStatus: noop,
    });
    loop.setActive(true);
    loop.setActive(false);
    answerStart(status());
    await vi.advanceTimersByTimeAsync(INPUT_TEST_LIVE_POLL_MS * 5);
    expect(calls).toEqual(['start', 'stop', 'stop']);
  });

  it('an active strip whose backend says stopped (or fails) starts again at the slow cadence, never hot-loops', async () => {
    let answer: InputTestStatus | null = status({ state: 'stopped', backend: 'none' });
    const { loop, calls } = harness(() => answer);
    loop.setActive(true);
    await vi.advanceTimersByTimeAsync(0);
    expect(calls).toEqual(['start']);
    await vi.advanceTimersByTimeAsync(INPUT_TEST_PAUSED_POLL_MS - 1);
    expect(calls).toEqual(['start']);
    await vi.advanceTimersByTimeAsync(1);
    expect(calls).toEqual(['start', 'start']);
    answer = null; // a failed call
    await vi.advanceTimersByTimeAsync(INPUT_TEST_PAUSED_POLL_MS);
    expect(calls).toEqual(['start', 'start', 'start']);
    answer = status();
    await vi.advanceTimersByTimeAsync(INPUT_TEST_PAUSED_POLL_MS + INPUT_TEST_LIVE_POLL_MS);
    expect(calls.slice(3)).toEqual(['start', 'poll']);
    loop.dispose();
  });

  it('a strip that stops showing says so (no live lamp while nothing is read)', () => {
    const live = viewFrom(status({ held: [{ family: 'playstation', input: 'A' }] }));
    const withKey = applyPcPress(live, 'W', T0);
    const stopped = markInputTestStopped(withKey);
    expect(stopped.state).toBe('stopped');
    expect(stopped.hint).toBeNull();
    expect(stopped.lit.map((l) => l.family)).toEqual(['pc']);
    expect(controlsTabSource).toContain('setTestView((prev) => markInputTestStopped(prev))');
  });

  it('an idle poll that changes nothing keeps the same view (no 30 Hz re-render of the tab)', () => {
    const idle = viewFrom(status());
    expect(applyInputTestStatus(idle, status(), T0 + 33)).toBe(idle);
    expect(applyInputTestStatus(idle, status({ hint: 'not_detected' }), T0 + 66)).not.toBe(idle);
  });

  it('the Controls tab stops the strip when it unmounts (tab left) and the App enables it only on desktop', () => {
    expect(controlsTabSource).toMatch(/return \(\) => \{\s*loop\.dispose\(\);/);
    expect(controlsTabSource).toContain("document.addEventListener('visibilitychange'");
    expect(controlsTabSource).toContain("window.addEventListener('blur'");
    expect(controlsTabSource).toContain('capturing: capturing !== null');
    expect(appSource).toContain('liveInputTest={isLiveDesktop}');
  });

  it('the PC key listeners never block or swallow input', () => {
    const listeners = controlsTabSource.slice(controlsTabSource.indexOf('// Live test strip: keyboard and mouse'));
    const block = listeners.slice(0, listeners.indexOf('}, ['));
    expect(block).toContain('passive: true');
    expect(block).not.toContain('preventDefault');
    expect(block).not.toContain('stopPropagation');
  });

  it('bridges start, poll and stop to the backend with the exact status shape', async () => {
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === 'start_input_test' || cmd === 'poll_input_test' || cmd === 'stop_input_test') return statusFixture;
      throw new Error(`unexpected ${cmd}`);
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    expect((await startInputTest())?.held[0]).toEqual({ family: 'playstation', input: 'A' });
    expect((await pollInputTest())?.state).toBe('live');
    expect((await stopInputTest())?.hint).toBe('sdl_missing');
    expect(invoke.mock.calls.map((c) => c[0])).toEqual(['start_input_test', 'poll_input_test', 'stop_input_test']);
  });
});
