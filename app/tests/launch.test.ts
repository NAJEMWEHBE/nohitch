import { describe, expect, it } from 'vitest';
import { STOCK_PROFILES } from '../src/contracts/telemetry';
import {
  RUNTIME_WIRED_PROFILE_FIELDS,
  barWidthPercent,
  buildRuntimeLaunchRequest,
  describeRuntimeStatus,
  listUnwiredProfileFields,
  validateTitleExePath,
} from '../src/contracts/launch';

describe('real Runtime launch contract', () => {
  const profile = STOCK_PROFILES[1];

  it('accepts only an absolute path to a .exe the user picked', () => {
    expect(validateTitleExePath('')).toMatch(/pick/i);
    expect(validateTitleExePath('   ')).toMatch(/pick/i);
    expect(validateTitleExePath('title.exe')).toMatch(/full path/i);
    expect(validateTitleExePath('D:\\Titles\\readme.txt')).toMatch(/\.exe/i);
    expect(validateTitleExePath('D:\\Titles\\Some Title\\title.exe')).toBeNull();
    expect(validateTitleExePath('\\\\server\\share\\title.EXE')).toBeNull();
  });

  it('builds a request carrying only settings the Runtime really reads', () => {
    const req = buildRuntimeLaunchRequest(profile, 'D:\\Titles\\title.exe', true);
    expect(req).toEqual({
      titleExe: 'D:\\Titles\\title.exe',
      settings: {
        telemetry: true,
        pipelineWorkers: profile.compileWorkersCap,
        targetFps: profile.targetFps,
        upscalerMode: profile.upscalerMode,
        upscalerQuality: 'quality',
        presentMode: profile.presentMode,
        subrenderWorkers: profile.subrenderWorkers,
        dredAlwaysOn: false,
        prewarmMode: 'smart',
        commitReserveGb: profile.commitReserveGb,
      },
    });
    expect(buildRuntimeLaunchRequest(profile, 'D:\\Titles\\title.exe', false).settings.telemetry).toBe(false);
  });

  it('refuses to build a request for an invalid title path', () => {
    expect(() => buildRuntimeLaunchRequest(profile, 'notes.txt', true)).toThrow();
  });

  it('marks every profile field the Runtime ignores as not wired', () => {
    expect(RUNTIME_WIRED_PROFILE_FIELDS).toContain('compileWorkersCap');
    expect(RUNTIME_WIRED_PROFILE_FIELDS).toContain('commitReserveGb');
    const unwired = listUnwiredProfileFields().map((f) => f.field);
    expect(unwired).not.toContain('commitReserveGb');
    expect(unwired).toContain('precisionGuardStrict');
    expect(unwired).toContain('vramShieldEnabled');
    expect(unwired).not.toContain('compileWorkersCap');
    expect(unwired).not.toContain('targetFps');
    expect(unwired).not.toContain('upscalerMode');
    expect(unwired).not.toContain('presentMode');
    expect(unwired).not.toContain('subrenderWorkers');
  });

  it('gives a usable bar width even when a budget is zero', () => {
    expect(barWidthPercent(0, 0)).toBe(0);
    expect(barWidthPercent(5, 10)).toBe(50);
    expect(barWidthPercent(20, 10)).toBe(100);
  });

  it('describes the real Runtime process state, including its exit code and last output', () => {
    expect(describeRuntimeStatus(null)).toMatch(/not started/i);
    expect(
      describeRuntimeStatus({ running: true, pid: 4242, exit_code: null, log_tail: [], log_path: 'x' })
    ).toMatch(/running.*4242/i);
    expect(
      describeRuntimeStatus({ running: false, pid: 4242, exit_code: 0, log_tail: [], log_path: 'x' })
    ).toMatch(/ended.*exit code 0/i);
    // Exit code 0 can come from a launcher stub whose successor failed, so the
    // Deck never claims "normally" and still shows the last output line.
    const zero = describeRuntimeStatus({
      running: false,
      pid: 4242,
      exit_code: 0,
      log_tail: ['relaunching', 'Error: successor could not start'],
      log_path: 'x',
    });
    expect(zero).not.toMatch(/normally/i);
    expect(zero).toContain('successor could not start');
    const failed = describeRuntimeStatus({
      running: false,
      pid: 4242,
      exit_code: 1,
      log_tail: ['first line', 'Error: title image could not be mapped'],
      log_path: 'x',
    });
    expect(failed).toMatch(/stopped.*exit code 1/i);
    expect(failed).toContain('title image could not be mapped');
  });
});
