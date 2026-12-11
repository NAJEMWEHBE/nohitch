import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { AutoDetectPanel, SetupSheetView, type SetupSheetViewProps } from '../src/components/AutoDetectPanel';
import { recommendForHost, type AutoDetectProbe } from '../src/contracts/autoDetect';
import { buildSetupSheet, defaultTicks } from '../src/contracts/setupSheet';
import { STOCK_PROFILES } from '../src/contracts/telemetry';

const probe: AutoDetectProbe = {
  adapter_name: 'Example GeForce RTX 4070',
  vendor_id: 0x10de,
  vendor_profile: 'nvidia-rtx',
  dedicated_vram_mb: 12 * 1024,
  dxr_tier: '1.1',
  cpu_logical_cores: 16,
  display_refresh_hz: 144,
  total_ram_mb: 32 * 1024,
};

const noop = () => {};

function view(over: Partial<SetupSheetViewProps> = {}): string {
  const rec = recommendForHost(probe);
  const current = { profile: { ...STOCK_PROFILES[1], targetFps: 60, compileWorkersCap: 2 }, overrides: {} };
  const rows = buildSetupSheet(current, rec, ['target-fps']);
  const props: SetupSheetViewProps = {
    hardwareSummary: rec.hardwareSummary,
    rows,
    ticked: defaultTicks(rows),
    bias: 'balanced',
    vrr: 'unsure',
    notWired: rec.notWired,
    onToggle: noop,
    onBias: noop,
    onVrr: noop,
    onApply: noop,
    onKeep: noop,
    ...over,
  };
  return renderToStaticMarkup(createElement(SetupSheetView, props));
}

const rowHtml = (html: string, label: string) => {
  const start = html.indexOf(`<th scope="row">${label}`);
  expect(start, label).toBeGreaterThan(-1);
  return html.slice(start, html.indexOf('</tr>', start));
};

describe('Auto-Detect panel before a detect', () => {
  it('offers one Detect key and promises that nothing changes until Apply', () => {
    const html = renderToStaticMarkup(
      createElement(AutoDetectPanel, {
        current: { profile: STOCK_PROFILES[1], overrides: {} },
        touched: [],
        vendor: 'nvidia-rtx',
        detectProbe: async () => null,
        onDetected: noop,
        onApply: noop,
      })
    );
    expect(html).toContain('Detect my hardware');
    expect(html).toContain('Nothing changes until you press Apply');
  });
});

describe('the setup sheet', () => {
  it('shows the detected hardware line', () => {
    expect(view()).toContain('Example GeForce RTX 4070');
  });

  it('gives every row its now value, recommended value, reason and a Certain or Estimate tag', () => {
    const html = view();
    for (const label of [
      'Upscaler',
      'Upscaler quality',
      'Frame generation',
      'Target FPS',
      'Compile workers',
      'Commit reserve',
      'Pipeline pre-warm',
      'Sub-render workers',
      'GPU crash breadcrumbs (DRED)',
    ]) {
      const row = rowHtml(html, label);
      expect(row, label).toMatch(/>(Certain|Estimate)</);
      expect(row.length, label).toBeGreaterThan(200);
    }
  });

  it('a value the user set by hand says so and starts unticked', () => {
    const row = rowHtml(view(), 'Target FPS');
    expect(row).toContain('You set this');
    expect(row).toContain('aria-checked="false"');
  });

  it('a changed row the user did not set starts ticked', () => {
    expect(rowHtml(view(), 'Compile workers')).toContain('aria-checked="true"');
  });

  it('a row that already matches has nothing to tick', () => {
    const rec = recommendForHost(probe);
    const rows = buildSetupSheet({ profile: rec.profile, overrides: { ...rec.overrides } }, rec, []);
    const html = view({ rows, ticked: [] });
    expect(rowHtml(html, 'Compile workers')).toContain('Already set');
    expect(rowHtml(html, 'Compile workers')).not.toContain('role="switch"');
  });

  it('counts the ticked rows on the Apply key and offers to keep the current settings', () => {
    const html = view({ ticked: ['compile-workers', 'target-fps'] });
    expect(html).toContain('Apply 2 ticked');
    expect(html).toContain('Keep my settings');
  });

  it('has the Performance · Balanced · Quality switch and the one display question', () => {
    const html = view({ bias: 'quality', vrr: 'no' });
    for (const word of ['Performance', 'Balanced', 'Quality', 'G-SYNC or FreeSync', 'Not sure']) expect(html).toContain(word);
    expect(html).toMatch(/aria-pressed="true"[^>]*>Quality</);
    expect(html).toMatch(/aria-pressed="true"[^>]*>No</);
  });

  it('asks for the display answer on the FPS cap row while it is "Not sure"', () => {
    const rec = recommendForHost(probe);
    const current = { profile: { ...STOCK_PROFILES[1], targetFps: 30 }, overrides: {} };
    const rows = buildSetupSheet(current, rec, []);
    expect(rowHtml(view({ rows, vrr: 'unsure' }), 'Target FPS')).toContain('Answer the G-SYNC or FreeSync question first');
    expect(rowHtml(view({ rows, vrr: 'yes' }), 'Target FPS')).not.toContain('question first');
    // On a GPU where the answer changes nothing, the hint stays away.
    expect(rowHtml(view({ rows, vrr: 'unsure', vrrMatters: false }), 'Target FPS')).not.toContain('question first');
  });

  it('a value the detected card cannot run shows why, ticked and locked', () => {
    const amd = recommendForHost({ ...probe, adapter_name: 'Example Radeon RX 7800 XT', vendor_id: 0x1002, vendor_profile: 'amd-rdna' });
    const current = { profile: { ...STOCK_PROFILES[1], upscalerMode: 'dlss_sr' as const }, overrides: {} };
    const rows = buildSetupSheet(current, amd, ['upscaler'], 'nvidia-rtx');
    const row = rowHtml(view({ rows, ticked: defaultTicks(rows) }), 'Upscaler');
    expect(row).toContain('cannot run DLSS');
    expect(row).toContain('aria-checked="true"');
    expect(row).toMatch(/role="switch"[^>]*disabled=""/);
  });

  it('lists the advice the Runtime cannot take yet, apart from the sheet', () => {
    const html = view();
    expect(html).toContain('Not sent yet');
    const notSentSection = html.slice(html.indexOf('Not sent yet'));
    expect(notSentSection).toContain('VRAM Budget Shield');
    expect(notSentSection).not.toContain('Commit reserve');
  });
});
