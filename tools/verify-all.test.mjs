import { describe, it } from 'node:test';
import assert from 'node:assert/strict';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

import {
  parseArgs,
  buildVerificationPlan,
  runVerificationPlan,
  formatJsonReport,
  formatHumanReport,
} from './verify-all.mjs';

const THIS_DIR = path.dirname(fileURLToPath(import.meta.url));
const CLI_PATH = path.join(THIS_DIR, 'verify-all.mjs');

function createSyntheticRepo({ failShaderAudit = false, includeApp = true } = {}) {
  const repoDir = fs.mkdtempSync(path.join(os.tmpdir(), 'nohitch-verify-test-'));
  const toolsDir = path.join(repoDir, 'tools');
  fs.mkdirSync(toolsDir, { recursive: true });

  fs.writeFileSync(
    path.join(toolsDir, 'privacy-check.mjs'),
    "process.stdout.write('privacy-ok\\n');\n",
    'utf8',
  );

  fs.writeFileSync(
    path.join(toolsDir, 'shader-audit.mjs'),
    failShaderAudit
      ? "process.stderr.write('precision violation detected\\n');\nprocess.exit(1);\n"
      : "process.stdout.write('shader-ok\\n');\n",
    'utf8',
  );

  const testFiles = [
    'privacy-check.test.mjs',
    'shader-audit.test.mjs',
    'bench-harness.test.mjs',
    'preflight-cli.test.mjs',
  ];
  for (const fileName of testFiles) {
    fs.writeFileSync(
      path.join(toolsDir, fileName),
      "import { test } from 'node:test';\nimport assert from 'node:assert/strict';\ntest('passes', () => { assert.equal(1 + 1, 2); });\n",
      'utf8',
    );
  }

  if (includeApp) {
    const appDir = path.join(repoDir, 'app');
    fs.mkdirSync(appDir, { recursive: true });
    fs.writeFileSync(
      path.join(appDir, 'run-test.mjs'),
      "process.stdout.write('app-test-ok\\n');\n",
      'utf8',
    );
    fs.writeFileSync(
      path.join(appDir, 'run-build.mjs'),
      "process.stdout.write('app-build-ok\\n');\n",
      'utf8',
    );
    fs.writeFileSync(
      path.join(appDir, 'package.json'),
      JSON.stringify(
        {
          name: 'control-deck-fixture',
          version: '1.0.0',
          private: true,
          scripts: {
            test: 'node run-test.mjs',
            build: 'node run-build.mjs',
          },
        },
        null,
        2,
      ),
      'utf8',
    );
  }

  return repoDir;
}

describe('verify-all master verification runner', () => {
  it('all-pass plan exits 0 and runs every enabled step in order', () => {
    const virtualRoot = path.resolve('virtual-nohitch-repo');
    const steps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: true,
      platform: 'win32',
    });

    const executedIds = [];
    const report = runVerificationPlan(steps, (step) => {
      executedIds.push(step.id);
      return { ok: true, exitCode: 0, durationMs: 12.5 };
    });

    assert.equal(report.ok, true);
    assert.equal(report.exitCode, 0);
    assert.deepEqual(executedIds, [
      'privacy-check',
      'shader-audit',
      'node-tool-tests',
      'app-unit-tests',
      'app-build',
    ]);
    assert.deepEqual(report.summary, {
      total: 5,
      passed: 5,
      failed: 0,
      skipped: 0,
    });
    assert.equal(report.totalDurationMs, 62.5);
    assert.deepEqual(report.failedSteps, []);

    const human = formatHumanReport(report);
    assert.match(human, /OVERALL: \[PASS\]/);
    assert.match(human, /\[PASS\] Privacy & secret scan \[privacy-check\] — 12\.50 ms/);
  });

  it('single failing gate causes overall FAIL (exit 1) and names the failing step', () => {
    const virtualRoot = path.resolve('virtual-nohitch-repo');
    const steps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: true,
      platform: 'win32',
    });

    const executedIds = [];
    const report = runVerificationPlan(steps, (step) => {
      executedIds.push(step.id);
      if (step.id === 'shader-audit') {
        return {
          ok: false,
          exitCode: 1,
          durationMs: 9.25,
          stderr: 'mediump float forbidden in fragment stage',
        };
      }
      return { ok: true, exitCode: 0, durationMs: 5 };
    });

    assert.equal(report.ok, false);
    assert.equal(report.exitCode, 1);
    assert.equal(executedIds.length, 5);
    assert.deepEqual(report.failedSteps, ['shader-audit']);
    assert.deepEqual(report.failedStepNames, ['Shader Precision Guard audit']);
    assert.deepEqual(report.summary, {
      total: 5,
      passed: 4,
      failed: 1,
      skipped: 0,
    });

    const human = formatHumanReport(report);
    assert.match(human, /OVERALL: \[FAIL\]/);
    assert.match(human, /\[FAIL\] Shader Precision Guard audit \[shader-audit\]/);
    assert.match(human, /Failed steps: Shader Precision Guard audit \(shader-audit\)/);
  });

  it('fail-fast mode stops immediately after the first failing gate', () => {
    const virtualRoot = path.resolve('virtual-nohitch-repo');
    const steps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: true,
      platform: 'win32',
    });

    const executedIds = [];
    const report = runVerificationPlan(
      steps,
      (step) => {
        executedIds.push(step.id);
        if (step.id === 'shader-audit') {
          return { ok: false, exitCode: 2, durationMs: 4 };
        }
        return { ok: true, exitCode: 0, durationMs: 3 };
      },
      { failFast: true },
    );

    assert.equal(report.ok, false);
    assert.equal(report.exitCode, 1);
    assert.equal(report.failFast, true);
    assert.deepEqual(executedIds, ['privacy-check', 'shader-audit']);
    assert.deepEqual(report.summary, {
      total: 5,
      passed: 1,
      failed: 1,
      skipped: 3,
    });

    const skippedSteps = report.steps.filter((s) => s.status === 'skip');
    assert.equal(skippedSteps.length, 3);
    for (const s of skippedSteps) {
      assert.equal(s.skipReason, 'fail-fast');
    }
  });

  it('--skip-app omits app steps from execution and --no-build skips only build', () => {
    const skipAppOptions = parseArgs(['--root', '.', '--skip-app']);
    const skipAppSteps = buildVerificationPlan({
      ...skipAppOptions,
      hasAppPackageJson: true,
      platform: 'win32',
    });

    const ranWithSkipApp = [];
    const skipAppReport = runVerificationPlan(skipAppSteps, (step) => {
      ranWithSkipApp.push(step.id);
      return { ok: true, exitCode: 0, durationMs: 2 };
    });

    assert.equal(skipAppReport.ok, true);
    assert.deepEqual(ranWithSkipApp, [
      'privacy-check',
      'shader-audit',
      'node-tool-tests',
    ]);
    assert.equal(skipAppReport.summary.skipped, 2);
    assert.equal(
      skipAppReport.steps.find((s) => s.id === 'app-unit-tests').skipReason,
      '--skip-app',
    );
    assert.equal(
      skipAppReport.steps.find((s) => s.id === 'app-build').skipReason,
      '--skip-app',
    );

    const noBuildOptions = parseArgs(['--root', '.', '--no-build']);
    const noBuildSteps = buildVerificationPlan({
      ...noBuildOptions,
      hasAppPackageJson: true,
      platform: 'win32',
    });

    const ranWithNoBuild = [];
    const noBuildReport = runVerificationPlan(noBuildSteps, (step) => {
      ranWithNoBuild.push(step.id);
      return { ok: true, exitCode: 0, durationMs: 2 };
    });

    assert.equal(noBuildReport.ok, true);
    assert.deepEqual(ranWithNoBuild, [
      'privacy-check',
      'shader-audit',
      'node-tool-tests',
      'app-unit-tests',
    ]);
    assert.equal(
      noBuildReport.steps.find((s) => s.id === 'app-build').skipReason,
      '--no-build',
    );
  });

  it('skips app steps automatically when app/package.json is absent', () => {
    const virtualRoot = path.resolve('virtual-no-app-repo');
    const steps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: false,
      platform: 'win32',
    });

    const ranIds = [];
    const report = runVerificationPlan(steps, (step) => {
      ranIds.push(step.id);
      return { ok: true, exitCode: 0, durationMs: 1 };
    });

    assert.equal(report.ok, true);
    assert.deepEqual(ranIds, [
      'privacy-check',
      'shader-audit',
      'node-tool-tests',
    ]);
    assert.equal(
      report.steps.find((s) => s.id === 'app-unit-tests').skipReason,
      'no app/package.json',
    );
    assert.equal(
      report.steps.find((s) => s.id === 'app-build').skipReason,
      'no app/package.json',
    );
  });

  it('--with-rust appends cargo test --workspace step and omits it by default', () => {
    const virtualRoot = path.resolve('virtual-nohitch-repo');
    const defaultSteps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: true,
    });
    assert.equal(
      defaultSteps.some((s) => s.id === 'rust-workspace-tests'),
      false,
    );

    const rustOptions = parseArgs(['--root', '.', '--with-rust']);
    const rustSteps = buildVerificationPlan({
      ...rustOptions,
      hasAppPackageJson: true,
    });
    assert.equal(rustSteps.length, 6);

    const rustStep = rustSteps[rustSteps.length - 1];
    assert.equal(rustStep.id, 'rust-workspace-tests');
    assert.equal(rustStep.command, 'cargo');
    assert.deepEqual(rustStep.args, ['test', '--workspace']);
    assert.equal(rustStep.enabled, true);
  });

  it('JSON output matches the required CI summary schema', () => {
    const virtualRoot = path.resolve('virtual-nohitch-repo');
    const steps = buildVerificationPlan({
      root: virtualRoot,
      hasAppPackageJson: true,
      skipApp: true,
      withRust: true,
      platform: 'win32',
    });

    const report = runVerificationPlan(
      steps,
      () => ({ ok: true, exitCode: 0, durationMs: 10 }),
      { root: virtualRoot, failFast: false },
    );

    const rawJson = formatJsonReport(report);
    const parsed = JSON.parse(rawJson);

    assert.equal(parsed.schemaVersion, 1);
    assert.equal(typeof parsed.ok, 'boolean');
    assert.equal(parsed.ok, true);
    assert.equal(parsed.exitCode, 0);
    assert.equal(parsed.root, virtualRoot);
    assert.equal(parsed.failFast, false);
    assert.equal(typeof parsed.totalDurationMs, 'number');
    assert.deepEqual(parsed.summary, {
      total: 6,
      passed: 4,
      failed: 0,
      skipped: 2,
    });
    assert.deepEqual(parsed.failedSteps, []);
    assert.deepEqual(parsed.failedStepNames, []);
    assert.equal(Array.isArray(parsed.steps), true);
    assert.equal(parsed.steps.length, 6);

    for (const step of parsed.steps) {
      assert.equal(typeof step.id, 'string');
      assert.equal(typeof step.name, 'string');
      assert.ok(['pass', 'fail', 'skip'].includes(step.status));
      assert.equal(typeof step.durationMs, 'number');
      assert.equal(typeof step.command, 'string');
      assert.equal(Array.isArray(step.args), true);
      assert.equal(typeof step.cwd, 'string');
      assert.ok(step.exitCode === null || typeof step.exitCode === 'number');
      assert.ok(step.skipReason === null || typeof step.skipReason === 'string');
      assert.ok(step.error === null || typeof step.error === 'string');
    }
  });

  it('real CLI invocation passes all 5 gates against a synthetic repo (--json)', () => {
    const repoDir = createSyntheticRepo({ failShaderAudit: false, includeApp: true });
    try {
      const res = spawnSync(
        process.execPath,
        [CLI_PATH, '--root', repoDir, '--json'],
        {
          encoding: 'utf8',
          windowsHide: true,
        },
      );

      assert.equal(res.error, undefined);
      assert.equal(res.status, 0, `stderr: ${res.stderr}\nstdout: ${res.stdout}`);
      assert.equal(res.stderr, '');

      const parsed = JSON.parse(res.stdout);
      assert.equal(parsed.ok, true);
      assert.equal(parsed.exitCode, 0);
      assert.equal(parsed.root, path.resolve(repoDir));
      assert.deepEqual(parsed.summary, {
        total: 5,
        passed: 5,
        failed: 0,
        skipped: 0,
      });
      assert.equal(
        parsed.steps.every((s) => s.status === 'pass' && s.durationMs >= 0),
        true,
      );
    } finally {
      fs.rmSync(repoDir, { recursive: true, force: true });
    }
  });

  it('real CLI invocation returns exit 1 on failing gate and respects --skip-app', () => {
    const repoDir = createSyntheticRepo({ failShaderAudit: true, includeApp: true });
    try {
      const res = spawnSync(
        process.execPath,
        [CLI_PATH, '--root', repoDir, '--skip-app'],
        {
          encoding: 'utf8',
          windowsHide: true,
        },
      );

      assert.equal(res.error, undefined);
      assert.equal(res.status, 1, `stdout: ${res.stdout}\nstderr: ${res.stderr}`);
      assert.match(res.stdout, /OVERALL: \[FAIL\]/);
      assert.match(res.stdout, /\[FAIL\] Shader Precision Guard audit \[shader-audit\]/);
      assert.match(res.stdout, /\[SKIP\] Control Deck unit tests \[app-unit-tests\].*--skip-app/);
      assert.match(res.stdout, /\[SKIP\] Control Deck production build \[app-build\].*--skip-app/);
      assert.match(res.stdout, /Failed steps: Shader Precision Guard audit \(shader-audit\)/);
    } finally {
      fs.rmSync(repoDir, { recursive: true, force: true });
    }
  });
});
