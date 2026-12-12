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
// Splits code into scoped tokens at `;`, `{` and `}`, preserving block boundaries so
// declarations inside an inner `{ ... }` expire when that block closes.
function splitScopedTokens(codeOnly) {
  const tokens = [];
  let start = 0;
  for (let i = 0; i <= codeOnly.length; i += 1) {
    const ch = codeOnly[i];
    if (i === codeOnly.length || ch === ';' || ch === '{' || ch === '}') {
      const text = codeOnly.slice(start, i);
      if (ch === '{') {
        tokens.push({ kind: 'open', text });
      } else if (ch === '}') {
        if (text.trim()) tokens.push({ kind: 'stmt', text });
        tokens.push({ kind: 'close', text: '' });
      } else if (text.trim()) {
        tokens.push({ kind: 'stmt', text });
      }
      start = i + 1;
    }
  }
  return tokens;
}

const FLOAT_TYPE = /^(?:float|half|min16float|double)(?:[1-4](?:x[1-4])?)?$/;
const INT_TYPE = /^(?:u?int|min16u?int|dword|bool)(?:[1-4](?:x[1-4])?)?$/;
const DECL_QUALIFIERS = new Set([
  'precise',
  'const',
  'static',
  'in',
  'out',
  'inout',
  'uniform',
  'groupshared',
  'globallycoherent',
  'row_major',
  'column_major',
  'volatile',
  'linear',
  'centroid',
  'nointerpolation',
  'noperspective',
  'sample',
  'extern',
  'snorm',
  'unorm',
]);
const NON_TYPE_KEYWORDS = new Set([
  'return',
  'if',
  'else',
  'for',
  'while',
  'do',
  'switch',
  'case',
  'default',
  'break',
  'continue',
  'discard',
  'struct',
  'cbuffer',
  'tbuffer',
  'typedef',
  'namespace',
  'register',
  'packoffset',
]);

function stripLeadingAttributes(str) {
  let s = str.trimStart();
  while (s.startsWith('[')) {
    let depth = 0;
    let end = -1;
    for (let i = 0; i < s.length; i += 1) {
      if (s[i] === '[') depth += 1;
      else if (s[i] === ']') {
        depth -= 1;
        if (depth === 0) {
          end = i;
          break;
        }
      }
    }
    if (end === -1) break;
    s = s.slice(end + 1).trimStart();
  }
  return s;
}

function splitTopLevelCommas(str) {
  const parts = [];
  let start = 0;
  let paren = 0;
  let bracket = 0;
  let brace = 0;
  for (let i = 0; i < str.length; i += 1) {
    const ch = str[i];
    if (ch === '(') paren += 1;
    else if (ch === ')') paren = Math.max(0, paren - 1);
    else if (ch === '[') bracket += 1;
    else if (ch === ']') bracket = Math.max(0, bracket - 1);
    else if (ch === '{') brace += 1;
    else if (ch === '}') brace = Math.max(0, brace - 1);
    else if (ch === ',' && paren === 0 && bracket === 0 && brace === 0) {
      parts.push(str.slice(start, i));
      start = i + 1;
    }
  }
  parts.push(str.slice(start));
  return parts;
}

// Parses variable declarations from a statement (or single parameter), preserving shared
// type and `precise` qualifier across comma-separated declarators.
function parseDeclarations(stmtText) {
  let rest = stripLeadingAttributes(stmtText).trim();
  if (!rest || rest.startsWith('#')) return [];

  let isPrecise = false;
  while (true) {
    const qm = rest.match(/^([A-Za-z_]\w*)\s+([\s\S]+)$/);
    if (!qm || !DECL_QUALIFIERS.has(qm[1])) break;
    if (qm[1] === 'precise') isPrecise = true;
    rest = qm[2];
  }

  const tm = rest.match(/^([A-Za-z_]\w*)\s+([\s\S]+)$/);
  if (!tm || NON_TYPE_KEYWORDS.has(tm[1])) return [];
  const typeName = tm[1];
  const declarators = splitTopLevelCommas(tm[2]);
  const out = [];
  for (const chunk of declarators) {
    const dm = chunk.match(/^\s*([A-Za-z_]\w*)(?:\s*\[[^\]]*\])?(?:\s*:\s*[A-Za-z_]\w*)?(?:\s*=[\s\S]*)?\s*$/);
    if (!dm) return [];
    out.push({ name: dm[1], type: typeName, precise: isPrecise });
  }
  return out;
}

function parseFunctionParams(headerText) {
  const s = stripLeadingAttributes(headerText).trim();
  if (!s || /^(?:if|else|for|while|switch|do|struct|cbuffer|tbuffer|namespace)\b/.test(s)) {
    return [];
  }
  const openIdx = s.indexOf('(');
  if (openIdx === -1) return [];
  const beforeParen = s.slice(0, openIdx);
  if (beforeParen.includes('=')) return [];
  const closeIdx = s.lastIndexOf(')');
  if (closeIdx <= openIdx) return [];
  const paramsText = s.slice(openIdx + 1, closeIdx).trim();
  if (!paramsText || paramsText === 'void') return [];

  const decls = [];
  for (const param of splitTopLevelCommas(paramsText)) {
    decls.push(...parseDeclarations(param));
  }
  return decls;
}

function extractAsuintOperands(statement) {
  const operands = [];
  const re = /\basuint\s*\(/g;
  let match;
  while ((match = re.exec(statement)) !== null) {
    const argStart = match.index + match[0].length;
    let depth = 1;
    let i = argStart;
    while (i < statement.length && depth > 0) {
      if (statement[i] === '(') depth += 1;
      else if (statement[i] === ')') depth -= 1;
      if (depth > 0) i += 1;
    }
    if (depth !== 0) {
      operands.push({ expr: null, valid: false });
    } else {
      operands.push({ expr: statement.slice(argStart, i).trim(), valid: true });
    }
  }
  return operands;
}

function unwrapOuterParens(expr) {
  let s = expr.trim();
  while (s.startsWith('(') && s.endsWith(')')) {
    let depth = 0;
    let wrapsAll = true;
    for (let i = 0; i < s.length - 1; i += 1) {
      if (s[i] === '(') depth += 1;
      else if (s[i] === ')') depth -= 1;
      if (depth === 0) {
        wrapsAll = false;
        break;
      }
    }
    if (!wrapsAll) break;
    s = s.slice(1, -1).trim();
  }
  return s;
}

function lookupScope(scopes, name) {
  for (let s = scopes.length - 1; s >= 0; s -= 1) {
    if (scopes[s].has(name)) return scopes[s].get(name);
  }
  return null;
}

function isRgb9e5Pack(text) {
  return (
    (/<<\s*18u?\b/.test(text) && /<<\s*9u?\b/.test(text) && /\b(510u?|511u?|0x1fe|0x1ff)\b/i.test(text)) ||
    (/<<\s*27u?\b/.test(text) && /\b(510u?|511u?|0x1fe|0x1ff)\b/i.test(text)) ||
    /rgb9e5|r9g9b9e5/i.test(text)
  );
}

function inspectRgb9e5Precision(codeOnly) {
  const tokens = splitScopedTokens(codeOnly);
  const scopes = [new Map()];
  let hasRgb9e5 = false;
  let unguardedLines = 0;
  let unresolvedInputs = 0;

  for (const token of tokens) {
    if (token.kind === 'open') {
      // Record any outer declaration whose initializer starts with `{` before opening the inner scope.
      const trimmedHeader = token.text.trim();
      if (trimmedHeader.endsWith('=')) {
        for (const decl of parseDeclarations(trimmedHeader)) {
          scopes[scopes.length - 1].set(decl.name, decl);
        }
      }
      const nextScope = new Map();
      for (const param of parseFunctionParams(token.text)) {
        nextScope.set(param.name, param);
      }
      scopes.push(nextScope);
      continue;
    }

    if (token.kind === 'close') {
      if (scopes.length > 1) scopes.pop();
      continue;
    }

    const statement = token.text;
    if (isRgb9e5Pack(statement)) {
      hasRgb9e5 = true;
      const operands = extractAsuintOperands(statement);
      const seen = new Set();

      for (const op of operands) {
        if (!op.valid || !op.expr) {
          unresolvedInputs += 1;
          continue;
        }
        const normalized = unwrapOuterParens(op.expr);
        if (!normalized) {
          unresolvedInputs += 1;
          continue;
        }
        if (seen.has(normalized)) continue;
        seen.add(normalized);

        const identMatch = normalized.match(/^([A-Za-z_]\w*)(?:\.([A-Za-z_]\w*(?:\.[A-Za-z_]\w*)*))?$/);
        if (!identMatch) {
          unresolvedInputs += 1;
          continue;
        }

        const baseVar = identMatch[1];
        const memberPath = identMatch[2] || null;
        const decl = lookupScope(scopes, baseVar);
        if (!decl) {
          unresolvedInputs += 1;
          continue;
        }

        if (FLOAT_TYPE.test(decl.type)) {
          if (!decl.precise) {
            unguardedLines += 1;
          }
        } else if (memberPath && !INT_TYPE.test(decl.type)) {
          if (!decl.precise) {
            unresolvedInputs += 1;
          }
        }
      }
    }

    for (const decl of parseDeclarations(statement)) {
      scopes[scopes.length - 1].set(decl.name, decl);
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
