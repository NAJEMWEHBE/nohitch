/// <reference types="vite/client" />
import { afterEach, describe, expect, it, vi } from 'vitest';
import { describeClearCacheResult } from '../src/contracts/cacheClear';
import { clearDerivedShaderCache } from '../src/services/tauriBridge';
import LIB_RS from '../src-tauri/src/lib.rs?raw';

/**
 * Invoke keys a Tauri command takes: its parameters except injected `State`, with Tauri v2's
 * snake_case -> camelCase mapping.
 */
function rustCommandArgs(command: string): string[] {
  const match = LIB_RS.match(new RegExp(`#\\[tauri::command\\]\\s*fn ${command}\\s*\\(([^)]*)\\)`));
  if (!match) throw new Error(`command ${command} not found in lib.rs`);
  let params = match[1];
  // Drop generic arguments (they contain commas): `Option<String>` -> `Option`.
  while (/<[^<>]*>/.test(params)) params = params.replace(/<[^<>]*>/g, '');
  return params
    .split(',')
    .map((p) => p.trim())
    .filter(Boolean)
    .map((p) => {
      const [name, ...type] = p.split(':');
      return { name: name.trim(), type: type.join(':').trim() };
    })
    .filter((p) => !/(^|::)State$/.test(p.type))
    .map((p) => p.name.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase()));
}

const backendResult = {
  cache_dir: 'X:\\LocalAppData\\larp\\cache\\shaders',
  save_dir: 'X:\\LocalAppData\\larp\\data',
  removed_files: 3,
  skipped_files: 1,
  reclaimed_bytes: 5 * 1024 * 1024,
};

describe('clear shader cache result', () => {
  it('turns the backend object into a readable sentence', () => {
    const text = describeClearCacheResult(backendResult);
    expect(typeof text).toBe('string');
    expect(text).toMatch(/Removed 3 shader cache files/);
    expect(text).toMatch(/5\.0 MB/);
    expect(text).toContain(backendResult.cache_dir);
    expect(text).toMatch(/1 other file left alone/);
    expect(text).toMatch(/save data.*not touched/i);
  });

  it('says plainly when there was nothing to clear', () => {
    const text = describeClearCacheResult({ ...backendResult, removed_files: 0, skipped_files: 0, reclaimed_bytes: 0 });
    expect(text).toMatch(/nothing to clear/i);
    expect(text).toContain(backendResult.cache_dir);
  });

  it('never returns a non-string for odd payloads', () => {
    for (const odd of [null, undefined, 42, 'done', [], { removed_files: 'x' }]) {
      expect(typeof describeClearCacheResult(odd)).toBe('string');
    }
  });
});

describe('clear_derived_shader_cache bridge', () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it('sends only argument names the Rust command declares', async () => {
    const invoke = vi.fn(async () => backendResult);
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    await clearDerivedShaderCache({ cacheDir: 'X:\\c\\shaders', saveDir: 'X:\\d\\data' });
    const [cmd, args] = invoke.mock.calls[0] as unknown as [string, Record<string, unknown> | undefined];
    expect(cmd).toBe('clear_derived_shader_cache');
    const rustArgs = rustCommandArgs('clear_derived_shader_cache');
    expect(rustArgs.sort()).toEqual(['cacheDir', 'saveDir']);
    expect(Object.keys(args ?? {}).sort()).toEqual(rustArgs);
    expect(args).toEqual({ cacheDir: 'X:\\c\\shaders', saveDir: 'X:\\d\\data' });
  });

  it('lets the backend pick the Runtime folders when no override is given', async () => {
    const invoke = vi.fn(async () => backendResult);
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke } });
    await clearDerivedShaderCache();
    const [, args] = invoke.mock.calls[0] as unknown as [string, Record<string, unknown> | undefined];
    expect(args ?? {}).toEqual({});
  });

  it('resolves to text, never the raw backend object (React cannot render an object child)', async () => {
    vi.stubGlobal('window', { __TAURI_INTERNALS__: { invoke: async () => backendResult } });
    const message = await clearDerivedShaderCache();
    expect(typeof message).toBe('string');
    expect(message).toMatch(/Removed 3 shader cache files/);
  });

  it('turns a backend refusal into text', async () => {
    vi.stubGlobal('window', {
      __TAURI_INTERNALS__: {
        invoke: async () => {
          throw 'refusing operation: save_dir is nested inside cache_dir';
        },
      },
    });
    const message = await clearDerivedShaderCache();
    expect(message).toMatch(/^Cache clear refused: .*nested/);
  });
});
