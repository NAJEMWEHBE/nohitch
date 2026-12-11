import { describe, expect, it } from 'vitest';
import { LAUNCHER_EXTRAS } from '../src/contracts/launch';
import launcher from '../src-tauri/src/launcher.rs?raw';

describe('what the launcher adds beside the settings', () => {
  it('names every variable build_launch_plan pushes on its own', () => {
    const plan = launcher.slice(launcher.indexOf('pub fn build_launch_plan('), launcher.indexOf('Ok(LaunchPlan {'));
    const pushed = [...plan.matchAll(/env\.push\(\("([A-Z_]+)"/g)].map((m) => m[1]).sort();
    const shown = LAUNCHER_EXTRAS.map((line) => line.split('=')[0]).sort();
    expect(pushed.length).toBeGreaterThan(0);
    expect(shown).toEqual(pushed);
  });
});
