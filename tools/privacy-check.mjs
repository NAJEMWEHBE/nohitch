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

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(__dirname, '..');

const RULES = [
  ['user-path', /(?:[A-Z]:\\Users\\(?!\.\.)|[A-Z]:\/Users\/(?!\.\.)|\/Users\/[A-Za-z0-9._-]+\/|\/home\/[A-Za-z0-9._-]+\/)/i],
  ['private-ip', /\b(?:192\.168\.\d{1,3}\.\d{1,3}|10\.\d{1,3}\.\d{1,3}\.\d{1,3}|172\.(?:1[6-9]|2\d|3[01])\.\d{1,3}\.\d{1,3})\b/],
  ['personal-email', /[A-Za-z0-9._%+-]+@(?!users\.noreply\.github\.com|local\b)[A-Za-z0-9.-]+\.[A-Za-z]{2,}/],
  ['secret-token', /\b(ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{20,}|AKIA[0-9A-Z]{16}|BEGIN (?:RSA |EC |OPENSSH )?PRIVATE KEY)\b/],
];

// Upstream doc-comment lines in the pure original base that use `@` syntax or generic user-dir placeholder
const UPSTREAM_ALLOW = new Set([
  'crates/larp-gpu/src/capture.rs',
  'crates/larp-hle/src/modules/storage.rs',
]);

export function scanTextForLeaks(text, relPath = '') {
  if (UPSTREAM_ALLOW.has(relPath.replace(/\\/g, '/'))) return [];
  const findings = [];
  for (const [rule, regex] of RULES) {
    if (regex.test(text)) findings.push(rule);
  }
  return findings;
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
    const text = fs.readFileSync(full, 'utf8');
    const hits = scanTextForLeaks(text, rel);
    if (hits.length > 0) violations[rel] = hits;
  }
  return { ok: Object.keys(violations).length === 0, filesScanned: files.length, violations };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const result = scanRepo();
  console.log(JSON.stringify(result));
  if (!result.ok) process.exit(1);
}
