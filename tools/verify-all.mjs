#!/usr/bin/env node

import fs from 'node:fs';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';

const SCHEMA_VERSION = 1;

function roundMs(value) {
  return Math.round(Number(value) * 100) / 100;
}

export function parseArgs(argv) {
  const options = {
    root: process.cwd(),
    skipApp: false,
    noBuild: false,
    withRust: false,
    failFast: false,
    json: false,
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      options.help = true;
    } else if (arg === '--skip-app') {
      options.skipApp = true;
    } else if (arg === '--no-build') {
      options.noBuild = true;
    } else if (arg === '--with-rust') {
      options.withRust = true;
    } else if (arg === '--fail-fast') {
      options.failFast = true;
    } else if (arg === '--json') {
      options.json = true;
    } else if (arg === '--root') {
      const next = argv[i + 1];
      if (!next || next.startsWith('--')) {
        throw new Error('Missing value for --root');
      }
      options.root = next;
      i += 1;
    } else if (arg.startsWith('--root=')) {
      const value = arg.slice('--root='.length);
      if (!value) {
        throw new Error('Missing value for --root');
      }
      options.root = value;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  options.root = path.resolve(options.root);
  return options;
}

export function buildVerificationPlan(options = {}) {
  const resolvedRoot = path.resolve(options.root || process.cwd());
  const skipApp = Boolean(options.skipApp);
  const noBuild = Boolean(options.noBuild);
  const withRust = Boolean(options.withRust);
  const platform = options.platform || process.platform;
  const npmCommand = platform === 'win32' ? 'npm.cmd' : 'npm';
  const appDir = path.join(resolvedRoot, 'app');
  const appPackagePath = path.join(appDir, 'package.json');
  const hasAppPackageJson =
    typeof options.hasAppPackageJson === 'boolean'
      ? options.hasAppPackageJson
      : fs.existsSync(appPackagePath);

  const appTestSkipReason = skipApp
    ? '--skip-app'
    : !hasAppPackageJson
      ? 'no app/package.json'
      : null;

  const appBuildSkipReason = skipApp
    ? '--skip-app'
    : noBuild
      ? '--no-build'
      : !hasAppPackageJson
        ? 'no app/package.json'
        : null;

  const coreToolTests = [
    'tools/privacy-check.test.mjs',
    'tools/shader-audit.test.mjs',
    'tools/bench-harness.test.mjs',
    'tools/preflight-cli.test.mjs',
  ];
  const extraToolTests = [
    'tools/setup-doctor.test.mjs',
    'tools/hostProbeAdapter.test.mjs',
    'tools/autoTune.test.mjs',
    'tools/release-audit.test.mjs',
    'tools/runtime-contract.test.mjs',
    'tools/diag-bundle.test.mjs',
  ].filter((rel) => fs.existsSync(path.join(resolvedRoot, rel)));

  const steps = [
    {
      id: 'privacy-check',
      name: 'Privacy & secret scan',
      command: 'node',
      args: ['tools/privacy-check.mjs'],
      cwd: resolvedRoot,
      enabled: true,
      skipReason: null,
    },
    {
      id: 'shader-audit',
      name: 'Shader Precision Guard audit',
      command: 'node',
      args: ['tools/shader-audit.mjs'],
      cwd: resolvedRoot,
      enabled: true,
      skipReason: null,
    },
    {
      id: 'node-tool-tests',
      name: 'Node tool test suites',
      command: 'node',
      args: ['--test', ...coreToolTests, ...extraToolTests],
      cwd: resolvedRoot,
      enabled: true,
      skipReason: null,
    },
    {
      id: 'app-unit-tests',
      name: 'Control Deck unit tests',
      command: npmCommand,
      args: ['test'],
      cwd: appDir,
      enabled: appTestSkipReason === null,
      skipReason: appTestSkipReason,
    },
    {
      id: 'app-build',
      name: 'Control Deck production build',
      command: npmCommand,
      args: ['run', 'build'],
      cwd: appDir,
      enabled: appBuildSkipReason === null,
      skipReason: appBuildSkipReason,
    },
  ];

  if (withRust) {
    steps.push({
      id: 'rust-workspace-tests',
      name: 'Rust workspace test',
      command: 'cargo',
      args: ['test', '--workspace'],
      cwd: resolvedRoot,
      enabled: true,
      skipReason: null,
    });
  }

  return steps;
}

export function defaultStepRunner(step) {
  const startNs = process.hrtime.bigint();
  const isWinBatch =
    process.platform === 'win32' && /\.(cmd|bat)$/i.test(step.command);

  const spawnCmd = isWinBatch
    ? process.env.ComSpec || 'cmd.exe'
    : step.command === 'node'
      ? process.execPath
      : step.command;

  const spawnArgs = isWinBatch
    ? ['/d', '/c', step.command, ...(step.args || [])]
    : [...(step.args || [])];

  const result = spawnSync(spawnCmd, spawnArgs, {
    cwd: step.cwd,
    encoding: 'utf8',
    windowsHide: true,
    stdio: ['ignore', 'pipe', 'pipe'],
  });

  const durationMs = Number(process.hrtime.bigint() - startNs) / 1e6;
  const exitCode = typeof result.status === 'number' ? result.status : 1;
  const errorMessage = result.error
    ? result.error.message
    : result.signal
      ? `Terminated by signal ${result.signal}`
      : null;

  return {
    ok: !result.error && exitCode === 0,
    exitCode,
    durationMs: roundMs(durationMs),
    stdout: result.stdout || '',
    stderr: result.stderr || '',
    error: errorMessage,
  };
}

export function runVerificationPlan(steps, runner = defaultStepRunner, options = {}) {
  if (!Array.isArray(steps)) {
    throw new TypeError('steps must be an array');
  }
  if (typeof runner !== 'function') {
    throw new TypeError('runner must be a function');
  }

  const failFast = Boolean(options.failFast);
  const results = [];
  let hasFailed = false;
  let totalDurationMs = 0;

  for (const step of steps) {
    const normalizedStep = {
      id: String(step.id),
      name: String(step.name || step.id),
      command: String(step.command || ''),
      args: Array.isArray(step.args) ? [...step.args] : [],
      cwd: step.cwd ? String(step.cwd) : process.cwd(),
      enabled: step.enabled !== false && step.skip !== true,
      skipReason: step.skipReason || null,
    };

    if (!normalizedStep.enabled) {
      results.push({
        id: normalizedStep.id,
        name: normalizedStep.name,
        command: normalizedStep.command,
        args: normalizedStep.args,
        cwd: normalizedStep.cwd,
        status: 'skip',
        ok: true,
        exitCode: null,
        durationMs: 0,
        skipReason: normalizedStep.skipReason || 'disabled',
        error: null,
        stdout: '',
        stderr: '',
      });
      continue;
    }

    if (failFast && hasFailed) {
      results.push({
        id: normalizedStep.id,
        name: normalizedStep.name,
        command: normalizedStep.command,
        args: normalizedStep.args,
        cwd: normalizedStep.cwd,
        status: 'skip',
        ok: true,
        exitCode: null,
        durationMs: 0,
        skipReason: 'fail-fast',
        error: null,
        stdout: '',
        stderr: '',
      });
      continue;
    }

    const startNs = process.hrtime.bigint();
    let outcome;
    try {
      outcome = runner(normalizedStep) || {};
    } catch (err) {
      outcome = {
        ok: false,
        exitCode: 1,
        error: err instanceof Error ? err.message : String(err),
        stdout: '',
        stderr: '',
      };
    }
    const measuredMs = Number(process.hrtime.bigint() - startNs) / 1e6;
    const durationMs = roundMs(
      typeof outcome.durationMs === 'number' && Number.isFinite(outcome.durationMs)
        ? outcome.durationMs
        : measuredMs,
    );
    totalDurationMs += durationMs;

    let exitCode;
    let passed;
    if (typeof outcome.exitCode === 'number') {
      exitCode = outcome.exitCode;
      passed =
        typeof outcome.ok === 'boolean'
          ? outcome.ok && exitCode === 0
          : exitCode === 0;
    } else if (typeof outcome.ok === 'boolean') {
      passed = outcome.ok;
      exitCode = passed ? 0 : 1;
    } else {
      passed = false;
      exitCode = 1;
    }

    if (!passed) {
      hasFailed = true;
    }

    const error = passed
      ? null
      : outcome.error || `Step exited with code ${exitCode}`;

    results.push({
      id: normalizedStep.id,
      name: normalizedStep.name,
      command: normalizedStep.command,
      args: normalizedStep.args,
      cwd: normalizedStep.cwd,
      status: passed ? 'pass' : 'fail',
      ok: passed,
      exitCode,
      durationMs,
      skipReason: null,
      error,
      stdout: typeof outcome.stdout === 'string' ? outcome.stdout : '',
      stderr: typeof outcome.stderr === 'string' ? outcome.stderr : '',
    });
  }

  const passedSteps = results.filter((s) => s.status === 'pass');
  const failedSteps = results.filter((s) => s.status === 'fail');
  const skippedSteps = results.filter((s) => s.status === 'skip');
  const ok = failedSteps.length === 0;

  return {
    schemaVersion: SCHEMA_VERSION,
    ok,
    exitCode: ok ? 0 : 1,
    root: options.root ? String(options.root) : null,
    failFast,
    totalDurationMs: roundMs(totalDurationMs),
    summary: {
      total: results.length,
      passed: passedSteps.length,
      failed: failedSteps.length,
      skipped: skippedSteps.length,
    },
    failedSteps: failedSteps.map((s) => s.id),
    failedStepNames: failedSteps.map((s) => s.name),
    steps: results,
  };
}

export function formatJsonReport(report) {
  const payload = {
    schemaVersion: report.schemaVersion ?? SCHEMA_VERSION,
    ok: Boolean(report.ok),
    exitCode: report.exitCode,
    root: report.root ?? null,
    failFast: Boolean(report.failFast),
    totalDurationMs: roundMs(report.totalDurationMs),
    summary: {
      total: report.summary.total,
      passed: report.summary.passed,
      failed: report.summary.failed,
      skipped: report.summary.skipped,
    },
    failedSteps: [...report.failedSteps],
    failedStepNames: [...report.failedStepNames],
    steps: report.steps.map((step) => ({
      id: step.id,
      name: step.name,
      status: step.status,
      exitCode: step.exitCode,
      durationMs: roundMs(step.durationMs),
      command: step.command,
      args: [...step.args],
      cwd: step.cwd,
      skipReason: step.skipReason,
      error: step.error,
    })),
  };

  return JSON.stringify(payload, null, 2);
}

function firstDiagnosticLine(step) {
  const combined = `${step.stderr || ''}\n${step.stdout || ''}`.trim();
  if (combined) {
    const lines = combined
      .split(/\r?\n/)
      .map((line) => line.trim())
      .filter(Boolean);
    if (lines.length > 0) {
      return lines[lines.length - 1];
    }
  }
  return step.error || '';
}

export function formatHumanReport(report) {
  const lines = [];
  lines.push('NoHitch Master Verification Gate');
  if (report.root) {
    lines.push(`Root: ${report.root}`);
  }
  lines.push('');

  for (const step of report.steps) {
    const badge =
      step.status === 'pass'
        ? '[PASS]'
        : step.status === 'fail'
          ? '[FAIL]'
          : '[SKIP]';
    const duration = `${roundMs(step.durationMs).toFixed(2)} ms`;
    if (step.status === 'skip') {
      const reason = step.skipReason ? ` (${step.skipReason})` : '';
      lines.push(`${badge} ${step.name} [${step.id}] — ${duration}${reason}`);
    } else if (step.status === 'fail') {
      lines.push(
        `${badge} ${step.name} [${step.id}] — ${duration} (exit ${step.exitCode})`,
      );
      const detail = firstDiagnosticLine(step);
      if (detail) {
        lines.push(`       ${detail}`);
      }
    } else {
      lines.push(`${badge} ${step.name} [${step.id}] — ${duration}`);
    }
  }

  lines.push('');
  const overallBadge = report.ok ? 'PASS' : 'FAIL';
  lines.push(
    `OVERALL: [${overallBadge}] passed=${report.summary.passed} failed=${report.summary.failed} skipped=${report.summary.skipped} total=${report.summary.total} duration=${roundMs(report.totalDurationMs).toFixed(2)} ms`,
  );

  if (!report.ok) {
    const failedLabels = report.steps
      .filter((s) => s.status === 'fail')
      .map((s) => `${s.name} (${s.id})`);
    lines.push(`Failed steps: ${failedLabels.join(', ')}`);
  }

  return lines.join('\n');
}

function usageText() {
  return [
    'Usage: node verify-all.mjs [options]',
    '',
    'Options:',
    '  --root <dir>   Target NoHitch repository root (default: cwd)',
    '  --skip-app     Skip Control Deck unit tests and production build',
    '  --no-build     Skip Control Deck production build',
    '  --with-rust    Include cargo test --workspace step',
    '  --fail-fast    Stop immediately after the first failing step',
    '  --json         Emit machine-readable JSON summary',
    '  -h, --help     Show this help message',
  ].join('\n');
}

export function main(argv = process.argv.slice(2), runner = defaultStepRunner) {
  let options;
  try {
    options = parseArgs(argv);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    process.stderr.write(`Error: ${message}\n${usageText()}\n`);
    return 2;
  }

  if (options.help) {
    process.stdout.write(`${usageText()}\n`);
    return 0;
  }

  const steps = buildVerificationPlan(options);
  const report = runVerificationPlan(steps, runner, {
    failFast: options.failFast,
    root: options.root,
  });

  const output = options.json
    ? formatJsonReport(report)
    : formatHumanReport(report);
  process.stdout.write(`${output}\n`);
  return report.exitCode;
}

const isDirectRun =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
  process.exitCode = main(process.argv.slice(2));
}
