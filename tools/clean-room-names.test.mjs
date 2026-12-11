// Clean-room guard: the title's own shader program names and executable addresses must not come
// back into the code, the replacement shaders or their comments (CONTRIBUTING.md "Clean-Room &
// Legal Boundary"; REVIEW.md rule 5). The names taken out are kept here only as salted hashes, so
// this file does not carry them: each identifier-like token of the scanned files is hashed the
// same way and looked up. New names are caught by their shape (a stage prefix such as `CS_`
// before a capitalised word), and addresses and pass names by theirs.
import test from 'node:test';
import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const SALT = 'nohitch-clean-room-names-v1:';

// sha256(SALT + name), first 16 hex digits, of every program name removed.
const DENIED = new Set([
  '0083c41835e7cd97', '02631c0d83b0a547', '03bb514e2f95d158', '03df37f48043a91e', '051b9e94016f1582', '05a34ddc6610c3ee',
  '095d62ba95eb6714', '0a2b43192aef192e', '0abeef0ed9a99408', '0ac6c598cda9f716', '0d29a940df51f59f', '0ef80aeea3594352',
  '1066c38b396c572a', '10c34e6fe11c7adc', '1115452020c8b094', '111a1de3888a7afe', '11cfa641784c3c77', '11e696d11f505311',
  '121848536c655ea1', '139bd164a6fc16d4', '149eaf344c0be769', '151041fc458804cc', '1602d081caf49d4a', '171d9128b34875b5',
  '1766f43a7c661e27', '17eb151d30cd5f83', '1937452632a07e46', '193fc00bfb17d0cd', '19ac2000aeaea071', '1e38e3938efd35d2',
  '1e8e1b8bc694f9b0', '1eec8701ebf6fb13', '1fb8ede479586595', '202b97a9c27d7238', '2147cea79e012b42', '221a1d0d68cc1119',
  '23e37d3c6d17c34d', '240967d3bc6e3889', '248546eff9ef0725', '252adc31dd59b3f3', '26d758265f28dd30', '26dbe797c770dc24',
  '289cfb589d268fca', '296114aeedf64291', '2a2f1dbc472b5cf9', '2a683c93b8c9ffaa', '2a869971771f9e10', '2adb68efe02b81c7',
  '2b5eaff8f4542806', '2c4bb603df3e7bb8', '2ca5f58e25a2e819', '2d28e480bc7f76e3', '2d6eb4f88f8492b9', '2e4820d5a6a02c13',
  '2e4b8b2605111950', '2ee108d1336e92c9', '2ef3ecb8b3920e82', '2f041f3c9624b092', '2f4c2c63f90361b6', '321a067953f74f3c',
  '322dcd5403cb33d8', '33b56bc96df6cffc', '35eb463164035aa2', '3606ddc7ef77c387', '36166e0519894b8a', '37260ced7302c97a',
  '373951c343481563', '3862a0191545ace0', '38a7693e67685f54', '394a8a6fa8ec34b5', '39cca089efa1dac2', '39db6c1696ed7d32',
  '3a2a508992d61f44', '3c81f9f13e71dff6', '3dc217af429d044c', '3e5c55c33150b59a', '3e703b920d413d94', '3f0de16aee184df7',
  '40e1e5ebcb1228b2', '41aff1ca2d4c9245', '4265d188c830d36d', '442b4cf9e9c4ed08', '478e390d9088bd76', '47e59a5d0456f5ca',
  '48bbb1efd1036452', '49d89c4def57dbfe', '4a4e57ed2e85dd3c', '4a7696521f270138', '4a7d32f09637a338', '4af9f5771b6149ec',
  '4ca083a53381d5e3', '4d6c896d0a22d641', '4dcaef804b2b1476', '4e9fe63282b18335', '517fefc8327d778a', '55597f5608e27708',
  '5593a7bb89469ca5', '55a9dbf4df528493', '5669aebb95b3a437', '571ceb9ee5c7b33d', '59568b6708ca665d', '59983945183ae3be',
  '5a586c7f0d950bd0', '5c7a4d9fbe4f36da', '5ccbf9bc2f6ae06d', '5cd054f493143da7', '5ce04f028203a409', '5cf0616b104ac960',
  '5da06e0f1693ed9b', '5dc03c0542eca00f', '5e633f3bf62dab4d', '5f43403a193f56d5', '6166c67e61e9dd1f', '61686b5238ddd649',
  '618f4c121abe1d54', '6237e16c1b36a2bd', '62cbaa137b271607', '63742d6d752072b0', '644f33b250755f74', '64729f1a9a60d15e',
  '64933a372dc34ca2', '65f70f945f2d4906', '6695c6ea1ff713bd', '676529ff43b6be2e', '680cd959e80d4657', '688aa6fd5bb7a9b2',
  '6a08cd8beeee3724', '6a723304f6bf6f87', '6aa8fbfa03d17168', '707d4d846c3900fd', '7081c82eba2256b2', '7163ad3c9711d3af',
  '738012658ff23257', '74b988486e8e2e2a', '74fad4b81cd529b3', '75c2c3ff73c64ed0', '75d42f3408714c09', '7681d110fb4df271',
  '775abb60038da97e', '775cd0f9e5b46b97', '77fc1396ec6f55a6', '7801e97de4294472', '7a4ad247b28acb1b', '7c53345476e819d7',
  '7dcbe9dc9c9274f1', '7dd72d7e23f914f3', '7df64289e71bafbe', '7e2f46e58a6988b6', '7e5d4f225c11d697', '7ee9f4ac813e7f14',
  '7ef90b4ed65e7bd5', '7f7f9fed1581192a', '808d8d3b795f1623', '80ead42d7c15c025', '811c1eb5868615c5', '8273e1fcd2c46b08',
  '828505b6792616fa', '84c9309e107b9388', '84faa62c4bfdd6d5', '8632c65ebfc8728b', '864d52cef0c4f91d', '867ab66fe05b3573',
  '873d1cb05fb94288', '87bf16c557d8ea13', '883ad6a5abc87d33', '884550141c20890c', '8bb1f78ab2dab9ce', '8bb9cba7bf8721ab',
  '8cc2d36c495e6f90', '8db2f9cad3820958', '8e92041f000948bf', '8fa727c587ef0db5', '90a6d8260eee98c7', '91ae0faa31b15959',
  '9522b0fda60388b8', '95553fc1ad2f36e0', '96d7d9f4e3f7bee8', '97930fef79f0fb11', '97cec098560d8d29', '9819f4f99c327316',
  '992881592a7e976e', '99586e49b3d087ed', '9982698f30fb3e16', '9b479407b86c893f', '9c99c370447a3cc5', '9d8e7b122b28e895',
  '9f4400543c69a5f1', '9fa0143c3fd08257', 'a07624d16e07dafd', 'a0e6af4a43455e85', 'a183f1de9b0f6417', 'a2840aaa4e2eb56a',
  'a3a4bf123363d202', 'a43333e5e0215ea5', 'a4593eb0a7a05701', 'a4b07dcc7c09b9c4', 'a4f774c842941730', 'a5108412d9e18528',
  'a55d6b00a6684ba9', 'a6e4218d3e553a07', 'a6eec3562dfe39da', 'a719b1b44efce394', 'a7ee96986be941e2', 'a7f6d71379afb1ae',
  'a995e129decad923', 'ab2fad6a69923915', 'ab9433bef7dfc07b', 'adb03c3c6b148fc0', 'adf4a150242f78fa', 'ae3cd10ab01541c6',
  'ae54c6bd7810dec9', 'af6b88101bab9a20', 'af7f0abe4dfb3631', 'af92b3f6a2d0cd6b', 'b18b6429b8bf74af', 'b25b039289e019bc',
  'b29373b3407f12c9', 'b2fa08a8f4365c77', 'b31199d7806146f8', 'b3e269517e2a9229', 'b5282f63e6ba82d4', 'b5b1e5ee4bb8cae4',
  'b5c29cb5f604410b', 'b5f7889933b43132', 'b644755abab868db', 'b72db70b97922cfa', 'b7ad1b4adb3521d8', 'bacd42541b86d3b5',
  'bbd3e8a0e12a223f', 'bd0dbe39c89cd746', 'be27690b7ee06ebc', 'bfd1de461a00a659', 'c072c51b32d6d27c', 'c10b6999f348e351',
  'c2ba9c4773b6c117', 'c4a63314680ea5a4', 'c52b5c8f71a21047', 'c695422d51ee3caf', 'c8a1a80e5c23d3bc', 'c90de1f6e6dc26b9',
  'cb564f46d1557c2f', 'cb9f6eb38fd6e29a', 'cbc8bf988233005c', 'ccd16624e29f15cb', 'cd216d4c0f6447af', 'cebfb8d723828278',
  'cfba8b7c159cfe71', 'd0268946f527dd47', 'd16d1dc56607e92c', 'd2fc4dbb19bd5c8e', 'd3328879fff5efcb', 'd402a961c8a1c30d',
  'd464fb8529208f9f', 'd4dc8a7152a8d3ff', 'd5e66bb2ddb69637', 'd88156769a4d7a34', 'dcab9e9a3707253c', 'dd200e896adbee8a',
  'dd5411092d695040', 'dd5aad40d12fc5b6', 'dd9269bfe6517513', 'dfa754a19306855d', 'dfe046afd884da32', 'e1066f756ddaf2d8',
  'e1ce4d0b67703cb3', 'e1e75e957d4e0696', 'e22f12204d4ef8e3', 'e25d7b9f619b485c', 'e4b36408b21dafdb', 'e4fd75bd2b32ffaa',
  'e513a862225d48b2', 'e54cd4e9668739b4', 'e5a88a632a3cd1ad', 'e5d9177938388101', 'e81e8e1d330c7a8a', 'e8d0b79b25d59990',
  'e9d1b7d4e60a968e', 'ea587c696578bff1', 'ea5a800f1b6f8031', 'eb421a822bbb2807', 'f0389c5cd7101c45', 'f14c97f68e8d54fd',
  'f274db01da3d7057', 'f319505d39856a32', 'f471408a5dadb6f3', 'f53986a2ec4a4458', 'f53b2eea44ad33c9', 'f65731886b22192f',
  'f65a10602758d149', 'f93a6ee2a4b6e3ed', 'f93e00f9c9514c8c', 'f947f0d091d87767', 'f95a30129aa98818', 'f969896965637374',
  'fa07d43a34cb026e', 'fa0aafcb4491d2f1', 'fab4a5368b9c3892', 'fb2211f521a96ce3', 'fbe3a29a8a484b7f', 'fcc009163512ca44',
  'fd8010f3afb58e6d', 'ffe9e63476f027b4',
]);

const hashes = new Map();
const hashOf = (token) => {
  let h = hashes.get(token);
  if (h === undefined) {
    h = crypto.createHash('sha256').update(SALT + token).digest('hex').slice(0, 16);
    hashes.set(token, h);
  }
  return h;
};

// A stage prefix (optionally after a lower-case family word) before a capitalised word: the
// shape of the title's program names. Our own constants (`PS_INPUTS`, `CS_THREADS`,
// `GS_ALLOC_REQ`) are upper case after the prefix and do not match.
const PROGRAM_SHAPE = /(?<![A-Za-z0-9])(?:[A-Za-z]+_)?(?:CS|PS|VS|GS|HS|DS|MS)_[A-Za-z][a-z]/;
// The title executable's addresses (image base 0x140000000) and its render-pass function names.
const ADDRESS_SHAPE = /\b0x14[0-9A-Fa-f]{7}\b/;
const PASS_SHAPE = /\bpass_[a-z0-9]+_[a-z0-9_]+/;

function walk(dir, exts, out = []) {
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

function shapeLines(text, shape) {
  const found = [];
  text.split(/\r?\n/).forEach((line, i) => {
    if (shape.test(line)) found.push(i + 1);
  });
  return found;
}

const rel = (f) => path.relative(ROOT, f).replace(/\\/g, '/');
const CODE = ['crates', 'apps', 'shaders'].flatMap((d) => walk(path.join(ROOT, d), ['.rs', '.hlsl', '.hlsli', '.md']));
const SHADER_SIDE = [
  ...walk(path.join(ROOT, 'shaders'), ['.hlsl', '.hlsli', '.md']),
  ...walk(path.join(ROOT, 'crates', 'larp-shader'), ['.rs']),
];

test('the deny list is loaded and the scan sees the code', () => {
  assert.ok(DENIED.size > 250, `only ${DENIED.size} hashes`);
  assert.ok(CODE.length > 100, `only ${CODE.length} files scanned`);
  assert.ok(CODE.some((f) => rel(f) === 'crates/larp-gpu/src/indirect.rs'));
  assert.ok(CODE.some((f) => rel(f).startsWith('shaders/replace/')));
});

test('no removed program name is back in the code, the shaders or their notes', () => {
  const bad = [];
  for (const f of CODE) {
    for (const line of deniedTokens(fs.readFileSync(f, 'utf8'))) bad.push(`${rel(f)}:${line}`);
  }
  assert.deepEqual(bad, [], 'a title program name (by its salted hash) at: ' + bad.join(', '));
});

test('no program-name shape in Rust or HLSL', () => {
  const bad = [];
  for (const f of CODE.filter((f) => !f.endsWith('.md'))) {
    for (const line of shapeLines(fs.readFileSync(f, 'utf8'), PROGRAM_SHAPE)) bad.push(`${rel(f)}:${line}`);
  }
  assert.deepEqual(bad, [], 'a stage-prefixed program name at: ' + bad.join(', '));
});

test('no title executable address or pass function name on the shader side', () => {
  const bad = [];
  for (const f of SHADER_SIDE) {
    const text = fs.readFileSync(f, 'utf8');
    for (const line of shapeLines(text, ADDRESS_SHAPE)) bad.push(`${rel(f)}:${line} (address)`);
    for (const line of shapeLines(text, PASS_SHAPE)) bad.push(`${rel(f)}:${line} (pass name)`);
  }
  assert.deepEqual(bad, [], bad.join(', '));
});

test('known-bad control: a denied token is found by its hash, and the shapes match made-up names', () => {
  // A made-up name, not the title's: denied for this test only.
  const madeUp = 'ZzMadeUpProgram_Variant2';
  const denied = new Set([hashOf(madeUp)]);
  assert.deepEqual(deniedTokens(`fine\n// the ${madeUp} pass\n`, denied), [2]);
  assert.deepEqual(deniedTokens(`// ${madeUp.toLowerCase()} differs\n`, denied), []);
  assert.ok(PROGRAM_SHAPE.test('// CS_MadeUpPass reads it'));
  assert.ok(PROGRAM_SHAPE.test('// zz_CS_madeUp_Thing'));
  assert.ok(!PROGRAM_SHAPE.test('const PS_INPUTS: usize = 0x24; const CS_THREADS: usize = 0x28;'));
  assert.ok(!PROGRAM_SHAPE.test('/// The title\'s name of a shader (`PS_<name>_<hash>_Wrapped`)'));
  assert.ok(ADDRESS_SHAPE.test('// (0x1400ABCDE)'));
  assert.ok(!ADDRESS_SHAPE.test('0x14c, 0x1400'));
  assert.ok(PASS_SHAPE.test('// (pass_made_up_q dispatches it)'));
});
