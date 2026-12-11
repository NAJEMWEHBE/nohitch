#!/usr/bin/env node
/**
 * release-audit.mjs: pre-publish repository and git-history security auditor.
 *
 * Usage:
 *   node release-audit.mjs [--root <dir>] [--check-history] [--since <rev>]
 *                          [--require-clean] [--forbid-commit <sha>]... [--json]
 *                          [--max-file-bytes <n>]
 *   node release-audit.mjs --print-gpl3 > LICENSE
 *
 * Six gates. Exit 0 only when no gate FAILs; exit 1 when any gate fails;
 * exit 2 on a usage error (bad option, not a git repository, unknown --since).
 *   1  Git history author & trailer hygiene
 *   2  Privacy leak scan: tracked files, HEAD and index copies of dirty files,
 *      and with --check-history every commit patch (merges included, git
 *      attributes ignored, UTF-16 decoded) and every commit message
 *   3  Upstream purity: zero Vodka lineage, zero game files / .exe tracked
 *   4  GPL-3.0 licence: word-for-word GNU GPL v3 (never LGPL or AGPL)
 *   5  No time-lock / event-expiry screens in app/src/ and crates/
 *   6  Clean working tree (WARN only, FAIL with --require-clean)
 *
 * One deliberate exception in gate 1: a commit whose committer is GitHub's
 * web-flow identity (name "GitHub", noreply address) may differ from its
 * author, because GitHub sets it on every merge made in its web interface.
 *
 * Pure Node built-ins. Every pattern is structural (character classes), so
 * this file contains no literal path, address, key or email and passes its
 * own scan. Matches are printed redacted, never in full.
 */
import fs from 'node:fs';
import path from 'node:path';
import { execFileSync } from 'node:child_process';

const DEFAULT_MAX_FILE_BYTES = 256 * 1024 * 1024;
const HISTORY_BATCH_BYTES = 64 * 1024 * 1024;
const HUMAN_FINDINGS_PER_GATE = 60;
const EMPTY_TREE = '4b825dc642cb6eb9a060e54bf8d69288fbee4904';
/** Binary formats never decoded as text when a history diff says "Binary files differ". */
const MEDIA_EXT_RE = /\.(?:png|jpe?g|gif|webp|avif|bmp|ico|icns|tiff?|psd|mp[34]|m4a|wav|ogg|flac|webm|mov|avi|mkv|zip|7z|rar|gz|tgz|bz2|xz|zst|jar|pdf|woff2?|ttf|otf|eot|glb|gltf|fbx|blend|uasset|umap|pak|wasm|dll|so|dylib|exe|bin|dat|rpf|xvd|xvc)$/i;

// ---------------------------------------------------------------- patterns

/**
 * Content rules for gate 2. `validate(match, line, index)` filters structural
 * false positives. `needs` is a cheap substring every match must contain.
 */
export const CONTENT_RULES = [
  {
    id: 'windows-user-path',
    re: /\b[A-Za-z]:(?:\\|\/)+Users(?:\\|\/)+(?![%$<{]|Public\b|Default\b|All Users\b)[^\\/\s"'`<>|*?:;,()[\]]+/gi,
  },
  {
    // Git Bash, MSYS, WSL and Cygwin spellings of the same profile folder.
    id: 'windows-user-path',
    re: /(?<![\w.])\/(?:mnt\/|cygdrive\/)?[A-Za-z]\/Users\/(?![%$<{]|Public\/|Default\/|All Users\/)[^\\/\s"'`<>|*?:;,()[\]]+/g,
  },
  {
    id: 'macos-user-path',
    re: /(?<![\w.])\/Users\/(?!Shared\/|[%$<{])[A-Za-z0-9._-]+\//g,
  },
  {
    // Linux home folders; placeholders such as <user>, $USER, %USERNAME% and {user} are not names.
    id: 'linux-user-path',
    re: /(?<![\w.-])\/home\/(?![%$<{])[A-Za-z0-9._-]+(?:\/|(?=["'`\s]|$))/g,
  },
  {
    id: 'private-lan-ip',
    re: /(?<![A-Za-z0-9.])(?:10(?:\.\d{1,3}){3}|192\.168(?:\.\d{1,3}){2}|172\.(?:1[6-9]|2\d|3[01])(?:\.\d{1,3}){2})(?!\.?\d)(?![A-Za-z0-9])/g,
    validate: (m, line, idx) => {
      if (!m.split('.').every((o) => Number(o) <= 255)) return false;
      const before = line.slice(Math.max(0, idx - 16), idx);
      if (/version\s*[=:]?\s*["']?$/i.test(before)) return false;
      // After a hyphen, keep host and file names (nas-, backup-) but drop
      // negative numbers and SVG path data such as "4l-10.5" followed by ".5.5".
      if (before.endsWith('-') && /(?:^|[\d\s.,(=:"'])[A-Za-z]?-$/.test(before)) return false;
      return true;
    },
  },
  {
    id: 'sk-api-key',
    re: /(?<![\w-])sk-[A-Za-z0-9_-]{20,}/g,
    validate: (m) => /\d/.test(m.slice(3)) && /[A-Za-z]/.test(m.slice(3)),
  },
  { id: 'stripe-live-key', re: /\b(?:sk|rk)_live_[A-Za-z0-9]{20,}/g },
  { id: 'github-token', re: /\bgh[pousr]_[A-Za-z0-9]{36,}\b/g },
  { id: 'github-fine-grained-pat', re: /\bgithub_pat_[A-Za-z0-9_]{22,}/g },
  { id: 'google-api-key', re: /\bAIza[0-9A-Za-z_-]{35}/g },
  { id: 'aws-access-key-id', re: /\b(?:AKIA|ASIA)[0-9A-Z]{16}\b/g },
  { id: 'slack-token', re: /\bxox[abprs]-[A-Za-z0-9-]{10,}/g },
  { id: 'npm-token', re: /\bnpm_[A-Za-z0-9]{36}\b/g },
  { id: 'private-key-block', re: /-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY(?: BLOCK)?-----/g },
  {
    id: 'personal-email',
    needs: '@',
    re: /[A-Za-z0-9._%+-]{1,64}@[A-Za-z0-9-]{1,63}(?:\.[A-Za-z0-9-]{1,63}){0,8}\.[A-Za-z]{2,24}/g,
    validate: (m) => !isAllowedContentEmail(m),
  },
];

const ENV_TEMPLATE_RE = /(?:^|\.)(?:example|sample|template|dist|defaults)(?:\.|$)/i;

/** Tracked files that are credentials by name (gate 2). */
const CREDENTIAL_FILE_RULES = [
  { id: 'dotenv-file', test: (base) => (/^\.env(?:\..+)?$/i.test(base) || /.\.env$/i.test(base)) && !ENV_TEMPLATE_RE.test(base.replace(/^\.env\.?/i, '')) },
  { id: 'key-or-cert-file', re: /\.(?:pem|key|p12|pfx|jks|keystore|ppk)$/i },
  { id: 'ssh-private-key-file', re: /(?:^|\/)id_(?:rsa|dsa|ecdsa|ed25519)$/ },
  { id: 'cloud-credential-file', re: /(?:^|\/)(?:credentials|service[-_]account[^/]*|client_secret[^/]*)\.json$/i },
  { id: 'credential-dotfile', re: /(?:^|\/)\.(?:netrc|pypirc|git-credentials)$/i },
  { id: 'aws-credentials-file', re: /(?:^|\/)\.aws\/credentials$/i },
];

const FORBIDDEN_BINARY_RE = /\.(?:rpf|xvd|xvc|exe)$/i;
const VODKA_RE = /vodka/i;
const VODKA_PATH_RE = /(?:^|\/)vodka(?:\/|$)/i;

const TIME_LOCK_RULES = [
  // EventLock, EventLockScreen, useEventLock, event_lock, EVENT_LOCK; not preventLock.
  { id: 'event-lock', re: /(?:(?<![A-Za-z])(?:[Ee]vent|EVENT)|Event)[\s_-]?(?:[Ll]ock|LOCK)/ },
  { id: 'event-finished-screen', re: /\bevent\s+(?:is\s+)?finished\b/i },
  { id: 'test-expiry', re: /\b24[\s-]*hours?\s+test\s+expiry\b/i },
];
const TIME_LOCK_DIRS = ['app/src/', 'crates/'];

const LICENSE_CANDIDATES = ['LICENSE', 'LICENSE.txt', 'LICENSE.md', 'COPYING'];
const GPL3_TERMS_END = 'END OF TERMS AND CONDITIONS';
const GPL3_FORBIDDEN = [
  ['lgpl', 'This version of the GNU Lesser General Public License incorporates'],
  ['agpl', 'The GNU Affero General Public License is a free, copyleft license for'],
];

// ---------------------------------------------------------------- helpers

export function isNoreplyEmail(email) {
  const e = String(email).trim().toLowerCase();
  return /@users\.noreply\.github\.com$/.test(e) || /^no-?reply@/.test(e) || /@no-?reply\./.test(e);
}

const DOC_DOMAIN_RE = /@(?:[a-z0-9-]+\.)*(?:example\.(?:com|org|net)|example|test|invalid)$/i;
const FILE_TLD_RE = /\.(?:png|jpe?g|gif|svg|webp|avif|ico|m?js|cjs|tsx?|jsx|css|json|html?|md|rs|toml|ya?ml|lock|wasm)$/i;

function isAllowedContentEmail(m) {
  return isNoreplyEmail(m) || DOC_DOMAIN_RE.test(m) || /^git@/i.test(m) || FILE_TLD_RE.test(m);
}

/** Shows enough to locate a hit without repeating the secret itself. */
export function redact(s) {
  const t = String(s);
  return t.length <= 8 ? `${t.slice(0, 2)}…` : `${t.slice(0, 6)}…[${t.length} chars]`;
}

/** Scans one line; returns [{rule, excerpt}]. */
function scanLine(line, skip) {
  const hits = [];
  for (const rule of CONTENT_RULES) {
    if (skip && skip.has(rule.id)) continue;
    if (rule.needs && !line.includes(rule.needs)) continue;
    rule.re.lastIndex = 0;
    for (const m of line.matchAll(rule.re)) {
      if (rule.validate && !rule.validate(m[0], line, m.index)) continue;
      hits.push({ rule: rule.id, excerpt: redact(m[0]) });
    }
  }
  return hits;
}

/** Replaces every content-rule match in a line with its redacted form (for echoed source lines). */
export function maskSecrets(line) {
  let out = String(line).replace(/(:\/\/)[^/@\s]+@/g, '$1***@');
  for (const rule of CONTENT_RULES) {
    rule.re.lastIndex = 0;
    out = out.replace(rule.re, (m) => redact(m));
  }
  return out;
}

/**
 * Decodes a file or blob as text: UTF-8, or UTF-16 (BOM or NUL-pattern
 * heuristic). Returns null for real binary data.
 */
export function decodeText(buf) {
  if (buf.length >= 2 && buf[0] === 0xff && buf[1] === 0xfe) return buf.subarray(2).toString('utf16le');
  if (buf.length >= 2 && buf[0] === 0xfe && buf[1] === 0xff) return swap16(buf.subarray(2)).toString('utf16le');
  const head = buf.subarray(0, 8000);
  if (!head.includes(0)) return buf.toString('utf8');
  if (head.length >= 4 && head.length % 2 === 0) {
    let oddNul = 0;
    let evenNul = 0;
    for (let i = 0; i < head.length; i += 2) {
      if (head[i] === 0) evenNul++;
      if (head[i + 1] === 0) oddNul++;
    }
    const half = head.length / 2;
    if (oddNul / half > 0.3 && evenNul / half < 0.05) return buf.toString('utf16le');
    if (evenNul / half > 0.3 && oddNul / half < 0.05) return swap16(buf).toString('utf16le');
  }
  return null;
}

function swap16(buf) {
  const out = Buffer.from(buf.subarray(0, buf.length - (buf.length % 2)));
  return out.swap16();
}

/** Scans text; returns [{line, rule, excerpt}] with 1-based line numbers. */
export function scanText(text, { skip } = {}) {
  const skipSet = skip ? new Set(skip) : null;
  const out = [];
  String(text)
    .split(/\r?\n/)
    .forEach((ln, i) => {
      for (const h of scanLine(ln, skipSet)) out.push({ line: i + 1, ...h });
    });
  return out;
}

export function credentialFileRule(file) {
  const f = file.replace(/\\/g, '/');
  const base = f.split('/').pop();
  const hit = CREDENTIAL_FILE_RULES.find((r) => (r.test ? r.test(base) : r.re.test(f)));
  return hit ? hit.id : null;
}

function unquoteGitPath(p) {
  if (!p.startsWith('"')) return p;
  return p.slice(1, -1).replace(/\\([0-7]{3}|.)/g, (_, c) => (c.length === 3 ? String.fromCharCode(parseInt(c, 8)) : c === 't' ? '\t' : c === 'n' ? '\n' : c));
}

class UsageError extends Error {}

/**
 * Runs git with every user setting that would change what it prints pinned:
 * root commit shown, no signature lines, no relative diffs. `git log` also
 * runs with no repo- or user-level attributes, so `-diff` / `binary` marks
 * cannot hide a file from the history scan. Every other command keeps the
 * attributes, because `git status` needs their eol and filter rules.
 */
function makeGit(root) {
  const pinned = [
    '-c', 'core.quotepath=off', '-c', 'i18n.logOutputEncoding=UTF-8', '-c', 'log.showRoot=true',
    '-c', 'log.showSignature=false', '-c', 'diff.relative=false',
  ];
  const noUserAttributes = ['-c', `core.attributesFile=${path.join(root, '.git', 'release-audit-no-attributes')}`];
  const exec = (pre, args, encoding = 'utf8', input) =>
    execFileSync('git', [...pre, '-C', root, ...pinned, ...(pre.length ? noUserAttributes : []), ...args], {
      encoding: encoding === 'buffer' ? undefined : encoding,
      input,
      maxBuffer: 1024 * 1024 * 1024,
      stdio: [input === undefined ? 'ignore' : 'pipe', 'pipe', 'pipe'],
      windowsHide: true,
    });
  let attrPre = [];
  try {
    exec([`--attr-source=${EMPTY_TREE}`], ['version']);
    attrPre = [`--attr-source=${EMPTY_TREE}`];
  } catch {
    /* git older than 2.40: attributes still apply, noted by the caller */
  }
  const run = (args) => exec(args[0] === 'log' ? attrPre : [], args);
  run.attrPinned = attrPre.length > 0;
  run.ok = (args) => {
    try {
      run(args);
      return true;
    } catch {
      return false;
    }
  };
  /** `git cat-file --batch` for many "<rev>:<path>" specs; returns Map(spec -> Buffer|null). */
  run.blobs = (specs) => {
    const out = new Map();
    if (!specs.length) return out;
    const raw = exec(attrPre, ['cat-file', '--batch'], 'buffer', specs.join('\n') + '\n');
    let pos = 0;
    for (const spec of specs) {
      const nl = raw.indexOf(0x0a, pos);
      const header = raw.subarray(pos, nl).toString('utf8');
      pos = nl + 1;
      const m = /^\S+ (\w+) (\d+)$/.exec(header);
      if (!m) {
        out.set(spec, null);
        continue;
      }
      const size = Number(m[2]);
      out.set(spec, m[1] === 'blob' ? raw.subarray(pos, pos + size) : null);
      pos += size + 1;
    }
    return out;
  };
  /** Sizes for "<rev>:<path>" specs; returns Map(spec -> size|null). */
  run.blobSizes = (specs) => {
    const out = new Map();
    if (!specs.length) return out;
    const lines = exec(attrPre, ['cat-file', '--batch-check=%(objecttype) %(objectsize)'], 'utf8', specs.join('\n') + '\n').split('\n');
    specs.forEach((spec, i) => {
      const m = /^blob (\d+)$/.exec(lines[i] || '');
      out.set(spec, m ? Number(m[1]) : null);
    });
    return out;
  };
  return run;
}

function newGate(id, name) {
  return { id, name, status: 'PASS', notes: [], findings: [] };
}

function addFinding(g, where, rule, detail) {
  g.findings.push({ where, rule, detail });
  g.status = 'FAIL';
}

// ---------------------------------------------------------------- context

function buildContext(opts) {
  const start = path.resolve(opts.root || process.cwd());
  if (!fs.existsSync(start)) throw new UsageError(`--root does not exist: ${start}`);
  const probe = makeGit(start);
  let root;
  try {
    root = path.resolve(probe(['rev-parse', '--show-toplevel']).trim());
  } catch {
    throw new UsageError(`not a git repository: ${start}`);
  }
  const git = makeGit(root);
  const hasHead = git.ok(['rev-parse', '--verify', '-q', 'HEAD^{commit}']);
  let range = [];
  if (opts.since) {
    if (!git.ok(['rev-parse', '--verify', '-q', `${opts.since}^{commit}`])) throw new UsageError(`--since: unknown revision ${opts.since}`);
    range = [`${opts.since}..HEAD`];
  } else if (hasHead) {
    range = ['HEAD', '--branches', '--tags'];
  }
  const files = git(['ls-files', '-z']).split('\0').filter(Boolean);
  let commitsCache = null;
  let addedCache = null;
  let statusCache = null;
  return {
    root,
    git,
    hasHead,
    range,
    files,
    opts,
    maxFileBytes: opts.maxFileBytes || DEFAULT_MAX_FILE_BYTES,
    /** Every path in the index or in HEAD: [{file, label}] where label is 'HEAD:' when only HEAD holds it. */
    names() {
      if (this._names) return this._names;
      const head = hasHead ? git(['ls-tree', '-r', '-z', '--name-only', 'HEAD']).split('\0').filter(Boolean) : [];
      const inIndex = new Set(files);
      this._names = [...files.map((file) => ({ file, label: '' })), ...head.filter((f) => !inIndex.has(f)).map((file) => ({ file, label: 'HEAD:' }))];
      return this._names;
    },
    /**
     * Distinct text copies of a path: the working file, and for a dirty or
     * deleted path also its HEAD and index copies. [{label, text}]
     */
    textCopies(file) {
      if (!this._dirty) {
        this._dirty = new Set();
        for (const e of this.status()) if (e.code !== '??') [e.path, e.from].filter(Boolean).forEach((p) => this._dirty.add(p));
      }
      const copies = [];
      const add = (label, buf) => {
        if (!buf || buf.length > this.maxFileBytes) return;
        const text = decodeText(buf);
        if (text !== null && !copies.some((c) => c.text === text)) copies.push({ label, text });
      };
      let onDisk = false;
      try {
        const abs = path.join(root, file);
        onDisk = fs.lstatSync(abs).isFile();
        if (onDisk) add('', fs.readFileSync(abs));
      } catch {
        /* not in the working tree */
      }
      if (hasHead && (this._dirty.has(file) || !onDisk)) {
        const blobs = git.blobs([`HEAD:${file}`, `:${file}`]);
        add('HEAD:', blobs.get(`HEAD:${file}`));
        add('index:', blobs.get(`:${file}`));
      }
      return copies;
    },
    /** `git status` entries: {code, path, from} (from = rename/copy source). */
    status() {
      if (statusCache) return statusCache;
      const entries = git(['status', '--porcelain=v1', '-z', '--untracked-files=all']).split('\0').filter(Boolean);
      statusCache = [];
      for (let i = 0; i < entries.length; i++) {
        const e = { code: entries[i].slice(0, 2), path: entries[i].slice(3), from: null };
        if (/[RC]/.test(e.code[0])) e.from = entries[++i]; // rename/copy carries its source next
        statusCache.push(e);
      }
      return statusCache;
    },
    commits() {
      if (commitsCache) return commitsCache;
      if (!hasHead) return (commitsCache = []);
      const raw = git(['log', ...range, '--format=%H%x1f%an%x1f%ae%x1f%cn%x1f%ce%x1f%B%x1e']);
      commitsCache = raw
        .split('\x1e')
        .map((s) => s.replace(/^\r?\n/, ''))
        .filter((s) => s.trim())
        .map((rec) => {
          const [sha, an, ae, cn, ce, ...rest] = rec.split('\x1f');
          return { sha: sha.trim(), an, ae: ae.trim(), cn, ce: ce.trim(), body: rest.join('\x1f') };
        });
      return commitsCache;
    },
    /** Every (commit, path) where a file was added, across the audited range. */
    addedFiles() {
      if (addedCache) return addedCache;
      addedCache = [];
      if (!hasHead) return addedCache;
      // --cc: a merge lists the files it adds that are in none of its parents.
      const raw = git(['log', ...range, '--cc', '--diff-filter=A', '--name-only', '--no-renames', '--format=%x00%H']);
      let sha = '';
      for (const l of raw.split(/\r?\n/)) {
        if (l.startsWith('\0')) sha = l.slice(1).trim();
        else if (l.trim()) addedCache.push({ sha, file: unquoteGitPath(l) });
      }
      return addedCache;
    },
  };
}

const short = (sha) => sha.slice(0, 10);

// ---------------------------------------------------------------- gate 1

function gateHistoryHygiene(ctx) {
  const g = newGate(1, 'Git history author & trailer hygiene');
  if (!ctx.hasHead) {
    addFinding(g, '(repository)', 'no-commits', 'repository has no commits to audit');
    return g;
  }
  const commits = ctx.commits();
  g.notes.push(`${commits.length} commit(s) checked${ctx.opts.since ? ` since ${ctx.opts.since}` : ''}`);
  const emailRe = /[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}/g;
  for (const c of commits) {
    const at = `commit ${short(c.sha)}`;
    c.body.split(/\r?\n/).forEach((ln, i) => {
      const where = `${at} message line ${i + 1}`;
      if (/^\s*co-authored-by\s*:/i.test(ln)) addFinding(g, where, 'co-authored-by-trailer', `Co-Authored-By: ${redact(ln.replace(/^[^:]*:\s*/, ''))}`);
      else if (/^\s*(?:ai-)?(?:assisted|generated)-by\s*:/i.test(ln)) addFinding(g, where, 'ai-trailer', redact(ln.trim()));
      else if (/generated with \[?claude|\u{1F916}\s*generated/iu.test(ln)) addFinding(g, where, 'ai-generated-footer', redact(ln.trim()));
      for (const m of ln.matchAll(emailRe)) {
        if (!isNoreplyEmail(m[0])) addFinding(g, where, 'personal-email-in-message', redact(m[0]));
      }
    });
    const webFlow = c.cn === 'GitHub' && c.ce.toLowerCase() === ['noreply', 'github.com'].join('@');
    if (!isNoreplyEmail(c.ae)) addFinding(g, `${at} author`, 'personal-author-email', redact(c.ae));
    if (!isNoreplyEmail(c.ce)) addFinding(g, `${at} committer`, 'personal-committer-email', redact(c.ce));
    if (!webFlow && c.ae.toLowerCase() !== c.ce.toLowerCase()) {
      addFinding(g, `${at}`, 'author-committer-mismatch', `author ${redact(c.ae)} != committer ${redact(c.ce)}`);
    }
  }
  return g;
}

// ---------------------------------------------------------------- gate 2

/**
 * Scans every line each commit adds. Normal commits use the plain patch;
 * merges use the dense combined diff (--cc), where a line counts as new only
 * when it is in none of the parents (prefix all '+'), so side-branch lines
 * already scanned in their own commit are not reported twice. Files git
 * still calls binary are fetched as blobs and scanned when they decode as
 * UTF-16 text.
 */
function scanHistoryPatches(ctx, onHit) {
  const raw = ctx.git([
    'log', ...ctx.range, '-p', '--cc', '-U0', '--no-color', '--no-ext-diff', '--no-textconv', '--no-renames',
    '--src-prefix=a/', '--dst-prefix=b/', '--format=%x00%H',
  ]);
  let sha = '';
  let file = null;
  let inHeader = false;
  let lineNo = 0;
  let width = 1; // prefix columns: 1 for a normal diff, parent count for --cc
  let headerPath = null;
  const binaries = [];
  const hunk = (l) => {
    width = Math.max(1, (/^@+/.exec(l) || ['@@'])[0].length - 1);
    lineNo = Number((/\+(\d+)/.exec(l) || [0, 0])[1]);
  };
  const cleanPath = (p) => unquoteGitPath(p.replace(/\t$/, '')).replace(/^b\//, '');
  for (const rawLine of raw.split('\n')) {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line.startsWith('\0')) {
      sha = line.slice(1).trim();
      file = null;
      inHeader = false;
    } else if (line.startsWith('diff --git ') || line.startsWith('diff --cc ') || line.startsWith('diff --combined ')) {
      inHeader = true;
      file = null;
      headerPath = diffHeaderPath(line);
    } else if (inHeader) {
      if (line.startsWith('+++ ')) {
        file = line.slice(4).replace(/\t$/, '') === '/dev/null' ? null : cleanPath(line.slice(4));
      } else if (line.startsWith('@@')) {
        inHeader = false;
        hunk(line);
      } else if (line.startsWith('Binary files ') && line.endsWith(' differ')) {
        // Combined diffs print no names here, and a name may hold " and ", so
        // the path comes from the diff header line (renames are off).
        if (headerPath && !line.endsWith(' and /dev/null differ')) binaries.push({ sha, file: headerPath });
      }
    } else if (line.startsWith('@@')) {
      hunk(line);
    } else if (line.startsWith('\\')) {
      // "\ No newline at end of file"
    } else {
      const prefix = line.slice(0, width);
      if (prefix.includes('-')) continue;
      if (file && /^\++$/.test(prefix) && prefix.length === width) {
        for (const h of scanLine(line.slice(width))) onHit(sha, file, lineNo, h);
      }
      lineNo++;
    }
  }
  // Binary-by-content entries: decode UTF-16 text; skip known media formats.
  // Blobs are fetched in batches of at most HISTORY_BATCH_BYTES; a blob over
  // the file-size cap is reported, never skipped silently.
  const candidates = binaries.filter((b) => !MEDIA_EXT_RE.test(b.file)).map((b) => ({ ...b, spec: `${b.sha}:${b.file}` }));
  const sizes = ctx.git.blobSizes(candidates.map((c) => c.spec));
  const oversized = [];
  const batches = [[]];
  let batchBytes = 0;
  for (const c of candidates) {
    const size = sizes.get(c.spec);
    if (size === null || size === undefined) continue;
    if (size > ctx.maxFileBytes) {
      oversized.push(c);
      continue;
    }
    if (batchBytes + size > HISTORY_BATCH_BYTES && batches[batches.length - 1].length) {
      batches.push([]);
      batchBytes = 0;
    }
    batches[batches.length - 1].push(c);
    batchBytes += size;
  }
  for (const batch of batches) {
    const blobs = ctx.git.blobs(batch.map((c) => c.spec));
    for (const c of batch) {
      const buf = blobs.get(c.spec);
      const text = buf && decodeText(buf);
      if (text === null || text === undefined) continue;
      for (const h of scanText(text)) onHit(c.sha, c.file, h.line, h);
    }
  }
  return { oversized };
}

/** Path from a "diff --git a/P b/P" or "diff --cc P" header (renames off, so a and b agree). */
function diffHeaderPath(line) {
  if (line.startsWith('diff --cc ') || line.startsWith('diff --combined ')) {
    return unquoteGitPath(line.slice(line.indexOf(' ', 5) + 1));
  }
  const rest = line.slice('diff --git '.length);
  if (rest.startsWith('"')) {
    const m = /^"((?:[^"\\]|\\.)*)"/.exec(rest);
    return m ? unquoteGitPath(`"${m[1]}"`).replace(/^a\//, '') : null;
  }
  if (rest.length < 5 || (rest.length - 5) % 2) return null;
  return rest.slice(2, 2 + (rest.length - 5) / 2);
}

function gatePrivacy(ctx) {
  const g = newGate(2, 'Working-tree & commit-diff privacy leak scan');
  let scanned = 0;
  for (const { file, label } of ctx.names()) {
    const cred = credentialFileRule(file);
    if (cred) addFinding(g, `${label}${file}`, cred, label ? 'credential file is still in HEAD' : 'credential file is tracked');
  }
  for (const f of ctx.files) {
    const abs = path.join(ctx.root, f);
    let st;
    try {
      st = fs.lstatSync(abs);
    } catch {
      continue; // deleted in the working tree; gate 6 reports it
    }
    if (!st.isFile()) continue;
    if (st.size > ctx.maxFileBytes) {
      const head = Buffer.alloc(8000);
      const fd = fs.openSync(abs, 'r');
      const n = fs.readSync(fd, head, 0, head.length, 0);
      fs.closeSync(fd);
      if (decodeText(head.subarray(0, n)) !== null) addFinding(g, f, 'unscanned-large-file', `text file over ${ctx.maxFileBytes} bytes was not scanned; untrack it or raise --max-file-bytes`);
      continue;
    }
    const text = decodeText(fs.readFileSync(abs));
    if (text === null) continue;
    scanned++;
    for (const h of scanText(text)) addFinding(g, `${f}:${h.line}`, h.rule, h.excerpt);
  }
  g.notes.push(`${scanned} tracked text file(s) scanned`);

  // What a push publishes is HEAD (and the next commit takes the index), so
  // a locally edited or deleted file is also scanned in those two copies.
  const dirty = ctx.status().filter((e) => e.code !== '??' && e.code !== '!!');
  if (dirty.length && ctx.hasHead) {
    const specs = [];
    for (const e of dirty) {
      for (const p of [e.path, e.from].filter(Boolean)) specs.push({ label: 'HEAD', p, spec: `HEAD:${p}` }, { label: 'index', p, spec: `:${p}` });
    }
    const blobs = ctx.git.blobs(specs.map((s) => s.spec));
    const seen = new Set();
    const bigSeen = [];
    const readWorkingRegularFile = (filePath) => {
      try {
        if (!fs.lstatSync(filePath).isFile()) return null;
        return fs.readFileSync(filePath);
      } catch {
        return null;
      }
    };
    for (const s of specs) {
      const buf = blobs.get(s.spec);
      if (!buf) continue;
      const workPath = path.join(ctx.root, s.p);
      if (buf.length > ctx.maxFileBytes) {
        // Too big to scan, like a working file over the limit: report it so a
        // size limit never turns unscanned published content into a pass.
        // Skipped only when the working copy is a regular file with the same bytes
        // (reported above) or an identical copy of this path was already reported.
        if (decodeText(buf.subarray(0, 8000)) === null) continue;
        const workBuf = readWorkingRegularFile(workPath);
        if (workBuf && workBuf.equals(buf)) continue;
        if (bigSeen.some((b) => b.p === s.p && b.buf.equals(buf))) continue;
        bigSeen.push({ p: s.p, buf });
        addFinding(g, `${s.label}:${s.p}`, 'unscanned-large-file', `${s.label} copy over ${ctx.maxFileBytes} bytes was not scanned; untrack it or raise --max-file-bytes`);
        continue;
      }
      const text = decodeText(buf);
      if (text === null) continue;
      const workRaw = readWorkingRegularFile(workPath);
      const work = workRaw ? decodeText(workRaw) : null;
      if (text === work || seen.has(`${s.p}\0${text}`)) continue; // already scanned as that copy
      seen.add(`${s.p}\0${text}`);
      for (const h of scanText(text)) addFinding(g, `${s.label}:${s.p}:${h.line}`, h.rule, h.excerpt);
    }
    g.notes.push(`HEAD and index copies of ${dirty.length} dirty file(s) scanned`);
  }

  if (!ctx.opts.checkHistory) {
    g.notes.push('history NOT scanned: run with --check-history before any first push');
    return g;
  }
  if (!ctx.hasHead) return g;
  if (!ctx.git.attrPinned) g.notes.push('git is older than 2.40: .gitattributes -diff/binary marks may hide files from the history scan');
  const { oversized } = scanHistoryPatches(ctx, (sha, file, line, h) => addFinding(g, `commit ${short(sha)} ${file}:${line}`, h.rule, h.excerpt));
  for (const c of oversized) {
    addFinding(g, `commit ${short(c.sha)} ${c.file}`, 'unscanned-large-file', `binary-looking blob over ${ctx.maxFileBytes} bytes was not decoded; raise --max-file-bytes`);
  }
  for (const { sha, file } of ctx.addedFiles()) {
    const cred = credentialFileRule(file);
    if (cred) addFinding(g, `commit ${short(sha)} ${file}`, cred, 'credential file was committed in history');
  }
  for (const c of ctx.commits()) {
    for (const h of scanText(c.body, { skip: ['personal-email'] })) {
      addFinding(g, `commit ${short(c.sha)} message line ${h.line}`, h.rule, h.excerpt);
    }
  }
  g.notes.push(`history scanned: ${ctx.commits().length} commit patch(es) and message(s)`);
  return g;
}

// ---------------------------------------------------------------- gate 3

function gateUpstream(ctx) {
  const g = newGate(3, 'Upstream purity (zero Vodka lineage, no game files)');
  const seen = new Set();
  for (const l of ctx.git(['remote', '-v']).split(/\r?\n/)) {
    const [name, rest = ''] = l.split('\t');
    const url = rest.replace(/\s+\((?:fetch|push)\)$/, '');
    if (!name || seen.has(`${name} ${url}`)) continue;
    seen.add(`${name} ${url}`);
    if (VODKA_RE.test(name) || VODKA_RE.test(url)) addFinding(g, `remote ${name}`, 'forbidden-remote', maskSecrets(url));
  }
  const gm = path.join(ctx.root, '.gitmodules');
  if (fs.existsSync(gm)) {
    fs.readFileSync(gm, 'utf8')
      .split(/\r?\n/)
      .forEach((l, i) => {
        if (VODKA_RE.test(l)) addFinding(g, `.gitmodules:${i + 1}`, 'forbidden-submodule', maskSecrets(l.trim()));
      });
  }
  for (const { file, label } of ctx.names()) {
    if (FORBIDDEN_BINARY_RE.test(file)) addFinding(g, `${label}${file}`, 'forbidden-binary', label ? 'game file or .exe is still in HEAD' : 'game file or .exe is tracked');
    if (VODKA_PATH_RE.test(file)) addFinding(g, `${label}${file}`, 'vodka-path', 'tracked path carries upstream Vodka content');
  }
  if (ctx.hasHead) {
    const roots = ctx.git(['rev-list', '--max-parents=0', 'HEAD', '--branches', '--tags']).split(/\r?\n/).filter(Boolean);
    g.notes.push(`${roots.length} root commit(s): ${roots.map(short).join(', ')}`);
    for (const r of roots) {
      const meta = ctx.git(['log', '-1', '--format=%an%x1f%ae%x1f%B', r]);
      if (VODKA_RE.test(meta)) addFinding(g, `root commit ${short(r)}`, 'vodka-root-commit', 'root commit author or message names Vodka');
      for (const f of ctx.git(['ls-tree', '-r', '--name-only', r]).split(/\r?\n/).filter(Boolean)) {
        const p = unquoteGitPath(f);
        if (FORBIDDEN_BINARY_RE.test(p) || VODKA_PATH_RE.test(p)) addFinding(g, `root commit ${short(r)} ${p}`, 'impure-root-tree', 'root tree holds upstream or game content');
      }
    }
    const tips = ctx.git(['for-each-ref', '--format=%(objectname)', 'refs/heads', 'refs/tags']).split(/\r?\n/).filter(Boolean);
    tips.push('HEAD');
    for (const sha of ctx.opts.forbidCommits || []) {
      if (!ctx.git.ok(['rev-parse', '--verify', '-q', `${sha}^{commit}`])) {
        g.notes.push(`forbidden commit ${short(sha)} not present: no lineage`);
        continue;
      }
      if (tips.some((t) => ctx.git.ok(['merge-base', '--is-ancestor', sha, t]))) {
        addFinding(g, `lineage ${short(sha)}`, 'forbidden-ancestor', 'history descends from a forbidden upstream commit');
      }
    }
  }
  if (ctx.opts.checkHistory) {
    for (const { sha, file } of ctx.addedFiles()) {
      if (FORBIDDEN_BINARY_RE.test(file)) addFinding(g, `commit ${short(sha)} ${file}`, 'forbidden-binary-in-history', 'game file or .exe was committed in history');
    }
  }
  return g;
}

// ---------------------------------------------------------------- gate 4

function gateLicense(ctx) {
  const g = newGate(4, 'GPL-3.0 license & attribution');
  const known = new Set(ctx.names().map((n) => n.file));
  const name = LICENSE_CANDIDATES.find((n) => known.has(n) || fs.existsSync(path.join(ctx.root, n)));
  const copies = name ? ctx.textCopies(name) : [];
  if (!name || !copies.length) {
    addFinding(g, 'LICENSE', 'license-missing', 'no LICENSE file at the repository root');
    return g;
  }
  if (!ctx.files.includes(name)) addFinding(g, name, 'license-untracked', 'LICENSE is not in the git index, so the next commit will not publish it');
  // Every distinct copy (working file, HEAD, index) must be the exact text.
  for (const { label, text } of copies) {
    const at = `${label}${name}`;
    const flat = text.replace(/\s+/g, ' ');
    const title = (text.split(/\r?\n/).find((l) => l.trim()) || '').trim().replace(/^﻿/, '');
    if (title !== 'GNU GENERAL PUBLIC LICENSE') {
      const kind = /LESSER/i.test(title) ? 'LGPL' : /AFFERO/i.test(title) ? 'AGPL' : 'unknown';
      addFinding(g, `${at}:1`, 'license-title', `title is not "GNU GENERAL PUBLIC LICENSE" (${kind}): ${maskSecrets(title.slice(0, 60))}`);
    }
    for (const [kind, marker] of GPL3_FORBIDDEN) {
      if (flat.includes(marker)) addFinding(g, at, `license-is-${kind}`, `${kind.toUpperCase()} text found, not GNU GPL v3`);
    }
    const diff = compareToGpl3(text);
    if (diff) addFinding(g, `${at}:${diff.line}`, 'license-not-exact-gpl3', diff.detail);
  }
  if (g.status === 'PASS') g.notes.push(`${name} is the exact GNU GPL v3 text (29 June 2007)`);
  return g;
}

/** Words of a licence text with their 1-based line numbers; official URL variants folded. */
function licenseWords(text) {
  const words = [];
  String(text)
    .replace(/^﻿/, '')
    .split(/\r?\n/)
    .forEach((l, i) => {
      for (const w of l.split(/\s+/)) {
        if (w) words.push({ w: w.replace(/http:\/\//g, 'https://').replace('www.gnu.org/licenses/why-not-lgpl.html', 'www.gnu.org/philosophy/why-not-lgpl.html'), line: i + 1 });
      }
    });
  return words;
}

let gplCache = null;

/**
 * Compares a licence with the canonical GPL v3, whitespace-insensitive.
 * The whole text, or the text up to "END OF TERMS AND CONDITIONS" (the
 * "How to Apply" appendix left out), passes. Returns null on a match, or
 * {line, detail} naming the first differing word.
 */
export function compareToGpl3(text) {
  if (!gplCache) {
    const words = licenseWords(GPL3_TEXT).map((x) => x.w);
    const endWords = GPL3_TERMS_END.split(' ');
    let termsEnd = words.length;
    for (let i = 0; i + endWords.length <= words.length; i++) {
      if (endWords.every((w, k) => words[i + k] === w)) {
        termsEnd = i + endWords.length;
        break;
      }
    }
    gplCache = { words, termsEnd };
  }
  const { words: canon, termsEnd } = gplCache;
  const mine = licenseWords(text);
  const n = Math.min(mine.length, canon.length);
  let i = 0;
  while (i < n && mine[i].w === canon[i]) i++;
  if (i === mine.length && (i === canon.length || i === termsEnd)) return null;
  const show = (arr, at) => arr.slice(at, at + 8).join(' ') || '(end of text)';
  const lastLine = mine.length ? mine[mine.length - 1].line : 1;
  if (i === n && mine.length < canon.length) {
    return { line: lastLine, detail: `LICENSE ends early at word ${i + 1}; GNU GPL v3 continues "${show(canon, i)}"` };
  }
  if (i === n) {
    return { line: mine[i].line, detail: `extra text after the GNU GPL v3 text: "${maskSecrets(show(mine.map((x) => x.w), i))}"` };
  }
  return {
    line: mine[i].line,
    detail: `word ${i + 1} differs: LICENSE has "${maskSecrets(show(mine.map((x) => x.w), i))}" where GNU GPL v3 has "${show(canon, i)}"`,
  };
}

// ---------------------------------------------------------------- gate 5

function gateTimeLock(ctx) {
  const g = newGate(5, 'No time-lock / event-expiry screens');
  const targets = ctx.names().map((n) => n.file).filter((f) => TIME_LOCK_DIRS.some((d) => f.startsWith(d)));
  if (!targets.length) g.notes.push(`no tracked files under ${TIME_LOCK_DIRS.join(' or ')}`);
  for (const f of targets) {
    for (const { label, text } of ctx.textCopies(f)) {
      text.split(/\r?\n/).forEach((l, i) => {
        for (const r of TIME_LOCK_RULES) if (r.re.test(l)) addFinding(g, `${label}${f}:${i + 1}`, r.id, maskSecrets(l.trim()).slice(0, 100));
      });
    }
  }
  if (targets.length) g.notes.push(`${targets.length} file(s) scanned`);
  return g;
}

// ---------------------------------------------------------------- gate 6

function gateCleanTree(ctx) {
  const g = newGate(6, 'Clean working tree');
  const real = ctx.status();
  if (!real.length) {
    g.notes.push('working tree clean');
    return g;
  }
  if (ctx.opts.requireClean) {
    for (const e of real) addFinding(g, e.path, e.code === '??' ? 'untracked' : 'dirty', `status "${e.code}"`);
  } else {
    g.status = 'WARN';
    g.notes.push(`${real.length} dirty/untracked entr${real.length === 1 ? 'y' : 'ies'} (enforce with --require-clean)`);
  }
  return g;
}

// ---------------------------------------------------------------- run

export function runAudit(opts = {}) {
  const ctx = buildContext(opts);
  const names = ['Git history author & trailer hygiene', 'Working-tree & commit-diff privacy leak scan', 'Upstream purity (zero Vodka lineage, no game files)', 'GPL-3.0 license & attribution', 'No time-lock / event-expiry screens', 'Clean working tree'];
  const gates = [gateHistoryHygiene, gatePrivacy, gateUpstream, gateLicense, gateTimeLock, gateCleanTree].map((fn, i) => {
    try {
      return fn(ctx);
    } catch (e) {
      const g = newGate(i + 1, names[i]);
      addFinding(g, '(audit)', 'gate-error', String(e.stderr || e.message || e).trim().split(/\r?\n/)[0]);
      return g;
    }
  });
  const failed = gates.filter((g) => g.status === 'FAIL').length;
  return { ok: failed === 0, root: ctx.root, checkHistory: !!opts.checkHistory, failedGates: failed, gates };
}

export function parseArgs(argv) {
  const o = { root: process.cwd(), checkHistory: false, json: false, requireClean: false, since: null, forbidCommits: [], help: false, printGpl3: false, maxFileBytes: 0 };
  for (let i = 0; i < argv.length; i++) {
    let a = argv[i];
    let inline;
    if (a.startsWith('--') && a.includes('=')) [a, inline] = [a.slice(0, a.indexOf('=')), a.slice(a.indexOf('=') + 1)];
    const val = () => {
      const v = inline ?? argv[++i];
      if (v === undefined || v === '') throw new UsageError(`${a} needs a value`);
      return v;
    };
    switch (a) {
      case '--root': o.root = val(); break;
      case '--since': o.since = val(); break;
      case '--forbid-commit': o.forbidCommits.push(val()); break;
      case '--check-history': o.checkHistory = true; break;
      case '--require-clean': o.requireClean = true; break;
      case '--json': o.json = true; break;
      case '--print-gpl3': o.printGpl3 = true; break;
      case '--max-file-bytes': {
        const v = val();
        o.maxFileBytes = Number(v);
        if (!Number.isInteger(o.maxFileBytes) || o.maxFileBytes < 1) throw new UsageError(`--max-file-bytes needs a positive integer, got ${v}`);
        break;
      }
      case '-h': case '--help': o.help = true; break;
      default: throw new UsageError(`unknown option: ${a}`);
    }
  }
  return o;
}

function formatHuman(r) {
  const out = [`release-audit: ${r.root}${r.checkHistory ? ' (with history)' : ''}`];
  for (const g of r.gates) {
    out.push(`[${g.status}] ${g.id} ${g.name}${g.notes.length ? `: ${g.notes[0]}` : ''}`);
    for (const n of g.notes.slice(1)) out.push(`       note: ${n}`);
    for (const f of g.findings.slice(0, HUMAN_FINDINGS_PER_GATE)) out.push(`   - ${f.where}  ${f.rule}  ${f.detail}`);
    if (g.findings.length > HUMAN_FINDINGS_PER_GATE) out.push(`   ... ${g.findings.length - HUMAN_FINDINGS_PER_GATE} more (use --json)`);
  }
  out.push(r.ok ? 'RESULT: PASS (all 6 gates)' : `RESULT: FAIL (${r.failedGates} of 6 gates failed)`);
  return out.join('\n');
}

const HELP = `Usage: node release-audit.mjs [--root <dir>] [--check-history] [--since <rev>]
                              [--require-clean] [--forbid-commit <sha>]... [--json]
                              [--max-file-bytes <n>]
       node release-audit.mjs --print-gpl3 > LICENSE
Exit 0 = all gates pass, 1 = a gate failed, 2 = usage error.`;

export function main(argv) {
  let opts;
  try {
    opts = parseArgs(argv);
    if (opts.help) {
      console.log(HELP);
      return 0;
    }
    if (opts.printGpl3) {
      process.stdout.write(GPL3_TEXT);
      return 0;
    }
    const report = runAudit(opts);
    console.log(opts.json ? JSON.stringify(report, null, 2) : formatHuman(report));
    return report.ok ? 0 : 1;
  } catch (e) {
    if (e instanceof UsageError) {
      console.error(`release-audit: ${e.message}\n${HELP}`);
      return 2;
    }
    console.error(`release-audit: ${e.stack || e}`);
    return 2;
  }
}

function isMainModule() {
  if (typeof import.meta.main === 'boolean') return import.meta.main; // Node 24+
  if (!process.argv[1]) return false;
  const self = import.meta.filename ?? decodeURIComponent(new URL(import.meta.url).pathname).replace(/^\/([A-Za-z]:)/, '$1');
  try {
    return fs.realpathSync(path.resolve(process.argv[1])) === fs.realpathSync(self);
  } catch {
    return false;
  }
}
// The CLI entry point sits at the very end of this file, after GPL3_TEXT is defined.

// ---------------------------------------------------------------- GPL v3 text
// The GNU General Public License, version 3, 29 June 2007, verbatim (gnu.org
// text, https links). Gate 4 compares LICENSE against it word for word;
// `--print-gpl3` prints it so a wrong LICENSE can be replaced.
export const GPL3_TEXT = `                    GNU GENERAL PUBLIC LICENSE
                       Version 3, 29 June 2007

 Copyright (C) 2007 Free Software Foundation, Inc. <https://fsf.org/>
 Everyone is permitted to copy and distribute verbatim copies
 of this license document, but changing it is not allowed.

                            Preamble

  The GNU General Public License is a free, copyleft license for
software and other kinds of works.

  The licenses for most software and other practical works are designed
to take away your freedom to share and change the works.  By contrast,
the GNU General Public License is intended to guarantee your freedom to
share and change all versions of a program--to make sure it remains free
software for all its users.  We, the Free Software Foundation, use the
GNU General Public License for most of our software; it applies also to
any other work released this way by its authors.  You can apply it to
your programs, too.

  When we speak of free software, we are referring to freedom, not
price.  Our General Public Licenses are designed to make sure that you
have the freedom to distribute copies of free software (and charge for
them if you wish), that you receive source code or can get it if you
want it, that you can change the software or use pieces of it in new
free programs, and that you know you can do these things.

  To protect your rights, we need to prevent others from denying you
these rights or asking you to surrender the rights.  Therefore, you have
certain responsibilities if you distribute copies of the software, or if
you modify it: responsibilities to respect the freedom of others.

  For example, if you distribute copies of such a program, whether
gratis or for a fee, you must pass on to the recipients the same
freedoms that you received.  You must make sure that they, too, receive
or can get the source code.  And you must show them these terms so they
know their rights.

  Developers that use the GNU GPL protect your rights with two steps:
(1) assert copyright on the software, and (2) offer you this License
giving you legal permission to copy, distribute and/or modify it.

  For the developers' and authors' protection, the GPL clearly explains
that there is no warranty for this free software.  For both users' and
authors' sake, the GPL requires that modified versions be marked as
changed, so that their problems will not be attributed erroneously to
authors of previous versions.

  Some devices are designed to deny users access to install or run
modified versions of the software inside them, although the manufacturer
can do so.  This is fundamentally incompatible with the aim of
protecting users' freedom to change the software.  The systematic
pattern of such abuse occurs in the area of products for individuals to
use, which is precisely where it is most unacceptable.  Therefore, we
have designed this version of the GPL to prohibit the practice for those
products.  If such problems arise substantially in other domains, we
stand ready to extend this provision to those domains in future versions
of the GPL, as needed to protect the freedom of users.

  Finally, every program is threatened constantly by software patents.
States should not allow patents to restrict development and use of
software on general-purpose computers, but in those that do, we wish to
avoid the special danger that patents applied to a free program could
make it effectively proprietary.  To prevent this, the GPL assures that
patents cannot be used to render the program non-free.

  The precise terms and conditions for copying, distribution and
modification follow.

                       TERMS AND CONDITIONS

  0. Definitions.

  "This License" refers to version 3 of the GNU General Public License.

  "Copyright" also means copyright-like laws that apply to other kinds of
works, such as semiconductor masks.

  "The Program" refers to any copyrightable work licensed under this
License.  Each licensee is addressed as "you".  "Licensees" and
"recipients" may be individuals or organizations.

  To "modify" a work means to copy from or adapt all or part of the work
in a fashion requiring copyright permission, other than the making of an
exact copy.  The resulting work is called a "modified version" of the
earlier work or a work "based on" the earlier work.

  A "covered work" means either the unmodified Program or a work based
on the Program.

  To "propagate" a work means to do anything with it that, without
permission, would make you directly or secondarily liable for
infringement under applicable copyright law, except executing it on a
computer or modifying a private copy.  Propagation includes copying,
distribution (with or without modification), making available to the
public, and in some countries other activities as well.

  To "convey" a work means any kind of propagation that enables other
parties to make or receive copies.  Mere interaction with a user through
a computer network, with no transfer of a copy, is not conveying.

  An interactive user interface displays "Appropriate Legal Notices"
to the extent that it includes a convenient and prominently visible
feature that (1) displays an appropriate copyright notice, and (2)
tells the user that there is no warranty for the work (except to the
extent that warranties are provided), that licensees may convey the
work under this License, and how to view a copy of this License.  If
the interface presents a list of user commands or options, such as a
menu, a prominent item in the list meets this criterion.

  1. Source Code.

  The "source code" for a work means the preferred form of the work
for making modifications to it.  "Object code" means any non-source
form of a work.

  A "Standard Interface" means an interface that either is an official
standard defined by a recognized standards body, or, in the case of
interfaces specified for a particular programming language, one that
is widely used among developers working in that language.

  The "System Libraries" of an executable work include anything, other
than the work as a whole, that (a) is included in the normal form of
packaging a Major Component, but which is not part of that Major
Component, and (b) serves only to enable use of the work with that
Major Component, or to implement a Standard Interface for which an
implementation is available to the public in source code form.  A
"Major Component", in this context, means a major essential component
(kernel, window system, and so on) of the specific operating system
(if any) on which the executable work runs, or a compiler used to
produce the work, or an object code interpreter used to run it.

  The "Corresponding Source" for a work in object code form means all
the source code needed to generate, install, and (for an executable
work) run the object code and to modify the work, including scripts to
control those activities.  However, it does not include the work's
System Libraries, or general-purpose tools or generally available free
programs which are used unmodified in performing those activities but
which are not part of the work.  For example, Corresponding Source
includes interface definition files associated with source files for
the work, and the source code for shared libraries and dynamically
linked subprograms that the work is specifically designed to require,
such as by intimate data communication or control flow between those
subprograms and other parts of the work.

  The Corresponding Source need not include anything that users
can regenerate automatically from other parts of the Corresponding
Source.

  The Corresponding Source for a work in source code form is that
same work.

  2. Basic Permissions.

  All rights granted under this License are granted for the term of
copyright on the Program, and are irrevocable provided the stated
conditions are met.  This License explicitly affirms your unlimited
permission to run the unmodified Program.  The output from running a
covered work is covered by this License only if the output, given its
content, constitutes a covered work.  This License acknowledges your
rights of fair use or other equivalent, as provided by copyright law.

  You may make, run and propagate covered works that you do not
convey, without conditions so long as your license otherwise remains
in force.  You may convey covered works to others for the sole purpose
of having them make modifications exclusively for you, or provide you
with facilities for running those works, provided that you comply with
the terms of this License in conveying all material for which you do
not control copyright.  Those thus making or running the covered works
for you must do so exclusively on your behalf, under your direction
and control, on terms that prohibit them from making any copies of
your copyrighted material outside their relationship with you.

  Conveying under any other circumstances is permitted solely under
the conditions stated below.  Sublicensing is not allowed; section 10
makes it unnecessary.

  3. Protecting Users' Legal Rights From Anti-Circumvention Law.

  No covered work shall be deemed part of an effective technological
measure under any applicable law fulfilling obligations under article
11 of the WIPO copyright treaty adopted on 20 December 1996, or
similar laws prohibiting or restricting circumvention of such
measures.

  When you convey a covered work, you waive any legal power to forbid
circumvention of technological measures to the extent such circumvention
is effected by exercising rights under this License with respect to
the covered work, and you disclaim any intention to limit operation or
modification of the work as a means of enforcing, against the work's
users, your or third parties' legal rights to forbid circumvention of
technological measures.

  4. Conveying Verbatim Copies.

  You may convey verbatim copies of the Program's source code as you
receive it, in any medium, provided that you conspicuously and
appropriately publish on each copy an appropriate copyright notice;
keep intact all notices stating that this License and any
non-permissive terms added in accord with section 7 apply to the code;
keep intact all notices of the absence of any warranty; and give all
recipients a copy of this License along with the Program.

  You may charge any price or no price for each copy that you convey,
and you may offer support or warranty protection for a fee.

  5. Conveying Modified Source Versions.

  You may convey a work based on the Program, or the modifications to
produce it from the Program, in the form of source code under the
terms of section 4, provided that you also meet all of these conditions:

    a) The work must carry prominent notices stating that you modified
    it, and giving a relevant date.

    b) The work must carry prominent notices stating that it is
    released under this License and any conditions added under section
    7.  This requirement modifies the requirement in section 4 to
    "keep intact all notices".

    c) You must license the entire work, as a whole, under this
    License to anyone who comes into possession of a copy.  This
    License will therefore apply, along with any applicable section 7
    additional terms, to the whole of the work, and all its parts,
    regardless of how they are packaged.  This License gives no
    permission to license the work in any other way, but it does not
    invalidate such permission if you have separately received it.

    d) If the work has interactive user interfaces, each must display
    Appropriate Legal Notices; however, if the Program has interactive
    interfaces that do not display Appropriate Legal Notices, your
    work need not make them do so.

  A compilation of a covered work with other separate and independent
works, which are not by their nature extensions of the covered work,
and which are not combined with it such as to form a larger program,
in or on a volume of a storage or distribution medium, is called an
"aggregate" if the compilation and its resulting copyright are not
used to limit the access or legal rights of the compilation's users
beyond what the individual works permit.  Inclusion of a covered work
in an aggregate does not cause this License to apply to the other
parts of the aggregate.

  6. Conveying Non-Source Forms.

  You may convey a covered work in object code form under the terms
of sections 4 and 5, provided that you also convey the
machine-readable Corresponding Source under the terms of this License,
in one of these ways:

    a) Convey the object code in, or embodied in, a physical product
    (including a physical distribution medium), accompanied by the
    Corresponding Source fixed on a durable physical medium
    customarily used for software interchange.

    b) Convey the object code in, or embodied in, a physical product
    (including a physical distribution medium), accompanied by a
    written offer, valid for at least three years and valid for as
    long as you offer spare parts or customer support for that product
    model, to give anyone who possesses the object code either (1) a
    copy of the Corresponding Source for all the software in the
    product that is covered by this License, on a durable physical
    medium customarily used for software interchange, for a price no
    more than your reasonable cost of physically performing this
    conveying of source, or (2) access to copy the
    Corresponding Source from a network server at no charge.

    c) Convey individual copies of the object code with a copy of the
    written offer to provide the Corresponding Source.  This
    alternative is allowed only occasionally and noncommercially, and
    only if you received the object code with such an offer, in accord
    with subsection 6b.

    d) Convey the object code by offering access from a designated
    place (gratis or for a charge), and offer equivalent access to the
    Corresponding Source in the same way through the same place at no
    further charge.  You need not require recipients to copy the
    Corresponding Source along with the object code.  If the place to
    copy the object code is a network server, the Corresponding Source
    may be on a different server (operated by you or a third party)
    that supports equivalent copying facilities, provided you maintain
    clear directions next to the object code saying where to find the
    Corresponding Source.  Regardless of what server hosts the
    Corresponding Source, you remain obligated to ensure that it is
    available for as long as needed to satisfy these requirements.

    e) Convey the object code using peer-to-peer transmission, provided
    you inform other peers where the object code and Corresponding
    Source of the work are being offered to the general public at no
    charge under subsection 6d.

  A separable portion of the object code, whose source code is excluded
from the Corresponding Source as a System Library, need not be
included in conveying the object code work.

  A "User Product" is either (1) a "consumer product", which means any
tangible personal property which is normally used for personal, family,
or household purposes, or (2) anything designed or sold for incorporation
into a dwelling.  In determining whether a product is a consumer product,
doubtful cases shall be resolved in favor of coverage.  For a particular
product received by a particular user, "normally used" refers to a
typical or common use of that class of product, regardless of the status
of the particular user or of the way in which the particular user
actually uses, or expects or is expected to use, the product.  A product
is a consumer product regardless of whether the product has substantial
commercial, industrial or non-consumer uses, unless such uses represent
the only significant mode of use of the product.

  "Installation Information" for a User Product means any methods,
procedures, authorization keys, or other information required to install
and execute modified versions of a covered work in that User Product from
a modified version of its Corresponding Source.  The information must
suffice to ensure that the continued functioning of the modified object
code is in no case prevented or interfered with solely because
modification has been made.

  If you convey an object code work under this section in, or with, or
specifically for use in, a User Product, and the conveying occurs as
part of a transaction in which the right of possession and use of the
User Product is transferred to the recipient in perpetuity or for a
fixed term (regardless of how the transaction is characterized), the
Corresponding Source conveyed under this section must be accompanied
by the Installation Information.  But this requirement does not apply
if neither you nor any third party retains the ability to install
modified object code on the User Product (for example, the work has
been installed in ROM).

  The requirement to provide Installation Information does not include a
requirement to continue to provide support service, warranty, or updates
for a work that has been modified or installed by the recipient, or for
the User Product in which it has been modified or installed.  Access to a
network may be denied when the modification itself materially and
adversely affects the operation of the network or violates the rules and
protocols for communication across the network.

  Corresponding Source conveyed, and Installation Information provided,
in accord with this section must be in a format that is publicly
documented (and with an implementation available to the public in
source code form), and must require no special password or key for
unpacking, reading or copying.

  7. Additional Terms.

  "Additional permissions" are terms that supplement the terms of this
License by making exceptions from one or more of its conditions.
Additional permissions that are applicable to the entire Program shall
be treated as though they were included in this License, to the extent
that they are valid under applicable law.  If additional permissions
apply only to part of the Program, that part may be used separately
under those permissions, but the entire Program remains governed by
this License without regard to the additional permissions.

  When you convey a copy of a covered work, you may at your option
remove any additional permissions from that copy, or from any part of
it.  (Additional permissions may be written to require their own
removal in certain cases when you modify the work.)  You may place
additional permissions on material, added by you to a covered work,
for which you have or can give appropriate copyright permission.

  Notwithstanding any other provision of this License, for material you
add to a covered work, you may (if authorized by the copyright holders of
that material) supplement the terms of this License with terms:

    a) Disclaiming warranty or limiting liability differently from the
    terms of sections 15 and 16 of this License; or

    b) Requiring preservation of specified reasonable legal notices or
    author attributions in that material or in the Appropriate Legal
    Notices displayed by works containing it; or

    c) Prohibiting misrepresentation of the origin of that material, or
    requiring that modified versions of such material be marked in
    reasonable ways as different from the original version; or

    d) Limiting the use for publicity purposes of names of licensors or
    authors of the material; or

    e) Declining to grant rights under trademark law for use of some
    trade names, trademarks, or service marks; or

    f) Requiring indemnification of licensors and authors of that
    material by anyone who conveys the material (or modified versions of
    it) with contractual assumptions of liability to the recipient, for
    any liability that these contractual assumptions directly impose on
    those licensors and authors.

  All other non-permissive additional terms are considered "further
restrictions" within the meaning of section 10.  If the Program as you
received it, or any part of it, contains a notice stating that it is
governed by this License along with a term that is a further
restriction, you may remove that term.  If a license document contains
a further restriction but permits relicensing or conveying under this
License, you may add to a covered work material governed by the terms
of that license document, provided that the further restriction does
not survive such relicensing or conveying.

  If you add terms to a covered work in accord with this section, you
must place, in the relevant source files, a statement of the
additional terms that apply to those files, or a notice indicating
where to find the applicable terms.

  Additional terms, permissive or non-permissive, may be stated in the
form of a separately written license, or stated as exceptions;
the above requirements apply either way.

  8. Termination.

  You may not propagate or modify a covered work except as expressly
provided under this License.  Any attempt otherwise to propagate or
modify it is void, and will automatically terminate your rights under
this License (including any patent licenses granted under the third
paragraph of section 11).

  However, if you cease all violation of this License, then your
license from a particular copyright holder is reinstated (a)
provisionally, unless and until the copyright holder explicitly and
finally terminates your license, and (b) permanently, if the copyright
holder fails to notify you of the violation by some reasonable means
prior to 60 days after the cessation.

  Moreover, your license from a particular copyright holder is
reinstated permanently if the copyright holder notifies you of the
violation by some reasonable means, this is the first time you have
received notice of violation of this License (for any work) from that
copyright holder, and you cure the violation prior to 30 days after
your receipt of the notice.

  Termination of your rights under this section does not terminate the
licenses of parties who have received copies or rights from you under
this License.  If your rights have been terminated and not permanently
reinstated, you do not qualify to receive new licenses for the same
material under section 10.

  9. Acceptance Not Required for Having Copies.

  You are not required to accept this License in order to receive or
run a copy of the Program.  Ancillary propagation of a covered work
occurring solely as a consequence of using peer-to-peer transmission
to receive a copy likewise does not require acceptance.  However,
nothing other than this License grants you permission to propagate or
modify any covered work.  These actions infringe copyright if you do
not accept this License.  Therefore, by modifying or propagating a
covered work, you indicate your acceptance of this License to do so.

  10. Automatic Licensing of Downstream Recipients.

  Each time you convey a covered work, the recipient automatically
receives a license from the original licensors, to run, modify and
propagate that work, subject to this License.  You are not responsible
for enforcing compliance by third parties with this License.

  An "entity transaction" is a transaction transferring control of an
organization, or substantially all assets of one, or subdividing an
organization, or merging organizations.  If propagation of a covered
work results from an entity transaction, each party to that
transaction who receives a copy of the work also receives whatever
licenses to the work the party's predecessor in interest had or could
give under the previous paragraph, plus a right to possession of the
Corresponding Source of the work from the predecessor in interest, if
the predecessor has it or can get it with reasonable efforts.

  You may not impose any further restrictions on the exercise of the
rights granted or affirmed under this License.  For example, you may
not impose a license fee, royalty, or other charge for exercise of
rights granted under this License, and you may not initiate litigation
(including a cross-claim or counterclaim in a lawsuit) alleging that
any patent claim is infringed by making, using, selling, offering for
sale, or importing the Program or any portion of it.

  11. Patents.

  A "contributor" is a copyright holder who authorizes use under this
License of the Program or a work on which the Program is based.  The
work thus licensed is called the contributor's "contributor version".

  A contributor's "essential patent claims" are all patent claims
owned or controlled by the contributor, whether already acquired or
hereafter acquired, that would be infringed by some manner, permitted
by this License, of making, using, or selling its contributor version,
but do not include claims that would be infringed only as a
consequence of further modification of the contributor version.  For
purposes of this definition, "control" includes the right to grant
patent sublicenses in a manner consistent with the requirements of
this License.

  Each contributor grants you a non-exclusive, worldwide, royalty-free
patent license under the contributor's essential patent claims, to
make, use, sell, offer for sale, import and otherwise run, modify and
propagate the contents of its contributor version.

  In the following three paragraphs, a "patent license" is any express
agreement or commitment, however denominated, not to enforce a patent
(such as an express permission to practice a patent or covenant not to
sue for patent infringement).  To "grant" such a patent license to a
party means to make such an agreement or commitment not to enforce a
patent against the party.

  If you convey a covered work, knowingly relying on a patent license,
and the Corresponding Source of the work is not available for anyone
to copy, free of charge and under the terms of this License, through a
publicly available network server or other readily accessible means,
then you must either (1) cause the Corresponding Source to be so
available, or (2) arrange to deprive yourself of the benefit of the
patent license for this particular work, or (3) arrange, in a manner
consistent with the requirements of this License, to extend the patent
license to downstream recipients.  "Knowingly relying" means you have
actual knowledge that, but for the patent license, your conveying the
covered work in a country, or your recipient's use of the covered work
in a country, would infringe one or more identifiable patents in that
country that you have reason to believe are valid.

  If, pursuant to or in connection with a single transaction or
arrangement, you convey, or propagate by procuring conveyance of, a
covered work, and grant a patent license to some of the parties
receiving the covered work authorizing them to use, propagate, modify
or convey a specific copy of the covered work, then the patent license
you grant is automatically extended to all recipients of the covered
work and works based on it.

  A patent license is "discriminatory" if it does not include within
the scope of its coverage, prohibits the exercise of, or is
conditioned on the non-exercise of one or more of the rights that are
specifically granted under this License.  You may not convey a covered
work if you are a party to an arrangement with a third party that is
in the business of distributing software, under which you make payment
to the third party based on the extent of your activity of conveying
the work, and under which the third party grants, to any of the
parties who would receive the covered work from you, a discriminatory
patent license (a) in connection with copies of the covered work
conveyed by you (or copies made from those copies), or (b) primarily
for and in connection with specific products or compilations that
contain the covered work, unless you entered into that arrangement,
or that patent license was granted, prior to 28 March 2007.

  Nothing in this License shall be construed as excluding or limiting
any implied license or other defenses to infringement that may
otherwise be available to you under applicable patent law.

  12. No Surrender of Others' Freedom.

  If conditions are imposed on you (whether by court order, agreement or
otherwise) that contradict the conditions of this License, they do not
excuse you from the conditions of this License.  If you cannot convey a
covered work so as to satisfy simultaneously your obligations under this
License and any other pertinent obligations, then as a consequence you may
not convey it at all.  For example, if you agree to terms that obligate you
to collect a royalty for further conveying from those to whom you convey
the Program, the only way you could satisfy both those terms and this
License would be to refrain entirely from conveying the Program.

  13. Use with the GNU Affero General Public License.

  Notwithstanding any other provision of this License, you have
permission to link or combine any covered work with a work licensed
under version 3 of the GNU Affero General Public License into a single
combined work, and to convey the resulting work.  The terms of this
License will continue to apply to the part which is the covered work,
but the special requirements of the GNU Affero General Public License,
section 13, concerning interaction through a network will apply to the
combination as such.

  14. Revised Versions of this License.

  The Free Software Foundation may publish revised and/or new versions of
the GNU General Public License from time to time.  Such new versions will
be similar in spirit to the present version, but may differ in detail to
address new problems or concerns.

  Each version is given a distinguishing version number.  If the
Program specifies that a certain numbered version of the GNU General
Public License "or any later version" applies to it, you have the
option of following the terms and conditions either of that numbered
version or of any later version published by the Free Software
Foundation.  If the Program does not specify a version number of the
GNU General Public License, you may choose any version ever published
by the Free Software Foundation.

  If the Program specifies that a proxy can decide which future
versions of the GNU General Public License can be used, that proxy's
public statement of acceptance of a version permanently authorizes you
to choose that version for the Program.

  Later license versions may give you additional or different
permissions.  However, no additional obligations are imposed on any
author or copyright holder as a result of your choosing to follow a
later version.

  15. Disclaimer of Warranty.

  THERE IS NO WARRANTY FOR THE PROGRAM, TO THE EXTENT PERMITTED BY
APPLICABLE LAW.  EXCEPT WHEN OTHERWISE STATED IN WRITING THE COPYRIGHT
HOLDERS AND/OR OTHER PARTIES PROVIDE THE PROGRAM "AS IS" WITHOUT WARRANTY
OF ANY KIND, EITHER EXPRESSED OR IMPLIED, INCLUDING, BUT NOT LIMITED TO,
THE IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR
PURPOSE.  THE ENTIRE RISK AS TO THE QUALITY AND PERFORMANCE OF THE PROGRAM
IS WITH YOU.  SHOULD THE PROGRAM PROVE DEFECTIVE, YOU ASSUME THE COST OF
ALL NECESSARY SERVICING, REPAIR OR CORRECTION.

  16. Limitation of Liability.

  IN NO EVENT UNLESS REQUIRED BY APPLICABLE LAW OR AGREED TO IN WRITING
WILL ANY COPYRIGHT HOLDER, OR ANY OTHER PARTY WHO MODIFIES AND/OR CONVEYS
THE PROGRAM AS PERMITTED ABOVE, BE LIABLE TO YOU FOR DAMAGES, INCLUDING ANY
GENERAL, SPECIAL, INCIDENTAL OR CONSEQUENTIAL DAMAGES ARISING OUT OF THE
USE OR INABILITY TO USE THE PROGRAM (INCLUDING BUT NOT LIMITED TO LOSS OF
DATA OR DATA BEING RENDERED INACCURATE OR LOSSES SUSTAINED BY YOU OR THIRD
PARTIES OR A FAILURE OF THE PROGRAM TO OPERATE WITH ANY OTHER PROGRAMS),
EVEN IF SUCH HOLDER OR OTHER PARTY HAS BEEN ADVISED OF THE POSSIBILITY OF
SUCH DAMAGES.

  17. Interpretation of Sections 15 and 16.

  If the disclaimer of warranty and limitation of liability provided
above cannot be given local legal effect according to their terms,
reviewing courts shall apply local law that most closely approximates
an absolute waiver of all civil liability in connection with the
Program, unless a warranty or assumption of liability accompanies a
copy of the Program in return for a fee.

                     END OF TERMS AND CONDITIONS

            How to Apply These Terms to Your New Programs

  If you develop a new program, and you want it to be of the greatest
possible use to the public, the best way to achieve this is to make it
free software which everyone can redistribute and change under these terms.

  To do so, attach the following notices to the program.  It is safest
to attach them to the start of each source file to most effectively
state the exclusion of warranty; and each file should have at least
the "copyright" line and a pointer to where the full notice is found.

    <one line to give the program's name and a brief idea of what it does.>
    Copyright (C) <year>  <name of author>

    This program is free software: you can redistribute it and/or modify
    it under the terms of the GNU General Public License as published by
    the Free Software Foundation, either version 3 of the License, or
    (at your option) any later version.

    This program is distributed in the hope that it will be useful,
    but WITHOUT ANY WARRANTY; without even the implied warranty of
    MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
    GNU General Public License for more details.

    You should have received a copy of the GNU General Public License
    along with this program.  If not, see <https://www.gnu.org/licenses/>.

Also add information on how to contact you by electronic and paper mail.

  If the program does terminal interaction, make it output a short
notice like this when it starts in an interactive mode:

    <program>  Copyright (C) <year>  <name of author>
    This program comes with ABSOLUTELY NO WARRANTY; for details type \`show w'.
    This is free software, and you are welcome to redistribute it
    under certain conditions; type \`show c' for details.

The hypothetical commands \`show w' and \`show c' should show the appropriate
parts of the General Public License.  Of course, your program's commands
might be different; for a GUI interface, you would use an "about box".

  You should also get your employer (if you work as a programmer) or school,
if any, to sign a "copyright disclaimer" for the program, if necessary.
For more information on this, and how to apply and follow the GNU GPL, see
<https://www.gnu.org/licenses/>.

  The GNU General Public License does not permit incorporating your program
into proprietary programs.  If your program is a subroutine library, you
may consider it more useful to permit linking proprietary applications with
the library.  If this is what you want to do, use the GNU Lesser General
Public License instead of this License.  But first, please read
<https://www.gnu.org/philosophy/why-not-lgpl.html>.
`;

if (isMainModule()) process.exitCode = main(process.argv.slice(2));
