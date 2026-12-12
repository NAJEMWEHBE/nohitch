/// <reference types="vite/client" />
/**
 * IPC contract between the Control Deck web UI and its Tauri backend.
 *
 * v1.0.1 shipped with the UI calling backend commands that did not exist, and the
 * host probe's field names differed between the two sides; no test noticed. This file
 * fails when:
 *   1. the UI invokes a command the backend does not register;
 *   2. the UI sends argument names the command does not take, or leaves out a required one;
 *   3. the UI's `invoke<T>` result type does not match what the command returns, or a
 *      field a UI interface declares is missing from (or typed differently in) the
 *      backend's JSON. The JSON samples come from `src-tauri/tests/ipc_fixtures.rs`
 *      (`tests/fixtures/ipc/*.json`), which fails itself when they drift from Rust.
 */
import { describe, expect, it } from 'vitest';
import type * as ts from 'typescript';
import backendSource from '../src-tauri/src/lib.rs?raw';
import {
  acceptedKinds,
  compareInterfaceWithSample,
  findInvokeCalls,
  indexTypes,
  parseSource,
  readRustCommand,
  referencedInterfaces,
  registeredCommands,
  type InvokeCall,
  type RustReturn,
} from './support/ipcContract';

const uiSourceText = import.meta.glob(['../src/**/*.ts', '../src/**/*.tsx'], {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const fixtureJson = import.meta.glob('./fixtures/ipc/*.json', {
  import: 'default',
  eager: true,
}) as Record<string, unknown>;

const fixtures = new Map(
  Object.entries(fixtureJson).map(([path, value]) => [path.replace(/^.*\/(.+)\.json$/, '$1'), value])
);

const uiFiles = Object.entries(uiSourceText).map(([path, text]) => parseSource(path.replace(/^\.\.\//, ''), text));
const typeIndex = indexTypes(uiFiles);
const invokes: InvokeCall[] = uiFiles.flatMap(findInvokeCalls);
const registered = registeredCommands(backendSource);
const backend = new Map(registered.map((name) => [name, readRustCommand(backendSource, name)]));

const at = (c: InvokeCall) => `${c.file}:${c.line}`;

function describeReturn(r: RustReturn): string {
  if (r.kind === 'void' || r.kind === 'unknown') return r.kind;
  const base = r.kind === 'struct' ? r.name : r.kind;
  return r.nullable ? `${base} | null` : base;
}

/** Problems with the `T` in `invoke<T>` against what the command really returns. */
function checkResultType(call: InvokeCall, returns: RustReturn): string[] {
  const where = `${at(call)} invoke<${call.resultType?.getText(call.sourceFile) ?? '(none)'}>('${call.command}')`;
  if (returns.kind === 'void' || returns.kind === 'unknown') return [];

  const typeNode: ts.TypeNode | null = call.resultType;
  if (returns.kind === 'struct') {
    const named = typeNode ? referencedInterfaces(typeNode, typeIndex) : [];
    if (named.length === 0) {
      return [`${where}: the backend returns the struct ${returns.name}; type the call with a UI interface for it`];
    }
    const sample = fixtures.get(returns.name);
    if (sample === undefined) {
      return [
        `${where}: no fixture tests/fixtures/ipc/${returns.name}.json; add a sample of ${returns.name} to src-tauri/tests/ipc_fixtures.rs and run it with UPDATE_IPC_FIXTURES=1`,
      ];
    }
    return named.flatMap((name) => compareInterfaceWithSample(name, sample, typeIndex)).map((p) => `${where}: ${p}`);
  }

  if (!typeNode) return [];
  const accepted = acceptedKinds(typeNode, typeIndex);
  if (accepted.has('any')) return [];
  const problems: string[] = [];
  if (!accepted.has(returns.kind)) problems.push(`${where}: the backend returns ${describeReturn(returns)}`);
  if (returns.nullable && !accepted.has('null')) problems.push(`${where}: the backend can return null`);
  return problems;
}

describe('IPC contract: the readers see the real code', () => {
  it('finds the backend command list and the UI invoke calls', () => {
    expect(registered.length).toBeGreaterThanOrEqual(10);
    expect(registered).toContain('probe_host_environment');
    expect(invokes.length).toBeGreaterThanOrEqual(8);
    expect(invokes.map((c) => c.command)).toContain('probe_host_environment');
  });

  it('every command name the UI invokes is a plain string literal', () => {
    expect(invokes.filter((c) => c.command === null).map(at)).toEqual([]);
  });

  it('has a fixture for each type the shape check needs', () => {
    expect([...fixtures.keys()].sort()).toEqual(
      expect.arrayContaining(['HostProbeReport', 'RuntimeProcessStatus', 'StallEnvelope', 'TelemetryEnvelope'])
    );
  });
});

describe('IPC contract: UI <-> Tauri backend', () => {
  it('the UI only invokes commands the backend registers', () => {
    const unknown = invokes
      .filter((c) => c.command !== null && !backend.has(c.command))
      .map((c) => `${at(c)} invokes '${c.command}', which the backend does not register`);
    expect(unknown).toEqual([]);
  });

  it('the UI sends exactly the argument names each command takes', () => {
    const problems: string[] = [];
    for (const call of invokes) {
      const cmd = call.command ? backend.get(call.command) : undefined;
      if (!cmd) continue;
      if (call.argKeys === null) {
        problems.push(`${at(call)} '${cmd.name}': pass the arguments as an object literal so they can be checked`);
        continue;
      }
      const known = new Set(cmd.params.map((p) => p.jsName));
      for (const key of call.argKeys) {
        if (!known.has(key)) {
          problems.push(
            `${at(call)} '${cmd.name}' sends '${key}', which it does not take (takes: ${[...known].join(', ') || 'nothing'})`
          );
        }
      }
      for (const p of cmd.params) {
        if (!p.optional && !call.argKeys.includes(p.jsName)) {
          problems.push(`${at(call)} '${cmd.name}' leaves out the required argument '${p.jsName}'`);
        }
      }
    }
    expect(problems).toEqual([]);
  });

  it('checks array elements and tuple positions, not only that a field is an array', () => {
    const status = fixtures.get('RuntimeProcessStatus') as Record<string, unknown>;
    expect(compareInterfaceWithSample('RuntimeProcessStatus', status, typeIndex)).toEqual([]);
    // log_tail is string[] in the UI: numbers must be caught.
    const numbers = compareInterfaceWithSample('RuntimeProcessStatus', { ...status, log_tail: [1, 2] }, typeIndex);
    expect(numbers.join('\n')).toMatch(/log_tail\[0\]/);

    // sent_env is Array<[string, string]>: a number in the value position must be caught.
    const launch = fixtures.get('LaunchOutcome') as Record<string, unknown>;
    expect(compareInterfaceWithSample('RuntimeLaunchResult', launch, typeIndex)).toEqual([]);
    const badPair = compareInterfaceWithSample('RuntimeLaunchResult', { ...launch, sent_env: [['LARP_X', 8]] }, typeIndex);
    expect(badPair.join('\n')).toMatch(/sent_env\[0\]\[1\]/);
    const shortPair = compareInterfaceWithSample('RuntimeLaunchResult', { ...launch, sent_env: [['LARP_X']] }, typeIndex);
    expect(shortPair.join('\n')).toMatch(/sent_env\[0\]/);
  });

  it("each invoke's result type matches what the backend returns, field by field", () => {
    const problems = invokes.flatMap((call) => {
      const cmd = call.command ? backend.get(call.command) : undefined;
      return cmd ? checkResultType(call, cmd.returns) : [];
    });
    expect(problems).toEqual([]);
  });
});
