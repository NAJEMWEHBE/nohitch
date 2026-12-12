#!/usr/bin/env node
/**
 * NoHitch Privacy & Security Hygiene Gate.
 * Scans tracked repo files to guarantee zero personal device hostnames, Windows user paths,
 * private IP addresses, personal emails, or secret/token patterns ever enter the repository.
 */
import { execSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { decodeText } from './release-audit.mjs';

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

const RULES = [
  ['user-path', /(?:[A-Z]:\\Users\\(?!\.\.)|[A-Z]:\/Users\/(?!\.\.)|\/Users\/[A-Za-z0-9._-]+\/|\/home\/[A-Za-z0-9._-]+\/)/i],
  ['private-ip', /\b(?:192\.168\.\d{1,3}\.\d{1,3}|10\.\d{1,3}\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b/],
  ['personal-email', /[A-Za-z0-9._%+-]+@(?!users\.noreply\.github\.com|local\b)[A-Za-z0-9.-]+\.[A-Za-z]{2,}/],
  ['secret-token', /\b(ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY)\b/],
];

// Exact placeholder text in upstream doc comments of the original base. Only
// these strings are skipped; the rest of each file is scanned by every rule.
const UPSTREAM_PLACEHOLDERS = new Map([
  ['crates/larp-hle/src/modules/storage.rs', ['C:\\Users\\<name>']],
]);

export function scanTextForLeaks(text, relPath = '') {
  let scanned = text;
  for (const placeholder of UPSTREAM_PLACEHOLDERS.get(relPath.replace(/\\/g, '/')) ?? []) {
    scanned = scanned.split(placeholder).join(' ');
  }
  const findings = [];
  for (const [rule, regex] of RULES) {
    if (regex.test(scanned)) findings.push(rule);
  }
  return findings;
}

// Scan both raw UTF-8 and any UTF-16 decoding (BOM or NUL-pattern heuristic),
// deduplicating findings so a NUL-padded prefix can never hide a plaintext secret.
function scanFileForLeaks(full, relPath) {
  const buf = fs.readFileSync(full);
  const utf8 = buf.toString('utf8');
  const decoded = decodeText(buf);
  const hits = new Set(scanTextForLeaks(utf8, relPath));
  if (decoded !== null && decoded !== utf8) {
    for (const rule of scanTextForLeaks(decoded, relPath)) {
      hits.add(rule);
    }
  }
  return [...hits];
}

export function scanRepo(repoDir = REPO_ROOT) {
  const files = execSync('git ls-files', { cwd: repoDir, encoding: 'utf8' })
    .trim()
    .split(/\r?\n/)
    .filter(Boolean);
  const violations = {};
  for (const rel of files) {
    if (
      rel === 'tools/privacy-check.mjs' ||
      rel === 'tools/privacy-check.test.mjs' ||
      rel.endsWith('.bin') ||
      rel.endsWith('.ico') ||
      rel.endsWith('.lock') ||
      rel.endsWith('package-lock.json')
    ) {
      continue;
    }
    const full = path.join(repoDir, rel);
    if (!fs.existsSync(full)) continue;
    const hits = scanFileForLeaks(full, rel);
    if (hits.length > 0) violations[rel] = hits;
  }
  return { ok: Object.keys(violations).length === 0, filesScanned: files.length, violations };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const result = scanRepo();
  console.log(JSON.stringify(result));
  if (!result.ok) process.exit(1);
}
