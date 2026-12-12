import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { StallDiagnosticsPanel } from '../src/components/StallDiagnosticsPanel';
import { adaptRuntimeStall } from '../src/contracts/runtimeFeed';
import deckCss from '../src/styles/deck.css?raw';

const stalls = [4, 9].map(
  (frame) =>
    adaptRuntimeStall({ schema: 'nohitch.stall.v1', taken_us: frame, frame, stalled_ms: 70, kind: 'gpu_hang' })!
);

function render(injectDisabledReason: string | null = null): string {
  return renderToStaticMarkup(
    createElement(StallDiagnosticsPanel, {
      stalls,
      selectedStall: null,
      onSelectStall: () => {},
      onInjectStall: () => {},
      injectDisabledReason,
    })
  );
}

describe('Stall Diagnostics can be used from the keyboard', () => {
  it('every incident row has a native button to select it', () => {
    const rows = render().split('<tr').slice(2); // skip the header row
    expect(rows).toHaveLength(stalls.length);
    rows.forEach((row, i) => {
      expect(row).toMatch(/<button[^>]*type="button"/);
      expect(row).toContain(`#${stalls[i].frame_index}`);
    });
  });
});

describe('simulated incidents stay out of a live capture', () => {
  it('the inject buttons are disabled, with the reason, while a live Runtime is attached', () => {
    const html = render('Not available while a live Runtime is attached');
    const injects = html.match(/<button[^>]*>(GPU spike|Shader burst|Commit pressure|Display sleep)/g) ?? [];
    expect(injects).toHaveLength(4);
    for (const b of injects) expect(b).toMatch(/disabled=""/);
    expect(html).toContain('Not available while a live Runtime is attached');
  });

  it('they stay usable on the replay feed', () => {
    const injects = render(null).match(/<button[^>]*>(GPU spike|Shader burst|Commit pressure|Display sleep)/g) ?? [];
    expect(injects).toHaveLength(4);
    for (const b of injects) expect(b).not.toMatch(/disabled/);
  });
});

describe('keyboard focus stays visible on the chamfered keys', () => {
  it('.kd-key, which clips its own outline, draws its focus ring inside the clip', () => {
    const rule = deckCss.match(/\.kd-key:focus-visible\s*\{([^}]*)\}/);
    expect(rule, '.kd-key:focus-visible rule').not.toBeNull();
    expect(rule![1]).toMatch(/outline-offset:\s*-\d+px/);
  });
});
