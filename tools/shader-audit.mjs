#!/usr/bin/env node
/**
 * NoHitch Shader Replacement & Precision Guard Auditor.
 * Verifies shaders/replace/*.hlsl for:
 *  1. RGB9E5 Precision Guard preservation — checks EVERY float bias-pack line in RGB9E5 blocks
 *     (catches partial strips, not only full-file strips!)
 *  2. Valid .views and .interface companion file pairings (zero orphans)
 *  3. Forbidden [RootSignature(...)] attributes inside replacement HLSL
 *  4. Cross-vendor NVIDIA hardcoded heap-slot tracking (606783u / 999999u)
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_SHADERS_DIR = path.resolve(__dirname, '..', 'shaders', 'replace');

/**
 * Detects real RGB9E5 shared-exponent packing in HLSL using invariant mathematical constants
 * (`<< 18u`, `<< 9u`, `511u`/`0x1ff`, or `<< 27u`) — never compiler-generated variable names —
 * and verifies that every float bias-addition feeding the pack line carries `precise`.
 */
// Splits code into statements at `;`, `{` and `}`, so an expression written over several
// lines is judged whole.
function splitStatements(codeOnly) {
  const statements = [];
  let start = 0;
  for (let i = 0; i <= codeOnly.length; i += 1) {
    const ch = codeOnly[i];
    if (i === codeOnly.length || ch === ';' || ch === '{' || ch === '}') {
      const text = codeOnly.slice(start, i);
      if (text.trim()) statements.push(text);
      start = i + 1;
    }
  }
  return statements;
}

const FLOAT_TYPE = /^(?:float|half|min16float|double)(?:[1-4](?:x[1-4])?)?$/;

function isRgb9e5Pack(text) {
  return (
    (/<<\s*18u?\b/.test(text) && /<<\s*9u?\b/.test(text) && /\b(510u?|511u?|0x1fe|0x1ff)\b/i.test(text)) ||
    (/<<\s*27u?\b/.test(text) && /\b(510u?|511u?|0x1fe|0x1ff)\b/i.test(text)) ||
    /rgb9e5|r9g9b9e5/i.test(text)
  );
}

function inspectRgb9e5Precision(codeOnly) {
  const statements = splitStatements(codeOnly);
  let hasRgb9e5 = false;
  let unguardedLines = 0;
  let unresolvedInputs = 0;

  for (let i = 0; i < statements.length; i += 1) {
    const statement = statements[i];
    if (!isRgb9e5Pack(statement)) continue;
    hasRgb9e5 = true;

    // Every variable passed into `asuint(<var>)` by the pack expression.
    const packedVars = new Set([...statement.matchAll(/asuint\(\s*([A-Za-z_]\w*)\s*\)/g)].map((m) => m[1]));

    for (const varName of packedVars) {
      // The nearest earlier declaration: a local (`[precise] float x = ...` or `float x`) or a
      // parameter. `precise` on the declaration covers every later assignment.
      const declRegex = new RegExp(
        `(?:^|[(,])\\s*(precise\\s+)?(?:(?:in|const|static)\\s+)*([A-Za-z_]\\w*)\\s+${varName}\\s*(?:=|,|\\)|$)`
      );
      let resolved = false;
      for (let j = i - 1; j >= 0; j -= 1) {
        const m = statements[j].trim().match(declRegex);
        if (!m || m[2] === 'return') continue;
        resolved = true;
        if (FLOAT_TYPE.test(m[2]) && !m[1]) {
          unguardedLines += 1;
        }
        break;
      }
      if (!resolved) {
        unresolvedInputs += 1;
      }
    }
  }

  return { hasRgb9e5, unguardedLines, unresolvedInputs };
}

export function auditShadersDir(dir) {
  const files = fs.readdirSync(dir);
  const hlsl = files.filter((f) => f.endsWith('.hlsl')).sort();
  const viewsSet = new Set(files.filter((f) => f.endsWith('.views')));
  const ifaceSet = new Set(files.filter((f) => f.endsWith('.interface')));
  const hlslBases = new Set(hlsl.map((f) => f.replace(/\.hlsl$/, '')));

  const orphanCompanions = [
    ...[...viewsSet].filter((f) => !hlslBases.has(f.replace(/\.views$/, ''))),
    ...[...ifaceSet].filter((f) => !hlslBases.has(f.replace(/\.interface$/, ''))),
  ];

  const items = hlsl.map((f) => {
    const text = fs.readFileSync(path.join(dir, f), 'utf8');
    const codeOnly = text.replace(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g, '');
    const match = f.match(/^([0-9a-f]+)\.(compute|pixel|vertex|mesh)\.hlsl$/);
    const hash = match ? match[1] : f.replace('.hlsl', '');
    const stage = match ? match[2] : 'other';
    const base = f.replace(/\.hlsl$/, '');
    const hasViews = viewsSet.has(`${base}.views`);
    const hasInterface = ifaceSet.has(`${base}.interface`);
    const viewsText = hasViews ? fs.readFileSync(path.join(dir, `${base}.views`), 'utf8') : '';
    const preciseCount = (codeOnly.match(/\bprecise\b/g) || []).length;
    const rayQueries = (codeOnly.match(/\bTraceRayInline\b/g) || []).length;
    const hasPositions = /\bpositions\b/.test(viewsText);
    const hasHeap = /^\s*heap\b/m.test(viewsText);
    const { hasRgb9e5, unguardedLines, unresolvedInputs } = inspectRgb9e5Precision(codeOnly);
    const hasEmbeddedRootSig = /\[\s*RootSignature\s*\(/i.test(codeOnly);
    const hardcodedNvHeapSlot = /\b606783u?\b/.test(codeOnly);
    const hardcodedNvNullSlot = /\b999999u?\b/.test(codeOnly);
    const lines = text.split(/\r?\n/).length;

    let precisionGuardStatus = 'standard';
    if (hasRgb9e5) {
      // An input whose declaration was not found cannot be shown to be precise.
      precisionGuardStatus =
        preciseCount > 0 && unguardedLines === 0 && unresolvedInputs === 0 ? 'verified' : 'fault';
    } else if (preciseCount > 0) {
      precisionGuardStatus = 'guarded';
    }

    return {
      file: f,
      hash,
      stage,
      bytes: Buffer.byteLength(text.replace(/\r\n/g, '\n'), 'utf8'),
      lines,
      preciseCount,
      rayQueries,
      hasViews,
      hasInterface,
      hasPositions,
      hasHeap,
      hasRgb9e5,
      unguardedRgb9e5Lines: unguardedLines,
      unresolvedRgb9e5Inputs: unresolvedInputs,
      hasEmbeddedRootSig,
      hardcodedNvHeapSlot,
      hardcodedNvNullSlot,
      precisionGuardStatus,
    };
  });

  const precisionFaults = items.filter((i) => i.precisionGuardStatus === 'fault');
  const rootSigViolations = items.filter((i) => i.hasEmbeddedRootSig);
  const hardcodedNvHeapCount = items.filter((i) => i.hardcodedNvHeapSlot).length;
  const hardcodedNvNullCount = items.filter((i) => i.hardcodedNvNullSlot).length;

  return {
    generatedAt: new Date().toISOString(),
    sourceBase: 'ce4db14 (cnf src_3 / 67a25de)',
    totalShaders: items.length,
    byStage: items.reduce((acc, i) => {
      acc[i.stage] = (acc[i.stage] || 0) + 1;
      return acc;
    }, {}),
    withViews: items.filter((i) => i.hasViews).length,
    withInterface: items.filter((i) => i.hasInterface).length,
    withRayQuery: items.filter((i) => i.rayQueries > 0).length,
    withPrecisionGuard: items.filter((i) => i.preciseCount > 0).length,
    totalPreciseQualifiers: items.reduce((sum, i) => sum + i.preciseCount, 0),
    precisionFaults: precisionFaults.length,
    rootSigViolations: rootSigViolations.length,
    orphanCompanions,
    hardcodedNvHeapCount,
    hardcodedNvNullCount,
    ok:
      precisionFaults.length === 0 &&
      rootSigViolations.length === 0 &&
      orphanCompanions.length === 0,
    items,
  };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const args = process.argv.slice(2);
  const dirIdx = args.indexOf('--dir');
  const outIdx = args.indexOf('--out');
  const targetDir = dirIdx >= 0 ? path.resolve(args[dirIdx + 1]) : DEFAULT_SHADERS_DIR;
  const report = auditShadersDir(targetDir);

  if (outIdx >= 0) {
    const outPath = path.resolve(args[outIdx + 1]);
    fs.mkdirSync(path.dirname(outPath), { recursive: true });
    fs.writeFileSync(outPath, JSON.stringify(report, null, 2));
  }

  console.log(
    JSON.stringify({
      ok: report.ok,
      totalShaders: report.totalShaders,
      byStage: report.byStage,
      totalPreciseQualifiers: report.totalPreciseQualifiers,
      precisionFaults: report.precisionFaults,
      rootSigViolations: report.rootSigViolations,
      orphanCompanions: report.orphanCompanions.length,
      hardcodedNvHeapCount: report.hardcodedNvHeapCount,
      hardcodedNvNullCount: report.hardcodedNvNullCount,
    })
  );

  if (!report.ok) {
    process.exit(1);
  }
}
