import { describe, expect, it } from 'vitest';
import launcher from '../src-tauri/src/launcher.rs?raw';
import runtimeSettings from '../../crates/larp-game/src/settings.rs?raw';

describe('output sizes', () => {
  it("the launcher's cap list is the Runtime's resolution choices, largest first", () => {
    const deckLine = launcher.match(/pub const OUTPUT_SIZES[^=]*=\s*\[([^;]+)\];/);
    expect(deckLine, 'OUTPUT_SIZES in launcher.rs').not.toBeNull();
    const deck = [...deckLine![1].matchAll(/\((\d+),\s*(\d+)\)/g)].map((m) => `${m[1]}x${m[2]}`);

    const block = runtimeSettings.slice(runtimeSettings.indexOf('key: "resolution"'));
    const choices = block.slice(block.indexOf('choices:'), block.indexOf('],'));
    const runtime = [...choices.matchAll(/c\("(\d+x\d+)"/g)].map((m) => m[1]);

    expect(runtime.length).toBeGreaterThan(0);
    expect(deck).toEqual(runtime);
  });
});
