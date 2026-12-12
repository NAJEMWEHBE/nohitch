#!/usr/bin/env node
/**
 * NoHitch Cross-Vendor (NVIDIA RTX / AMD Radeon / Intel Arc) Shader & Profile Parity Auditor.
 * Pure Node.js ESM built-ins only — zero external npm dependencies.
 *
 * Performs 4 verification checks:
 *   1. Descriptor Slot Parity: crates/larp-gpu/src/descriptor/slots.in.rs & layout.rs
 *      vs nohitch_slots.hlsli (and apps/larp/src/replace_out.rs generator).
 *   2. Shader Portability Audit: shaders/replace/*.hlsl include coverage, zero hardcoded
 *      descriptor slot literals (606783u / 999999u / 606782u), and wave32 safety.
 *   3. Vendor Upscaler Clamping Matrix: exhaustive vendor x VRAM x RAM x refresh sweep
 *      across both profile-cli clamping and autoTune hardware recommendations.
 *   4. Honest Silicon Coverage Summary: marks automated parity PASS/FAIL while explicitly
 *      reporting physical AMD Radeon and Intel Arc silicon as NOT_CHECKED (pending physical hardware).
 */

import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

import {
  clampProfileForVendor as defaultClampProfileForVendor,
  listBuiltinPresets as defaultListBuiltinPresets,
  validateProfile as defaultValidateProfile,
} from './profile-cli.mjs';
import { PROFILE_DATA, recommendHardwareProfile as defaultRecommendHardwareProfile } from './autoTune.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const DEFAULT_REPO_ROOT = path.resolve(__dirname, '..');

export const SCHEMA_VERSION = 'nohitch.cross-vendor-audit.v1';

export const EXPECTED_SLOTS = Object.freeze({
  HEAP_VIEW_SLOT: 606783,
  TITLE_NULL_SLOT: 606782,
  NULL_SLOT: 999999,
  RESERVED_VIEW_SLOTS: 393216,
  PORTABLE_VIEWS: 1000000,
  UNCAPPED_VIEWS: 2097152,
});

export const MATRIX_AXES = Object.freeze({
  vendors: Object.freeze(['nvidia', 'amd', 'intel']),
  vramGb: Object.freeze([8, 12, 16]),
  ramGb: Object.freeze([16, 32]),
  refreshHz: Object.freeze([59.94, 60, 120, 144, 240]),
  autoTuneCoreTiers: Object.freeze([4, 16]),
});

const REPRESENTATIVE_GPUS = Object.freeze({
  nvidia: 'NVIDIA GeForce RTX 4080',
  amd: 'AMD Radeon RX 7800 XT',
  intel: 'Intel(R) Arc(TM) B580 Graphics',
});

const SLOT_MACRO_MAP = Object.freeze([
  ['NOHITCH_HEAP_VIEW_SLOT', 'HEAP_VIEW_SLOT'],
  ['NOHITCH_NULL_SLOT', 'NULL_SLOT'],
  ['NOHITCH_TITLE_NULL_SLOT', 'TITLE_NULL_SLOT'],
  ['NOHITCH_RESERVED_VIEW_SLOTS', 'RESERVED_VIEW_SLOTS'],
]);

function toRepoRel(rootDir, targetPath) {
  const rel = path.relative(rootDir, targetPath);
  if (!rel || rel.startsWith('..') || path.isAbsolute(rel)) {
    return path.basename(targetPath);
  }
  return rel.replace(/\\/g, '/');
}

function stripComments(source) {
  return source.replace(/\/\*[\s\S]*?\*\/|\/\/[^\n]*/g, (match) =>
    match.replace(/[^\n]/g, ' '),
  );
}

function parseRustU32Consts(source) {
  const code = stripComments(source);
  const map = {};
  const re = /\bpub\s+const\s+([A-Z0-9_]+)\s*:\s*u32\s*=\s*([^;]+);/g;
  let match;
  while ((match = re.exec(code)) !== null) {
    const [, name, rawExpr] = match;
    const expr = rawExpr.trim();
    if (/^\d[\d_]*$/.test(expr)) {
      map[name] = Number.parseInt(expr.replace(/_/g, ''), 10);
    } else if (/^1\s*<<\s*(\d+)$/.test(expr)) {
      const shift = Number.parseInt(expr.match(/^1\s*<<\s*(\d+)$/)[1], 10);
      map[name] = (1 << shift) >>> 0;
    } else {
      map[name] = expr;
    }
  }
  return map;
}

function parseHlslSlotMacros(source) {
  const code = stripComments(source);
  const macros = {};
  // HLSL substitutes the whole replacement text, so only a value that is one integer
  // literal is read as a number; anything else (`999999u + 1u`) stays text and fails parity.
  const re = /^[ \t]*#[ \t]*define[ \t]+(NOHITCH_[A-Z0-9_]+)[ \t]+([^\r\n]*)$/gm;
  let match;
  while ((match = re.exec(code)) !== null) {
    const value = match[2].trim();
    macros[match[1]] = /^\d+[uU]?$/.test(value) ? Number.parseInt(value, 10) : value;
  }
  return macros;
}

function discoverSlotsHeaders(rootDir, explicitPath = null) {
  const found = [];
  if (explicitPath) {
    const resolved = path.resolve(explicitPath);
    if (fs.existsSync(resolved)) {
      found.push(resolved);
    }
    return found;
  }

  const staticHeader = path.join(rootDir, 'shaders', 'replace', 'nohitch_slots.hlsli');
  if (fs.existsSync(staticHeader)) {
    found.push(staticHeader);
  }

  const targetDir = path.join(rootDir, 'target');
  if (fs.existsSync(targetDir) && fs.statSync(targetDir).isDirectory()) {
    const profiles = fs.readdirSync(targetDir, { withFileTypes: true }).filter((d) => d.isDirectory());
    for (const profile of profiles) {
      const buildDir = path.join(targetDir, profile.name, 'build');
      if (!fs.existsSync(buildDir) || !fs.statSync(buildDir).isDirectory()) continue;
      const crates = fs.readdirSync(buildDir, { withFileTypes: true }).filter((d) => d.isDirectory() && d.name.startsWith('larp-'));
      for (const crate of crates) {
        const candidate = path.join(buildDir, crate.name, 'out', 'hlsl', 'nohitch_slots.hlsli');
        if (fs.existsSync(candidate)) {
          found.push(candidate);
        }
      }
    }
  }

  return found.sort();
}

/**
 * Check (a): Descriptor Slot Parity (`slots.in.rs` & `layout.rs` vs `nohitch_slots.hlsli`).
 */
export function auditDescriptorSlotParity(rootDir = DEFAULT_REPO_ROOT, options = {}) {
  const resolvedRoot = path.resolve(rootDir);
  const errors = [];

  const slotsPath = options.slotsInRsPath
    ? path.resolve(options.slotsInRsPath)
    : path.join(resolvedRoot, 'crates', 'larp-gpu', 'src', 'descriptor', 'slots.in.rs');
  const layoutPath = options.layoutRsPath
    ? path.resolve(options.layoutRsPath)
    : path.join(resolvedRoot, 'crates', 'larp-gpu', 'src', 'descriptor', 'layout.rs');
  const replaceOutPath = options.replaceOutRsPath
    ? path.resolve(options.replaceOutRsPath)
    : path.join(resolvedRoot, 'apps', 'larp', 'src', 'replace_out.rs');

  let rustSlots = {};
  if (!fs.existsSync(slotsPath)) {
    errors.push(`Missing Rust slot definition file: ${toRepoRel(resolvedRoot, slotsPath)}`);
  } else {
    rustSlots = parseRustU32Consts(fs.readFileSync(slotsPath, 'utf8'));
    for (const key of ['HEAP_VIEW_SLOT', 'TITLE_NULL_SLOT', 'NULL_SLOT', 'RESERVED_VIEW_SLOTS']) {
      if (typeof rustSlots[key] !== 'number') {
        errors.push(`Missing or non-numeric Rust constant ${key} in slots.in.rs`);
      } else if (rustSlots[key] !== EXPECTED_SLOTS[key]) {
        errors.push(
          `Rust slots.in.rs ${key} expected ${EXPECTED_SLOTS[key]} but got ${rustSlots[key]}`,
        );
      }
    }

    if (
      typeof rustSlots.TITLE_NULL_SLOT === 'number' &&
      typeof rustSlots.HEAP_VIEW_SLOT === 'number' &&
      rustSlots.TITLE_NULL_SLOT + 1 !== rustSlots.HEAP_VIEW_SLOT
    ) {
      errors.push(
        `Window contiguity violation: TITLE_NULL_SLOT (${rustSlots.TITLE_NULL_SLOT}) + 1 !== HEAP_VIEW_SLOT (${rustSlots.HEAP_VIEW_SLOT})`,
      );
    }

    if (
      typeof rustSlots.HEAP_VIEW_SLOT === 'number' &&
      typeof rustSlots.RESERVED_VIEW_SLOTS === 'number' &&
      typeof rustSlots.NULL_SLOT === 'number' &&
      rustSlots.HEAP_VIEW_SLOT + rustSlots.RESERVED_VIEW_SLOTS !== rustSlots.NULL_SLOT
    ) {
      errors.push(
        `Window size violation: HEAP_VIEW_SLOT (${rustSlots.HEAP_VIEW_SLOT}) + RESERVED_VIEW_SLOTS (${rustSlots.RESERVED_VIEW_SLOTS}) !== NULL_SLOT (${rustSlots.NULL_SLOT})`,
      );
    }
  }

  let layoutBounds = {
    includesSlotsInRs: false,
    PORTABLE_VIEWS: null,
    UNCAPPED_VIEWS: null,
  };

  if (!fs.existsSync(layoutPath)) {
    errors.push(`Missing Rust heap layout file: ${toRepoRel(resolvedRoot, layoutPath)}`);
  } else {
    const layoutText = fs.readFileSync(layoutPath, 'utf8');
    const layoutCode = stripComments(layoutText);
    const layoutConsts = parseRustU32Consts(layoutText);
    layoutBounds.includesSlotsInRs = /include!\(\s*"slots\.in\.rs"\s*\)/.test(layoutCode);

    if (!layoutBounds.includesSlotsInRs) {
      errors.push('layout.rs does not include!("slots.in.rs")');
    }

    let portableViews = null;
    if (typeof layoutConsts.PORTABLE_VIEWS === 'number') {
      portableViews = layoutConsts.PORTABLE_VIEWS;
    } else if (
      layoutConsts.PORTABLE_VIEWS === 'NULL_SLOT + 1' &&
      typeof rustSlots.NULL_SLOT === 'number'
    ) {
      portableViews = rustSlots.NULL_SLOT + 1;
    }
    layoutBounds.PORTABLE_VIEWS = portableViews;

    if (portableViews !== EXPECTED_SLOTS.PORTABLE_VIEWS) {
      errors.push(
        `NVIDIA 1M bound PORTABLE_VIEWS expected ${EXPECTED_SLOTS.PORTABLE_VIEWS} but got ${String(portableViews)}`,
      );
    }

    const uncappedViews =
      typeof layoutConsts.UNCAPPED_VIEWS === 'number' ? layoutConsts.UNCAPPED_VIEWS : null;
    layoutBounds.UNCAPPED_VIEWS = uncappedViews;

    if (uncappedViews !== EXPECTED_SLOTS.UNCAPPED_VIEWS) {
      errors.push(
        `AMD/Intel 2M uncapped bound UNCAPPED_VIEWS expected ${EXPECTED_SLOTS.UNCAPPED_VIEWS} (1 << 21) but got ${String(uncappedViews)}`,
      );
    }
  }

  let replaceOutVerified = false;
  if (fs.existsSync(replaceOutPath)) {
    const genCode = stripComments(fs.readFileSync(replaceOutPath, 'utf8'));
    const includesSlots = /include!\(\s*"[^"]*slots\.in\.rs"\s*\)/.test(genCode);
    // Each macro must be written from its own Rust constant: the SLOTS table rows
    // `("NOHITCH_X", X)` and the `NOHITCH_RESERVED_VIEW_SLOTS {RESERVED_VIEW_SLOTS}` line.
    const generated = new Map();
    const addRow = (macro, constName) => {
      if (!generated.has(macro)) generated.set(macro, []);
      generated.get(macro).push(constName);
    };
    for (const m of genCode.matchAll(/\(\s*"(NOHITCH_[A-Z0-9_]+)"\s*,\s*([A-Z][A-Z0-9_]*)\s*\)/g)) {
      addRow(m[1], m[2]);
    }
    for (const m of genCode.matchAll(/#define\s+(NOHITCH_[A-Z0-9_]+)\s+\{\s*([A-Z][A-Z0-9_]*)\s*\}/g)) {
      addRow(m[1], m[2]);
    }
    const mappingErrors = [];
    for (const [macro, constName] of SLOT_MACRO_MAP) {
      const sources = generated.get(macro) ?? [];
      if (sources.length === 0) {
        mappingErrors.push(`replace_out.rs generator does not write ${macro} from a Rust constant`);
      } else if (sources.some((s) => s !== constName)) {
        mappingErrors.push(
          `replace_out.rs generator writes ${macro} from ${sources.join(', ')}; expected ${constName}`,
        );
      }
    }
    replaceOutVerified = includesSlots && mappingErrors.length === 0;
    if (!includesSlots) {
      errors.push('replace_out.rs generator does not include slots.in.rs');
    }
    errors.push(...mappingErrors);
  }

  const headerPaths = discoverSlotsHeaders(resolvedRoot, options.slotsHeaderPath || null);
  const headerChecks = [];

  for (const headerPath of headerPaths) {
    const text = fs.readFileSync(headerPath, 'utf8');
    const macros = parseHlslSlotMacros(text);
    const mismatches = [];

    for (const [macroName, rustConstName] of SLOT_MACRO_MAP) {
      const actual = macros[macroName];
      const expected =
        typeof rustSlots[rustConstName] === 'number'
          ? rustSlots[rustConstName]
          : EXPECTED_SLOTS[rustConstName];

      if (typeof actual === 'string') {
        mismatches.push(`${macroName} value "${actual}" is not one integer literal (expected ${expected}u)`);
      } else if (typeof actual !== 'number') {
        mismatches.push(`${macroName} missing (expected ${expected}u)`);
      } else if (actual !== expected) {
        mismatches.push(`${macroName}=${actual}u does not match Rust ${rustConstName}=${expected}`);
      }
    }

    const relHeader = toRepoRel(resolvedRoot, headerPath);
    if (mismatches.length > 0) {
      errors.push(`HLSL slot header mismatch in ${relHeader}: ${mismatches.join('; ')}`);
    }

    headerChecks.push({
      path: relHeader,
      macros,
      ok: mismatches.length === 0,
      mismatches,
    });
  }

  if (options.slotsHeaderPath && headerChecks.length === 0) {
    errors.push(`Explicit slots header not found: ${toRepoRel(resolvedRoot, options.slotsHeaderPath)}`);
  } else if (headerChecks.length === 0 && !replaceOutVerified) {
    errors.push('Neither nohitch_slots.hlsli nor verified apps/larp/src/replace_out.rs generator was found');
  }

  return {
    id: 'descriptor-slot-parity',
    ok: errors.length === 0,
    rustSlots: {
      HEAP_VIEW_SLOT: rustSlots.HEAP_VIEW_SLOT ?? null,
      TITLE_NULL_SLOT: rustSlots.TITLE_NULL_SLOT ?? null,
      NULL_SLOT: rustSlots.NULL_SLOT ?? null,
      RESERVED_VIEW_SLOTS: rustSlots.RESERVED_VIEW_SLOTS ?? null,
    },
    layoutBounds,
    replaceOutVerified,
    // The generator's table names each macro's Rust constant; the numbers themselves are
    // compared only against a written nohitch_slots.hlsli (a build puts one under target/).
    numericParity:
      headerChecks.length > 0
        ? 'CHECKED'
        : 'NOT_CHECKED (no nohitch_slots.hlsli found; a build writes one under target/)',
    headersChecked: headerChecks.length,
    headerChecks,
    errors,
  };
}

function inspectShaderWaveSafety(file, codeOnly) {
  const waveSizeMatches = [...codeOnly.matchAll(/\[\s*WaveSize\s*\(\s*(\d+)\s*\)\s*\]/g)].map((m) =>
    Number.parseInt(m[1], 10),
  );
  const pinnedWaveSize = waveSizeMatches.length > 0 ? waveSizeMatches[0] : null;
  const hasWaveIntrinsics = /\bWave[A-Z]\w*\s*\(/.test(codeOnly);
  const hasWaveGetLaneCount = /\bWaveGetLaneCount\s*\(/.test(codeOnly);

  const nonPortableWaveSizeAttrs = waveSizeMatches.filter((n) => n !== 32);
  const unsafeWave32Lines = [];

  // A WaveGetLaneCount() query makes the operations that use it portable, not the whole
  // file: a hardcoded 32 elsewhere still breaks on a 64-lane wave, so every line is checked.
  if (hasWaveIntrinsics && pinnedWaveSize !== 32) {
    const lines = codeOnly.split(/\r?\n/);
    const laneIndexVars = new Set();

    for (let i = 0; i < lines.length; i += 1) {
      const line = lines[i];
      const laneAssign = line.match(/\b(?:uint|int)\s+([A-Za-z_]\w*)\s*=\s*WaveGetLaneIndex\s*\(\s*\)/);
      if (laneAssign) {
        laneIndexVars.add(laneAssign[1]);
      }

      const hasWaveOp = /\bWave[A-Z]\w*\s*\(/.test(line);
      if (hasWaveOp) {
        const hardcodedLaneMask =
          /\bWaveGetLaneIndex\s*\(\s*\)\s*(?:[<>]=?|==|!=|%|&|\/)\s*(?:31|32|63|64)u?\b/.test(line) ||
          /\b(?:31|32|63|64)u?\s*(?:[<>]=?|==|!=|%|&)\s*WaveGetLaneIndex\s*\(\s*\)/.test(line) ||
          (/\bWaveGetLaneIndex\s*\(\s*\)/.test(line) && /\b(?:4294967264u?|0x[fF]{6}[eE]0u?)\b/.test(line));
        const hardcodedWaveCountWidth =
          /\b(?:WaveGetLaneCount|WaveActiveCountBits|WavePrefixCountBits)\s*\([^)]*\)\s*(?:[<>]=?|==|!=|%|&|\/)\s*(?:31|32|63|64)u?\b/.test(line) ||
          /\b(?:31|32|63|64)u?\s*(?:[<>]=?|==|!=|%|&)\s*(?:WaveGetLaneCount|WaveActiveCountBits|WavePrefixCountBits)\s*\([^)]*\)/.test(line) ||
          (/\bWaveActiveBallot\s*\([^)]*\)/.test(line) && /\b(?:31|32|63|64)u?\b/.test(line));
        const hardcodedHighLaneRead = /\bWaveReadLaneAt\s*\([^,]+,\s*(?:3[1-9]|[4-9]\d)u?\s*\)/.test(line);
        const truncatedBallotX = /\bWaveActiveBallot\s*\([^)]*\)\.x\b/.test(line);

        if (hardcodedLaneMask || hardcodedWaveCountWidth || hardcodedHighLaneRead || truncatedBallotX) {
          unsafeWave32Lines.push({
            file,
            line: i + 1,
            snippet: line.trim().slice(0, 140),
            reason: truncatedBallotX
              ? 'WaveActiveBallot(...).x assumes 32-lane waves without [WaveSize(32)] or WaveGetLaneCount()'
              : 'Hardcoded wave-width assumption in wave intrinsic without [WaveSize(32)]',
          });
          continue;
        }
      }

      for (const varName of laneIndexVars) {
        const varRe = new RegExp(`\\b${varName}\\b\\s*(?:[<>]=?|==|!=|%|&|/)\\s*(?:31|32|63|64)u?\\b`);
        if (varRe.test(line)) {
          unsafeWave32Lines.push({
            file,
            line: i + 1,
            snippet: line.trim().slice(0, 140),
            reason: `WaveGetLaneIndex() variable "${varName}" uses hardcoded wave-width constant without [WaveSize(32)]`,
          });
          break;
        }
      }
    }
  }

  return {
    pinnedWaveSize,
    hasWaveIntrinsics,
    hasWaveGetLaneCount,
    nonPortableWaveSizeAttrs,
    unsafeWave32Lines,
  };
}

function findHardcodedSlotLiterals(file, codeOnly) {
  const violations = [];
  const lines = codeOnly.split(/\r?\n/);
  const re = /(?<![\w.])(606783|999999|606782)(?:[uU])?(?![\w.])/g;

  for (let i = 0; i < lines.length; i += 1) {
    const line = lines[i];
    let match;
    re.lastIndex = 0;
    while ((match = re.exec(line)) !== null) {
      violations.push({
        file,
        line: i + 1,
        literal: match[0],
        slotValue: Number.parseInt(match[1], 10),
      });
    }
  }

  return violations;
}

/**
 * Check (b): Shader Portability Audit (`shaders/replace/*.hlsl` & `*.hlsli`).
 */
export function auditShaderPortability(rootDir = DEFAULT_REPO_ROOT, options = {}) {
  const resolvedRoot = path.resolve(rootDir);
  const shadersDir = options.shadersDir
    ? path.resolve(options.shadersDir)
    : path.join(resolvedRoot, 'shaders', 'replace');

  if (!fs.existsSync(shadersDir) || !fs.statSync(shadersDir).isDirectory()) {
    return {
      id: 'shader-portability',
      ok: false,
      shadersDir: toRepoRel(resolvedRoot, shadersDir),
      totalShaders: 0,
      noReplacementShaders: false,
      totalIncludes: 0,
      withSlotsInclude: 0,
      missingSlotsInclude: [],
      hardcodedSlotViolations: [],
      waveSummary: {
        shadersUsingWaveIntrinsics: 0,
        pinnedWaveSize32: 0,
        dynamicWaveGetLaneCount: 0,
        waveAgnosticWithoutPin: 0,
        nonPortableWaveSizeAttrs: [],
        unsafeWave32Violations: [],
      },
      errors: [`Missing shaders directory: ${toRepoRel(resolvedRoot, shadersDir)}`],
    };
  }

  const entries = fs.readdirSync(shadersDir).sort();
  const hlslFiles = entries.filter((f) => f.endsWith('.hlsl'));
  const hlsliFiles = entries.filter((f) => f.endsWith('.hlsli') && f !== 'nohitch_slots.hlsli');

  const missingSlotsInclude = [];
  const hardcodedSlotViolations = [];
  const nonPortableWaveSizeAttrs = [];
  const unsafeWave32Violations = [];

  let withSlotsInclude = 0;
  let shadersUsingWaveIntrinsics = 0;
  let pinnedWaveSize32 = 0;
  let dynamicWaveGetLaneCount = 0;
  let waveAgnosticWithoutPin = 0;

  for (const file of hlslFiles) {
    const raw = fs.readFileSync(path.join(shadersDir, file), 'utf8');
    const codeOnly = stripComments(raw);

    if (/^\s*#\s*include\s+"nohitch_slots\.hlsli"/m.test(codeOnly)) {
      withSlotsInclude += 1;
    } else {
      missingSlotsInclude.push(file);
    }

    hardcodedSlotViolations.push(...findHardcodedSlotLiterals(file, codeOnly));

    const wave = inspectShaderWaveSafety(file, codeOnly);
    if (wave.hasWaveIntrinsics) {
      shadersUsingWaveIntrinsics += 1;
      if (wave.pinnedWaveSize === 32) {
        pinnedWaveSize32 += 1;
      } else if (wave.hasWaveGetLaneCount) {
        dynamicWaveGetLaneCount += 1;
      } else {
        waveAgnosticWithoutPin += 1;
      }
    }
    for (const badSize of wave.nonPortableWaveSizeAttrs) {
      nonPortableWaveSizeAttrs.push({
        file,
        waveSize: badSize,
        reason: `[WaveSize(${badSize})] is not portable across NVIDIA (32), AMD RDNA (32/64), and Intel Arc (16/32)`,
      });
    }
    unsafeWave32Violations.push(...wave.unsafeWave32Lines);
  }

  for (const incFile of hlsliFiles) {
    const raw = fs.readFileSync(path.join(shadersDir, incFile), 'utf8');
    const codeOnly = stripComments(raw);
    hardcodedSlotViolations.push(...findHardcodedSlotLiterals(incFile, codeOnly));
  }

  // No .hlsl file is a supported state (none ships today): every program then runs as the
  // translator gives it, and there is nothing in the folder to be unportable.
  const errors = [];
  if (missingSlotsInclude.length > 0) {
    errors.push(`${missingSlotsInclude.length} shader(s) missing #include "nohitch_slots.hlsli"`);
  }
  if (hardcodedSlotViolations.length > 0) {
    errors.push(`${hardcodedSlotViolations.length} hardcoded descriptor slot literal(s) found`);
  }
  if (nonPortableWaveSizeAttrs.length > 0) {
    errors.push(`${nonPortableWaveSizeAttrs.length} non-portable [WaveSize(N)] attribute(s) found`);
  }
  if (unsafeWave32Violations.length > 0) {
    errors.push(`${unsafeWave32Violations.length} unguarded wave32 assumption(s) found`);
  }

  return {
    id: 'shader-portability',
    ok: errors.length === 0,
    shadersDir: toRepoRel(resolvedRoot, shadersDir),
    totalShaders: hlslFiles.length,
    noReplacementShaders: hlslFiles.length === 0,
    totalIncludes: hlsliFiles.length,
    withSlotsInclude,
    missingSlotsInclude,
    hardcodedSlotViolations,
    waveSummary: {
      shadersUsingWaveIntrinsics,
      pinnedWaveSize32,
      dynamicWaveGetLaneCount,
      waveAgnosticWithoutPin,
      nonPortableWaveSizeAttrs,
      unsafeWave32Violations,
    },
    errors,
  };
}

/**
 * Check (c): Exhaustive Vendor Upscaler Clamping Matrix (`profile-cli` + `autoTune`).
 */
export function auditVendorClampingMatrix(options = {}) {
  const axes = {
    vendors: options.vendors ?? MATRIX_AXES.vendors,
    vramGb: options.vramGb ?? MATRIX_AXES.vramGb,
    ramGb: options.ramGb ?? MATRIX_AXES.ramGb,
    refreshHz: options.refreshHz ?? MATRIX_AXES.refreshHz,
    autoTuneCoreTiers: options.autoTuneCoreTiers ?? MATRIX_AXES.autoTuneCoreTiers,
  };

  const clampFn = options.clampProfileForVendor || defaultClampProfileForVendor;
  const validateFn = options.validateProfile || defaultValidateProfile;
  const recommendFn = options.recommendHardwareProfile || defaultRecommendHardwareProfile;
  const presets = options.presets ?? defaultListBuiltinPresets();

  // An empty or non-array list skips its loop or throws, so fail cleanly before iterating.
  const inputErrors = [];
  for (const [name, list] of [['presets', presets], ...Object.entries(axes)]) {
    if (!Array.isArray(list)) {
      inputErrors.push(`${name} must be a non-empty array`);
    } else if (list.length === 0) {
      inputErrors.push(`${name} is empty: the matrix checks nothing on that axis`);
    }
  }

  const violations = [];
  let hardwareCombinations = 0;
  let profileCliPermutations = 0;
  let autoTunePermutations = 0;

  const invariantCounts = {
    amdNeverDlssChecks: 0,
    amdAlwaysFsr3Checks: 0,
    intelNeverDlssChecks: 0,
    intelAlwaysXessChecks: 0,
    ram16WorkerCapChecks: 0,
    rational5994Checks: 0,
  };

  if (inputErrors.length > 0) {
    return {
      id: 'vendor-upscaler-clamping-matrix',
      ok: false,
      checked: true,
      axes,
      counts: {
        hardwareCombinations: 0,
        presetsTested: Array.isArray(presets) ? presets.length : 0,
        profileCliPermutations: 0,
        autoTunePermutations: 0,
        totalPermutations: 0,
        violations: 0,
      },
      invariants: invariantCounts,
      violations,
      errors: inputErrors.map((e) => `[input] ${e}`),
    };
  }

  for (const vendor of axes.vendors) {
    for (const vramGb of axes.vramGb) {
      for (const ramGb of axes.ramGb) {
        for (const refreshHz of axes.refreshHz) {
          hardwareCombinations += 1;
          const comboTag = `${vendor}/${vramGb}GB-VRAM/${ramGb}GB-RAM/${refreshHz}Hz`;

          // 1. Exhaustive profile-cli clamping across every built-in preset
          for (const preset of presets) {
            profileCliPermutations += 1;
            const label = `profile-cli[${preset.id}]@${comboTag}`;
            const clampedResult = clampFn(preset, { vendor, vramGb, ramGb, refreshHz });
            const clamped = clampedResult.profile;
            const s = clamped.settings;

            const validation = validateFn(clamped);
            if (!validation.valid) {
              violations.push({
                source: 'profile-cli',
                case: label,
                rule: 'profile-schema-valid',
                detail: `Clamped profile failed validateProfile: ${validation.errors.join('; ')}`,
              });
            }

            const startedWithDlss = preset.settings.upscaler === 'dlss';

            if (vendor === 'amd') {
              invariantCounts.amdNeverDlssChecks += 1;
              if (s.upscaler === 'dlss' || s.frame_gen === 'dlss-fg' || s.frame_gen === 'xess-fg') {
                violations.push({
                  source: 'profile-cli',
                  case: label,
                  rule: 'amd-never-dlss',
                  detail: `AMD received forbidden upscaler="${s.upscaler}" / frame_gen="${s.frame_gen}"`,
                });
              }
              if (startedWithDlss || preset.id === 'amd-radeon-rdna') {
                invariantCounts.amdAlwaysFsr3Checks += 1;
                if (s.upscaler !== 'fsr3' || s.frame_gen !== 'none') {
                  violations.push({
                    source: 'profile-cli',
                    case: label,
                    rule: 'amd-always-fsr3',
                    detail: `AMD expected upscaler="fsr3", frame_gen="none" but got upscaler="${s.upscaler}", frame_gen="${s.frame_gen}"`,
                  });
                }
              }
            }

            if (vendor === 'intel') {
              invariantCounts.intelNeverDlssChecks += 1;
              if (s.upscaler === 'dlss' || s.frame_gen === 'dlss-fg') {
                violations.push({
                  source: 'profile-cli',
                  case: label,
                  rule: 'intel-never-dlss',
                  detail: `Intel Arc received forbidden upscaler="${s.upscaler}" / frame_gen="${s.frame_gen}"`,
                });
              }
              if (startedWithDlss || preset.id === 'intel-arc-xess') {
                invariantCounts.intelAlwaysXessChecks += 1;
                if (s.upscaler !== 'xess' || s.frame_gen !== 'none') {
                  violations.push({
                    source: 'profile-cli',
                    case: label,
                    rule: 'intel-always-xess',
                    detail: `Intel Arc expected upscaler="xess", frame_gen="none" but got upscaler="${s.upscaler}", frame_gen="${s.frame_gen}"`,
                  });
                }
              }
            }

            if (ramGb <= 16) {
              invariantCounts.ram16WorkerCapChecks += 1;
              if (typeof s.pso_workers !== 'number' || s.pso_workers > 2) {
                violations.push({
                  source: 'profile-cli',
                  case: label,
                  rule: 'ram16-pso-workers-cap',
                  detail: `16 GB RAM expected pso_workers <= 2 but got ${s.pso_workers}`,
                });
              }
              if (s.uma_eviction_policy !== 'clean-only') {
                violations.push({
                  source: 'profile-cli',
                  case: label,
                  rule: 'ram16-uma-clean-only',
                  detail: `16 GB RAM expected uma_eviction_policy="clean-only" but got "${s.uma_eviction_policy}"`,
                });
              }
            }

            if (refreshHz === 59.94) {
              invariantCounts.rational5994Checks += 1;
              if (s.frame_cap_hz !== 59.94) {
                violations.push({
                  source: 'profile-cli',
                  case: label,
                  rule: 'refresh-5994-rational-pacing',
                  detail: `59.94 Hz expected rational frame_cap_hz=59.94 (never truncated to 59) but got ${s.frame_cap_hz}`,
                });
              }
            }

            if (vramGb <= 8 && s.frame_gen === 'dlss-fg') {
              violations.push({
                source: 'profile-cli',
                case: label,
                rule: 'vram8-no-dlss-fg',
                detail: '8 GB VRAM must never enable dlss-fg',
              });
            }
          }

          // 2. Exhaustive autoTune hardware recommendation across core tiers
          for (const logicalCores of axes.autoTuneCoreTiers) {
            autoTunePermutations += 1;
            const label = `autoTune[${logicalCores}c]@${comboTag}`;
            const rec = recommendFn({
              vendor,
              gpuName: REPRESENTATIVE_GPUS[vendor],
              vramGb,
              ramGb,
              logicalCores,
              displayHz: refreshHz,
              dxrTier: 1.1,
            });

            if (vendor === 'amd') {
              invariantCounts.amdNeverDlssChecks += 1;
              invariantCounts.amdAlwaysFsr3Checks += 1;
              if (/DLSS/i.test(rec.upscalerMode) || /DLSS|reflex/i.test(rec.presentMode) || rec.frameGenEnabled) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'amd-never-dlss',
                  detail: `AMD received forbidden DLSS/FrameGen: upscalerMode="${rec.upscalerMode}", presentMode="${rec.presentMode}", frameGen=${rec.frameGenEnabled}`,
                });
              }
              if (!/^FSR 3\.1\b/.test(rec.upscalerMode)) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'amd-always-fsr3',
                  detail: `AMD expected FSR 3.1 upscalerMode but got "${rec.upscalerMode}"`,
                });
              }
              if (rec.descriptorHeapMode !== 'unified-2M') {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'amd-unified-2m-heap',
                  detail: `AMD expected descriptorHeapMode="unified-2M" but got "${rec.descriptorHeapMode}"`,
                });
              }
            }

            if (vendor === 'intel') {
              invariantCounts.intelNeverDlssChecks += 1;
              invariantCounts.intelAlwaysXessChecks += 1;
              if (/DLSS/i.test(rec.upscalerMode) || /DLSS|reflex/i.test(rec.presentMode) || rec.frameGenEnabled) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'intel-never-dlss',
                  detail: `Intel Arc received forbidden DLSS/FrameGen: upscalerMode="${rec.upscalerMode}", presentMode="${rec.presentMode}", frameGen=${rec.frameGenEnabled}`,
                });
              }
              if (!/^XeSS\b/.test(rec.upscalerMode)) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'intel-always-xess',
                  detail: `Intel Arc expected XeSS upscalerMode but got "${rec.upscalerMode}"`,
                });
              }
            }

            if (ramGb <= 16) {
              invariantCounts.ram16WorkerCapChecks += 1;
              const expectedMaxWorkers = logicalCores <= 4 ? 2 : 4;
              if (
                !rec.lowCommitSafeCompile ||
                !rec.sparseUmaEnabled ||
                rec.compileWorkersCap > expectedMaxWorkers
              ) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'ram16-low-commit-safe-compile',
                  detail: `16 GB RAM (${logicalCores} cores) expected lowCommitSafeCompile=true, sparseUmaEnabled=true, compileWorkersCap<=${expectedMaxWorkers} but got ${rec.compileWorkersCap}`,
                });
              }
            }

            if (refreshHz === 59.94) {
              invariantCounts.rational5994Checks += 1;
              // 59.94 Hz counts as 60, never 59: VRR off targets 60, otherwise the VRR headroom under it.
              const fixed = recommendFn({
                vendor,
                gpuName: REPRESENTATIVE_GPUS[vendor],
                vramGb,
                ramGb,
                logicalCores,
                displayHz: refreshHz,
                dxrTier: 1.1,
                vrr: 'no',
              });
              const capped = 60 - PROFILE_DATA.thresholds.vrrCapHeadroomFps;
              if (fixed.targetFps !== 60 || rec.targetFps !== capped || fixed.frameGenEnabled || rec.frameGenEnabled) {
                violations.push({
                  source: 'autoTune',
                  case: label,
                  rule: 'refresh-5994-never-truncated-59',
                  detail: `59.94 Hz expected targetFps=60 with VRR off and ${capped} otherwise, without Frame Gen, but got ${fixed.targetFps} (frameGen=${fixed.frameGenEnabled}) and ${rec.targetFps} (frameGen=${rec.frameGenEnabled})`,
                });
              }
            }
          }
        }
      }
    }
  }

  const totalPermutations = profileCliPermutations + autoTunePermutations;
  if (profileCliPermutations === 0) inputErrors.push('no profile-cli permutations ran');
  if (autoTunePermutations === 0) inputErrors.push('no autoTune permutations ran');

  return {
    id: 'vendor-upscaler-clamping-matrix',
    ok: violations.length === 0 && inputErrors.length === 0,
    checked: true,
    axes,
    counts: {
      hardwareCombinations,
      presetsTested: presets.length,
      profileCliPermutations,
      autoTunePermutations,
      totalPermutations,
      violations: violations.length,
    },
    invariants: invariantCounts,
    violations,
    errors: [
      ...inputErrors.map((e) => `[input] ${e}`),
      ...violations.map((v) => `[${v.source}] ${v.case} (${v.rule}): ${v.detail}`),
    ],
  };
}

/**
 * Check (d): Honest Silicon Coverage Summary.
 */
export function buildSiliconCoverageSummary({ slotParity, shaderPortability, clampingMatrix }) {
  const automatedOk = Boolean(slotParity.ok && shaderPortability.ok && clampingMatrix.ok);
  // Without the matrix only the static checks ran: a pass then says so.
  const matrixChecked = clampingMatrix.checked !== false;
  const automatedParity = !automatedOk ? 'FAIL' : matrixChecked ? 'PASS' : 'STATIC_ONLY';

  return {
    id: 'honest-silicon-coverage',
    ok: automatedOk,
    automatedParity,
    vendors: {
      nvidia: {
        label: 'NVIDIA RTX',
        automatedParity,
        physicalSilicon: 'NOT_CHECKED_IN_OFFLINE_AUDIT (static and matrix parity only)',
      },
      amd: {
        label: 'AMD Radeon',
        automatedParity,
        physicalSilicon: 'NOT_CHECKED (pending physical hardware)',
      },
      intel: {
        label: 'Intel Arc',
        automatedParity,
        physicalSilicon: 'NOT_CHECKED (pending physical hardware)',
      },
    },
  };
}

function isSameDir(a, b) {
  const fold = (p) => (process.platform === 'win32' ? p.toLowerCase() : p);
  if (fold(path.resolve(a)) === fold(path.resolve(b))) return true;
  try {
    return fold(fs.realpathSync.native(a)) === fold(fs.realpathSync.native(b));
  } catch {
    return false;
  }
}

function matrixNotChecked(reason) {
  return {
    id: 'vendor-upscaler-clamping-matrix',
    ok: true,
    checked: false,
    reason,
    axes: null,
    counts: {
      hardwareCombinations: 0,
      presetsTested: 0,
      profileCliPermutations: 0,
      autoTunePermutations: 0,
      totalPermutations: 0,
      violations: 0,
    },
    invariants: null,
    violations: [],
    errors: [],
  };
}

export function runCrossVendorAudit(options = {}) {
  const rootDir = path.resolve(options.root || DEFAULT_REPO_ROOT);

  const slotParity = auditDescriptorSlotParity(rootDir, options);
  const shaderPortability = auditShaderPortability(rootDir, options);
  // The matrix runs the profile and tuner modules this script imported, which belong to the
  // script's own checkout; for any other --root it would report that checkout's results.
  const clampingMatrix = isSameDir(rootDir, DEFAULT_REPO_ROOT)
    ? auditVendorClampingMatrix(options)
    : matrixNotChecked(
        '--root names another checkout, and the matrix can only run the profile and tuner code next to this script; run the audit from that checkout to check it',
      );
  const siliconCoverage = buildSiliconCoverageSummary({
    slotParity,
    shaderPortability,
    clampingMatrix,
  });

  const ok = slotParity.ok && shaderPortability.ok && clampingMatrix.ok;

  return {
    schema: SCHEMA_VERSION,
    ok,
    exitCode: ok ? 0 : 1,
    checks: {
      slotParity,
      shaderPortability,
      clampingMatrix,
      siliconCoverage,
    },
    summary: {
      automatedParity: siliconCoverage.automatedParity,
      shadersAudited: shaderPortability.totalShaders,
      headersChecked: slotParity.headersChecked,
      hardwareCombinations: clampingMatrix.counts.hardwareCombinations,
      profileCliPermutations: clampingMatrix.counts.profileCliPermutations,
      autoTunePermutations: clampingMatrix.counts.autoTunePermutations,
      totalMatrixPermutations: clampingMatrix.counts.totalPermutations,
      physicalAmdSilicon: siliconCoverage.vendors.amd.physicalSilicon,
      physicalIntelSilicon: siliconCoverage.vendors.intel.physicalSilicon,
      totalErrors:
        slotParity.errors.length +
        shaderPortability.errors.length +
        clampingMatrix.errors.length,
    },
  };
}

export function parseArgs(argv) {
  const options = {
    root: DEFAULT_REPO_ROOT,
    json: false,
    help: false,
  };

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--json') {
      options.json = true;
    } else if (arg === '--help' || arg === '-h') {
      options.help = true;
    } else if (arg === '--root') {
      const next = argv[i + 1];
      if (!next || next.startsWith('--')) {
        throw new Error('Missing value for --root');
      }
      options.root = next;
      i += 1;
    } else if (arg.startsWith('--root=')) {
      const val = arg.slice('--root='.length);
      if (!val) throw new Error('Missing value for --root');
      options.root = val;
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  options.root = path.resolve(options.root);
  return options;
}

export function formatJsonReport(report) {
  return JSON.stringify(report, null, 2);
}

export function formatHumanReport(report) {
  const { slotParity, shaderPortability, clampingMatrix, siliconCoverage } = report.checks;
  const badge = (ok) => (ok ? '[PASS]' : '[FAIL]');
  const lines = [
    'NoHitch Cross-Vendor (NVIDIA RTX / AMD Radeon / Intel Arc) Parity Auditor',
    '',
    `${badge(slotParity.ok)} Descriptor Slot Parity (slots.in.rs / layout.rs vs nohitch_slots.hlsli)`,
    `       Unified window: title_null=${slotParity.rustSlots.TITLE_NULL_SLOT}, heap_view=${slotParity.rustSlots.HEAP_VIEW_SLOT}, null=${slotParity.rustSlots.NULL_SLOT}, reserved=${slotParity.rustSlots.RESERVED_VIEW_SLOTS}`,
    `       Heap bounds   : NVIDIA 1M=${slotParity.layoutBounds.PORTABLE_VIEWS}, AMD/Intel 2M=${slotParity.layoutBounds.UNCAPPED_VIEWS}, headers checked=${slotParity.headersChecked}, replace_out=${slotParity.replaceOutVerified ? 'verified' : 'not-verified'}, header values ${slotParity.numericParity}`,
    `${badge(shaderPortability.ok)} Shader Portability Audit (shaders/replace/*.hlsl)`,
    ...(shaderPortability.noReplacementShaders
      ? [
          `       Shaders: 0 | no replacement shaders ship; every program runs as translated | hardcoded slot literals: ${shaderPortability.hardcodedSlotViolations.length}`,
        ]
      : [
          `       Shaders: ${shaderPortability.totalShaders} | includes nohitch_slots.hlsli: ${shaderPortability.withSlotsInclude}/${shaderPortability.totalShaders} | hardcoded slot literals: ${shaderPortability.hardcodedSlotViolations.length}`,
          `       Wave safety: ${shaderPortability.waveSummary.shadersUsingWaveIntrinsics} wave shaders (pinned [WaveSize(32)]: ${shaderPortability.waveSummary.pinnedWaveSize32}, WaveGetLaneCount(): ${shaderPortability.waveSummary.dynamicWaveGetLaneCount}, agnostic: ${shaderPortability.waveSummary.waveAgnosticWithoutPin}, unsafe wave32: ${shaderPortability.waveSummary.unsafeWave32Violations.length})`,
        ]),
    ...(clampingMatrix.checked === false
      ? [
          '[NOT CHECKED] Vendor Upscaler Clamping Matrix (profile-cli + autoTune)',
          `       ${clampingMatrix.reason}`,
        ]
      : [
          `${badge(clampingMatrix.ok)} Vendor Upscaler Clamping Matrix (profile-cli + autoTune)`,
          `       Combinations: ${clampingMatrix.counts.hardwareCombinations} hardware x (${clampingMatrix.counts.presetsTested} presets + ${clampingMatrix.axes.autoTuneCoreTiers.length} core tiers) = ${clampingMatrix.counts.totalPermutations} permutations (${clampingMatrix.counts.profileCliPermutations} profile-cli, ${clampingMatrix.counts.autoTunePermutations} autoTune) | violations: ${clampingMatrix.counts.violations}`,
        ]),
    '',
    'Honest Silicon Coverage Summary:',
    `  Automated Cross-Vendor Parity : ${siliconCoverage.automatedParity}`,
    `  Physical AMD Radeon Silicon   : ${siliconCoverage.vendors.amd.physicalSilicon}`,
    `  Physical Intel Arc Silicon    : ${siliconCoverage.vendors.intel.physicalSilicon}`,
    `  Physical NVIDIA RTX Silicon   : ${siliconCoverage.vendors.nvidia.physicalSilicon}`,
  ];

  const allErrors = [
    ...slotParity.errors.map((e) => `  - [slot-parity] ${e}`),
    ...shaderPortability.errors.map((e) => `  - [shader-portability] ${e}`),
    ...clampingMatrix.errors.slice(0, 10).map((e) => `  - [clamping-matrix] ${e}`),
  ];

  if (allErrors.length > 0) {
    lines.push('', 'Failures:');
    lines.push(...allErrors);
    if (clampingMatrix.errors.length > 10) {
      lines.push(`  - ... and ${clampingMatrix.errors.length - 10} more clamping matrix violation(s)`);
    }
  }

  return lines.join('\n');
}

function usageText() {
  return [
    'Usage: node tools/cross-vendor-audit.mjs [options]',
    '',
    'Options:',
    '  --root <dir>   Target NoHitch repository root (default: repo root)',
    '  --json         Emit machine-readable JSON report',
    '  -h, --help     Show this help message',
  ].join('\n');
}

export function main(argv = process.argv.slice(2), io = { stdout: process.stdout, stderr: process.stderr }) {
  let options;
  try {
    options = parseArgs(argv);
  } catch (err) {
    const message = err instanceof Error ? err.message : String(err);
    io.stderr.write(`Error: ${message}\n${usageText()}\n`);
    return 2;
  }

  if (options.help) {
    io.stdout.write(`${usageText()}\n`);
    return 0;
  }

  const report = runCrossVendorAudit({ root: options.root });
  const output = options.json ? formatJsonReport(report) : formatHumanReport(report);
  io.stdout.write(`${output}\n`);
  return report.exitCode;
}

const isDirectRun =
  process.argv[1] &&
  path.resolve(process.argv[1]) === path.resolve(fileURLToPath(import.meta.url));

if (isDirectRun) {
  process.exitCode = main(process.argv.slice(2));
}
