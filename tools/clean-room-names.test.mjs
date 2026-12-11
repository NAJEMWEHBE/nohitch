// Clean-room guard: the title's own shader program names, executable addresses, engine struct
// names and reconstructed pass/helper symbols must not come back into the code, replacement
// shaders, Control Deck or docs (CONTRIBUTING.md "Clean-Room & Legal Boundary"; REVIEW.md rule 5).
// The names taken out are kept here only as salted case-insensitive hashes, so this file does not
// carry them: each identifier-like token of the scanned files is lowercased, hashed the same way
// and looked up. New names are caught by their shape (a stage prefix such as `CS_` before a
// capitalised word), and addresses, pass names, engine struct names and reconstructed `*_q`
// symbols by theirs across every non-hook file.
import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SALT = 'nohitch-clean-room-names-v1:';

// sha256(SALT + name.toLowerCase()), first 16 hex digits, of every specific title program/pass
// name removed (generic unprefixed dictionary words are excluded; their stage-prefixed forms stay).
const DENIED = new Set([
  '000d15b732fc5579', '00e43f6b945ea18e', '00f9c54e07ecbdb5', '02ee4a399dde3ced', '046bde92df585a55', '04de91376a568532',
  '0549ba775ea485a7', '05ce43995e7d5b2a', '0847a43d5a2e579f', '0b20fbbf2972aedf', '0cb57f752b69fb25', '0dbf37e76a613926',
  '0e4cda1e8143c9d5', '100272a11d57b241', '1187f9d665f41594', '1402f61fd84f39d0', '15c2563beabada9f', '18ecd98ce4599e4f',
  '191128694becadb1', '19d7a76fcce800c3', '1a4eff775c8ba8d7', '1a9582d7e7282617', '1b22a805ad61adad', '1c1b9c8e9a0342b1',
  '1ca5acd0bbbb7683', '1ce1ae6ce7e4539e', '1cec3728a1fb524e', '1fc0d66400e3dab8', '2160bba8bd2f9c10', '2246b923d0be7575',
  '23c9fc5250ffc799', '24b51de010702f7f', '255c228b9da82c94', '275a772be902f9a3', '29a944cdf8101601', '2a8b5f6796a3667b',
  '2a8e6ce7a26a7f75', '2bb33cc5160a79d1', '2e9c84c88584daa5', '2f914b83340cac3f', '2fcc4a668b598218', '3196d99048e409ec',
  '31d4355a963e58ef', '323396a8a9b32e7a', '330fcb64bbc4c178', '3376098db13bd7ba', '33a704bd481d2675', '3673eb0eba6b1092',
  '38f11d0ed5027c61', '3b6279e821dae58c', '3c785a3639724c1c', '3cd1cdac10e95cda', '3cfab8babd694115', '3ef96ca81b558e08',
  '3f420df8009feaba', '4199fe25dd003ac6', '43109e6ef558964a', '44175601947ce876', '448f42a1e9586b25', '456673831264dc97',
  '45cb88efad039deb', '46127b44c3627ce0', '4715e99a14fb1383', '477c0f75cf4a0762', '490a125997e3518c', '4a4bc6c0e2d5385e',
  '4a5b1ebbad1be81e', '4ac1dcc29e8f59db', '4c45fb225aae790e', '4e0c57ea3e57e326', '4e13964e1cdbd386', '5166adcbc4d508ca',
  '51d0e8cd583178c9', '51fd79017cbbc10a', '5214850bc4cd1b2e', '53c9ff6fdf74bb8c', '554cdc81b7f61f93', '558144d4f53735df',
  '571ceb9ee5c7b33d', '578ba9797b8af2d6', '5cf94964b85f2e91', '5e55ca2d189cf223', '5e8f9bef050df620', '6189e151ff47e542',
  '6356ee4ada2fcc33', '63e859ef06affccc', '64c810819d596b78', '6626be200c9376f2', '664f4e24c227b00d', '6774571ba98dbada',
  '67b72b866250eb1d', '67c459905acaca3d', '684e298e4778a9d6', '68b332fc3d567255', '6a57984cd1f0f1e3', '6db07a48bd44dc19',
  '6fdb50702e6827fa', '7028e5c16a4e55a9', '70a4afa38d786ca7', '70af71c94e7ca18d', '717f8122d2344b5a', '72a0f9bdb81a086d',
  '73002d3fcbadbd43', '743ba9e4534449ab', '74507ef908b9fc5e', '746c01b3bba70236', '75891abb1202149b', '77b22e9ff7430ed6',
  '787730205df3e572', '797542485cab40b7', '7a680ea855cd366b', '7c626aa6f799c2f1', '7d7522c1d5324612', '7e2328aa57909f05',
  '7edaee8f2ebb6943', '801443d5ccfe2b77', '80f8ae088a27c60e', '832629aaeb22cf59', '835741477350e168', '877f0d7be77a010e',
  '8956daeeb46e9bcd', '89dd9c5ba8fdbaa6', '8afbb13b03688daf', '8b8a040999ea15b8', '8b909ea15c79bab7', '8bb17fe51713d9d8',
  '8bb9cba7bf8721ab', '8cd1cfaee1a7e257', '90c5b9b4ab1a7ab3', '923928e04e097e88', '93225b7d4e513ac7', '9392c05aa255accb',
  '93a25dde8ea12209', '9520804ae1bcc948', '963892dfb7e9e45f', '97dd534aea299360', '980a99b0adf9d3a5', '9948f99512765f07',
  '9a0c25d38fbeb458', '9a427c9771742d52', '9aedd7715a85fb5e', '9cb55142f7c7909d', '9cce109bda04beaf', '9e55ff0af7986126',
  '9ec4c8cdc57f5360', 'a05c3101083e8a39', 'a0d15aeed6599b7c', 'a2d8d0c85d1fcff7', 'a40e24a465286076', 'a4155bd13a53e413',
  'a4e76ba403b5d7b1', 'a5726806577c7c68', 'a577e755eb6536af', 'a6514d4f286fc6b5', 'a6cc49ee8866e4b8', 'a83c381caa5cdbd7',
  'a87e437212172d62', 'a8fac831eeef4238', 'a969bafc91d4781c', 'a98461eac02a2e41', 'a9bcafc2922f94fb', 'aaea67e1aa8088ec',
  'aaf54a4b9e884d55', 'ac81e410102f4482', 'acc790537c11a06a', 'af66b56d85c8af94', 'b15902ef7f80f9fb', 'b179612da25cd4ab',
  'b325d3c5c73f4a53', 'b413a922ef3623f5', 'b589ab79368829ea', 'b5db4a1171244345', 'b6ea27cdb0762520', 'b7a96bea68e58dd3',
  'b80baaaac302aa0f', 'b883a7c1b32e79ea', 'b9912b58f41f9d63', 'ba3d6a42c6574a02', 'bc69895929d95d1d', 'bc9c5f09536f5fee',
  'bdde44433f4f14c8', 'be03297a1a6123b1', 'befc6ddaa6ff591e', 'c068c3c78466b2fc', 'c1743146d2ecdc6b', 'c1bcff3e11e009df',
  'c29385999c28dc39', 'c2ea9d12dfc1c9c8', 'c318d37ac407322b', 'c347dd7ddaab90a4', 'c54f556435dc3c2f', 'c5783b81d1155f44',
  'c73bbce08ab13a75', 'c80974777b1a762c', 'c868df23260fc6c2', 'c8c053510efb710f', 'c94defef4146f561', 'cab9564aa5a2895d',
  'cbda6529936c2e2a', 'cbde1d96387ceefc', 'cc04fc61a8e137f6', 'cdf79e6284dcd088', 'ce7f7dd6499ca2d5', 'cf6759a97e96690b',
  'cfc963dd4bd2e388', 'd39ff426de959448', 'd46ad332a35b95c7', 'd4c248c0559cb4c8', 'd52ef87766d341b5', 'd636d071af54711e',
  'd66a6af986e2aada', 'd6bed3fc3ccab90c', 'd7c55551385d8c93', 'd93363e5c9554c00', 'db8dfaa2e35346be', 'dbbce8e206610efd',
  'dcd980ca3fe80d7b', 'dd39d78b5ffbe1b4', 'dde5a2c6de884161', 'de1dbae4d185320d', 'de5fc8d4b80bce27', 'e01e2bd18d9565ef',
  'e110cd4cda5b9a64', 'e1261e6226b840b0', 'e32bc55e8e6579b8', 'e3441cc3e21dcdba', 'e42482a46900f378', 'e493b679f7b88752',
  'e652b3b2299a8d13', 'e78949d9d573f2e4', 'eb44ae5d763e447d', 'edd5b15059f6638b', 'ef64e400f2d6fbac', 'f093c8430685fe64',
  'f1bb1e695b3d2bd9', 'f1cb4c47b5d4217c', 'f2421ef6c0daa6fc', 'f2f2e62261bcdb36', 'f5feed3c5efa878b', 'f67d45b1078bf92e',
  'f75b8c5d05b19cb6', 'f88e9162f3f6ad3e', 'fab957be6c71e51f', 'fb89559d9a045c2e', 'fbe9f320ccda7f10', 'fd31cc653d69a94a',
  'fdd8ffa41b498937', 'fef286683821154e',
]);

const hashes = new Map();
export const hashOf = (token) => {
  const key = token.toLowerCase();
  let h = hashes.get(key);
  if (h === undefined) {
    h = crypto.createHash('sha256').update(SALT + key).digest('hex').slice(0, 16);
    hashes.set(key, h);
  }
  return h;
};

// A stage prefix (optionally after a lower-case family word) before a capitalised word: the
// shape of the title's program names. Upper-case constants (`PS_INPUTS`, `CS_THREADS`),
// lower-case names (`MS_per_frame`, `CS_main`), and common non-shader tokens (`VS_Code`,
// `DS_Store`) do not match.
export const PROGRAM_SHAPE =
  /(?<![A-Za-z0-9_])(?!(?:VS_Code|DS_Store)\b)(?:[a-z]+_)?(?:CS|PS|VS|GS|HS|DS|MS)_[A-Z][a-z]/;

// The title executable's addresses (image base 0x140000000): 0x14..., zero-padded 0x000000014...,
// underscored hex forms, bare 9-hex-digit 14... containing a hex letter, and sub_14....
// Shorter offsets (0x14c, 0x1400), 16-hex-digit shader/FNV hashes, and 9-digit decimals do not.
// The default x64 image base itself (0x140000000, any padding or underscores) is a generic PE
// constant every 64-bit Windows program shares, not one of the title's addresses.
export const ADDRESS_SHAPE =
  /(?<![A-Za-z0-9_])(?:0[xX](?!(?:0+_?)*1_?4(?:_?0){7}(?![0-9A-Fa-f_]))(?:0+_?)*1_?4(?:_?[0-9A-Fa-f]){7}|sub_14[0-9A-Fa-f]{7}|(?=[0-9A-Fa-f]{9}(?![0-9A-Fa-f_]))14(?=[0-9]*[A-Fa-f])[0-9A-Fa-f]{7})(?![0-9A-Fa-f_])/;

// Reconstructed render-pass function names ending in `_q`. Removed non-`_q` pass names are
// covered by `DENIED` (case-insensitive), so ordinary snake_case (`pass_state_left`,
// `pass_frame_data`) does not match.
export const PASS_SHAPE = /\bpass_[a-z0-9_]+_q\b/i;

// Engine struct names and reconstructed `*_q` helper/global symbols in non-hook code.
export const RAGE_STRUCT_SHAPE = /\brage_[a-z0-9_]+\b/i;
export const RECONSTRUCTED_Q_SHAPE = /\b(?:g_mem|g_frame|gctx|gbuf|xmem|tex|desc|pass)_[a-z0-9_]+_q\b/i;

// Hook-side exclusions left for the owner's decision (RVAs, hook tables, and hook tracing strings):
// - Hook crates/apps omitted from the address/struct/symbol-shape scan:
export const HOOK_EXCLUDED_DIRS = [
  'apps/larp',
  'crates/larp-game',
];
// - Specific hook-coupled files inside `crates/larp-gpu` and `crates/larp-hle` omitted from that scan:
export const HOOK_EXCLUDED_GPU_FILES = new Set([
  'crates/larp-gpu/src/bufobj.rs',
  'crates/larp-gpu/src/wcheap.rs',
]);
export const HOOK_EXCLUDED_HLE_FILES = new Set([
  'crates/larp-hle/src/mouselook.rs',
  'crates/larp-hle/src/rainrange.rs',
]);
// - Crates with no hooks at all, scanned whole:
export const PLAIN_CRATES = [
  'larp-core',
  'larp-formats',
  'larp-loader',
  'larp-pe',
  'larp-pipeline',
  'larp-tracy',
];

function walk(dir, exts, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.name === 'target' || entry.name === 'node_modules' || entry.name.startsWith('.')) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) walk(full, exts, out);
    else if (exts.some((e) => entry.name.endsWith(e))) out.push(full);
  }
  return out;
}

export function deniedTokens(text, denied = DENIED) {
  const found = [];
  text.split(/\r?\n/).forEach((line, i) => {
    for (const m of line.matchAll(/[A-Za-z0-9_]+/g)) {
      if (denied.has(hashOf(m[0]))) found.push(i + 1);
    }
  });
  return found;
}

export function shapeLines(text, shape) {
  const found = [];
  text.split(/\r?\n/).forEach((line, i) => {
    if (shape.test(line)) found.push(i + 1);
  });
  return found;
}

const rel = (f) => path.relative(ROOT, f).replace(/\\/g, '/');

const DOCS_AND_UI = [
  ...walk(path.join(ROOT, 'docs'), ['.md', '.json', '.html', '.txt']),
  ...walk(path.join(ROOT, 'site'), ['.html', '.js', '.mjs', '.css', '.md']),
  ...walk(path.join(ROOT, 'app', 'src'), ['.ts', '.tsx', '.js', '.jsx', '.mjs', '.css', '.json', '.html', '.md']),
  ...['README.md', 'COMPATIBILITY.md', 'CHANGELOG.md']
    .map((f) => path.join(ROOT, f))
    .filter((f) => fs.existsSync(f)),
];

const ALL_SCANNED = [
  ...['crates', 'apps', 'shaders'].flatMap((d) => walk(path.join(ROOT, d), ['.rs', '.hlsl', '.hlsli', '.md'])),
  ...DOCS_AND_UI,
];

const NON_HOOK_CLEAN = [
  ...walk(path.join(ROOT, 'shaders'), ['.hlsl', '.hlsli', '.md']),
  ...walk(path.join(ROOT, 'crates', 'larp-shader'), ['.rs']),
  ...walk(path.join(ROOT, 'crates', 'larp-gpu'), ['.rs', '.hlsl', '.h']).filter(
    (f) => !HOOK_EXCLUDED_GPU_FILES.has(rel(f))
  ),
  ...walk(path.join(ROOT, 'crates', 'larp-hle'), ['.rs']).filter((f) => !HOOK_EXCLUDED_HLE_FILES.has(rel(f))),
  ...PLAIN_CRATES.flatMap((c) => walk(path.join(ROOT, 'crates', c), ['.rs'])),
  ...DOCS_AND_UI,
];

test('the deny list is loaded and the scan sees code, larp-gpu, docs, site and app/src', () => {
  assert.ok(DENIED.size > 200, `only ${DENIED.size} hashes`);
  assert.ok(ALL_SCANNED.length > 200, `only ${ALL_SCANNED.length} files scanned`);
  assert.ok(ALL_SCANNED.some((f) => rel(f) === 'crates/larp-gpu/src/indirect.rs'));
  assert.ok(ALL_SCANNED.some((f) => rel(f).startsWith('shaders/replace/')));
  assert.ok(ALL_SCANNED.some((f) => rel(f) === 'README.md'));
  assert.ok(ALL_SCANNED.some((f) => rel(f) === 'COMPATIBILITY.md'));
  assert.ok(ALL_SCANNED.some((f) => rel(f) === 'CHANGELOG.md'));
  assert.ok(ALL_SCANNED.some((f) => rel(f).startsWith('docs/')));
  assert.ok(ALL_SCANNED.some((f) => rel(f).startsWith('site/')));
  assert.ok(ALL_SCANNED.some((f) => rel(f).startsWith('app/src/')));

  // Non-hook clean scope includes larp-gpu files outside the explicit hook exclusions.
  assert.ok(NON_HOOK_CLEAN.some((f) => rel(f) === 'crates/larp-gpu/src/barriers.rs'));
  assert.ok(NON_HOOK_CLEAN.some((f) => rel(f) === 'crates/larp-gpu/src/texevents.rs'));
  assert.ok(NON_HOOK_CLEAN.some((f) => rel(f) === 'crates/larp-hle/src/modules/dstorage.rs'));
  for (const c of PLAIN_CRATES) {
    assert.ok(NON_HOOK_CLEAN.some((f) => rel(f).startsWith(`crates/${c}/`)), `crates/${c} must be scanned`);
  }
  for (const excluded of [...HOOK_EXCLUDED_GPU_FILES, ...HOOK_EXCLUDED_HLE_FILES]) {
    assert.ok(!NON_HOOK_CLEAN.some((f) => rel(f) === excluded), `${excluded} must stay excluded`);
  }
  for (const dir of HOOK_EXCLUDED_DIRS) {
    assert.ok(!NON_HOOK_CLEAN.some((f) => rel(f).startsWith(`${dir}/`)), `${dir} must stay excluded`);
  }
});

test('no removed program or pass name is back in the code, shaders, docs, site or app/src', () => {
  const bad = [];
  for (const f of ALL_SCANNED) {
    for (const line of deniedTokens(fs.readFileSync(f, 'utf8'))) bad.push(`${rel(f)}:${line}`);
  }
  assert.deepEqual(bad, [], 'a denied title name (by salted case-insensitive hash) at: ' + bad.join(', '));
});

test('no program-name shape in code, shaders, docs, site or app/src', () => {
  const bad = [];
  for (const f of ALL_SCANNED) {
    for (const line of shapeLines(fs.readFileSync(f, 'utf8'), PROGRAM_SHAPE)) bad.push(`${rel(f)}:${line}`);
  }
  assert.deepEqual(bad, [], 'a stage-prefixed program name at: ' + bad.join(', '));
});

test('no title executable address, pass name, engine struct or *_q symbol outside excluded hook files', () => {
  const bad = [];
  for (const f of NON_HOOK_CLEAN) {
    const text = fs.readFileSync(f, 'utf8');
    for (const line of shapeLines(text, ADDRESS_SHAPE)) bad.push(`${rel(f)}:${line} (address)`);
    for (const line of shapeLines(text, PASS_SHAPE)) bad.push(`${rel(f)}:${line} (pass name)`);
    for (const line of shapeLines(text, RAGE_STRUCT_SHAPE)) bad.push(`${rel(f)}:${line} (engine struct)`);
    for (const line of shapeLines(text, RECONSTRUCTED_Q_SHAPE)) bad.push(`${rel(f)}:${line} (*_q symbol)`);
  }
  assert.deepEqual(bad, [], bad.join(', '));
});

test('known-bad and must-pass controls: case-insensitive deny list, narrowed shapes and address variants', () => {
  // Case-insensitive deny matching on a made-up name (not the title's).
  const madeUp = 'ZzMadeUpProgram_Variant2';
  const denied = new Set([hashOf(madeUp)]);
  assert.deepEqual(deniedTokens(`fine\n// the ${madeUp} pass\n`, denied), [2]);
  assert.deepEqual(deniedTokens(`// ${madeUp.toLowerCase()} matches too\n`, denied), [1]);
  assert.deepEqual(deniedTokens(`// ${madeUp.toUpperCase()} matches too\n`, denied), [1]);

  // Generic unprefixed dictionary words must NOT be denied.
  const genericWords = [
    'BoundsCheck',
    'DrawBatch',
    'MergeQuads',
    'BeginUpdate',
    'CollectTriangles',
    'ComputeTimestep',
    'SpatialFilter',
    'FarScatter',
    'TerrainTransform',
    'SortRayTiles',
    'LightMapPropagate',
    'GenBlurArgs',
  ];
  assert.deepEqual(deniedTokens(genericWords.join(' ') + '\n' + genericWords.join(' ').toLowerCase()), []);

  // PROGRAM_SHAPE: must match stage-prefixed PascalCase names, must pass controls.
  assert.ok(PROGRAM_SHAPE.test('// CS_MadeUpPass reads it'));
  assert.ok(PROGRAM_SHAPE.test('// zz_CS_MadeUp_Thing'));
  assert.ok(!PROGRAM_SHAPE.test('const PS_INPUTS: usize = 0x24; const CS_THREADS: usize = 0x28;'));
  assert.ok(!PROGRAM_SHAPE.test('/// The title\'s name of a shader (`PS_<name>_<hash>_Wrapped`)'));
  assert.ok(!PROGRAM_SHAPE.test('let MS_per_frame = 16.67;'));
  assert.ok(!PROGRAM_SHAPE.test('void CS_main() {}'));
  assert.ok(!PROGRAM_SHAPE.test('// edited in VS_Code'));
  assert.ok(!PROGRAM_SHAPE.test('// skip .DS_Store and DS_Store'));

  // ADDRESS_SHAPE: standard, zero-padded, underscored hex, bare 9-hex, and sub_14...,
  // without false-positiving on short offsets, 16-hex hashes or 9-digit decimals.
  assert.ok(ADDRESS_SHAPE.test('// (0x1400ABCDE)'));
  assert.ok(ADDRESS_SHAPE.test('// 0x00000001440ABCDE'));
  assert.ok(ADDRESS_SHAPE.test('// 0x0000_0001_440A_BCDE'));
  assert.ok(ADDRESS_SHAPE.test('// 0x1_440A_BCDE'));
  assert.ok(ADDRESS_SHAPE.test('// 0x1440_ABCDE'));
  assert.ok(ADDRESS_SHAPE.test('// sub_1400ABCDE'));
  assert.ok(ADDRESS_SHAPE.test('// 1400ABCDE'));
  assert.ok(!ADDRESS_SHAPE.test('0x14c, 0x1400'));
  assert.ok(!ADDRESS_SHAPE.test('0x140000000000abcd'));
  assert.ok(!ADDRESS_SHAPE.test('0x0a0b_c0d0_e014_f00d'));
  assert.ok(!ADDRESS_SHAPE.test('140000000'));
  // The default x64 image base is a generic PE constant, not a title address.
  assert.ok(!ADDRESS_SHAPE.test('image_base: 0x1_4000_0000,'));
  assert.ok(!ADDRESS_SHAPE.test('const BASE: u64 = 0x140000000;'));
  assert.ok(!ADDRESS_SHAPE.test('0x0000000140000000'));
  assert.ok(ADDRESS_SHAPE.test('0x140000010'));
  assert.ok(ADDRESS_SHAPE.test('0x1_4000_0001'));

  // PASS_SHAPE: matches reconstructed `pass_*_q`, ignores ordinary snake_case.
  assert.ok(PASS_SHAPE.test('// (pass_made_up_q dispatches it)'));
  assert.ok(!PASS_SHAPE.test('if list.pass_state_left() {}'));
  assert.ok(!PASS_SHAPE.test('let pass_frame_data = 0;'));

  // Engine struct & reconstructed `*_q` shapes.
  assert.ok(RAGE_STRUCT_SHAPE.test('// rage_fake_struct'));
  assert.ok(!RAGE_STRUCT_SHAPE.test('storage_buffer average_ms'));
  assert.ok(RECONSTRUCTED_Q_SHAPE.test('// tex_fake_helper_q'));
  assert.ok(!RECONSTRUCTED_Q_SHAPE.test('let signed_q = 0;'));
});
