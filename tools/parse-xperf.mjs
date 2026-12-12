#!/usr/bin/env node
/**
 * parse-xperf.mjs: parses `xperf -a profile -detail` text tables and `wpaexporter`
 * CSV exports into Top-N CPU hotspot rankings and A/B profile diffs.
 *
 * Usage:
 *   node tools/parse-xperf.mjs <profile.txt|csv> [--process nohitch-runtime,larp | --all] [--pid <num>] [--top 20] [--json]
 *   node tools/parse-xperf.mjs --compare <a.txt> <b.txt> [--process nohitch-runtime,larp | --all] [--top 20] [--json] [--md-out <path>]
 */
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const DEFAULT_PROCESSES = ['nohitch-runtime', 'larp'];

function round(value, digits = 3) {
  if (value === null || value === undefined || Number.isNaN(value)) return null;
  const factor = 10 ** digits;
  return Math.round(value * factor) / factor;
}

export function readTextAutoEncoding(filePath) {
  const buf = fs.readFileSync(filePath);
  if (buf.length >= 2 && buf[0] === 0xff && buf[1] === 0xfe) {
    return buf.subarray(2).toString('utf16le');
  }
  if (buf.length >= 2 && buf[0] === 0xfe && buf[1] === 0xff) {
    const body = Buffer.from(buf.subarray(2));
    const evenLen = body.length - (body.length % 2);
    body.subarray(0, evenLen).swap16();
    return body.subarray(0, evenLen).toString('utf16le');
  }
  if (buf.length >= 3 && buf[0] === 0xef && buf[1] === 0xbb && buf[2] === 0xbf) {
    return buf.subarray(3).toString('utf8');
  }
  return buf.toString('utf8');
}

export function parseCsvLine(line, maxColumns = Number.POSITIVE_INFINITY) {
  if (maxColumns <= 1) return [String(line || '').trim()];
  const cells = [];
  let current = '';
  let inQuotes = false;
  let wasQuoted = false;
  let afterCloseQuote = false;

  for (let i = 0; i < line.length; i += 1) {
    const ch = line[i];
    if (inQuotes) {
      if (ch === '"') {
        if (line[i + 1] === '"') {
          current += '"';
          i += 1;
        } else {
          inQuotes = false;
          afterCloseQuote = true;
        }
      } else {
        current += ch;
      }
    } else if (afterCloseQuote) {
      if (ch === ',') {
        cells.push(current);
        current = '';
        wasQuoted = false;
        afterCloseQuote = false;
        if (cells.length === maxColumns - 1) {
          cells.push(line.slice(i + 1).trim());
          return cells;
        }
      } else if (ch !== ' ' && ch !== '\t') {
        current += ch;
        afterCloseQuote = false;
      }
    } else if (ch === '"' && current.trim().length === 0) {
      current = '';
      inQuotes = true;
      wasQuoted = true;
    } else if (ch === ',') {
      cells.push(wasQuoted ? current : current.trim());
      current = '';
      wasQuoted = false;
      if (cells.length === maxColumns - 1) {
        cells.push(line.slice(i + 1).trim());
        return cells;
      }
    } else {
      current += ch;
    }
  }
  cells.push(wasQuoted ? current : current.trim());
  return cells;
}

export function normalizeProcessName(raw) {
  return String(raw || '')
    .replace(/\s*\(\s*\d+\s*\)\s*$/, '')
    .trim();
}

export function extractProcessPid(raw) {
  const match = String(raw || '').match(/\(\s*(\d+)\s*\)\s*$/);
  if (!match) return null;
  const pid = Number(match[1]);
  return Number.isSafeInteger(pid) ? pid : null;
}

function isSingleQuotedCsvCell(raw) {
  if (raw.length < 2 || raw[0] !== '"' || raw[raw.length - 1] !== '"') {
    return false;
  }
  for (let i = 1; i < raw.length - 1; i += 1) {
    if (raw[i] === '"') {
      if (raw[i + 1] === '"') {
        i += 1;
      } else {
        return false;
      }
    }
  }
  return true;
}

function stripOuterQuotes(raw) {
  const trimmed = String(raw || '').trim();
  if (isSingleQuotedCsvCell(trimmed)) {
    return trimmed.slice(1, -1).replace(/""/g, '"').trim();
  }
  return trimmed;
}

export function splitModuleSymbol(raw) {
  let value = String(raw || '').trim();
  if (!value) return { module: '', symbol: '' };
  if (isSingleQuotedCsvCell(value)) {
    value = value.slice(1, -1).replace(/""/g, '"').trim();
  }
  const bangIdx = value.indexOf('!');
  if (bangIdx === -1) {
    return { module: stripOuterQuotes(value), symbol: '' };
  }
  const moduleName = stripOuterQuotes(value.slice(0, bangIdx));
  const symbol = stripOuterQuotes(value.slice(bangIdx + 1));
  return { module: moduleName, symbol };
}

function parseNumber(raw) {
  const cleaned = String(raw || '')
    .replace(/,/g, '')
    .replace(/%$/, '')
    .trim();
  if (!cleaned) return Number.NaN;
  return Number(cleaned);
}

function detectColumns(cells) {
  const cols = {
    process: -1,
    weight: -1,
    usagePct: -1,
    module: -1,
    symbol: -1,
    moduleSymbol: -1,
    columnCount: cells.length,
  };

  cells.forEach((raw, idx) => {
    const h = raw.toLowerCase().replace(/\s+/g, ' ').trim();
    if (cols.process === -1 && (h === 'process' || h.startsWith('process name'))) {
      cols.process = idx;
    } else if (cols.usagePct === -1 && (h.includes('%') || h.includes('usage'))) {
      cols.usagePct = idx;
    } else if (cols.weight === -1 && (h === 'weight' || h.startsWith('weight ') || h === 'samples' || h === 'count')) {
      cols.weight = idx;
    } else if (
      cols.moduleSymbol === -1 &&
      h.includes('!') &&
      h.includes('module') &&
      (h.includes('function') || h.includes('symbol'))
    ) {
      cols.moduleSymbol = idx;
    } else if (cols.module === -1 && (h === 'module' || h === 'module name')) {
      cols.module = idx;
    } else if (
      cols.symbol === -1 &&
      (h === 'function' || h === 'symbol' || h === 'function name' || h === 'symbol name' || h === 'stack')
    ) {
      cols.symbol = idx;
    }
  });

  if (cols.weight !== -1 && (cols.process !== -1 || cols.module !== -1 || cols.moduleSymbol !== -1)) {
    return cols;
  }
  return null;
}

export function parseXperfTable(text) {
  const lines = String(text || '').replace(/^\uFEFF/, '').split(/\r?\n/);
  const rows = [];
  let cols = null;

  for (let i = 0; i < lines.length; i += 1) {
    const rawLine = lines[i].trim();
    if (!rawLine || rawLine === 'BeginHeader' || rawLine === 'EndHeader' || /^[-=]+$/.test(rawLine)) {
      continue;
    }

    if (!cols) {
      const detected = detectColumns(parseCsvLine(rawLine));
      if (detected) cols = detected;
      continue;
    }

    const cells =
      cols.moduleSymbol !== -1 && cols.moduleSymbol === cols.columnCount - 1
        ? parseCsvLine(rawLine, cols.columnCount)
        : parseCsvLine(rawLine);

    const weight = parseNumber(cols.weight !== -1 ? cells[cols.weight] : '');
    if (!Number.isFinite(weight) || weight < 0) {
      // Re-detect if a new section header appears in the same file
      const maybeHeader = detectColumns(parseCsvLine(rawLine));
      if (maybeHeader) cols = maybeHeader;
      continue;
    }

    const rawProcess = cols.process !== -1 ? (cells[cols.process] || '').trim() : '';
    const processName = normalizeProcessName(rawProcess);
    if (processName.toLowerCase() === 'total' || processName.toLowerCase() === 'grand total') {
      continue;
    }
    const pid = extractProcessPid(rawProcess);

    const usagePct = cols.usagePct !== -1 ? parseNumber(cells[cols.usagePct]) : Number.NaN;
    let moduleName = '';
    let symbol = '';
    if (cols.moduleSymbol !== -1) {
      const parsed = splitModuleSymbol(cells[cols.moduleSymbol]);
      moduleName = parsed.module;
      symbol = parsed.symbol;
    } else {
      moduleName = cols.module !== -1 ? (cells[cols.module] || '').trim() : '';
      symbol = cols.symbol !== -1 ? (cells[cols.symbol] || '').trim() : '';
    }

    if (!processName && !moduleName && !symbol) continue;

    rows.push({
      rawProcess,
      process: processName,
      pid,
      weight,
      usagePct: Number.isFinite(usagePct) ? usagePct : null,
      module: moduleName,
      symbol,
    });
  }

  return rows;
}

function makeHotspotKey(row) {
  const mod = row.module || '';
  const sym = row.symbol || '';
  if (sym) {
    if (mod && !sym.toLowerCase().startsWith(`${mod.toLowerCase()}!`)) {
      return `${mod}!${sym}`;
    }
    return sym;
  }
  return mod || row.process || '(unknown)';
}

function groupHotspots(rows, options = {}) {
  const all = Boolean(options.all);
  const pid = options.pid !== null && options.pid !== undefined ? options.pid : null;
  const hasExplicitProcesses = Array.isArray(options.processes) && options.processes.length > 0;
  const processes = hasExplicitProcesses
    ? options.processes.map((p) => p.toLowerCase().trim())
    : pid !== null
      ? []
      : DEFAULT_PROCESSES.map((p) => p.toLowerCase().trim());

  let totalWeight = 0;
  let targetWeight = 0;
  let rowsWithPid = 0;
  const groups = new Map();

  for (const row of rows) {
    totalWeight += row.weight;
    if (row.pid !== null && row.pid !== undefined) rowsWithPid += 1;
    const procLower = row.process.toLowerCase();
    const processMatched =
      all || (pid !== null && processes.length === 0) || processes.some((needle) => procLower.includes(needle));
    const pidMatched = pid === null || row.pid === pid;
    if (!processMatched || !pidMatched) continue;

    targetWeight += row.weight;
    const key = makeHotspotKey(row);
    let entry = groups.get(key);
    if (!entry) {
      entry = {
        key,
        module: row.module || null,
        symbol: row.symbol || null,
        weight: 0,
        processes: new Set(),
      };
      groups.set(key, entry);
    }
    entry.weight += row.weight;
    if (row.process) entry.processes.add(row.process);
  }

  const allHotspots = [...groups.values()]
    .map((g) => ({
      key: g.key,
      module: g.module,
      symbol: g.symbol,
      processes: [...g.processes].sort(),
      weight: round(g.weight, 4),
      pctOfTarget: targetWeight > 0 ? round((g.weight / targetWeight) * 100, 3) : 0,
      pctOfTotal: totalWeight > 0 ? round((g.weight / totalWeight) * 100, 3) : 0,
    }))
    .sort((a, b) => (b.weight !== a.weight ? b.weight - a.weight : a.key.localeCompare(b.key)));

  return { totalWeight: round(totalWeight, 4), targetWeight: round(targetWeight, 4), rowsWithPid, allHotspots };
}

function parseStrictPid(raw) {
  if (typeof raw === 'number') {
    if (!Number.isSafeInteger(raw) || raw < 0) {
      throw new Error(`Invalid pid filter: ${raw}`);
    }
    return raw;
  }
  if (typeof raw === 'string') {
    const trimmed = raw.trim();
    if (!/^\d+$/.test(trimmed)) {
      throw new Error(`Invalid pid filter: ${raw}`);
    }
    const n = Number(trimmed);
    if (!Number.isSafeInteger(n) || n < 0) {
      throw new Error(`Invalid pid filter: ${raw}`);
    }
    return n;
  }
  throw new Error(`Invalid pid filter: ${raw}`);
}

export function summarizeXperf(rows, options = {}) {
  const top = Number.isFinite(options.top) && options.top > 0 ? Math.floor(options.top) : 20;
  const all = Boolean(options.all);
  const hasPid = options.pid !== null && options.pid !== undefined;
  const pid = hasPid ? parseStrictPid(options.pid) : null;
  const processes = all
    ? []
    : options.processes && options.processes.length > 0
      ? options.processes
      : hasPid
        ? []
        : DEFAULT_PROCESSES;

  const { totalWeight, targetWeight, rowsWithPid, allHotspots } = groupHotspots(rows, { all, processes, pid });
  const targetPctOfTotal = totalWeight > 0 ? round((targetWeight / totalWeight) * 100, 3) : 0;

  let filter;
  if (pid !== null) {
    filter = processes.length > 0 ? `${processes.join(', ')} (pid=${pid})` : `pid=${pid}`;
  } else {
    filter = all ? 'all' : processes;
  }

  const warning =
    pid !== null && rows.length > 0 && rowsWithPid === 0
      ? 'Input rows contain no PID values; --pid filter matched nothing.'
      : null;

  return {
    filter,
    pid,
    warning,
    rowCount: rows.length,
    totalWeight,
    targetWeight,
    targetPctOfTotal,
    uniqueHotspots: allHotspots.length,
    hotspots: allHotspots.slice(0, top),
    _allHotspots: allHotspots,
  };
}

export function compareXperf(baseline, candidate, options = {}) {
  const top = Number.isFinite(options.top) && options.top > 0 ? Math.floor(options.top) : 20;
  const baseList = baseline._allHotspots || baseline.hotspots || [];
  const candList = candidate._allHotspots || candidate.hotspots || [];

  const baseMap = new Map(baseList.map((h) => [h.key, h]));
  const candMap = new Map(candList.map((h) => [h.key, h]));
  const keys = new Set([...baseMap.keys(), ...candMap.keys()]);

  const changes = [];
  for (const key of keys) {
    const b = baseMap.get(key);
    const c = candMap.get(key);
    const baselineWeight = b ? b.weight : 0;
    const candidateWeight = c ? c.weight : 0;
    const deltaWeight = round(candidateWeight - baselineWeight, 4);
    const baselinePctOfTarget = b ? b.pctOfTarget : 0;
    const candidatePctOfTarget = c ? c.pctOfTarget : 0;
    const deltaTargetPctPoints = round(candidatePctOfTarget - baselinePctOfTarget, 3);
    const baselinePctOfTotal = b ? b.pctOfTotal : 0;
    const candidatePctOfTotal = c ? c.pctOfTotal : 0;
    const deltaTotalPctPoints = round(candidatePctOfTotal - baselinePctOfTotal, 3);

    changes.push({
      key,
      baselineWeight,
      candidateWeight,
      deltaWeight,
      baselinePctOfTarget,
      candidatePctOfTarget,
      deltaTargetPctPoints,
      baselinePctOfTotal,
      candidatePctOfTotal,
      deltaTotalPctPoints,
    });
  }

  changes.sort((a, b) => {
    const diff = Math.abs(b.deltaWeight) - Math.abs(a.deltaWeight);
    return diff !== 0 ? diff : a.key.localeCompare(b.key);
  });

  const deltaTargetWeight = round(candidate.targetWeight - baseline.targetWeight, 4);
  const deltaTargetPctOfTotal = round(candidate.targetPctOfTotal - baseline.targetPctOfTotal, 3);

  return {
    baselineTotalWeight: baseline.totalWeight,
    candidateTotalWeight: candidate.totalWeight,
    baselineTargetWeight: baseline.targetWeight,
    candidateTargetWeight: candidate.targetWeight,
    deltaTargetWeight,
    baselineTargetPctOfTotal: baseline.targetPctOfTotal,
    candidateTargetPctOfTotal: candidate.targetPctOfTotal,
    deltaTargetPctOfTotal,
    changes: changes.slice(0, top),
  };
}

function fmt(val, digits = 2) {
  return Number(val || 0).toFixed(digits);
}

function fmtSigned(val, digits = 2) {
  const n = Number(val || 0);
  return `${n > 0 ? '+' : ''}${n.toFixed(digits)}`;
}

export function formatXperfText(summary, label = '') {
  const header = label ? `ETW CPU Hotspots (${label})` : 'ETW CPU Hotspots';
  const filterDesc = Array.isArray(summary.filter) ? summary.filter.join(', ') : summary.filter;
  const lines = [
    header,
    `  Filter: ${filterDesc} | Target weight: ${fmt(summary.targetWeight)} / ${fmt(summary.totalWeight)} (${fmt(summary.targetPctOfTotal)}% of total CPU)`,
  ];
  if (summary.warning) {
    lines.push(`  Warning: ${summary.warning}`);
  }
  if (summary.hotspots.length === 0) {
    lines.push('  No matching hotspot rows found.');
    return lines.join('\n');
  }
  lines.push('  Rank  Target%   Total%    Weight  Hotspot');
  summary.hotspots.forEach((h, idx) => {
    const rank = String(idx + 1).padStart(4);
    const tPct = `${fmt(h.pctOfTarget)}%`.padStart(8);
    const allPct = `${fmt(h.pctOfTotal)}%`.padStart(8);
    const wt = fmt(h.weight, 1).padStart(9);
    lines.push(`  ${rank}  ${tPct}  ${allPct}  ${wt}  ${h.key}`);
  });
  return lines.join('\n');
}

export function formatXperfCompareText(diff, labels = {}) {
  const baseLabel = labels.baseline || 'baseline';
  const candLabel = labels.candidate || 'candidate';
  const lines = [
    `ETW CPU Hotspot Diff: ${baseLabel} -> ${candLabel}`,
    `  Target weight: ${fmt(diff.baselineTargetWeight)} -> ${fmt(diff.candidateTargetWeight)} (${fmtSigned(diff.deltaTargetWeight)})`,
    `  Target % of total CPU: ${fmt(diff.baselineTargetPctOfTotal)}% -> ${fmt(diff.candidateTargetPctOfTotal)}% (${fmtSigned(diff.deltaTargetPctOfTotal)} pp)`,
    '  DeltaWt   BaseWt   CandWt   DeltaTotalPP  Hotspot',
  ];
  for (const c of diff.changes) {
    lines.push(
      `  ${fmtSigned(c.deltaWeight, 1).padStart(7)}  ${fmt(c.baselineWeight, 1).padStart(7)}  ${fmt(c.candidateWeight, 1).padStart(7)}  ${fmtSigned(c.deltaTotalPctPoints, 2).padStart(12)}  ${c.key}`
    );
  }
  return lines.join('\n');
}

export function formatXperfCompareMarkdown(diff, labels = {}) {
  const baseLabel = labels.baseline || 'Baseline';
  const candLabel = labels.candidate || 'Candidate';
  const lines = [
    `## ETW CPU Hotspot Diff (${baseLabel} vs ${candLabel})`,
    '',
    `- **Target weight:** ${fmt(diff.baselineTargetWeight)} -> ${fmt(diff.candidateTargetWeight)} (${fmtSigned(diff.deltaTargetWeight)})`,
    `- **Target % of total CPU:** ${fmt(diff.baselineTargetPctOfTotal)}% -> ${fmt(diff.candidateTargetPctOfTotal)}% (${fmtSigned(diff.deltaTargetPctOfTotal)} pp)`,
    '',
    '| Hotspot | Base Wt | Cand Wt | Delta Wt | Delta Total CPU (pp) |',
    '| --- | ---: | ---: | ---: | ---: |',
  ];
  for (const c of diff.changes) {
    lines.push(
      `| \`${c.key}\` | ${fmt(c.baselineWeight, 1)} | ${fmt(c.candidateWeight, 1)} | ${fmtSigned(c.deltaWeight, 1)} | ${fmtSigned(c.deltaTotalPctPoints, 2)} |`
    );
  }
  return lines.join('\n') + '\n';
}

export function parseCliArgs(argv) {
  const opts = {
    mode: 'single',
    files: [],
    processes: [...DEFAULT_PROCESSES],
    pid: null,
    all: false,
    top: 20,
    json: false,
    mdOut: null,
    help: false,
  };
  let explicitProcess = false;

  for (let i = 0; i < argv.length; i += 1) {
    const arg = argv[i];
    if (arg === '--help' || arg === '-h') {
      opts.help = true;
    } else if (arg === '--json') {
      opts.json = true;
    } else if (arg === '--all') {
      opts.all = true;
    } else if (arg === '--compare') {
      opts.mode = 'compare';
    } else if (arg === '--process') {
      const next = argv[++i];
      if (!next) throw new Error('Missing value for --process');
      explicitProcess = true;
      opts.processes = next
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
    } else if (arg === '--pid') {
      const next = argv[++i];
      if (next === undefined || String(next).trim() === '') {
        throw new Error('Missing value for --pid');
      }
      if (!/^\d+$/.test(String(next).trim())) {
        throw new Error(`Invalid --pid value: ${next}`);
      }
      const n = Number(next);
      if (!Number.isSafeInteger(n) || n < 0) {
        throw new Error(`Invalid --pid value: ${next}`);
      }
      opts.pid = n;
    } else if (arg === '--top') {
      const next = argv[++i];
      if (next === undefined || String(next).trim() === '') {
        throw new Error('Missing value for --top');
      }
      const n = Number(next);
      if (!Number.isInteger(n) || n <= 0) throw new Error(`Invalid --top value: ${next}`);
      opts.top = n;
    } else if (arg === '--md-out') {
      const next = argv[++i];
      if (!next) throw new Error('Missing value for --md-out');
      opts.mdOut = next;
    } else if (arg.startsWith('--')) {
      throw new Error(`Unknown option: ${arg}`);
    } else {
      opts.files.push(arg);
    }
  }
  if (opts.pid !== null && !explicitProcess) {
    opts.processes = [];
  }
  return opts;
}

function stripInternal(summary) {
  const copy = { ...summary };
  delete copy._allHotspots;
  return copy;
}

function runCli(argv) {
  const opts = parseCliArgs(argv);
  if (opts.help) {
    console.log(
      [
        'Usage:',
        '  node tools/parse-xperf.mjs <profile.txt|csv> [--process nohitch-runtime,larp | --all] [--pid <num>] [--top 20] [--json]',
        '  node tools/parse-xperf.mjs --compare <a.txt> <b.txt> [--process nohitch-runtime,larp | --all] [--top 20] [--json] [--md-out <path>]',
      ].join('\n')
    );
    return;
  }

  if (opts.mode === 'compare') {
    if (opts.pid !== null) {
      throw new Error('--pid cannot be used with --compare (two captures have different PIDs; use --process or --all instead).');
    }
    if (opts.files.length !== 2) {
      throw new Error('--compare requires exactly 2 files: <a.txt> <b.txt>');
    }
    const [aFile, bFile] = opts.files;
    const base = summarizeXperf(parseXperfTable(readTextAutoEncoding(aFile)), opts);
    const cand = summarizeXperf(parseXperfTable(readTextAutoEncoding(bFile)), opts);
    const diff = compareXperf(base, cand, opts);
    const labels = { baseline: path.basename(aFile), candidate: path.basename(bFile) };
    if (opts.mdOut) {
      fs.mkdirSync(path.dirname(path.resolve(opts.mdOut)), { recursive: true });
      fs.writeFileSync(opts.mdOut, formatXperfCompareMarkdown(diff, labels), 'utf8');
    }
    if (opts.json) {
      console.log(JSON.stringify(diff, null, 2));
    } else {
      console.log(formatXperfCompareText(diff, labels));
    }
    return;
  }

  if (opts.files.length !== 1) {
    throw new Error('Provide exactly 1 profile file (or use --compare <a.txt> <b.txt>).');
  }
  const file = opts.files[0];
  const summary = summarizeXperf(parseXperfTable(readTextAutoEncoding(file)), opts);
  if (summary.warning) {
    console.error(`parse-xperf: warning: ${summary.warning}`);
  }
  if (opts.json) {
    console.log(JSON.stringify(stripInternal(summary), null, 2));
  } else {
    console.log(formatXperfText(summary, path.basename(file)));
  }
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  try {
    runCli(process.argv.slice(2));
  } catch (err) {
    console.error(`parse-xperf: ${err.message}`);
    process.exit(1);
  }
}
