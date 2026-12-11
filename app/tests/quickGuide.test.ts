import { createElement, isValidElement, type ReactElement, type ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import {
  QUICK_GUIDE_FIXES,
  QUICK_GUIDE_SEEN_KEY,
  QUICK_GUIDE_STEPS,
  assessFolderStatus,
  computeQuickGuideRecommendation,
  formatHardwareSnapshot,
  formatUpscalerLabel,
  markQuickGuideSeen,
  shouldAutoOpenQuickGuide,
  type GuideStorage,
} from '../src/contracts/quickGuide';
import { DECK_CHOICES_STORAGE_KEY } from '../src/contracts/deckChoices';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { evaluatePreflightChecks } from '../src/services/telemetryFeed';
import type { HostProbeReport } from '../src/services/tauriBridge';
import {
  PREFLIGHT_PREVIEW_MESSAGE,
  QuickGuidePanel,
  QuickGuideView,
  TARGET_FPS_VRR_NOTE,
  attachQuickGuideModalBehavior,
  executeQuickGuidePreflightCheck,
  type ModalKeyEvent,
  type PreflightFeedbackState,
  type QuickGuideViewProps,
} from '../src/components/QuickGuidePanel';
import { QuickGuideIllustration } from '../src/components/QuickGuideIllustrations';

function memoryStorage(initial: Record<string, string> = {}): GuideStorage & { data: Record<string, string> } {
  const data: Record<string, string> = { ...initial };
  return {
    data,
    getItem: (k: string) => (Object.hasOwn(data, k) ? data[k] : null),
    setItem: (k: string, v: string) => {
      data[k] = v;
    },
  };
}

const sampleProbe: HostProbeReport = {
  os: 'windows',
  arch: 'x86_64',
  cpu_logical_cores: 16,
  state_dir: 'C:\\Games\\NoHitch\\state',
  state_dir_writable: true,
  cache_dir: 'C:\\Games\\NoHitch\\cache',
  save_dir: 'C:\\Games\\NoHitch\\saves',
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
  install_dir: 'C:\\Games\\NoHitch',
  install_dir_safe: true,
  install_dir_warning: null,
  adapter_name: 'Example GeForce RTX 4070',
  vendor_id: 0x10de,
  vendor_profile: 'nvidia-rtx',
  dedicated_vram_mb: 12 * 1024,
  dxr_tier: '1.1',
  display_refresh_hz: 144,
  total_ram_mb: 32 * 1024,
};

interface ButtonProps {
  onClick?: () => void;
  disabled?: boolean;
  'aria-label'?: string;
  children?: ReactNode;
}

/** Extracts plain text inside a ReactNode subtree for finding rendered buttons. */
function nodeText(node: ReactNode): string {
  if (node === null || node === undefined || typeof node === 'boolean') return '';
  if (typeof node === 'string' || typeof node === 'number') return String(node);
  if (Array.isArray(node)) return node.map(nodeText).join('');
  if (isValidElement<{ children?: ReactNode }>(node)) return nodeText(node.props.children);
  return '';
}

/** Collects every <button> element in a rendered React element tree. */
function findButtons(node: ReactNode, out: Array<ReactElement<ButtonProps>> = []): Array<ReactElement<ButtonProps>> {
  if (node === null || node === undefined || typeof node === 'boolean') return out;
  if (Array.isArray(node)) {
    for (const child of node) findButtons(child, out);
    return out;
  }
  if (isValidElement<ButtonProps>(node)) {
    if (node.type === 'button') out.push(node);
    if (node.props.children !== undefined) findButtons(node.props.children, out);
  }
  return out;
}

/** Finds a rendered <button> by exact text or aria-label and fires its real onClick handler. */
function clickButton(tree: ReactElement, labelOrAria: string): void {
  const buttons = findButtons(tree);
  const match = buttons.find(
    (b) => nodeText(b.props.children).trim() === labelOrAria || b.props['aria-label'] === labelOrAria
  );
  expect(match, `button "${labelOrAria}" not found among: ${buttons.map((b) => nodeText(b.props.children).trim()).join(', ')}`).toBeDefined();
  expect(match!.props.disabled, `button "${labelOrAria}" should not be disabled`).not.toBe(true);
  expect(typeof match!.props.onClick).toBe('function');
  match!.props.onClick!();
}

describe('Quick Guide first-run auto-open logic', () => {
  it('auto-opens ONLY on a brand-new install with no seen flag, saved choices, or title .exe', () => {
    const fresh = memoryStorage();
    expect(shouldAutoOpenQuickGuide(fresh)).toBe(true);
  });

  it('does not auto-open once marked seen', () => {
    const store = memoryStorage();
    markQuickGuideSeen(store);
    expect(store.data[QUICK_GUIDE_SEEN_KEY]).toBe('1');
    expect(shouldAutoOpenQuickGuide(store)).toBe(false);
  });

  it('does not auto-open for returning users who already have saved deck choices', () => {
    const returning = memoryStorage({
      [DECK_CHOICES_STORAGE_KEY]: JSON.stringify({ version: 1 }),
    });
    expect(shouldAutoOpenQuickGuide(returning)).toBe(false);
  });

  it('does not auto-open for returning users who already picked a title .exe', () => {
    const returning = memoryStorage({
      'nohitch.titleExe': 'C:\\Games\\MyTitle\\title.exe',
    });
    expect(shouldAutoOpenQuickGuide(returning)).toBe(false);
  });

  it('fails closed cleanly when storage throws', () => {
    const broken: GuideStorage = {
      getItem() {
        throw new Error('blocked');
      },
      setItem() {
        throw new Error('blocked');
      },
    };
    expect(shouldAutoOpenQuickGuide(broken)).toBe(false);
    expect(() => markQuickGuideSeen(broken)).not.toThrow();
  });
});

describe('Quick Guide steps, upscaler labels, and quick-fix catalog', () => {
  it('defines the 5 ordered cards with clean-room paths and honest copy', () => {
    expect(QUICK_GUIDE_STEPS.map((s) => s.id)).toEqual(['folder', 'gpu', 'title', 'preflight', 'modes']);
    const allText = [
      ...QUICK_GUIDE_STEPS.map((s) => `${s.title} ${s.summary} ${s.bullets.join(' ')}`),
      ...QUICK_GUIDE_FIXES.map((f) => `${f.title} ${f.symptom} ${f.fix}`),
    ].join(' ');
    expect(allText).toContain('C:\\Games\\NoHitch');
    expect(allText).toContain('C:\\Games\\MyTitle\\title.exe');
    expect(allText).not.toMatch(/(^|[^0-9])0 Hz/);
    expect(allText).not.toMatch(/zero-overhead/i);
  });

  it('maps every internal upscaler id to a human-readable label', () => {
    expect(formatUpscalerLabel('dlss_sr')).toBe('DLSS Super Resolution');
    expect(formatUpscalerLabel('dlss_rr')).toBe('DLSS Ray Reconstruction');
    expect(formatUpscalerLabel('fsr')).toBe('AMD FSR');
    expect(formatUpscalerLabel('native')).toBe('Native');
    expect(formatUpscalerLabel('xess')).toBe('XeSS');
  });

  it('covers all 5 common Windows quick fixes', () => {
    expect(QUICK_GUIDE_FIXES).toHaveLength(5);
    const joined = QUICK_GUIDE_FIXES.map((f) => `${f.title} ${f.fix}`).join(' ');
    expect(joined).toMatch(/SmartScreen/i);
    expect(joined).toMatch(/OneDrive/i);
    expect(joined).toMatch(/VCRUNTIME140\.dll/i);
    expect(joined).toMatch(/Unblock|ZIP/i);
    expect(joined).toMatch(/overlay/i);
  });

  it('formats preview, safe, and warning folder states from HostProbeReport', () => {
    expect(assessFolderStatus(null).state).toBe('preview');
    expect(assessFolderStatus(sampleProbe).state).toBe('safe');
    const unsafe = assessFolderStatus({
      install_dir: 'C:\\Program Files\\NoHitch',
      install_dir_safe: false,
      install_dir_warning: 'Move NoHitch to C:\\Games\\NoHitch.',
    });
    expect(unsafe.state).toBe('warning');
    expect(unsafe.detail).toContain('C:\\Games\\NoHitch');
  });
});

describe('Quick Guide real Auto-Detect recommendation pipeline', () => {
  it('computes balanced recommendations and applies real setting changes', () => {
    const current = {
      profile: { ...STOCK_PROFILES[0], compileWorkersCap: 2, upscalerMode: 'native' as const },
      overrides: {},
    };
    const bundle = computeQuickGuideRecommendation(sampleProbe, current, [], 'nvidia-rtx');
    expect(bundle.rec.hardwareSummary).toContain('Example GeForce RTX 4070');
    expect(bundle.ticked.length).toBeGreaterThan(0);
    expect(bundle.tickedRows.map((r) => r.id)).toEqual(bundle.ticked);

    const applied = bundle.apply();
    expect(applied.applied).toEqual(bundle.ticked);
    expect(applied.state.profile.upscalerMode).toBe('dlss_sr');
    expect(applied.state.profile.compileWorkersCap).toBeGreaterThan(2);
    expect(applied.summary).toMatch(/Applied \d+ of 7/);
  });

  it('reproduces RTX + 144 Hz + default 60-fps-locked without unapplied FPS promises or raw dlss_sr', () => {
    const current = { profile: { ...STOCK_PROFILES[1] }, overrides: {} };
    const bundle = computeQuickGuideRecommendation(sampleProbe, current, [], 'nvidia-rtx');
    expect(bundle.vrrMatters).toBe(true);
    expect(bundle.targetFpsWaitingOnVrr).toBe(true);
    expect(bundle.ticked).not.toContain('target-fps');
    expect(bundle.ticked.length).toBeGreaterThan(0);

    const basePanelProps = {
      variant: 'modal' as const,
      initialStep: 1,
      isLiveDesktop: true,
      paused: false,
      hostProbe: sampleProbe,
      currentSettings: current,
      touchedSettings: [] as const,
      hardwareTier: 'nvidia-rtx' as const,
      titleExe: '',
      preflightVerdict: 'READY' as const,
      preflightChecks: [{ id: 'c1', label: 'Host', status: 'pass' as const, detail: 'ok' }],
      onRunProbe: async () => sampleProbe,
      onApplyAutoDetect: () => {},
      onPickTitle: async () => null,
      onRunPreflight: async () => sampleProbe,
      onOpenPreflightTab: () => {},
      onOpenAllSettingsTab: () => {},
      onOpenCompactPlay: () => {},
      onOpenPitWall: () => {},
      onDismiss: () => {},
    };

    const html = renderToStaticMarkup(createElement(QuickGuidePanel, basePanelProps));
    // (a) Never promises an unapplied 70 FPS target as if Apply will set it
    expect(html).not.toContain('70 FPS');
    // (b) Never exposes raw internal upscaler id
    expect(html).not.toContain('dlss_sr');
    expect(html).toContain(TARGET_FPS_VRR_NOTE);

    // (c) Every setting named in the Apply preview actually changes when apply() runs
    const applied = bundle.apply();
    expect(applied.applied).toEqual(bundle.ticked);
    for (const row of bundle.tickedRows) {
      expect(html).toContain(row.label);
      expect(html).toContain(row.recommended);
    }

    // After applying, button clearly distinguishes Target FPS waiting on All Settings from "Settings already match"
    const afterHtml = renderToStaticMarkup(
      createElement(QuickGuidePanel, {
        ...basePanelProps,
        currentSettings: applied.state,
        touchedSettings: applied.touched,
      })
    );
    expect(afterHtml).not.toContain('Settings already match');
    expect(afterHtml).toContain('Target FPS waits on All Settings');
    expect(afterHtml).toContain(TARGET_FPS_VRR_NOTE);

    // When VRR does not change the target (safe fallback / unconfirmed GPU) and every row matches,
    // "Settings already match" IS shown without the VRR note.
    const fallbackProbe: HostProbeReport = {
      ...sampleProbe,
      adapter_name: 'Microsoft Basic Render Driver',
      vendor_id: 0x1414,
      vendor_profile: 'unknown',
      dedicated_vram_mb: 0,
      dxr_tier: 'None',
    };
    const matchedBundle = computeQuickGuideRecommendation(fallbackProbe, current, [], 'nvidia-rtx');
    expect(matchedBundle.vrrMatters).toBe(false);
    const matchedApplied = matchedBundle.apply();
    const fullyMatchedHtml = renderToStaticMarkup(
      createElement(QuickGuidePanel, {
        ...basePanelProps,
        hostProbe: fallbackProbe,
        currentSettings: matchedApplied.state,
        touchedSettings: matchedApplied.touched,
      })
    );
    expect(fullyMatchedHtml).toContain('Settings already match');
    expect(fullyMatchedHtml).not.toContain(TARGET_FPS_VRR_NOTE);
  });
});

describe('QuickGuidePanel interactive actions (every control wired and verified)', () => {
  function makeViewProps(over: Partial<QuickGuideViewProps> = {}): QuickGuideViewProps {
    const activeProbe = over.activeProbe !== undefined ? over.activeProbe : null;
    const currentSettings = { profile: { ...STOCK_PROFILES[1] }, overrides: {} };
    const preflight = evaluatePreflightChecks(85, 0, currentSettings.profile, 'nvidia-rtx', false, activeProbe);
    return {
      variant: 'modal',
      stepIndex: 0,
      paused: false,
      activeProbe,
      folderStatus: assessFolderStatus(activeProbe),
      hwSnapshot: activeProbe ? formatHardwareSnapshot(activeProbe) : null,
      recommendation: computeQuickGuideRecommendation(activeProbe, currentSettings, [], 'nvidia-rtx'),
      probing: false,
      folderChecked: false,
      gpuChecked: false,
      applyFeedback: null,
      titleExe: '',
      titleFeedback: null,
      preflightVerdict: preflight.verdict,
      preflightChecks: preflight.checks,
      preflightRunning: false,
      preflightFeedback: 'none',
      fixesOpen: false,
      onSelectStep: vi.fn(),
      onBack: vi.fn(),
      onNext: vi.fn(),
      onCheckFolder: vi.fn(),
      onDetectHardware: vi.fn(),
      onApplyRecommended: vi.fn(),
      onPickTitle: vi.fn(),
      onRunPreflight: vi.fn(),
      onOpenPreflightTab: vi.fn(),
      onOpenAllSettingsTab: vi.fn(),
      onOpenCompactPlay: vi.fn(),
      onOpenPitWall: vi.fn(),
      onToggleFixes: vi.fn(),
      onCloseFixes: vi.fn(),
      onDismiss: vi.fn(),
      ...over,
    };
  }

  it('Card 1: clicking Check my folder invokes the host probe callback', () => {
    const onCheckFolder = vi.fn();
    const tree = QuickGuideView(makeViewProps({ stepIndex: 0, onCheckFolder }));
    clickButton(tree, 'Check my folder');
    expect(onCheckFolder).toHaveBeenCalledTimes(1);
  });

  it('Card 2: clicking Detect my hardware, Apply recommended settings, and Open All Settings invoke real handlers and apply exact state', () => {
    const onDetectHardware = vi.fn();
    const onOpenAllSettingsTab = vi.fn();
    const current = {
      profile: { ...STOCK_PROFILES[0], compileWorkersCap: 2, upscalerMode: 'native' as const },
      overrides: {},
    };
    const recBundle = computeQuickGuideRecommendation(sampleProbe, current, [], 'nvidia-rtx');

    // Before detect: click Detect my hardware
    const preTree = QuickGuideView(
      makeViewProps({ stepIndex: 1, activeProbe: null, onDetectHardware, onOpenAllSettingsTab })
    );
    clickButton(preTree, 'Detect my hardware');
    expect(onDetectHardware).toHaveBeenCalledTimes(1);

    // After detect: click Apply recommended settings and verify applied state & rendered feedback
    const onApplyAutoDetect = vi.fn();
    let appliedSummary: string | null = null;
    const onApplyRecommended = () => {
      const res = recBundle.apply();
      onApplyAutoDetect(res, sampleProbe);
      appliedSummary = res.summary;
    };

    const detectedTree = QuickGuideView(
      makeViewProps({
        stepIndex: 1,
        activeProbe: sampleProbe,
        recommendation: recBundle,
        onApplyRecommended,
        onOpenAllSettingsTab,
      })
    );
    clickButton(detectedTree, 'Apply recommended settings');
    expect(onApplyAutoDetect).toHaveBeenCalledTimes(1);
    const [appliedResult, passedProbe] = onApplyAutoDetect.mock.calls[0];
    expect(passedProbe).toBe(sampleProbe);
    expect(appliedResult.applied).toEqual(recBundle.ticked);
    expect(appliedResult.state.profile.upscalerMode).toBe('dlss_sr');
    expect(appliedSummary).toMatch(/Applied \d+ of 7/);

    // Verify rendered status reflects applied summary and never shows raw dlss_sr
    const statusHtml = renderToStaticMarkup(
      createElement(QuickGuideView, makeViewProps({
        stepIndex: 1,
        activeProbe: sampleProbe,
        recommendation: computeQuickGuideRecommendation(sampleProbe, appliedResult.state, appliedResult.touched, 'nvidia-rtx'),
        applyFeedback: appliedSummary,
      }))
    );
    expect(statusHtml).toContain(appliedSummary!);
    expect(statusHtml).not.toContain('dlss_sr');

    clickButton(detectedTree, 'Open All Settings');
    expect(onOpenAllSettingsTab).toHaveBeenCalledTimes(1);
  });

  it('Card 3: clicking Pick title .exe… invokes onPickTitle', () => {
    const onPickTitle = vi.fn();
    const tree = QuickGuideView(makeViewProps({ stepIndex: 2, onPickTitle }));
    clickButton(tree, 'Pick title .exe…');
    expect(onPickTitle).toHaveBeenCalledTimes(1);
  });

  it('Card 4: clicking Run Preflight check awaits completion, shows honest preview vs desktop status, and Inspect Preflight Health works', async () => {
    const onOpenPreflightTab = vi.fn();
    let resolveProbe!: (report: HostProbeReport | null) => void;
    const pendingProbe = new Promise<HostProbeReport | null>((resolve) => {
      resolveProbe = resolve;
    });
    const onRunPreflightSpy = vi.fn(() => pendingProbe);

    let feedback: PreflightFeedbackState = 'none';
    let running = false;
    let inFlight: Promise<void> | null = null;
    const triggerPreflight = () => {
      running = true;
      inFlight = executeQuickGuidePreflightCheck(onRunPreflightSpy).then((res) => {
        feedback = res.feedback;
        running = false;
      });
    };

    const tree = QuickGuideView(
      makeViewProps({
        stepIndex: 3,
        onRunPreflight: triggerPreflight,
        onOpenPreflightTab,
      })
    );
    clickButton(tree, 'Run Preflight check');
    expect(onRunPreflightSpy).toHaveBeenCalledTimes(1);
    expect(running).toBe(true);
    expect(feedback).toBe('none');

    // While pending, rendered UI must NOT claim "Preflight checked"
    const pendingHtml = renderToStaticMarkup(
      createElement(QuickGuideView, makeViewProps({ stepIndex: 3, preflightRunning: true, preflightFeedback: 'none' }))
    );
    expect(pendingHtml).toContain('Checking Preflight…');
    expect(pendingHtml).not.toContain('Preflight checked');

    // Resolve with real desktop probe -> shows "Preflight checked"
    resolveProbe(sampleProbe);
    await inFlight;
    expect(running).toBe(false);
    expect(feedback).toBe('checked');
    const checkedHtml = renderToStaticMarkup(
      createElement(
        QuickGuideView,
        makeViewProps({ stepIndex: 3, activeProbe: sampleProbe, preflightRunning: false, preflightFeedback: feedback })
      )
    );
    expect(checkedHtml).toContain('Preflight checked — verdict READY');

    // Preview mode (host probe returns null) -> honest preview message, never claims host probe ran
    const previewRes = await executeQuickGuidePreflightCheck(async () => null);
    expect(previewRes.feedback).toBe('preview');
    const previewHtml = renderToStaticMarkup(
      createElement(
        QuickGuideView,
        makeViewProps({ stepIndex: 3, activeProbe: null, preflightFeedback: previewRes.feedback })
      )
    );
    expect(previewHtml).toContain(PREFLIGHT_PREVIEW_MESSAGE);
    expect(previewHtml).not.toContain('Preflight checked');

    clickButton(tree, 'Inspect Preflight Health');
    expect(onOpenPreflightTab).toHaveBeenCalledTimes(1);
  });

  it('Card 5: clicking Open Compact Play, Open Pit-Wall Bay, and Stuck? Quick fixes toggle work and reveal all 5 fixes', () => {
    const onOpenCompactPlay = vi.fn();
    const onOpenPitWall = vi.fn();
    let fixesOpen = false;
    const toggle = () => {
      fixesOpen = !fixesOpen;
    };

    const closedProps = makeViewProps({
      stepIndex: 4,
      fixesOpen,
      onOpenCompactPlay,
      onOpenPitWall,
      onToggleFixes: toggle,
      onCloseFixes: () => {
        fixesOpen = false;
      },
    });
    const closedTree = QuickGuideView(closedProps);
    clickButton(closedTree, 'Open Compact Play');
    clickButton(closedTree, 'Open Pit-Wall Bay');
    expect(onOpenCompactPlay).toHaveBeenCalledTimes(1);
    expect(onOpenPitWall).toHaveBeenCalledTimes(1);

    // Drawer closed initially
    expect(renderToStaticMarkup(createElement(QuickGuideView, closedProps))).not.toContain('id="qg-quick-fixes-drawer"');

    // Toggle open
    clickButton(closedTree, 'Stuck? Quick fixes');
    expect(fixesOpen).toBe(true);
    const openProps = { ...closedProps, fixesOpen };
    const openHtml = renderToStaticMarkup(createElement(QuickGuideView, openProps));
    expect(openHtml).toContain('id="qg-quick-fixes-drawer"');
    for (const fix of QUICK_GUIDE_FIXES) {
      expect(openHtml).toContain(fix.title);
    }

    // Toggle closed again
    clickButton(QuickGuideView(openProps), 'Hide Quick fixes');
    expect(fixesOpen).toBe(false);
  });

  it('Modal dismiss: Skip, × (Close), and Escape focus the dialog, invoke onDismiss, and persist seen key', () => {
    const store = memoryStorage();
    const onDismiss = vi.fn(() => markQuickGuideSeen(store));

    const modalTree = QuickGuideView(makeViewProps({ variant: 'modal', onDismiss }));
    clickButton(modalTree, 'Skip');
    expect(onDismiss).toHaveBeenCalledTimes(1);
    expect(store.data[QUICK_GUIDE_SEEN_KEY]).toBe('1');

    clickButton(modalTree, 'Close Quick Guide');
    expect(onDismiss).toHaveBeenCalledTimes(2);

    // Focus on open + Escape keydown
    const focus = vi.fn();
    const listeners: Array<(e: ModalKeyEvent) => void> = [];
    const fakeWindow = {
      addEventListener: (_type: 'keydown', fn: (e: ModalKeyEvent) => void) => listeners.push(fn),
      removeEventListener: (_type: 'keydown', fn: (e: ModalKeyEvent) => void) => {
        const idx = listeners.indexOf(fn);
        if (idx >= 0) listeners.splice(idx, 1);
      },
    };
    const cleanup = attachQuickGuideModalBehavior({ focus }, fakeWindow, onDismiss);
    expect(focus).toHaveBeenCalledTimes(1);
    expect(listeners).toHaveLength(1);

    const preventDefault = vi.fn();
    listeners[0]({ key: 'Escape', preventDefault });
    expect(preventDefault).toHaveBeenCalledTimes(1);
    expect(onDismiss).toHaveBeenCalledTimes(3);

    cleanup();
    expect(listeners).toHaveLength(0);
  });

  it('Tab page variant offers Skip to Compact Play and invokes onOpenCompactPlay', () => {
    const onOpenCompactPlay = vi.fn();
    const pageTree = QuickGuideView(makeViewProps({ variant: 'page', stepIndex: 0, onOpenCompactPlay }));
    clickButton(pageTree, 'Skip to Compact Play');
    expect(onOpenCompactPlay).toHaveBeenCalledTimes(1);
  });
});

describe('QuickGuidePanel and QuickGuideIllustration rendering & honesty checks', () => {
  const noop = () => {};
  const baseProps = {
    variant: 'modal' as const,
    isLiveDesktop: false,
    paused: false,
    hostProbe: null,
    currentSettings: { profile: { ...STOCK_PROFILES[1] }, overrides: {} },
    touchedSettings: [] as const,
    hardwareTier: 'nvidia-rtx' as const,
    titleExe: '',
    preflightVerdict: 'READY' as const,
    preflightChecks: [{ id: 'c1', label: 'Host', status: 'pass' as const, detail: 'ok' }],
    onRunProbe: async () => null,
    onApplyAutoDetect: noop,
    onPickTitle: async () => null,
    onRunPreflight: async () => null,
    onOpenPreflightTab: noop,
    onOpenAllSettingsTab: noop,
    onOpenCompactPlay: noop,
    onOpenPitWall: noop,
    onDismiss: noop,
  };

  it('renders modal variant with accessible dialog semantics and focusable container', () => {
    const html = renderToStaticMarkup(createElement(QuickGuidePanel, baseProps));
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toContain('tabindex="-1"');
    expect(html).toContain('Check my folder');
    expect(html).toContain('Safe folder');
  });

  it('keeps all 5 cards honest across modal & page variants (no 0 Hz, no zero-overhead, no raw dlss_sr)', () => {
    for (const variant of ['modal', 'page'] as const) {
      for (const probe of [null, sampleProbe]) {
        for (let step = 0; step < QUICK_GUIDE_STEPS.length; step += 1) {
          const html = renderToStaticMarkup(
            createElement(QuickGuidePanel, {
              ...baseProps,
              variant,
              initialStep: step,
              hostProbe: probe,
            })
          );
          expect(html, `${variant} step ${step}`).not.toMatch(/(^|[^0-9])0 Hz/);
          expect(html, `${variant} step ${step}`).not.toMatch(/zero-overhead/i);
          expect(html, `${variant} step ${step}`).not.toContain('dlss_sr');
          expect(html, `${variant} step ${step}`).not.toContain('dlss_rr');
          expect(html, `${variant} step ${step}`).not.toContain('frame_gen_dlss_g');
        }
      }
    }
  });

  it('highlights the actual detected refresh rate in GPU schematic instead of always highlighting 144 HZ', () => {
    const svg165 = renderToStaticMarkup(
      createElement(QuickGuideIllustration, {
        stepId: 'gpu',
        paused: false,
        folderState: 'safe',
        gpuDetected: true,
        gpuLabel: 'Example RTX 4070',
        detectedHz: 165,
        titlePicked: false,
        preflightVerdict: 'READY',
      })
    );
    expect(svg165).toContain('165 HZ');
    expect(svg165).not.toContain('144 HZ');

    const svg60 = renderToStaticMarkup(
      createElement(QuickGuideIllustration, {
        stepId: 'gpu',
        paused: false,
        folderState: 'safe',
        gpuDetected: true,
        gpuLabel: 'Example RTX 4070',
        detectedHz: 60,
        titlePicked: false,
        preflightVerdict: 'READY',
      })
    );
    expect(svg60).toMatch(/fill="#FF9E1B"[^>]*>60 HZ</);
    expect(svg60).not.toMatch(/fill="#FF9E1B"[^>]*>144 HZ</);
  });

  it('renders all 5 bespoke SVG schematics with 420x220 viewBox and paused class support', () => {
    for (const stepId of ['folder', 'gpu', 'title', 'preflight', 'modes'] as const) {
      const svg = renderToStaticMarkup(
        createElement(QuickGuideIllustration, {
          stepId,
          paused: true,
          folderState: 'safe',
          gpuDetected: true,
          gpuLabel: 'Example RTX 4070',
          detectedHz: 144,
          titlePicked: true,
          preflightVerdict: 'READY',
        })
      );
      expect(svg, stepId).toContain('viewBox="0 0 420 220"');
      expect(svg, stepId).toContain('is-paused');
    }
  });
});
