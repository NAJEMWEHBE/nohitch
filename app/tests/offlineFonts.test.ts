/// <reference types="vite/client" />
import { describe, expect, it } from 'vitest';
import indexHtml from '../index.html?raw';
import mainTsx from '../src/main.tsx?raw';
import fontsCss from '../src/styles/fonts.css?raw';

/** The Deck claims to run fully offline: no font (or anything else) may come from Google's font CDN. */
const FORBIDDEN_HOSTS = ['fonts.googleapis.com', 'fonts.gstatic.com'];

const sources: Record<string, string> = {
  'index.html': indexHtml,
  ...import.meta.glob<string>('../src/**/*.{css,ts,tsx,html}', { query: '?raw', import: 'default', eager: true }),
};

describe('offline fonts', () => {
  it('scans index.html and every source file under app/src', () => {
    const names = Object.keys(sources);
    expect(names.length).toBeGreaterThan(5);
    expect(names.some((f) => f.endsWith('.css'))).toBe(true);
    expect(names.some((f) => f.endsWith('.tsx'))).toBe(true);
    // A file read back empty would pass the scan below without being checked.
    const empty = Object.entries(sources)
      .filter(([, text]) => typeof text !== 'string' || text.trim().length === 0)
      .map(([name]) => name);
    expect(empty).toEqual([]);
  });

  it('never references the Google font CDN', () => {
    const offenders = Object.entries(sources)
      .filter(([, text]) => FORBIDDEN_HOSTS.some((host) => text.toLowerCase().includes(host)))
      .map(([name]) => name);
    expect(offenders).toEqual([]);
  });

  it('bundles all four font families locally with OFL-1.1 notices', () => {
    expect(mainTsx).toMatch(/import\s+'\.\/styles\/fonts\.css'/);
    expect(fontsCss).toMatch(/@fontsource-variable\/archivo/);
    expect(fontsCss).toMatch(/@fontsource\/barlow-semi-condensed/);
    expect(fontsCss).toMatch(/@fontsource\/ibm-plex-sans-arabic/);
    expect(fontsCss).toMatch(/@fontsource\/ibm-plex-sans\/cyrillic-/);
    expect(fontsCss).toMatch(/OFL-1\.1/);
  });
});
