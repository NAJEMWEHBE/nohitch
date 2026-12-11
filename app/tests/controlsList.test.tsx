import { describe, expect, it } from 'vitest';
import { renderToStaticMarkup } from 'react-dom/server';
import { ControlsList } from '../src/components/ControlsList';

const text = () =>
  renderToStaticMarkup(<ControlsList />)
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#x27;/g, "'")
    .replace(/\s+/g, ' ');

describe('the Controls block', () => {
  // The Deck cannot see the Runtime's folder from here: the standalone exe
  // downloads carry neither file, so each claim names the file it needs.
  it('ties keyboard and mouse to bindings.ini beside the Runtime', () => {
    expect(text()).toMatch(/With bindings\.ini next to nohitch-runtime\.exe[^.]*, keyboard and mouse play as an Xbox controller/);
  });

  it('ties PlayStation pads to SDL3.dll beside the Runtime', () => {
    expect(text()).toMatch(/PlayStation controller needs SDL3\.dll next to nohitch-runtime\.exe/);
  });

  it('says the list is the release layout, not the file on disk', () => {
    expect(text()).toContain("This list is the release's layout");
  });
});
