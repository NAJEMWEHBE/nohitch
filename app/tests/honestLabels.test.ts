/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterAll, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { OVERLAY_DEFAULTS } from '../src/contracts/overlay';
import { SetupWizardPanel } from '../src/components/SetupWizardPanel';
import {
  NOT_WIRED_LABEL,
  RUNTIME_WIRED_PROFILE_FIELDS,
  isProfileFieldWired,
  listUnwiredProfileFields,
  planRuntimeEnv,
  launchSettingsFor,
} from '../src/contracts/launch';
import { adaptRuntimeStall } from '../src/contracts/runtimeFeed';
import { NO_REPLACEMENT_SHADERS_LABEL, STOCK_PROFILES } from '../src/contracts/telemetry';
import { SETUP_PREVIEW_LABEL, SETUP_STEPS } from '../src/contracts/setupWizard';
import setupWizardSource from '../src/components/SetupWizardPanel.tsx?raw';

/** Text between two markers in rendered HTML (tags stripped). */
function section(html: string, from: string, to: string): string {
  const start = html.indexOf(from);
  const end = html.indexOf(to, start + from.length);
  expect(start, `marker "${from}" not rendered`).toBeGreaterThanOrEqual(0);
  expect(end, `marker "${to}" not rendered after "${from}"`).toBeGreaterThan(start);
  return html.slice(start, end).replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ');
}

// The describe bodies below render at collection time, so the browser globals App reads
// during render (matchMedia, localStorage) are stubbed before any of them runs.
vi.stubGlobal('window', {
  matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
  localStorage: { getItem: () => null, setItem() {} },
});

afterAll(() => {
  vi.unstubAllGlobals();
});

describe('wiring helpers', () => {
  it('marks exactly the fields sent at launch as wired', () => {
    for (const f of RUNTIME_WIRED_PROFILE_FIELDS) expect(isProfileFieldWired(f)).toBe(true);
    for (const f of listUnwiredProfileFields()) {
      expect(isProfileFieldWired(f.field)).toBe(false);
    }
    expect(isProfileFieldWired('compileWorkersCap')).toBe(true);
    expect(isProfileFieldWired('commitReserveGb')).toBe(true);
    expect(isProfileFieldWired('upscalerMode')).toBe(true);
    expect(isProfileFieldWired('presentMode')).toBe(true);
    expect(isProfileFieldWired('vramShieldEnabled')).toBe(false);
    expect(NOT_WIRED_LABEL).toBe('Not wired yet');
  });
});

describe('Compact Play view', () => {
  const html = renderToStaticMarkup(createElement(App));

  it('says which preset settings are sent at launch and labels the rest as not wired', () => {
    const quick = section(html, 'Quick Tuning Profile', 'Hardware profile');
    expect(quick).toMatch(/Sent to the Runtime at launch/i);
    expect(quick).not.toMatch(/only the compile worker cap/i);
    expect(quick).toContain(NOT_WIRED_LABEL);
    for (const f of listUnwiredProfileFields()) expect(quick).toContain(f.label);
    for (const p of STOCK_PROFILES) expect(quick).toContain(p.name);
  });

  it('shows what the vendor buttons and the active upscaler / present line really send', () => {
    const hw = section(html, 'Hardware profile', 'Session pacing summary');
    expect(hw).toMatch(/NVIDIA RTX/);
    // Intel Arc presets send FSR (XeSS has no Runtime support), so the button names FSR.
    expect(hw).toMatch(/Intel Arc · FSR/);
    expect(hw).not.toMatch(/Intel Arc · XeSS/);
    const vendorNote = hw.slice(0, hw.indexOf('NVIDIA RTX'));
    expect(vendorNote).toMatch(/sent at launch/i);
    expect(vendorNote).toMatch(/XeSS/);
    expect(vendorNote).toContain(NOT_WIRED_LABEL);
    const line = hw.slice(hw.indexOf('Active upscaler'));
    expect(line).not.toMatch(/saved only/i);
    // The default profile's line names exactly the upscaler and frame-generation variables a launch sets.
    const plan = planRuntimeEnv(launchSettingsFor(STOCK_PROFILES[1], true));
    const sent = plan.set.filter(([k]) => k === 'LARP_UPSCALER' || k.startsWith('LARP_FRAME_GENERAT'));
    if (sent.length === 0) expect(line).toMatch(/not sent/i);
    for (const [k, v] of sent) expect(line).toContain(`${k}=${v}`);
  });

  it('does not claim the Deck idles at 0 Hz', () => {
    expect(html).not.toMatch(/(^|[^0-9])0 Hz/);
  });
});

describe('All Settings pause text', () => {
  const html = renderToStaticMarkup(
    createElement(ProfilesPanel, {
      activeProfile: { ...STOCK_PROFILES[1] },
      hardwareTier: 'nvidia-rtx',
      overrides: {},
      overlay: OVERLAY_DEFAULTS,
      onChangeOverlay: () => {},
      onChangeOverrides: () => {},
      onSelectHardwareTier: () => {},
      onChangeProfile: () => {},
      onRevertStock: () => {},
      onCacheReset: () => {},
      cacheResetMessage: null,
    })
  );

  it('says graphs pause and the Deck still checks the Runtime once a second', () => {
    expect(html).not.toMatch(/(^|[^0-9])0 Hz/);
    expect(html).not.toMatch(/stops refreshing completely/i);
    expect(html).not.toMatch(/zero-overhead/i);
    expect(html).toMatch(/graphs pause/i);
    expect(html).toMatch(/checks the Runtime once a second/i);
  });

  it('shows Pipeline pre-warm mode and Commit reserve as wired Runtime settings', () => {
    expect(html).toContain('Sent at launch: LARP_PREWARM_MODE');
    expect(html).toContain('Smart Pre-warm');
    expect(html).toContain('Full Pre-warm');
    expect(html).toContain('On-Demand');
    expect(html).not.toContain('Pre-warm + Strict');
    expect(html).toContain('LARP_COMMIT_RESERVE_GB=');
    expect(html).toContain('LARP_PREWARM_MODE=smart');
  });
});

describe('setup wizard', () => {
  // No replacement shaders ship: the bundled inventory the Deck passes in is empty.
  const render = (summary: string | null, shaderCount = 0) =>
    renderToStaticMarkup(
      createElement(SetupWizardPanel, {
        shaderCount,
        hardwareLabel: 'NVIDIA RTX',
        hostProbeSummary: summary,
        onRunHostProbe: () => {},
        onComplete: () => {},
      })
    );

  it('marks every step the Deck does not perform as a preview', () => {
    const previews = SETUP_STEPS.filter((s) => !s.performed);
    expect(previews.map((s) => s.id).sort()).toEqual(['bootstrap', 'shaders']);
    const html = render(null);
    expect(html).toContain(SETUP_PREVIEW_LABEL);
    expect(SETUP_PREVIEW_LABEL).toBe('Preview — these steps are not performed yet');
  });

  it('only real backend checks can show as checked', () => {
    const performed = SETUP_STEPS.filter((s) => s.performed);
    expect(performed.map((s) => s.id)).toEqual(['probe']);
    expect(performed[0].detail).toMatch(/probe_host_environment/);
    const html = render('windows/x86_64');
    expect(html).toContain('windows/x86_64');
  });

  it('has no fake progress timer and no fake time claims', () => {
    expect(setupWizardSource).not.toMatch(/setTimeout|setInterval/);
    const html = render(null);
    expect(html).not.toMatch(/60[- ]s(econd)?/i);
    expect(html).not.toMatch(/Verified runtime bootstrap/i);
  });

  it('labels recovery cards and portable mode that have no code behind them', () => {
    const html = render(null);
    const recovery = html.slice(html.indexOf('recovery cards')).replace(/<[^>]+>/g, ' ');
    expect(recovery).toMatch(/checksum recovery.*Not built yet/i);
    expect(recovery).toMatch(/crash rollback.*Not built yet/i);
    expect(recovery).toMatch(/Portable.*Not built yet/i);
    expect(html).not.toMatch(/are supported without admin prompts/);
  });

  it('says plainly that no replacement shaders ship, and counts them when some do', () => {
    const none = render(null).replace(/<[^>]+>/g, ' ');
    expect(none).toContain(NO_REPLACEMENT_SHADERS_LABEL);
    expect(none).not.toMatch(/\b0 shaders in the bundled inventory/);
    const some = render(null, 3).replace(/<[^>]+>/g, ' ');
    expect(some).toMatch(/3 shaders in the bundled inventory/);
    expect(some).not.toContain(NO_REPLACEMENT_SHADERS_LABEL);
  });
});

describe('Preflight Health with no replacement shaders', () => {
  it('says no replacement shaders ship and every program runs as translated', () => {
    const html = renderToStaticMarkup(createElement(App));
    const health = section(html, 'Preflight Health', 'Hardware profile');
    expect(health).toMatch(/No replacement shaders ship · every program runs as translated/);
    expect(health).not.toMatch(/\b0 bundled shaders/);
  });
});

describe('stall remediation', () => {
  it('gives a gpu_hang tip that works today (no unwired setting to change)', () => {
    const s = adaptRuntimeStall({ schema: 'nohitch.stall.v1', kind: 'gpu_hang', taken_us: 1, frame: 2 })!;
    expect(s.remediation).toMatch(/driver/i);
    expect(s.remediation).not.toMatch(/Ray Structure|quality|upscaler|present mode|lower /i);
  });
});
