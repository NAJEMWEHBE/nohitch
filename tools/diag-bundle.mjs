#!/usr/bin/env node
// NoHitch privacy-scrubbed diagnostic bundle exporter.
// Pure Node.js built-ins, no dependencies.
// CLI: node tools/diag-bundle.mjs [--state-dir <dir>] [--out <file>] [--json]
// The state dir defaults to the Runtime's: NOHITCH_STATE_DIR, else
// %LOCALAPPDATA%\NoHitch (runtime-contract.mjs).

import fs from 'node:fs';
import path from 'node:path';
import os from 'node:os';
import crypto from 'node:crypto';
import { fileURLToPath, pathToFileURL } from 'node:url';
import { resolveStateDir } from './runtime-contract.mjs';

export const SCHEMA = 'nohitch.diag.v1';
export const MAX_ARTIFACT_BYTES = 2 * 1024 * 1024;
// Only files something writes: the Runtime's two reports
// (crates/larp-core/src/telemetry.rs TELEMETRY_FILE, STALL_FILE) and the
// profile profile-cli.mjs applies.
export const ARTIFACT_FILES = Object.freeze([
  'telemetry.v1.json',
  'stall.v1.json',
  'profiles/active.json',
]);

const T = Object.freeze({
  PATH: '<REDACTED_PATH>',
  HOST: '<REDACTED_HOST>',
  USER: '<REDACTED_USER>',
  IP: '<REDACTED_IP>',
  SECRET: '<REDACTED_SECRET>',
});

const RESERVED_WORDS = /^(redacted|redacted_path|redacted_host|redacted_user|redacted_ip|redacted_secret|path|host|user|ip|secret)$/i;

function escapeRegExp(s) {
  return s.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
}

function safeHostname() {
  try { return os.hostname() || ''; } catch { return ''; }
}

function safeUsername() {
  try { return os.userInfo().username || ''; } catch { return process.env.USERNAME || process.env.USER || ''; }
}

/** Identities to scrub by default: this machine's hostname and current user. */
export function defaultIdentities() {
  return { hostnames: [safeHostname()], usernames: [safeUsername()] };
}

function cleanList(list) {
  const out = new Set();
  for (const raw of list || []) {
    if (typeof raw !== 'string') continue;
    const v = raw.trim();
    if (v.length < 2 || RESERVED_WORDS.test(v)) continue;
    out.add(v);
    // Also cover the short (non-FQDN) form of a hostname.
    const short = v.split('.')[0];
    if (short.length >= 2 && !RESERVED_WORDS.test(short)) out.add(short);
  }
  // Longest first so "host.domain" is replaced before "host".
  return [...out].sort((a, b) => b.length - a.length);
}

function identityRegex(names) {
  if (!names.length) return null;
  const alt = names.map(escapeRegExp).join('|');
  // `_` is a boundary (MYPC_dump.log, x_user); `<` and `>` keep <HOST>/<USER>
  // placeholders from being matched again.
  return new RegExp(`(?<![A-Za-z0-9<])(?:${alt})(?![A-Za-z0-9>])`, 'gi');
}

function isValidOctet(s) {
  return /^\d{1,3}$/.test(s) && Number(s) <= 255;
}

function isEmailLocalChar(ch) {
  const c = ch.charCodeAt(0);
  return (
    (c >= 65 && c <= 90) ||
    (c >= 97 && c <= 122) ||
    (c >= 48 && c <= 57) ||
    c === 46 ||
    c === 95 ||
    c === 37 ||
    c === 43 ||
    c === 45
  );
}

function isDomainLabelChar(ch) {
  const c = ch.charCodeAt(0);
  return (
    (c >= 65 && c <= 90) ||
    (c >= 97 && c <= 122) ||
    (c >= 48 && c <= 57) ||
    c === 45
  );
}

function isAsciiLetter(ch) {
  const c = ch.charCodeAt(0);
  return (c >= 65 && c <= 90) || (c >= 97 && c <= 122);
}

// Linear-time email scanner: anchors at each '@', walks backward no further than the
// previous match's end (so adjacent addresses separated by '+' both redact), and scans
// domain labels linearly with zero regex backtracking.
function scrubEmails(text) {
  let at = text.indexOf('@', 0);
  if (at === -1) return { text, redactions: 0 };
  let out = '';
  let lastEnd = 0;
  let redactions = 0;
  const len = text.length;

  while (at !== -1) {
    let localStart = at;
    while (localStart > lastEnd && isEmailLocalChar(text[localStart - 1])) {
      localStart -= 1;
    }
    if (localStart === at) {
      at = text.indexOf('@', at + 1);
      continue;
    }

    const labels = [];
    let pos = at + 1;
    while (pos < len) {
      const start = pos;
      while (pos < len && isDomainLabelChar(text[pos])) pos += 1;
      if (pos === start) break;
      labels.push({ start, end: pos });
      if (pos < len && text[pos] === '.') {
        pos += 1;
      } else {
        break;
      }
    }

    let matchEnd = -1;
    for (let j = labels.length - 1; j >= 1; j -= 1) {
      let letterEnd = labels[j].start;
      while (letterEnd < labels[j].end && isAsciiLetter(text[letterEnd])) {
        letterEnd += 1;
      }
      if (letterEnd - labels[j].start >= 2) {
        matchEnd = letterEnd;
        break;
      }
    }

    if (matchEnd !== -1) {
      out += text.slice(lastEnd, localStart) + T.USER;
      redactions += 1;
      lastEnd = matchEnd;
      at = text.indexOf('@', matchEnd);
    } else {
      at = text.indexOf('@', at + 1);
    }
  }

  if (redactions === 0) return { text, redactions: 0 };
  return { text: out + text.slice(lastEnd), redactions };
}

function buildRules(identities) {
  const ids = identities || defaultIdentities();
  const hosts = cleanList(ids.hostnames);
  const users = cleanList(ids.usernames);
  const rules = [
    // Secrets first, so nothing else eats part of a token.
    { re: /\bBearer\s+[A-Za-z0-9._~+/=-]{6,}/g, to: `Bearer ${T.SECRET}` },
    { re: /\bgh[pousr]_[A-Za-z0-9]{16,}\b/g, to: T.SECRET },
    { re: /\bgithub_pat_[A-Za-z0-9_]{20,}\b/g, to: T.SECRET },
    { re: /\bsk-[A-Za-z0-9_-]{16,}/g, to: T.SECRET },
    { re: /\bAIza[0-9A-Za-z_-]{30,}/g, to: T.SECRET },
    { re: /\bAKIA[0-9A-Z]{16}\b/g, to: T.SECRET },
    // Email addresses: linear-time scan permitting restarts at the previous match's end.
    { fn: scrubEmails },
    // Windows user profile paths (backslash, forward slash, or JSON-escaped), including usernames with spaces.
    { re: /\b[A-Za-z]:(?:\\+|\/+)Users(?:\\+|\/+)(?:[^\\/\r\n"'<>|:*?]+(?=(?:\\+|\/+))|[^\\/\s"'<>|:*?]+)/gi, to: T.PATH },
    // UNC paths: \\server\share\... (also JSON-escaped \\\\server\\share).
    { re: /(?<![A-Za-z0-9:\\])\\{2,4}[A-Za-z0-9._$-]+(?:\\+[^\\\s"'<>|]+)+/g, to: T.PATH },
    // Non-loopback IPv4 addresses.
    {
      re: /(?<![\d.])(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})(?!\.?\d)/g,
      to: (m, a, b, c, d) => {
        if (![a, b, c, d].every(isValidOctet)) return m;
        if (a === '127') return m; // loopback
        if (m === '0.0.0.0') return m; // unspecified, not identifying
        return T.IP;
      },
    },
  ];
  const hostRe = identityRegex(hosts);
  if (hostRe) rules.push({ re: hostRe, to: T.HOST });
  const userRe = identityRegex(users);
  if (userRe) rules.push({ re: userRe, to: T.USER });
  return rules;
}

/** Scrub a string and report how many redactions were made. */
export function scrubTextDetailed(input, options = {}) {
  if (typeof input !== 'string') return { text: input, redactions: 0 };
  const rules = options._rules || buildRules(options.identities);
  let text = input;
  let redactions = 0;
  for (const rule of rules) {
    if (rule.fn) {
      const res = rule.fn(text);
      text = res.text;
      redactions += res.redactions;
      continue;
    }
    const { re, to } = rule;
    re.lastIndex = 0;
    text = text.replace(re, (...args) => {
      const out = typeof to === 'function' ? to(...args) : to;
      if (out !== args[0]) redactions += 1;
      return out;
    });
  }
  return { text, redactions };
}

/** Scrub user paths, UNC paths, IPs, hostname, username, emails and tokens. */
export function scrubText(input, options = {}) {
  return scrubTextDetailed(input, options).text;
}

/** Recursively scrub every string key and value. Returns { value, redactions }. */
export function scrubValue(value, options = {}) {
  const rules = options._rules || buildRules(options.identities);
  const opts = { _rules: rules };
  const seen = new WeakSet();
  let redactions = 0;
  const walk = (v, depth) => {
    if (typeof v === 'string') {
      const r = scrubTextDetailed(v, opts);
      redactions += r.redactions;
      return r.text;
    }
    if (v === null || typeof v !== 'object') {
      if (typeof v === 'bigint') return v.toString();
      if (typeof v === 'function' || typeof v === 'symbol') return undefined;
      return v;
    }
    if (depth > 64) return '[MaxDepth]';
    if (seen.has(v)) return '[Circular]';
    seen.add(v);
    let out;
    if (Array.isArray(v)) {
      out = v.map((item) => walk(item, depth + 1));
    } else {
      out = {};
      for (const [k, item] of Object.entries(v)) {
        const rk = scrubTextDetailed(k, opts);
        redactions += rk.redactions;
        out[rk.text] = walk(item, depth + 1);
      }
    }
    seen.delete(v);
    return out;
  };
  const result = walk(value, 0);
  return { value: result, redactions };
}

/** Deterministic JSON: object keys sorted recursively. */
export function canonicalJson(value) {
  const norm = (v) => {
    if (Array.isArray(v)) return v.map(norm);
    if (v && typeof v === 'object') {
      const o = {};
      for (const k of Object.keys(v).sort()) if (v[k] !== undefined) o[k] = norm(v[k]);
      return o;
    }
    return v;
  };
  return JSON.stringify(norm(value));
}

/** SHA-256 over the canonical JSON of the bundle without its sha256 field. */
export function computeBundleHash(bundle) {
  const { sha256: _omit, ...rest } = bundle;
  return crypto.createHash('sha256').update(canonicalJson(rest), 'utf8').digest('hex');
}

export function verifyBundle(bundle) {
  return !!bundle && typeof bundle.sha256 === 'string' && computeBundleHash(bundle) === bundle.sha256;
}

/** Sanitized machine summary. Never includes hostname, username or paths. */
export function hostSummary() {
  let cpus = [];
  try { cpus = os.cpus() || []; } catch { cpus = []; }
  const gib = (n) => Math.round((n / 1024 ** 3) * 10) / 10;
  return {
    platform: process.platform,
    os_type: os.type(),
    os_release: os.release(),
    arch: process.arch,
    cpu_model: cpus[0]?.model?.trim() || 'unknown',
    cpu_count: cpus.length,
    ram_total_gib: gib(os.totalmem()),
    ram_free_gib: gib(os.freemem()),
    node_version: process.version,
  };
}

function readBounded(file, maxBytes) {
  let st;
  try {
    st = fs.statSync(file);
  } catch (e) {
    if (e && (e.code === 'ENOENT' || e.code === 'ENOTDIR')) return { status: 'missing' };
    return { status: 'read_error', error: e && e.code ? String(e.code) : 'read failed' };
  }
  if (!st.isFile()) return { status: 'not_file' };
  if (st.size > maxBytes) return { status: 'too_large', bytes: st.size };
  let fd;
  try {
    fd = fs.openSync(file, 'r');
    const buf = Buffer.alloc(maxBytes + 1);
    let total = 0;
    while (total < buf.length) {
      const n = fs.readSync(fd, buf, total, buf.length - total, total);
      if (n === 0) break;
      total += n;
    }
    if (total > maxBytes) return { status: 'too_large', bytes: total };
    return { status: 'ok', bytes: total, text: buf.subarray(0, total).toString('utf8') };
  } catch (e) {
    return { status: 'read_error', error: e && e.code ? String(e.code) : 'read failed' };
  } finally {
    if (fd !== undefined) try { fs.closeSync(fd); } catch { /* ignore */ }
  }
}

/**
 * Collect and scrub NoHitch state into a diagnostic bundle.
 * @param {{ stateDir?: string, hostInfo?: object, identities?: {hostnames?: string[], usernames?: string[]}, now?: Date, maxBytes?: number }} opts
 */
export function collectDiagnosticBundle(opts = {}) {
  const { stateDir, hostInfo, identities, now, maxBytes = MAX_ARTIFACT_BYTES } = opts;
  const rules = buildRules(identities);
  const sopts = { _rules: rules };
  const warnings = [];
  const artifacts = {};

  let dirOk = false;
  if (typeof stateDir === 'string' && stateDir.length) {
    try { dirOk = fs.statSync(stateDir).isDirectory(); } catch { dirOk = false; }
    if (!dirOk) warnings.push('state directory not found');
  } else {
    warnings.push('no state directory given');
  }

  for (const rel of ARTIFACT_FILES) {
    const entry = { status: 'missing' };
    if (dirOk) {
      const r = readBounded(path.join(stateDir, ...rel.split('/')), maxBytes);
      entry.status = r.status;
      if (r.bytes !== undefined) entry.bytes = r.bytes;
      if (r.status === 'ok') {
        try {
          entry.data = JSON.parse(r.text.replace(/^\uFEFF/, ''));
        } catch {
          // JSON.parse messages can quote file content, so report a fixed message.
          entry.status = 'parse_error';
          entry.error = 'invalid JSON';
          warnings.push(`${rel}: invalid JSON`);
        }
      } else if (r.status === 'too_large') {
        entry.error = `exceeds ${maxBytes} bytes`;
        warnings.push(`${rel}: skipped, larger than ${maxBytes} bytes`);
      } else if (r.status === 'read_error') {
        entry.error = r.error;
        warnings.push(`${rel}: read error ${r.error}`);
      } else if (r.status === 'not_file') {
        warnings.push(`${rel}: not a regular file`);
      }
    }
    artifacts[rel] = entry;
  }

  const rawHost = hostInfo && typeof hostInfo === 'object' ? hostInfo : hostSummary();
  const scrubbedHost = scrubValue(rawHost, sopts);
  const scrubbedArtifacts = scrubValue(artifacts, sopts);
  const scrubbedWarnings = scrubValue(warnings, sopts);

  const bundle = {
    schema: SCHEMA,
    generated_utc: (now instanceof Date ? now : new Date()).toISOString(),
    scrubbed: true,
    redaction_count: scrubbedHost.redactions + scrubbedArtifacts.redactions + scrubbedWarnings.redactions,
    host: scrubbedHost.value,
    artifacts: scrubbedArtifacts.value,
    warnings: scrubbedWarnings.value,
  };
  bundle.sha256 = computeBundleHash(bundle);
  return bundle;
}

/** Atomic write: temp file in the same folder, fsync, rename. */
export function writeDiagnosticBundle(bundle, outPath) {
  if (!outPath || typeof outPath !== 'string') throw new TypeError('outPath is required');
  const abs = path.resolve(outPath);
  const dir = path.dirname(abs);
  fs.mkdirSync(dir, { recursive: true });
  const body = JSON.stringify(bundle, null, 2) + '\n';
  const tmp = path.join(dir, `.${path.basename(abs)}.tmp.${process.pid}.${crypto.randomBytes(6).toString('hex')}`);
  let fd;
  try {
    fd = fs.openSync(tmp, 'wx', 0o600);
    // writeSync may write fewer bytes than asked (a nearly full disk); loop
    // until the whole body is on disk, or let the error surface.
    const bytes = Buffer.from(body, 'utf8');
    let written = 0;
    while (written < bytes.length) {
      const n = fs.writeSync(fd, bytes, written, bytes.length - written);
      if (n <= 0) throw new Error('could not write the diagnostic bundle (0 bytes written)');
      written += n;
    }
    fs.fsyncSync(fd);
    fs.closeSync(fd);
    fd = undefined;
    fs.renameSync(tmp, abs);
  } catch (e) {
    if (fd !== undefined) try { fs.closeSync(fd); } catch { /* ignore */ }
    try { fs.unlinkSync(tmp); } catch { /* ignore */ }
    throw e;
  }
  return { path: abs, bytes: Buffer.byteLength(body, 'utf8'), sha256: bundle.sha256 };
}

// The Runtime's state dir, or undefined when it would write none (then the
// bundle says "no state directory given" rather than guessing a folder).
function defaultStateDir() {
  return resolveStateDir(process.env) ?? undefined;
}

export function parseArgs(argv) {
  const out = { stateDir: undefined, out: undefined, json: false, help: false };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    const take = () => {
      const v = argv[++i];
      if (v === undefined || v.startsWith('--')) throw new Error(`missing value for ${a}`);
      return v;
    };
    if (a === '--state-dir') out.stateDir = take();
    else if (a.startsWith('--state-dir=')) out.stateDir = a.slice(12);
    else if (a === '--out') out.out = take();
    else if (a.startsWith('--out=')) out.out = a.slice(6);
    else if (a === '--json') out.json = true;
    else if (a === '--help' || a === '-h') out.help = true;
    else throw new Error(`unknown argument: ${a}`);
  }
  return out;
}

const USAGE = 'Usage: node tools/diag-bundle.mjs [--state-dir <dir>] [--out <file>] [--json]\n';

export function main(argv = process.argv.slice(2)) {
  let args;
  try {
    args = parseArgs(argv);
  } catch (e) {
    process.stderr.write(`${e.message}\n${USAGE}`);
    return 2;
  }
  if (args.help) {
    process.stdout.write(USAGE);
    return 0;
  }
  try {
    const stateDir = args.stateDir || defaultStateDir();
    const stamp = new Date().toISOString().replace(/[:.]/g, '-');
    const outPath = args.out || path.join(process.cwd(), `nohitch-diag-${stamp}.json`);
    const bundle = collectDiagnosticBundle({ stateDir });
    const res = writeDiagnosticBundle(bundle, outPath);
    if (args.json) {
      process.stdout.write(JSON.stringify({
        ok: true,
        out: res.path,
        bytes: res.bytes,
        sha256: bundle.sha256,
        redaction_count: bundle.redaction_count,
        warnings: bundle.warnings,
      }) + '\n');
    } else {
      process.stdout.write(`Wrote ${res.path} (${res.bytes} bytes, ${bundle.redaction_count} redactions, sha256 ${bundle.sha256})\n`);
      for (const w of bundle.warnings) process.stdout.write(`warning: ${w}\n`);
    }
    return 0;
  } catch (e) {
    const msg = scrubText(e && e.message ? e.message : String(e));
    if (args.json) process.stdout.write(JSON.stringify({ ok: false, error: msg }) + '\n');
    else process.stderr.write(`diag-bundle failed: ${msg}\n`);
    return 1;
  }
}

function isMain() {
  if (!process.argv[1]) return false;
  try {
    const self = fs.realpathSync(fileURLToPath(import.meta.url));
    const arg = fs.realpathSync(path.resolve(process.argv[1]));
    return self === arg;
  } catch {
    return import.meta.url === pathToFileURL(path.resolve(process.argv[1])).href;
  }
}

if (isMain()) process.exitCode = main();
