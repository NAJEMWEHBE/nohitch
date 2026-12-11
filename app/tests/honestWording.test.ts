/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import appSource from '../src/App.tsx?raw';
import { ProfilesPanel } from '../src/components/ProfilesPanel';
import { recommendForHost } from '../src/contracts/autoDetect';
import { describeRuntimeStatus } from '../src/contracts/launch';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import { evaluatePreflightChecks } from '../src/services/telemetryFeed';

describe('the Deck only claims what it checked or sent', () => {
  it('the shader view is called the bundled inventory, not a live audit of this PC', () => {
    expect(appSource).not.toMatch(/Live audit/i);
    expect(appSource).toMatch(/bundled/i);
  });

  it('Auto-Detect does not say frames are locked to vsync or VRR: neither is sent to the Runtime', () => {
    for (const vrr of ['yes', 'no'] as const) {
      const r = recommendForHost(null, { vrr });
      const line = r.settings['frame-generation'].reason;
      expect(line).toMatch(/^Frame generation: off/);
      expect(line).not.toMatch(/locked to vsync|tearing allowed/i);
      expect(line).toMatch(/not sent/i);
    }
  });

  it('LARP_UPSCALER=off is the title\'s own upscaler, not full-resolution "Native"', () => {
    const r = recommendForHost(null);
    expect(r.profile.upscalerMode).toBe('native');
    expect(r.settings.upscaler.reason).not.toMatch(/Native/);
    expect(r.settings.upscaler.reason).toMatch(/title's own/);
    expect(r.settings['upscaler-quality'].reason).not.toMatch(/no upscaler is used|100% scale/);

    const html = renderToStaticMarkup(
      createElement(ProfilesPanel, {
        activeProfile: { ...STOCK_PROFILES[1] },
        hardwareTier: 'nvidia-rtx',
        overrides: {},
        onChangeOverrides: () => {},
        onSelectHardwareTier: () => {},
        onChangeProfile: () => {},
        onRevertStock: () => {},
        onCacheReset: () => {},
        cacheResetMessage: null,
      })
    );
    expect(html).not.toMatch(/>Native</);
    expect(html).not.toMatch(/upscaler \(Native,/);
    expect(html).toMatch(/Off \(title(?:&#x27;|')s own upscaler\)/);
  });

  it('a running Runtime is not described by a process that may have exited', () => {
    // After a relaunch the original child exits and its successor runs in the same job.
    const text = describeRuntimeStatus({ running: true, pid: 4242, exit_code: null, log_tail: [], log_path: 'x' });
    expect(text).not.toMatch(/running \(process 4242\)/);
    expect(text).toMatch(/started as process 4242/);
  });

  it('Preflight does not pass cache and save isolation before the host probe ran', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, null);
    const c = out.checks.find((x) => x.id === 'clean-paths')!;
    expect(c.status).toBe('check');
    expect(c.detail).toMatch(/not checked/i);
    expect(out.verdict).not.toBe('READY');
  });
});
