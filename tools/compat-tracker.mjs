#!/usr/bin/env node
/**
 * NoHitch Compatibility & Hardware Validation Tracker CLI and library.
 * Pure Node.js ESM (zero external dependencies).
 *
 * Commands:
 *   node tools/compat-tracker.mjs validate [--file docs/compatibility.json] [--json]
 *   node tools/compat-tracker.mjs render   [--file docs/compatibility.json] [--out COMPATIBILITY.md] [--check] [--json]
 *   node tools/compat-tracker.mjs summary  [--file docs/compatibility.json] [--json]
 */
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

export const SCHEMA_ID = 'nohitch.compatibility.v1';

export const VALID_STATUSES = Object.freeze([
  'Playable',
  'Ingame',
  'Intro',
  'Boots',
  'Nothing',
  'Untested',
]);

export const VALID_AUTOMATED_STATES = Object.freeze([
  'verified',
  'partial',
  'untested',
  'failing',
]);

export const VALID_PHYSICAL_STATES = Object.freeze([
  'verified-live-game',
  'verified-probe',
  'verified-unit-stress',
  'pending-hardware',
  'unsupported',
]);

const VALID_STATUS_SET = new Set(VALID_STATUSES);
const VALID_AUTOMATED_SET = new Set(VALID_AUTOMATED_STATES);
const VALID_PHYSICAL_SET = new Set(VALID_PHYSICAL_STATES);

const DATE_RE = /^\d{4}-\d{2}-\d{2}$/;
const KEBAB_RE = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const HTTPS_URL_RE = /^https:\/\/[^\s]+$/;

const RESERVED_IDENTITY_WORDS = /^(localhost|runner|github|actions|builder|container|admin|administrator|user|default|public|windows|linux|macos|nohitch)$/i;

const PRIVACY_RULES = [
  {
    id: 'windows-user-path',
    re: /\b[A-Za-z]:(?:\\|\/)+Users(?:\\|\/)+(?![%$<{]|Public\b|Default\b|All Users\b)[^\\/\s"'`<>|*?:;,()[\]]+/gi,
  },
  {
    id: 'windows-drive-path',
    re: /(?:^|[\s"'`(,=])[A-Za-z]:\\[^\\\s"'`<>|*?:;]+/g,
  },
  {
    id: 'posix-user-path',
    re: /(?<![\w.])\/(?:Users|home)\/(?!Shared\/|[%$<{])[A-Za-z0-9._-]+\//g,
  },
  {
    id: 'unc-path',
    re: /(?<![A-Za-z0-9:\\])\\{2}[A-Za-z0-9._$-]+\\[^\\\s"'`<>|]+/g,
  },
  {
    id: 'private-ip',
    re: /(?<![A-Za-z0-9.])(?:10(?:\.\d{1,3}){3}|192\.168(?:\.\d{1,3}){2}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2})(?!\.?\d)(?![A-Za-z0-9])/g,
    validate: (match) => match.split('.').every((octet) => Number(octet) <= 255),
  },
  {
    id: 'personal-email',
    re: /[A-Za-z0-9._%+-]+@(?!users\.noreply\.github\.com\b|local\b)[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,24}/gi,
  },
  {
    id: 'secret-token',
    re: /(?<![A-Za-z0-9])(?:gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9_-]{20,}|AIza[0-9A-Za-z_-]{30,}|AKIA[0-9A-Z]{16}|BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY)(?![A-Za-z0-9])/g,
  },
  {
    id: 'pc-hostname',
    re: /\b(?:(?:DESKTOP|LAPTOP|WIN|WORKSTATION|PC)-[A-Z0-9]{4,}|[A-Z][A-Z0-9]{1,15}-(?:HOME|WORK|OFFICE|STUDIO|PC|LAPTOP|DESKTOP|SERVER|WORKSTATION)|[a-z0-9][a-z0-9-]{1,30}\.(?:local|lan|home\.arpa))\b/g,
  },
];

function escapeRegExp(str) {
  return str.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function redactMatch(match) {
  if (!match || match.length <= 6) return '<redacted>';
  return `${match.slice(0, 3)}...${match.slice(-2)}`;
}

function collectRuntimeIdentities(options = {}) {
  if (options.includeHostIdentity === false) return [];
  const raw = [];
  if (Array.isArray(options.forbiddenIdentities)) {
    raw.push(...options.forbiddenIdentities);
  }
  try {
    const host = os.hostname();
    if (host) raw.push(host, host.split('.')[0]);
  } catch {
    // Ignore restricted environments.
  }
  try {
    const user = os.userInfo().username;
    if (user) raw.push(user);
  } catch {
    // Ignore restricted environments.
  }

  const out = new Set();
  for (const item of raw) {
    if (typeof item !== 'string') continue;
    const trimmed = item.trim();
    if (trimmed.length < 3 || RESERVED_IDENTITY_WORDS.test(trimmed)) continue;
    out.add(trimmed);
  }
  return [...out];
}

function buildIdentityRegexes(options = {}) {
  return collectRuntimeIdentities(options).map((id) => ({
    id,
    re: new RegExp(`(?<![A-Za-z0-9_])${escapeRegExp(id)}(?![A-Za-z0-9_])`, 'gi'),
  }));
}

function scanStringForPrivacy(text, fieldPath, identityRegexes, findings) {
  for (const rule of PRIVACY_RULES) {
    rule.re.lastIndex = 0;
    let m;
    while ((m = rule.re.exec(text)) !== null) {
      if (rule.validate && !rule.validate(m[0])) continue;
      findings.push({
        rule: rule.id,
        path: fieldPath,
        sample: redactMatch(m[0]),
      });
      break;
    }
  }

  for (const { re } of identityRegexes) {
    re.lastIndex = 0;
    const m = re.exec(text);
    if (m) {
      findings.push({
        rule: 'runtime-identity',
        path: fieldPath,
        sample: redactMatch(m[0]),
      });
      break;
    }
  }
}

export function scanPrivacyLeaks(value, options = {}) {
  const findings = [];
  const identityRegexes = buildIdentityRegexes(options);

  function walk(node, fieldPath) {
    if (typeof node === 'string') {
      scanStringForPrivacy(node, fieldPath, identityRegexes, findings);
      return;
    }
    if (Array.isArray(node)) {
      node.forEach((item, idx) => walk(item, `${fieldPath}[${idx}]`));
      return;
    }
    if (node && typeof node === 'object') {
      for (const [key, val] of Object.entries(node)) {
        const nextPath = fieldPath ? `${fieldPath}.${key}` : key;
        scanStringForPrivacy(key, `${nextPath} (key)`, identityRegexes, findings);
        walk(val, nextPath);
      }
    }
  }

  walk(value, '$');
  return findings;
}

function isNonEmptyString(val) {
  return typeof val === 'string' && val.trim().length > 0;
}

function isValidIsoDate(val) {
  if (typeof val !== 'string' || !DATE_RE.test(val)) return false;
  const parsed = Date.parse(`${val}T00:00:00Z`);
  if (Number.isNaN(parsed)) return false;
  return new Date(parsed).toISOString().slice(0, 10) === val;
}

function validateEntry(entry, label, hardwareTierIds, errors) {
  if (!entry || typeof entry !== 'object' || Array.isArray(entry)) {
    errors.push(`${label} must be an object`);
    return;
  }

  for (const field of ['titleId', 'title', 'gpuFamily', 'driver', 'os', 'nohitchVersion', 'notes']) {
    if (!isNonEmptyString(entry[field])) {
      errors.push(`${label}.${field} must be a non-empty string`);
    }
  }

  if (!VALID_STATUS_SET.has(entry.status)) {
    errors.push(
      `${label}.status "${String(entry.status)}" is invalid; expected one of: ${VALID_STATUSES.join(', ')}`,
    );
  }

  if (!isNonEmptyString(entry.hardwareTier) || !hardwareTierIds.has(entry.hardwareTier)) {
    errors.push(
      `${label}.hardwareTier "${String(entry.hardwareTier)}" must match an id in hardwareMatrix`,
    );
  }

  if (!isValidIsoDate(entry.testedDate)) {
    errors.push(`${label}.testedDate "${String(entry.testedDate)}" must be a valid YYYY-MM-DD date`);
  }

  if (
    entry.issueNumber !== undefined &&
    entry.issueNumber !== null &&
    (!Number.isInteger(entry.issueNumber) || entry.issueNumber <= 0)
  ) {
    errors.push(`${label}.issueNumber must be null or a positive integer`);
  }
}

export function summarizeCompatibilityData(data) {
  const byStatus = Object.fromEntries(VALID_STATUSES.map((s) => [s, 0]));
  const entries = Array.isArray(data?.entries) ? data.entries : [];
  for (const entry of entries) {
    if (entry && VALID_STATUS_SET.has(entry.status)) {
      byStatus[entry.status] += 1;
    }
  }

  const hardwareMatrix = Array.isArray(data?.hardwareMatrix) ? data.hardwareMatrix : [];
  let automatedVerified = 0;
  let probeVerified = 0;
  let unitStressVerified = 0;
  let liveGameVerified = 0;
  let pendingHardware = 0;

  for (const row of hardwareMatrix) {
    if (!row || typeof row !== 'object') continue;
    if (row.automatedTests === 'verified') automatedVerified += 1;
    if (row.physicalSilicon === 'verified-probe') probeVerified += 1;
    if (row.physicalSilicon === 'verified-unit-stress') unitStressVerified += 1;
    if (row.physicalSilicon === 'verified-live-game') liveGameVerified += 1;
    if (row.physicalSilicon === 'pending-hardware') pendingHardware += 1;
  }

  const rawSchema = data?.schema;
  const schema =
    rawSchema === SCHEMA_ID
      ? SCHEMA_ID
      : rawSchema == null
        ? null
        : '<invalid-schema>';

  return {
    schema,
    totalEntries: entries.length,
    byStatus,
    hardwareTiers: {
      total: hardwareMatrix.length,
      automatedVerified,
      probeVerified,
      unitStressVerified,
      liveGameVerified,
      pendingHardware,
    },
  };
}

export function validateCompatibilityData(data, options = {}) {
  const errors = [];
  const warnings = [];

  if (!data || typeof data !== 'object' || Array.isArray(data)) {
    return {
      ok: false,
      errors: ['Root compatibility document must be a JSON object'],
      warnings,
      stats: null,
    };
  }

  if (data.schema !== SCHEMA_ID) {
    errors.push(`schema must be "${SCHEMA_ID}", got "${String(data.schema)}"`);
  }

  for (const field of ['project', 'honestyPolicy', 'reportTemplatePath']) {
    if (!isNonEmptyString(data[field])) {
      errors.push(`${field} must be a non-empty string`);
    }
  }

  for (const urlField of ['repository', 'reportIssueUrl']) {
    if (!isNonEmptyString(data[urlField]) || !HTTPS_URL_RE.test(data[urlField])) {
      errors.push(`${urlField} must be a valid https:// URL`);
    }
  }

  // Validate statusDefinitions
  if (!data.statusDefinitions || typeof data.statusDefinitions !== 'object' || Array.isArray(data.statusDefinitions)) {
    errors.push('statusDefinitions must be an object keyed by canonical status names');
  } else {
    const keys = Object.keys(data.statusDefinitions);
    for (const status of VALID_STATUSES) {
      if (!Object.prototype.hasOwnProperty.call(data.statusDefinitions, status)) {
        errors.push(`statusDefinitions is missing required status "${status}"`);
        continue;
      }
      const def = data.statusDefinitions[status];
      if (!def || typeof def !== 'object' || Array.isArray(def)) {
        errors.push(`statusDefinitions.${status} must be an object`);
        continue;
      }
      if (!Number.isInteger(def.order) || def.order < 1) {
        errors.push(`statusDefinitions.${status}.order must be a positive integer`);
      }
      for (const req of ['badge', 'summary', 'criteria']) {
        if (!isNonEmptyString(def[req])) {
          errors.push(`statusDefinitions.${status}.${req} must be a non-empty string`);
        }
      }
    }
    for (const key of keys) {
      if (!VALID_STATUS_SET.has(key)) {
        errors.push(`statusDefinitions contains unknown status "${key}"`);
      }
    }
  }

  // Validate hardwareMatrix
  const hardwareTierIds = new Set();
  if (!Array.isArray(data.hardwareMatrix) || data.hardwareMatrix.length === 0) {
    errors.push('hardwareMatrix must be a non-empty array');
  } else {
    data.hardwareMatrix.forEach((row, index) => {
      const label = `hardwareMatrix[${index}]`;
      if (!row || typeof row !== 'object' || Array.isArray(row)) {
        errors.push(`${label} must be an object`);
        return;
      }
      if (!isNonEmptyString(row.id) || !KEBAB_RE.test(row.id)) {
        errors.push(`${label}.id must be a non-empty kebab-case identifier`);
      } else if (hardwareTierIds.has(row.id)) {
        errors.push(`${label}.id "${row.id}" is duplicated`);
      } else {
        hardwareTierIds.add(row.id);
      }

      for (const req of ['tier', 'vendor', 'descriptorHeap', 'upscaler', 'notes']) {
        if (!isNonEmptyString(row[req])) {
          errors.push(`${label}.${req} must be a non-empty string`);
        }
      }

      if (!VALID_AUTOMATED_SET.has(row.automatedTests)) {
        errors.push(
          `${label}.automatedTests "${String(row.automatedTests)}" must be one of: ${VALID_AUTOMATED_STATES.join(', ')}`,
        );
      }

      if (!VALID_PHYSICAL_SET.has(row.physicalSilicon)) {
        errors.push(
          `${label}.physicalSilicon "${String(row.physicalSilicon)}" must be one of: ${VALID_PHYSICAL_STATES.join(', ')}`,
        );
      }
    });
  }

  // Validate schemaExample
  if (!data.schemaExample || typeof data.schemaExample !== 'object' || Array.isArray(data.schemaExample)) {
    errors.push('schemaExample must be a documented example entry object');
  } else {
    validateEntry(data.schemaExample, 'schemaExample', hardwareTierIds, errors);
  }

  // Validate entries
  if (!Array.isArray(data.entries)) {
    errors.push('entries must be an array');
  } else {
    const seenPairs = new Set();
    data.entries.forEach((entry, index) => {
      const label = `entries[${index}]`;
      validateEntry(entry, label, hardwareTierIds, errors);
      if (entry && isNonEmptyString(entry.titleId) && isNonEmptyString(entry.hardwareTier)) {
        const pairKey = `${entry.titleId}::${entry.hardwareTier}`;
        if (seenPairs.has(pairKey)) {
          errors.push(`${label} duplicates titleId + hardwareTier "${pairKey}"`);
        }
        seenPairs.add(pairKey);
      }
    });
  }

  // Privacy leak check over entire document
  const leaks = scanPrivacyLeaks(data, options);
  for (const leak of leaks) {
    errors.push(`Privacy violation (${leak.rule}) at ${leak.path}: ${leak.sample}`);
  }

  // A leak's path holds the JSON keys and some errors quote a rejected value,
  // so every message is masked like the samples before it is shown.
  const identityRegexes = buildIdentityRegexes(options);
  return {
    ok: errors.length === 0,
    errors: errors.map((e) => maskDiagnostic(e, identityRegexes)),
    warnings: warnings.map((w) => maskDiagnostic(w, identityRegexes)),
    stats: summarizeCompatibilityData(data),
  };
}

function maskDiagnostic(text, identityRegexes) {
  let out = String(text);
  for (const rule of PRIVACY_RULES) {
    const re = new RegExp(rule.re.source, rule.re.flags.includes('g') ? rule.re.flags : `${rule.re.flags}g`);
    out = out.replace(re, (m) => (rule.validate && !rule.validate(m) ? m : redactMatch(m)));
  }
  for (const { re } of identityRegexes) {
    out = out.replace(new RegExp(re.source, re.flags), (m) => redactMatch(m));
  }
  return out;
}

function escapeCell(value) {
  return String(value ?? '')
    .replace(/\r?\n/g, ' ')
    .replace(/\|/g, '\\|')
    .trim();
}

function formatAutomatedBadge(state) {
  switch (state) {
    case 'verified':
      return '`verified`';
    case 'partial':
      return '`partial`';
    case 'failing':
      return '`failing`';
    default:
      return '`untested`';
  }
}

function formatSiliconBadge(state) {
  switch (state) {
    case 'verified-live-game':
      return '`verified-live-game`';
    case 'verified-probe':
      return '`verified-probe`';
    case 'verified-unit-stress':
      return '`verified-unit-stress`';
    case 'pending-hardware':
      return '`pending-hardware`';
    default:
      return '`unsupported`';
  }
}

export function renderCompatibilityMarkdown(data) {
  const summary = summarizeCompatibilityData(data);
  const tierMap = new Map(data.hardwareMatrix.map((row) => [row.id, row]));

  const pendingTierNames = data.hardwareMatrix
    .filter((row) => row.physicalSilicon === 'pending-hardware')
    .map((row) => `\`${escapeCell(row.tier)}\``);
  // An empty pending list proves nothing about physical runs (rows can be
  // unsupported or unit-test-only), so it only says nothing is pending.
  const pendingClause =
    pendingTierNames.length > 0
      ? ` (${pendingTierNames.join(', ')}) explicitly marked \`pending-hardware\` until physical hardware reports arrive.`
      : ' — no tiers are marked `pending-hardware`.';

  const lines = [
    '<!-- Auto-generated by tools/compat-tracker.mjs from docs/compatibility.json. Do not edit by hand; run: node tools/compat-tracker.mjs render -->',
    '',
    '# NoHitch Compatibility & Hardware Validation Tracker',
    '',
    'Tracking of subsystem checks, DXGI hardware probes, and community title reports across NVIDIA RTX, AMD Radeon, and Intel Arc.',
    '',
    `> **Submit a Hardware or Title Report:** [Open the 1-Click Hardware Report Form](${data.reportIssueUrl}) (template: [\`${data.reportTemplatePath}\`](${data.reportTemplatePath}))`,
    '',
    '---',
    '',
    '## What Is Verified vs Pending',
    '',
    data.honestyPolicy,
    '',
    `- **Automated Engine & Shader Matrix:** **${summary.hardwareTiers.automatedVerified}/${summary.hardwareTiers.total}** tiers with passing automated unit, shader, or auto-tuner tests (no hardware run).`,
    `- **DXGI Hardware Probes:** **${summary.hardwareTiers.probeVerified}/${summary.hardwareTiers.total}** tiers with a saved live DXGI probe result in the repo.`,
    `- **Unit-Test-Only Tiers:** **${summary.hardwareTiers.unitStressVerified}/${summary.hardwareTiers.total}** ${summary.hardwareTiers.unitStressVerified === 1 ? 'tier' : 'tiers'} covered by automated unit tests only.`,
    `- **Pending Physical Silicon:** **${summary.hardwareTiers.pendingHardware}/${summary.hardwareTiers.total}** ${summary.hardwareTiers.pendingHardware === 1 ? 'tier' : 'tiers'}${pendingClause}`,
    `- **Title Compatibility Registry:** **${summary.totalEntries} registry entries** in this clean-room repository (${summary.totalEntries === 0 ? 'zero copyrighted game titles tested yet' : `${summary.byStatus.Playable} Playable, ${summary.byStatus.Ingame} Ingame`}).`,
    '',
    '---',
    '',
    '## Verified Subsystem & Hardware-Probe Validation Matrix',
    '',
    '| Hardware Tier | Descriptor Heap | Upscaler & Safety Guard | Automated Tests | Physical Silicon | Evidence & Honesty Notes |',
    '| :--- | :--- | :--- | :--- | :--- | :--- |',
  ];

  for (const row of data.hardwareMatrix) {
    const autoText = row.automatedSummary
      ? `${formatAutomatedBadge(row.automatedTests)} — ${escapeCell(row.automatedSummary)}`
      : formatAutomatedBadge(row.automatedTests);
    lines.push(
      `| **${escapeCell(row.tier)}** | ${escapeCell(row.descriptorHeap)} | ${escapeCell(row.upscaler)} | ${autoText} | ${formatSiliconBadge(row.physicalSilicon)} | ${escapeCell(row.notes)} |`,
    );
  }

  lines.push(
    '',
    '---',
    '',
    '## Title Compatibility Registry',
    '',
    '| Playable | Ingame | Intro | Boots | Nothing | Untested | Total Reported |',
    '| :---: | :---: | :---: | :---: | :---: | :---: | :---: |',
    `| **${summary.byStatus.Playable}** | **${summary.byStatus.Ingame}** | **${summary.byStatus.Intro}** | **${summary.byStatus.Boots}** | **${summary.byStatus.Nothing}** | **${summary.byStatus.Untested}** | **${summary.totalEntries}** |`,
    '',
  );

  if (data.entries.length === 0) {
    lines.push(
      '> **Clean-Room Status — 0 Titles Tested Yet:** No copyrighted game titles have been tested in this clean-room repository. The registry schema (`docs/compatibility.json`, schema `nohitch.compatibility.v1`) is validated and ready for the first community reports.',
      '',
    );
  } else {
    lines.push(
      '| Title ID | Title | Status | Hardware Tier | GPU Family & Driver | Tested | Issue | Notes |',
      '| :--- | :--- | :---: | :--- | :--- | :---: | :---: | :--- |',
    );
    const sortedEntries = [...data.entries].sort((a, b) => {
      const orderA = data.statusDefinitions[a.status]?.order ?? 99;
      const orderB = data.statusDefinitions[b.status]?.order ?? 99;
      if (orderA !== orderB) return orderA - orderB;
      return a.title.localeCompare(b.title);
    });
    for (const entry of sortedEntries) {
      const tierLabel = tierMap.get(entry.hardwareTier)?.tier ?? entry.hardwareTier;
      const issueLink = entry.issueNumber
        ? `[#${entry.issueNumber}](${data.repository}/issues/${entry.issueNumber})`
        : '—';
      lines.push(
        `| \`${escapeCell(entry.titleId)}\` | ${escapeCell(entry.title)} | \`${escapeCell(entry.status)}\` | ${escapeCell(tierLabel)} | ${escapeCell(entry.gpuFamily)} · ${escapeCell(entry.driver)} | ${escapeCell(entry.testedDate)} | ${issueLink} | ${escapeCell(entry.notes)} |`,
      );
    }
    lines.push('');
  }

  lines.push(
    '---',
    '',
    '## Status Legend',
    '',
    '| Status | Meaning | Criteria |',
    '| :--- | :--- | :--- |',
  );

  for (const status of VALID_STATUSES) {
    const def = data.statusDefinitions[status];
    lines.push(
      `| \`${escapeCell(def.badge)}\` | ${escapeCell(def.summary)} | ${escapeCell(def.criteria)} |`,
    );
  }

  lines.push(
    '',
    '---',
    '',
    '## How to Submit a Verified Report',
    '',
    '1. Run `node tools/setup-doctor.mjs` to capture your sanitized GPU, driver, DX12, RAM, and display summary.',
    `2. Submit your measurements through the **[Hardware & Performance Report form](${data.reportIssueUrl})** — never include personal paths, hostnames, private IPs, or game files.`,
    '3. Maintainers append verified entries to [`docs/compatibility.json`](docs/compatibility.json) (matching `schemaExample`) and regenerate this page with:',
    '',
    '```powershell',
    'node tools/compat-tracker.mjs validate',
    'node tools/compat-tracker.mjs render',
    'node tools/compat-tracker.mjs render --check',
    '```',
    '',
  );

  return lines.join('\n');
}

export function formatSummaryText(summary) {
  const lines = [
    `NoHitch Compatibility Tracker (${summary.schema})`,
    `Hardware tiers: ${summary.hardwareTiers.total} total | ${summary.hardwareTiers.automatedVerified} automated-verified | ${summary.hardwareTiers.probeVerified} probe-verified | ${summary.hardwareTiers.unitStressVerified} unit/stress-verified | ${summary.hardwareTiers.pendingHardware} pending-hardware`,
    `Title entries:  ${summary.totalEntries} total`,
    `By status:      ${VALID_STATUSES.map((s) => `${s}=${summary.byStatus[s]}`).join(' | ')}`,
  ];
  return `${lines.join('\n')}\n`;
}

export function parseArgs(argv) {
  const options = {
    command: null,
    file: path.join(REPO_ROOT, 'docs', 'compatibility.json'),
    out: path.join(REPO_ROOT, 'COMPATIBILITY.md'),
    check: false,
    json: false,
    help: false,
  };

  if (argv.length === 0) {
    options.help = true;
    return options;
  }

  let idx = 0;
  if (argv[0] === '--help' || argv[0] === '-h') {
    options.help = true;
    return options;
  }

  const command = argv[0];
  if (!['validate', 'render', 'summary'].includes(command)) {
    throw new Error(`Unknown command: ${command}`);
  }
  options.command = command;
  idx = 1;

  for (; idx < argv.length; idx += 1) {
    const arg = argv[idx];
    if (arg === '--help' || arg === '-h') {
      options.help = true;
    } else if (arg === '--check') {
      options.check = true;
    } else if (arg === '--json') {
      options.json = true;
    } else if (arg === '--file') {
      const next = argv[idx + 1];
      if (!next || next.startsWith('--')) throw new Error('Missing value for --file');
      options.file = path.resolve(next);
      idx += 1;
    } else if (arg.startsWith('--file=')) {
      const value = arg.slice('--file='.length);
      if (!value) throw new Error('Missing value for --file');
      options.file = path.resolve(value);
    } else if (arg === '--out') {
      const next = argv[idx + 1];
      if (!next || next.startsWith('--')) throw new Error('Missing value for --out');
      options.out = path.resolve(next);
      idx += 1;
    } else if (arg.startsWith('--out=')) {
      const value = arg.slice('--out='.length);
      if (!value) throw new Error('Missing value for --out');
      options.out = path.resolve(value);
    } else {
      throw new Error(`Unknown argument: ${arg}`);
    }
  }

  return options;
}

function printUsage() {
  console.log(
    [
      'NoHitch Compatibility & Hardware Validation Tracker',
      '',
      'Usage:',
      '  node tools/compat-tracker.mjs validate [--file docs/compatibility.json] [--json]',
      '  node tools/compat-tracker.mjs render   [--file docs/compatibility.json] [--out COMPATIBILITY.md] [--check] [--json]',
      '  node tools/compat-tracker.mjs summary  [--file docs/compatibility.json] [--json]',
    ].join('\n'),
  );
}

function readJsonFile(filePath) {
  const raw = fs.readFileSync(filePath, 'utf8');
  return JSON.parse(raw);
}

function normalizeLf(text) {
  return text.replace(/\r\n/g, '\n');
}

export function runCli(argv = process.argv.slice(2)) {
  let opts;
  try {
    opts = parseArgs(argv);
  } catch (err) {
    console.error(`Error: ${err.message}`);
    return 2;
  }

  if (opts.help) {
    printUsage();
    return 0;
  }

  let data;
  try {
    data = readJsonFile(opts.file);
  } catch (err) {
    console.error(`Error reading ${opts.file}: ${err.message}`);
    return 1;
  }

  const validation = validateCompatibilityData(data);

  if (opts.command === 'validate') {
    if (opts.json) {
      console.log(JSON.stringify(validation, null, 2));
    } else if (validation.ok) {
      console.log(
        `OK: ${path.basename(opts.file)} valid (${validation.stats.hardwareTiers.total} hardware tiers, ${validation.stats.totalEntries} title entries, 0 privacy leaks).`,
      );
    } else {
      console.error(`FAIL: ${validation.errors.length} validation error(s):`);
      for (const err of validation.errors) console.error(`  - ${err}`);
    }
    return validation.ok ? 0 : 1;
  }

  if (!validation.ok) {
    if (opts.json) {
      console.log(JSON.stringify(validation, null, 2));
    } else {
      console.error(`FAIL: refusing to ${opts.command} invalid compatibility data:`);
      for (const err of validation.errors) console.error(`  - ${err}`);
    }
    return 1;
  }

  if (opts.command === 'summary') {
    if (opts.json) {
      console.log(JSON.stringify(validation.stats, null, 2));
    } else {
      process.stdout.write(formatSummaryText(validation.stats));
    }
    return 0;
  }

  if (opts.command === 'render') {
    const rendered = renderCompatibilityMarkdown(data);

    if (opts.check) {
      if (!fs.existsSync(opts.out)) {
        const msg = `FAIL: ${path.basename(opts.out)} is missing (drift detected). Run: node tools/compat-tracker.mjs render`;
        if (opts.json) {
          console.log(JSON.stringify({ ok: false, inSync: false, out: opts.out, reason: 'missing' }, null, 2));
        } else {
          console.error(msg);
        }
        return 1;
      }

      const existing = normalizeLf(fs.readFileSync(opts.out, 'utf8'));
      const inSync = existing === rendered;
      if (opts.json) {
        console.log(JSON.stringify({ ok: inSync, inSync, out: opts.out }, null, 2));
      } else if (inSync) {
        console.log(`OK: ${path.basename(opts.out)} is up to date.`);
      } else {
        console.error(
          `FAIL: ${path.basename(opts.out)} is out of date (drift detected). Run: node tools/compat-tracker.mjs render`,
        );
      }
      return inSync ? 0 : 1;
    }

    fs.mkdirSync(path.dirname(opts.out), { recursive: true });
    fs.writeFileSync(opts.out, rendered, 'utf8');
    if (opts.json) {
      console.log(JSON.stringify({ ok: true, written: opts.out, bytes: Buffer.byteLength(rendered, 'utf8') }, null, 2));
    } else {
      console.log(`Rendered ${path.basename(opts.out)} (${Buffer.byteLength(rendered, 'utf8')} bytes).`);
    }
    return 0;
  }

  return 2;
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  process.exit(runCli(process.argv.slice(2)));
}
