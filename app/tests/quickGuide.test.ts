import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import {
  QUICK_GUIDE_FIXES,
  QUICK_GUIDE_SEEN_KEY,
  QUICK_GUIDE_STEPS,
  assessFolderStatus,
  classifyFolderSafetyClientFallback,
  computeQuickGuideRecommendation,
  markQuickGuideSeen,
  shouldAutoOpenQuickGuide,
  type GuideStorage,
} from '../src/contracts/quickGuide';
import { DECK_CHOICES_STORAGE_KEY } from '../src/contracts/deckChoices';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import type { HostProbeReport } from '../src/services/tauriBridge';
import { QuickGuidePanel } from '../src/components/QuickGuidePanel';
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

describe('Quick Guide steps and quick-fix catalog', () => {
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

  it('covers all 5 common Windows quick fixes', () => {
    expect(QUICK_GUIDE_FIXES).toHaveLength(5);
    const joined = QUICK_GUIDE_FIXES.map((f) => `${f.title} ${f.fix}`).join(' ');
    expect(joined).toMatch(/SmartScreen/i);
    expect(joined).toMatch(/OneDrive/i);
    expect(joined).toMatch(/VCRUNTIME140\.dll/i);
    expect(joined).toMatch(/Unblock|ZIP/i);
    expect(joined).toMatch(/overlay/i);
  });
});

describe('Folder safety classifier and status formatter', () => {
  it('flags OneDrive, Program Files, and Windows system folders while allowing plain local paths', () => {
    expect(classifyFolderSafetyClientFallback('C:\\Games\\NoHitch')).toEqual({ safe: true, warning: null });
    expect(classifyFolderSafetyClientFallback('\\\\?\\C:\\Games\\NoHitch')).toEqual({ safe: true, warning: null });
    expect(classifyFolderSafetyClientFallback('')).toEqual({ safe: true, warning: null });

    const oneDrivePersonal = ['C:', 'Users', 'Player', 'OneDrive', 'Desktop', 'NoHitch'].join('\\');
    const r1 = classifyFolderSafetyClientFallback(oneDrivePersonal);
    expect(r1.safe).toBe(false);
    expect(r1.warning).toMatch(/OneDrive/i);
    expect(r1.warning).toContain('C:\\Games\\NoHitch');

    const oneDriveOrg = ['C:', 'Users', 'Player', 'OneDrive - Company', 'NoHitch'].join('\\');
    const r2 = classifyFolderSafetyClientFallback(oneDriveOrg);
    expect(r2.safe).toBe(false);
    expect(r2.warning).toMatch(/OneDrive/i);

    for (const bad of [
      'C:\\Program Files\\NoHitch',
      'C:\\Program Files (x86)\\NoHitch',
      '\\\\?\\C:\\Program Files\\NoHitch',
    ]) {
      const r = classifyFolderSafetyClientFallback(bad);
      expect(r.safe, bad).toBe(false);
      expect(r.warning).toMatch(/Program Files/i);
    }

    for (const sys of ['C:\\Windows\\System32\\NoHitch', 'C:\\Windows\\SysWOW64\\NoHitch']) {
      const r = classifyFolderSafetyClientFallback(sys);
      expect(r.safe, sys).toBe(false);
      expect(r.warning).toContain('C:\\Games\\NoHitch');
    }
  });

  it('formats preview, safe, and warning states from HostProbeReport', () => {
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

    const applied = bundle.apply();
    expect(applied.applied.length).toBeGreaterThan(0);
    expect(applied.state.profile.upscalerMode).toBe('dlss_sr');
    expect(applied.state.profile.compileWorkersCap).toBeGreaterThan(2);
    expect(applied.summary).toMatch(/Applied \d+ of 7/);
  });
});

describe('QuickGuidePanel and QuickGuideIllustration rendering', () => {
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
    preflightChecks: [
      { id: 'c1', label: 'Host', status: 'pass' as const, detail: 'ok' },
    ],
    onRunProbe: async () => null,
    onApplyAutoDetect: noop,
    onPickTitle: async () => null,
    onRunPreflight: noop,
    onOpenPreflightTab: noop,
    onOpenAllSettingsTab: noop,
    onOpenCompactPlay: noop,
    onOpenPitWall: noop,
    onDismiss: noop,
  };

  it('renders modal variant with accessible dialog semantics and real action controls', () => {
    const html = renderToStaticMarkup(createElement(QuickGuidePanel, baseProps));
    expect(html).toContain('role="dialog"');
    expect(html).toContain('aria-modal="true"');
    expect(html).toContain('Check my folder');
    expect(html).toContain('Safe folder');
    expect(html).not.toMatch(/(^|[^0-9])0 Hz/);
    expect(html).not.toMatch(/zero-overhead/i);
  });

  it('renders page variant without modal scrim and supports paused SVG illustrations', () => {
    const html = renderToStaticMarkup(
      createElement(QuickGuidePanel, { ...baseProps, variant: 'page', initialStep: 4, paused: true })
    );
    expect(html).not.toContain('aria-modal="true"');
    expect(html).toContain('Open Compact Play');
    expect(html).toContain('Open Pit-Wall Bay');
    expect(html).toContain('Stuck? Quick fixes');
    expect(html).toContain('is-paused');
  });

  it('renders all 5 bespoke SVG schematics with 420x220 viewBox', () => {
    for (const stepId of ['folder', 'gpu', 'title', 'preflight', 'modes'] as const) {
      const svg = renderToStaticMarkup(
        createElement(QuickGuideIllustration, {
          stepId,
          paused: false,
          folderState: 'safe',
          gpuDetected: true,
          gpuLabel: 'Example RTX 4070',
          titlePicked: true,
          preflightVerdict: 'READY',
        })
      );
      expect(svg, stepId).toContain('viewBox="0 0 420 220"');
    }
  });
});
