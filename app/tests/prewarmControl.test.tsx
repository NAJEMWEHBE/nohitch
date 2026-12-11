import { isValidElement, type ReactElement, type ReactNode } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import { PrewarmControl, type PrewarmControlProps } from '../src/components/PrewarmControl';
import { EMPTY_PREWARM_STATUS, type PrewarmStatus } from '../src/contracts/prewarm';

const make = (over: Partial<PrewarmStatus> = {}): PrewarmStatus => ({ ...EMPTY_PREWARM_STATUS, ...over });

const remaining = make({ total: 83530, warm: 81200, remaining: 2330, compute_remaining: 140 });
const complete = make({ total: 83530, warm: 83530, remaining: 0 });
const running = make({
  state: 'running',
  stage: 'compute',
  total: 83530,
  warm: 81300,
  remaining: 330,
  done: 120,
  rate_per_sec: 14.2,
});

const props = (over: Partial<PrewarmControlProps> = {}): PrewarmControlProps => ({
  variant: 'settings',
  status: remaining,
  gameRunning: false,
  desktop: true,
  onStart: () => {},
  onStop: () => {},
  ...over,
});

const html = (over: Partial<PrewarmControlProps> = {}) => renderToStaticMarkup(<PrewarmControl {...props(over)} />);
const plain = (over: Partial<PrewarmControlProps> = {}) =>
  html(over)
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#x27;/g, "'")
    .replace(/\s+/g, ' ');

/** Every <button> element in the tree the component returns (it has no hooks, so it can be called directly). */
function buttons(over: Partial<PrewarmControlProps> = {}): ReactElement<Record<string, unknown>>[] {
  const found: ReactElement<Record<string, unknown>>[] = [];
  const walk = (node: ReactNode): void => {
    if (Array.isArray(node)) return node.forEach(walk);
    if (!isValidElement(node)) return;
    const el = node as ReactElement<Record<string, unknown>>;
    if (el.type === 'button') found.push(el);
    walk(el.props.children as ReactNode);
  };
  walk(PrewarmControl(props(over)));
  return found;
}

describe('PrewarmControl at rest', () => {
  it('offers to pre-compile the remaining shaders and says how many are left', () => {
    expect(plain()).toContain('Pre-compile remaining shaders');
    expect(plain()).toContain('2,330 shaders remaining (140 compute)');
    expect(buttons()[0].props.disabled).toBe(false);
  });

  it('calls onStart when the button is pressed', () => {
    const onStart = vi.fn();
    (buttons({ onStart })[0].props.onClick as () => void)();
    expect(onStart).toHaveBeenCalledTimes(1);
  });

  it('shows the count on the button in Compact Play', () => {
    expect(plain({ variant: 'compact' })).toContain('Pre-compile remaining shaders (2,330 left)');
  });

  it('says all known shaders are compiled, and disables the button, when nothing is left', () => {
    const out = plain({ status: complete });
    expect(out).toContain('All known shaders compiled');
    expect(out).toContain('All 83,530 known shaders compiled');
    expect(buttons({ status: complete })[0].props.disabled).toBe(true);
  });

  it('is disabled with a plain-English reason while the game runs', () => {
    const out = plain({ gameRunning: true });
    expect(out).toContain('Close the running game before pre-compiling shaders.');
    expect(buttons({ gameRunning: true })[0].props.disabled).toBe(true);
  });

  it('does not call onStart while disabled by the game', () => {
    const onStart = vi.fn();
    const b = buttons({ gameRunning: true, onStart })[0];
    // A disabled <button> never fires click in the browser; the handler also refuses.
    (b.props.onClick as () => void)();
    expect(onStart).not.toHaveBeenCalled();
  });

  it('is disabled in the browser preview and says it needs the desktop app', () => {
    const out = plain({ desktop: false, status: null });
    expect(out).toMatch(/works only in the NoHitch Control Deck desktop app/);
    expect(buttons({ desktop: false, status: null })[0].props.disabled).toBe(true);
  });

  it('can start before the status is known on the desktop (the backend decides)', () => {
    expect(buttons({ status: null })[0].props.disabled).toBe(false);
  });

  it('shows the reason a start was refused', () => {
    expect(plain({ error: 'The game is running.' })).toContain('The game is running.');
  });
});

describe('PrewarmControl while running', () => {
  it('shows a progress bar, the live count with its rate, and a Stop button', () => {
    const out = html({ status: running });
    expect(out).toContain('role="progressbar"');
    expect(out).toContain('aria-valuenow="27"');
    expect(plain({ status: running })).toContain('Compiling compute shaders: 120 / 450 (14.2/s)');
    expect(plain({ status: running })).toContain('Stop (keeps finished shaders)');
    expect(plain({ status: running })).not.toContain('Pre-compile remaining shaders');
  });

  it('uses a short Stop on Compact Play', () => {
    const labels = buttons({ status: running, variant: 'compact' }).map((b) => b.props.children);
    expect(labels).toContain('Stop');
  });

  it('calls onStop when Stop is pressed', () => {
    const onStop = vi.fn();
    const stop = buttons({ status: running, onStop })[0];
    expect(stop.props.disabled).toBe(false);
    (stop.props.onClick as () => void)();
    expect(onStop).toHaveBeenCalledTimes(1);
  });

  it('shows Stopping while it winds down, with the button disabled', () => {
    const stopping = make({ ...running, state: 'stopping' });
    expect(plain({ status: stopping })).toContain('Stopping');
    expect(buttons({ status: stopping })[0].props.disabled).toBe(true);
  });

  it('keeps the bar fill width at the same percent', () => {
    expect(html({ status: running })).toContain('width:26.666');
  });
});

describe('PrewarmControl follows the Control Deck look', () => {
  it('uses the deck bar and key classes, no pills and no monospace', () => {
    const out = html({ status: running });
    expect(out).toContain('kd-bar-track');
    expect(out).toContain('kd-bar-fill');
    expect(out).toContain('kd-key');
    expect(out).not.toMatch(/pill|monospace|border-radius/i);
  });
});
