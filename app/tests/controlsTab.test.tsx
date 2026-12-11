/// <reference types="vite/client" />
import { createElement, isValidElement, type ReactElement, type ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterAll, afterEach, describe, expect, it, vi } from 'vitest';
import { App, pollInputDeviceState, resetKeymapAndRefreshInputMode } from '../src/App';
import { ControlsTab, type ControlsTabProps } from '../src/components/ControlsTab';
import { DeviceBadge } from '../src/components/DeviceBadge';
import { PlayStationGlyph } from '../src/components/PlayStationGlyph';
import {
  CANONICAL_ACTIONS,
  createDefaultKeymapViewState,
  type KeymapViewState,
} from '../src/contracts/controls';
import {
  CONTROLS_STRINGS,
  QUICK_GUIDE_CONTROLS_CARD,
  getQuickGuideControlsCard,
  tControls,
} from '../src/contracts/controlsStrings';
import {
  describeDeviceBadge,
  resolveDetectedInputFamily,
  type InputDevices,
} from '../src/contracts/inputDevice';
import { readKeymapState, writePromptProfile } from '../src/services/tauriBridge';
import appSource from '../src/App.tsx?raw';
import deckCss from '../src/styles/deck.css?raw';
import keymapStateFixture from './fixtures/ipc/KeymapState.json';
import inputNoFramesFixture from './fixtures/runtime/telemetry-input-no-frames.json';
import probeFixture from './fixtures/ipc/InputDevices.json';

const noop = () => {};

function renderTab(over: Partial<ControlsTabProps> = {}): string {
  const props: ControlsTabProps = {
    keymapState: createDefaultKeymapViewState(),
    onSelectPromptProfile: noop,
    ...over,
  };
  return renderToStaticMarkup(createElement(ControlsTab, props));
}

describe('ControlsTab: grouped Controls Guide and Prompt Profile switcher', () => {
  it('renders Movement, Camera / Aim, Actions, and Menus / Map groups with Xbox reference column', () => {
    const html = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
    });

    expect(html).toContain('Movement');
    expect(html).toContain('Camera / Aim');
    expect(html).toContain('Actions');
    expect(html).toContain('Menus / Map');
    expect(html).toContain('Original game prompt (Xbox)');
    expect(html).toContain('PC Keyboard &amp; Mouse');
    // Xbox reference badges beside PC bindings
    expect(html).toContain('data-action="MoveUp"');
    expect(html).toContain('data-action="A"');
    expect(html).toContain('data-action="RT"');
    expect(html).toContain('Left click');
    expect(html).toContain('Right click');
    // Primary + Secondary slot hooks ready for Ticket 05
    expect(html).toContain('data-slot="primary"');
    expect(html).toContain('data-slot="secondary"');
    // Test strip slot ready for Ticket 06
    expect(html).toContain('data-slot="input-test-strip"');
  });

  it('renders PlayStation custom inline SVG vector glyphs with aria-labels and zero <text> inside SVGs', () => {
    const html = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'playstation' },
    });

    // Every PlayStation SVG shape renders with role="img" and an accessible aria-label, and never uses <text>
    const svgs = html.match(/<svg[\s\S]*?<\/svg>/g) ?? [];
    expect(svgs.length).toBeGreaterThanOrEqual(15);
    for (const svg of svgs) {
      expect(svg).not.toMatch(/<text\b/i);
    }

    expect(html).toContain('aria-label="PlayStation Cross"');
    expect(html).toContain('aria-label="PlayStation Circle"');
    expect(html).toContain('aria-label="PlayStation Square"');
    expect(html).toContain('aria-label="PlayStation Triangle"');
    expect(html).toContain('aria-label="PlayStation L1"');
    expect(html).toContain('aria-label="PlayStation R1"');
    expect(html).toContain('aria-label="PlayStation L2"');
    expect(html).toContain('aria-label="PlayStation R2"');
    expect(html).toContain('aria-label="PlayStation L3"');
    expect(html).toContain('aria-label="PlayStation R3"');
    expect(html).toContain('aria-label="PlayStation Create"');
    expect(html).toContain('aria-label="PlayStation Options"');
    expect(html).toContain('aria-label="PlayStation D-Pad Up"');

    // Direct glyph smoke check for all canonical PlayStation shape ids
    const uniqueShapes = new Set(CANONICAL_ACTIONS.map((a) => a.psShape));
    for (const shape of uniqueShapes) {
      const glyphHtml = renderToStaticMarkup(
        createElement(PlayStationGlyph, { shape, label: `PlayStation ${shape}` })
      );
      expect(glyphHtml, shape).toContain('<svg');
      expect(glyphHtml, shape).toContain('role="img"');
      expect(glyphHtml, shape).not.toMatch(/<text\b/i);
    }
  });

  it('hides optional keyboard-look rows by default and reveals them as unbound when toggled on', () => {
    const hidden = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
      initialShowOptionalLook: false,
    });
    expect(hidden).toContain('Optional keyboard look');
    expect(hidden).toContain('aria-checked="false"');
    expect(hidden).not.toContain('data-action="LookUp"');
    expect(hidden).not.toContain('data-action="LookDown"');
    expect(hidden).not.toContain('data-action="LookLeft"');
    expect(hidden).not.toContain('data-action="LookRight"');

    const shown = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
      initialShowOptionalLook: true,
    });
    expect(shown).toContain('aria-checked="true"');
    expect(shown).toContain('data-action="LookUp"');
    expect(shown).toContain('data-action="LookDown"');
    expect(shown).toContain('data-action="LookLeft"');
    expect(shown).toContain('data-action="LookRight"');
    expect(shown).toContain('Unbound');
  });

  it('shows Prompt Profile switcher with lock state and one-click Return to Auto button', () => {
    const autoHtml = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'auto' },
      detectedFamily: 'playstation',
    });
    expect(autoHtml).toMatch(/aria-pressed="true"[^>]*>Auto</);
    expect(autoHtml).not.toContain('Return to Auto');
    // Auto with detectedFamily='playstation' renders PlayStation column
    expect(autoHtml).toContain('aria-label="PlayStation Cross"');

    const lockedHtml = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'xbox' },
    });
    expect(lockedHtml).toMatch(/aria-pressed="true"[^>]*>Xbox</);
    expect(lockedHtml).toContain('Return to Auto');
  });

  it('shows a broken-line diagnostic banner naming the exact line while keeping last good bindings', () => {
    const base = createDefaultKeymapViewState();
    const brokenState: KeymapViewState = {
      ...base,
      promptProfile: 'pc',
      errorLine: 7,
      errorLineText: 'BadAction = ???',
      error: 'Keymap line 7 is invalid: BadAction = ???',
    };
    const html = renderTab({ keymapState: brokenState });
    expect(html).toContain('role="alert"');
    expect(html).toContain('7');
    expect(html).toContain('BadAction = ???');
    expect(html).toContain('Last valid bindings');
    // Last good bindings are still visible on screen
    expect(html).toContain('Left click');
    expect(html).toContain('Enter');
  });

  it('marks Prompt Profile switcher disabled with path notice when LARP_MNK_BINDINGS override is read-only', () => {
    const html = renderTab({
      keymapState: {
        ...createDefaultKeymapViewState(),
        readOnly: true,
        keymapPath: 'D:\\Custom\\bindings.ini',
      },
    });
    expect(html).toContain('D:\\Custom\\bindings.ini');
    expect(html).toContain('disabled=""');
  });

  it('renders custom bindings including 0xNN decoding and extra-token badge (+N)', () => {
    const base = createDefaultKeymapViewState();
    const bindings = base.bindings.map((b) =>
      b.output === 'A'
        ? { output: 'A', primary: '0xBA', secondary: 'Space', extra_count: 2 }
        : b
    );
    const html = renderTab({
      keymapState: { ...base, promptProfile: 'pc', bindings },
    });
    expect(html).toContain(';');
    expect(html).toContain('Space');
    expect(html).toContain('+2');
  });

  it('renders custom testStripSlot when provided (Ticket 06 integration seam)', () => {
    const html = renderTab({
      testStripSlot: createElement('div', { 'data-testid': 'live-strip' }, 'Press any button to test'),
    });
    expect(html).toContain('Press any button to test');
  });

  it('gives every row a screen-reader aria-label naming action, Xbox prompt, and active binding', () => {
    const html = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'playstation' },
    });
    expect(html).toMatch(/aria-label="[^"]*Confirm[^"]*Xbox[^"]*PlayStation Cross[^"]*"/);
  });
});

describe('ControlsTab: Arabic RTL localization, logical CSS, and Quick Guide card contract', () => {
  it('has 100% key parity between EN and AR dictionaries and covers every canonical action i18n key', () => {
    const enKeys = Object.keys(CONTROLS_STRINGS.en).sort();
    const arKeys = Object.keys(CONTROLS_STRINGS.ar).sort();
    expect(arKeys).toEqual(enKeys);
    for (const action of CANONICAL_ACTIONS) {
      expect(CONTROLS_STRINGS.en[action.i18nKey as keyof typeof CONTROLS_STRINGS.en]).toBeTruthy();
      expect(CONTROLS_STRINGS.ar[action.i18nKey as keyof typeof CONTROLS_STRINGS.ar]).toBeTruthy();
    }
    expect(tControls('en', 'quickGuide.controls.title')).toBeTruthy();
    expect(tControls('ar', 'quickGuide.controls.title')).toBeTruthy();
  });

  it('renders full Arabic RTL layout (dir="rtl") with translated groups, actions, and PlayStation aria-labels', () => {
    const html = renderTab({
      locale: 'ar',
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'playstation' },
    });
    expect(html).toContain('dir="rtl"');
    expect(html).toContain('lang="ar"');
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.group.movement']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.group.camera']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.group.actions']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.group.menus']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.optionalLook.label']);
    expect(html).toContain(`aria-label="${CONTROLS_STRINGS.ar['controls.ps.cross']}"`);
    // Visible PlayStation label text in Arabic must be localized (never English "Cross"/"Circle"/"L Stick Up").
    expect(html).toContain('<span class="kd-controls-ps-name">علامة \u2066X\u2069</span>');
    expect(html).toContain('<span class="kd-controls-ps-name">الدائرة</span>');
    expect(html).not.toContain('<span class="kd-controls-ps-name">Cross</span>');
    expect(html).not.toContain('<span class="kd-controls-ps-name">Circle</span>');
  });

  it('uses logical CSS properties for all .kd-controls-* rules so RTL mirrors cleanly', () => {
    const marker = '/* Controls tab & Controls Guide';
    const start = deckCss.indexOf(marker);
    expect(start, 'Controls CSS section in deck.css').toBeGreaterThan(-1);
    const controlsCss = deckCss.slice(start);
    expect(controlsCss).not.toMatch(/\b(margin|padding|border)-(left|right)\b/);
    expect(controlsCss).not.toMatch(/text-align\s*:\s*(left|right)\b/);
  });

  it('exports a ready-to-drop-in Quick Guide Controls card contract (EN + AR)', () => {
    expect(QUICK_GUIDE_CONTROLS_CARD.id).toBe('controls');
    expect(QUICK_GUIDE_CONTROLS_CARD.tab).toBe('controls');
    expect(QUICK_GUIDE_CONTROLS_CARD.titleKey).toBe('quickGuide.controls.title');
    expect(QUICK_GUIDE_CONTROLS_CARD.summaryKey).toBe('quickGuide.controls.summary');
    expect(QUICK_GUIDE_CONTROLS_CARD.ctaKey).toBe('quickGuide.controls.cta');

    const enCard = getQuickGuideControlsCard('en');
    const arCard = getQuickGuideControlsCard('ar');
    expect(enCard.title).toMatch(/Controls/i);
    expect(enCard.highlights.length).toBeGreaterThanOrEqual(2);
    expect(arCard.title).not.toBe(enCard.title);
    expect(arCard.highlights.length).toBe(enCard.highlights.length);
  });
});

describe('App left rail & Tauri IPC bridge for Controls tab', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  afterAll(() => {
    vi.unstubAllGlobals();
  });

  it('shows the Controls tab in the Control Deck left rail and wires the Device Badge button on the main deck', () => {
    vi.stubGlobal('window', {
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      localStorage: { getItem: () => null, setItem() {} },
    });
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toMatch(/class="kd-rail-label">Controls</);
    expect(html).toMatch(/<button[^>]*aria-label="Input device:[^"]*Open the Controls tab"/);
  });

  it('clicking the Device Badge opens the Controls tab and live detected device updates Auto mode in ControlsTab', async () => {
    // 1. Clicking the DeviceBadge button invokes onOpenControls to navigate to the Controls tab.
    let activeTab: 'deck' | 'controls' = 'deck';
    const badgeTree = DeviceBadge({
      badge: describeDeviceBadge({ probe: probeFixture as InputDevices }),
      onOpenControls: () => {
        activeTab = 'controls';
      },
    });
    const findButton = (node: ReactNode): ReactElement<{ onClick?: () => void; 'aria-label'?: string }> | null => {
      if (!isValidElement(node)) return null;
      if (node.type === 'button') return node as ReactElement<{ onClick?: () => void; 'aria-label'?: string }>;
      const children = (node.props as { children?: ReactNode }).children;
      if (Array.isArray(children)) {
        for (const child of children) {
          const found = findButton(child);
          if (found) return found;
        }
      } else {
        return findButton(children);
      }
      return null;
    };
    const button = findButton(badgeTree);
    expect(button).not.toBeNull();
    expect(button?.props['aria-label']).toContain('Open the Controls tab');
    button?.props.onClick?.();
    expect(activeTab).toBe('controls');
    expect(appSource).toContain("<DeviceBadge badge={deviceBadge} onOpenControls={() => setActiveTab('controls')} />");
    expect(appSource).toContain('detectedFamily={detectedInputFamily ?? undefined}');

    // 2. Live Runtime telemetry (including when PromptProfile is locked) and local probe fallback
    //    both produce the live detected device family via pollInputDeviceState().
    let mode: 'ps-runtime' | 'xbox-runtime-locked' | 'pc-runtime' | 'probe-fallback' = 'ps-runtime';
    const invoke = vi.fn(async (cmd: string) => {
      if (cmd === 'read_live_telemetry') {
        if (mode === 'probe-fallback') {
          return { connected: false, fresh: false, payload: null };
        }
        const activeFamily =
          mode === 'ps-runtime' ? 'playstation' : mode === 'xbox-runtime-locked' ? 'xbox' : 'pc';
        const promptProfile = mode === 'xbox-runtime-locked' ? 'pc' : 'auto';
        return {
          connected: true,
          fresh: true,
          payload: {
            ...inputNoFramesFixture,
            input: {
              ...inputNoFramesFixture.input,
              active_family: activeFamily,
              prompt_profile: promptProfile,
            },
          },
        };
      }
      if (cmd === 'list_input_devices') {
        return probeFixture;
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });
    vi.stubGlobal('window', {
      __TAURI_INTERNALS__: { invoke },
      matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
      localStorage: { getItem: () => null, setItem() {} },
    });

    // Runtime reports PlayStation -> Auto mode in ControlsTab resolves to PlayStation glyphs.
    const psPoll = await pollInputDeviceState();
    expect(psPoll.detectedFamily).toBe('playstation');
    const psAppHtml = renderToStaticMarkup(
      createElement(App, { initialTab: activeTab, initialDetectedFamily: psPoll.detectedFamily })
    );
    expect(psAppHtml).toContain('aria-label="PlayStation Cross"');
    expect(psAppHtml).toMatch(/aria-pressed="true"[^>]*>Auto</);

    // Runtime reports Xbox (even while locked to PC) -> detectedFamily stays 'xbox', so Auto resolves to Xbox.
    mode = 'xbox-runtime-locked';
    const xboxPoll = await pollInputDeviceState();
    expect(xboxPoll.detectedFamily).toBe('xbox');
    const xboxAppHtml = renderToStaticMarkup(
      createElement(App, { initialTab: 'controls', initialDetectedFamily: xboxPoll.detectedFamily })
    );
    expect(xboxAppHtml).toContain('Xbox');
    expect(xboxAppHtml).not.toContain('aria-label="PlayStation Cross"');
    expect(xboxAppHtml).not.toContain('data-slot="primary"');

    // Runtime reports PC -> Auto mode in ControlsTab resolves to PC Keyboard & Mouse slots.
    mode = 'pc-runtime';
    const pcPoll = await pollInputDeviceState();
    expect(pcPoll.detectedFamily).toBe('pc');
    const pcAppHtml = renderToStaticMarkup(
      createElement(App, { initialTab: 'controls', initialDetectedFamily: pcPoll.detectedFamily })
    );
    expect(pcAppHtml).toContain('PC Keyboard &amp; Mouse');
    expect(pcAppHtml).toContain('data-slot="primary"');

    // Telemetry off -> falls back to local Deck probe (`list_input_devices`, PlayStation pad connected).
    mode = 'probe-fallback';
    const probePoll = await pollInputDeviceState();
    expect(probePoll.detectedFamily).toBe('playstation');
    expect(resolveDetectedInputFamily({ probe: probeFixture as InputDevices })).toBe('playstation');
    const probeAppHtml = renderToStaticMarkup(
      createElement(App, { initialTab: 'controls', initialDetectedFamily: probePoll.detectedFamily })
    );
    expect(probeAppHtml).toContain('aria-label="PlayStation Cross"');
  });

  it('reads KeymapState and writes PromptProfile via the Tauri bridge with exact backend shape', async () => {
    const invoke = vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'read_keymap_state') return keymapStateFixture;
      if (cmd === 'write_prompt_profile') {
        return { ...keymapStateFixture, prompt_profile: String(args?.profile ?? 'auto'), error: null, error_line: null, error_line_text: null };
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });

    const state = await readKeymapState();
    expect(invoke).toHaveBeenCalledWith('read_keymap_state');
    expect(state?.keymap_path).toBe(keymapStateFixture.keymap_path);

    const updated = await writePromptProfile('playstation');
    expect(invoke).toHaveBeenCalledWith('write_prompt_profile', { profile: 'playstation' });
    expect(updated?.prompt_profile).toBe('playstation');
  });

  it('refreshes InputMode via readInputMode when handleResetKeymap runs', async () => {
    const calls: string[] = [];
    const invoke = vi.fn(async (cmd: string) => {
      calls.push(cmd);
      if (cmd === 'reset_keymap') {
        return { ...keymapStateFixture, input_mode: 'auto', error: null, error_line: null, error_line_text: null };
      }
      if (cmd === 'read_input_mode') {
        return { mode: 'auto', keymap_path: keymapStateFixture.keymap_path, read_only: false, error: null };
      }
      throw new Error(`unexpected cmd ${cmd}`);
    });
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });

    const res = await resetKeymapAndRefreshInputMode();
    expect(calls).toEqual(['reset_keymap', 'read_input_mode']);
    expect(res.keymap?.input_mode).toBe('auto');
    expect(res.inputMode?.mode).toBe('auto');

    const resetFnStart = appSource.indexOf('const handleResetKeymap = () => {');
    const resetFnEnd = appSource.indexOf('// One-time migration of legacy input-mode', resetFnStart);
    expect(resetFnStart).toBeGreaterThan(-1);
    expect(resetFnEnd).toBeGreaterThan(resetFnStart);
    const resetBody = appSource.slice(resetFnStart, resetFnEnd);
    expect(resetBody).toContain('resetKeymapAndRefreshInputMode');
    expect(resetBody).toContain('readInputMode');
    expect(resetBody).toContain('applyInputModeState');
  });
});

describe('ControlsTab: Ticket 05 Keymap Editor & Mouse/Movement Feel panel', () => {
  it('renders interactive PC keycap buttons, per-slot Clear controls, and Reset to Defaults', () => {
    const html = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
    });

    // Primary and Secondary slots are interactive <button> controls carrying data-action & data-slot
    expect(html).toMatch(/<button[^>]*data-action="MoveUp"[^>]*data-slot="primary"/);
    expect(html).toMatch(/<button[^>]*data-action="MoveUp"[^>]*data-slot="secondary"/);
    expect(html).toMatch(/<button[^>]*data-action="A"[^>]*data-clear-slot="primary"/);
    expect(html).toMatch(/<button[^>]*data-action="A"[^>]*data-clear-slot="secondary"/);
    // Unbound secondary slot on MoveUp has no Clear button
    expect(html).not.toMatch(/data-action="MoveUp"[^>]*data-clear-slot="secondary"/);
    // Reset to Defaults button present
    expect(html).toContain('Reset to Defaults');
  });

  it('renders capture mode banner, conflict swap notice, and reserved-hotkey refusal cleanly inline', () => {
    const capturingHtml = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
      initialCapture: { action: 'X', slot: 'primary' },
    });
    expect(capturingHtml).toContain('Press key or mouse button');
    expect(capturingHtml).toContain('Esc');
    expect(capturingHtml).toMatch(/data-action="X"[^>]*data-slot="primary"[^>]*is-capturing|is-capturing[^>]*data-action="X"[^>]*data-slot="primary"/);

    const swapHtml = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
      initialFeedback: {
        kind: 'swapped',
        swap: {
          targetAction: 'A',
          targetSlot: 'primary',
          otherAction: 'X',
          otherSlot: 'primary',
          boundKey: 'R',
          replacedWith: 'Enter',
        },
      },
    });
    expect(swapHtml).toContain('role="status"');
    expect(swapHtml).toContain('Swapped');
    expect(swapHtml).toContain('Reload / Use');

    const refusedHtml = renderTab({
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
      initialFeedback: {
        kind: 'refused',
        refusal: { reason: 'reserved-hotkey', token: 'F9' },
      },
    });
    expect(refusedHtml).toContain('role="alert"');
    expect(refusedHtml).toContain('F9');
  });

  it('renders the Mouse & Movement Feel panel with honest AimSensitivity, Sensitivity, Invert Y, 4 Sprint Modes, Menu Mouse, Native Aim (with restart note), and Profile Indicator', () => {
    const html = renderTab({
      keymapState: {
        ...createDefaultKeymapViewState(),
        promptProfile: 'pc',
        aimSensitivity: 0.003,
        sensitivity: 0.09,
        invertY: true,
        sprintMode: 'holda',
        menuMouse: false,
        nativeAim: true,
        profileIndicator: false,
      },
    });

    expect(html).toContain('Mouse Look Sensitivity');
    expect(html).toContain('0.0030');
    expect(html).toContain('Wheel / Stick Mouse Sensitivity');
    expect(html).toContain('0.090');
    expect(html).toContain('Invert Y');
    expect(html).toContain('Menu Mouse');
    expect(html).toContain('Native Aim');
    expect(html).toMatch(/restart/i);
    expect(html).toContain('Profile Indicator');

    // Four honest Sprint Mode labels — never invalid "Toggle"
    expect(html).toContain('Click to sprint');
    expect(html).toContain('Hold to sprint');
    expect(html).toContain('Tap to sprint');
    expect(html).toContain('Hold A to sprint');
    expect(html).not.toContain('Toggle to sprint');
    expect(html).toMatch(/aria-pressed="true"[^>]*>Hold A to sprint</);

    // Switches reflect real values
    expect(html).toMatch(/aria-label="Invert Y"[^>]*aria-checked="true"|aria-checked="true"[^>]*aria-label="Invert Y"/);
    expect(html).toMatch(/aria-label="Menu Mouse"[^>]*aria-checked="false"|aria-checked="false"[^>]*aria-label="Menu Mouse"/);
    expect(html).toMatch(/aria-label="Profile Indicator"[^>]*aria-checked="false"|aria-checked="false"[^>]*aria-label="Profile Indicator"/);
  });

  it('locks down all editor buttons, sliders, toggles, Sprint Mode, and Reset to Defaults when readOnly is true', () => {
    const html = renderTab({
      keymapState: {
        ...createDefaultKeymapViewState(),
        promptProfile: 'pc',
        readOnly: true,
        keymapPath: 'D:\\Custom\\bindings.ini',
      },
    });

    expect(html).toContain('D:\\Custom\\bindings.ini');
    expect(html).not.toContain('data-clear-slot=');
    // Slot buttons, Reset button, sliders, and toggles must all be disabled
    expect(html).toMatch(/<button[^>]*data-action="MoveUp"[^>]*data-slot="primary"[^>]*disabled=""/);
    expect(html).toMatch(/<button[^>]*disabled=""[^>]*>Reset to Defaults</);
    expect(html).toMatch(/<input[^>]*type="range"[^>]*aria-label="Mouse Look Sensitivity"[^>]*disabled=""|<input[^>]*aria-label="Mouse Look Sensitivity"[^>]*disabled=""/);
    expect(html).toMatch(/<input[^>]*type="range"[^>]*aria-label="Wheel \/ Stick Mouse Sensitivity"[^>]*disabled=""|<input[^>]*aria-label="Wheel \/ Stick Mouse Sensitivity"[^>]*disabled=""/);
    expect(html).toMatch(/aria-label="Invert Y"[^>]*disabled=""|disabled=""[^>]*aria-label="Invert Y"/);
    expect(html).toMatch(/disabled=""[^>]*>Click to sprint</);
  });

  it('renders localized Arabic RTL labels for Keymap Editor and Mouse & Movement Feel panel', () => {
    const html = renderTab({
      locale: 'ar',
      keymapState: { ...createDefaultKeymapViewState(), promptProfile: 'pc' },
    });

    expect(html).toContain('dir="rtl"');
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.editor.resetDefaults']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.heading']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.aimSensitivity']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.wheelSensitivity']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.invertY']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.sprint.click']);
    expect(html).toContain(CONTROLS_STRINGS.ar['controls.feel.sprint.holda']);
  });
});
