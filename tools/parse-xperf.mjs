#!/usr/bin/env node
/**
 * parse-xperf.mjs: parses `xperf -a profile -detail` text tables and `wpaexporter`
 * CSV exports into Top-N CPU hotspot rankings and A/B profile diffs.
 *
 * Usage:
 *   node tools/parse-xperf.mjs <profile.txt|csv> [--process nohitch-runtime,larp | --all] [--top 20] [--json]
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

export function parseCsvLine(line) {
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
  };

  cells.forEach((raw, idx) => {
    const h = raw.toLowerCase().replace(/\s+/g, ' ').trim();
    if (cols.process === -1 && (h === 'process' || h.startsWith('process name'))) {
      cols.process = idx;
    } else if (cols.usagePct === -1 && (h.includes('%') || h.includes('usage'))) {
      cols.usagePct = idx;
    } else if (cols.weight === -1 && (h === 'weight' || h.startsWith('weight ') || h === 'samples' || h === 'count')) {
      cols.weight = idx;
    } else if (cols.module === -1 && (h === 'module' || h === 'module name')) {
      cols.module = idx;
    } else if (
      cols.symbol === -1 &&
      (h === 'function' || h === 'symbol' || h === 'function name' || h === 'symbol name' || h === 'stack')
    ) {
      cols.symbol = idx;
    }
  });

  if (cols.weight !== -1 && (cols.process !== -1 || cols.module !== -1)) {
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

    const cells = parseCsvLine(rawLine);
    if (!cols) {
      const detected = detectColumns(cells);
      if (detected) cols = detected;
      continue;
    }

    // Re-detect if a new section header appears in the same file
    const maybeHeader = detectColumns(cells);
    if (maybeHeader) {
      cols = maybeHeader;
      continue;
    }

    const rawProcess = cols.process !== -1 ? (cells[cols.process] || '').trim() : '';
    const processName = normalizeProcessName(rawProcess);
    if (processName.toLowerCase() === 'total' || processName.toLowerCase() === 'grand total') {
      continue;
    }

    const weight = parseNumber(cols.weight !== -1 ? cells[cols.weight] : '');
    if (!Number.isFinite(weight) || weight < 0) continue;

    const usagePct = cols.usagePct !== -1 ? parseNumber(cells[cols.usagePct]) : Number.NaN;
    const moduleName = cols.module !== -1 ? (cells[cols.module] || '').trim() : '';
    const symbol = cols.symbol !== -1 ? (cells[cols.symbol] || '').trim() : '';

    if (!processName && !moduleName && !symbol) continue;

    rows.push({
      rawProcess,
      process: processName,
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
  const processes = (options.processes && options.processes.length > 0 ? options.processes : DEFAULT_PROCESSES).map(
    (p) => p.toLowerCase().trim()
  );

  let totalWeight = 0;
  let targetWeight = 0;
  const groups = new Map();

  for (const row of rows) {
    totalWeight += row.weight;
    const procLower = row.process.toLowerCase();
    const matched = all || processes.some((needle) => procLower.includes(needle));
    if (!matched) continue;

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

  return { totalWeight: round(totalWeight, 4), targetWeight: round(targetWeight, 4), allHotspots };
}

export function summarizeXperf(rows, options = {}) {
  const top = Number.isFinite(options.top) && options.top > 0 ? Math.floor(options.top) : 20;
  const all = Boolean(options.all);
  const processes = all ? [] : options.processes && options.processes.length > 0 ? options.processes : DEFAULT_PROCESSES;

  const { totalWeight, targetWeight, allHotspots } = groupHotspots(rows, { all, processes });
  const targetPctOfTotal = totalWeight > 0 ? round((targetWeight / totalWeight) * 100, 3) : 0;

  return {
    filter: all ? 'all' : processes,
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
    all: false,
    top: 20,
    json: false,
    mdOut: null,
    help: false,
  };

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
      opts.processes = next
        .split(',')
        .map((s) => s.trim())
        .filter(Boolean);
    } else if (arg === '--top') {
      const next = argv[++i];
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
        '  node tools/parse-xperf.mjs <profile.txt|csv> [--process nohitch-runtime,larp | --all] [--top 20] [--json]',
        '  node tools/parse-xperf.mjs --compare <a.txt> <b.txt> [--process nohitch-runtime,larp | --all] [--top 20] [--json] [--md-out <path>]',
      ].join('\n')
    );
    return;
  }

  if (opts.mode === 'compare') {
    if (opts.files.length !== 2) {
      throw new Error('--compare requires exactly 2 files: <a.txt> <b.txt>');
    }
    const [aFile, bFile] = opts.files;
    const base = summarizeXperf(parseXperfTable(fs.readFileSync(aFile, 'utf8')), opts);
    const cand = summarizeXperf(parseXperfTable(fs.readFileSync(bFile, 'utf8')), opts);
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
  const summary = summarizeXperf(parseXperfTable(fs.readFileSync(file, 'utf8')), opts);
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
