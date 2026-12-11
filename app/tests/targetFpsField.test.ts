import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import { TargetFpsField } from '../src/components/ProfilesPanel';
import { parseTargetFps } from '../src/contracts/launch';

describe('typing a target FPS', () => {
  it('takes a whole number from 1 to 1000, written any plain way', () => {
    expect(parseTargetFps('144')).toBe(144);
    expect(parseTargetFps(' 60 ')).toBe(60);
    expect(parseTargetFps('1')).toBe(1);
    expect(parseTargetFps('1000')).toBe(1000);
  });

  it('gives nothing for an empty, partial or out-of-range entry, so the field keeps the old value', () => {
    for (const bad of ['', '0', '1001', '-5', '59.5', 'abc', '1e3', '   ']) expect(parseTargetFps(bad), bad).toBeNull();
  });

  it('shows the saved value in the field until a new one is committed', () => {
    const html = renderToStaticMarkup(createElement(TargetFpsField, { value: 75, onCommit: () => {} }));
    expect(html).toContain('value="75"');
    expect(html).toContain('aria-label="Target FPS"');
  });
});
