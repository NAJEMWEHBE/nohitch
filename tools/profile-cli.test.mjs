import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

import {
  BUILTIN_PRESETS,
  SCHEMA_VERSION,
  applyProfileAtomic,
  assertSafeIdentifier,
  assertSafePath,
  clampProfileForVendor,
  diffProfiles,
  getBuiltinPreset,
  listBuiltinPresets,
  revertProfileAtomic,
  validateProfile,
} from "./profile-cli.mjs";

const CLI_PATH = fileURLToPath(new URL("./profile-cli.mjs", import.meta.url));

function makeTempDir(prefix = "nohitch-profile-test-") {
  return fs.mkdtempSync(path.join(os.tmpdir(), prefix));
}

function runCliSubprocess(args) {
  return spawnSync(process.execPath, [CLI_PATH, ...args], {
    encoding: "utf8",
  });
}

test("lists all 7 built-in presets and validates every preset against validateProfile", () => {
  const expectedIds = [
    "nvidia-rtx-flagship",
    "nvidia-rtx-balanced",
    "nvidia-rtx-8gb-safe",
    "amd-radeon-rdna",
    "intel-arc-xess",
    "low-ram-16gb-safe",
    "competitive-low-latency",
  ];

  const presets = listBuiltinPresets();
  assert.equal(presets.length, 7);
  assert.deepEqual(
    presets.map((p) => p.id),
    expectedIds
  );

  for (const preset of presets) {
    const res = validateProfile(preset);
    assert.equal(
      res.valid,
      true,
      `Expected preset "${preset.id}" to be valid, got errors: ${res.errors.join("; ")}`
    );
    assert.equal(preset.schema, SCHEMA_VERSION);
  }

  // Verify key hardware-tier invariants across built-in presets
  assert.equal(BUILTIN_PRESETS["amd-radeon-rdna"].settings.upscaler, "fsr3");
  assert.equal(BUILTIN_PRESETS["amd-radeon-rdna"].settings.frame_gen, "none");
  assert.equal(BUILTIN_PRESETS["amd-radeon-rdna"].settings.vrr_tearing, true);

  assert.equal(BUILTIN_PRESETS["intel-arc-xess"].settings.upscaler, "xess");
  assert.equal(BUILTIN_PRESETS["intel-arc-xess"].settings.frame_gen, "none");
  assert.equal(BUILTIN_PRESETS["intel-arc-xess"].settings.vrr_tearing, true);

  assert.ok(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.pso_workers <= 2);
  assert.ok(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.vram_headroom_mb >= 512);
  assert.equal(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.uma_eviction_policy, "clean-only");

  assert.equal(BUILTIN_PRESETS["competitive-low-latency"].settings.max_frame_latency, 1);
  assert.equal(BUILTIN_PRESETS["competitive-low-latency"].settings.catch_up_frames, 0);
  assert.equal(BUILTIN_PRESETS["competitive-low-latency"].settings.present_mode, "vrr-tearing");
});

test("clamps DLSS and DLSS-FG off on AMD to FSR 3 + VRR tearing with explicit change reasons", () => {
  const flagship = getBuiltinPreset("nvidia-rtx-flagship");
  flagship.settings.present_mode = "fifo";
  flagship.settings.vrr_tearing = false;

  const snapshotBefore = JSON.stringify(flagship);
  const res = clampProfileForVendor(flagship, { vendor: "amd" });

  // Original input must not be mutated
  assert.equal(JSON.stringify(flagship), snapshotBefore);

  assert.equal(res.clamped, true);
  assert.equal(res.profile.settings.upscaler, "fsr3");
  assert.equal(res.profile.settings.frame_gen, "none");
  assert.equal(res.profile.settings.present_mode, "vrr-tearing");
  assert.equal(res.profile.settings.vrr_tearing, true);
  assert.deepEqual(res.profile.target_vendors, ["amd"]);

  const upscalerChange = res.changes.find((c) => c.key === "settings.upscaler");
  const fgChange = res.changes.find((c) => c.key === "settings.frame_gen");
  assert.ok(upscalerChange && /FSR 3/i.test(upscalerChange.reason));
  assert.ok(fgChange && /unsupported on AMD/i.test(fgChange.reason));

  const validation = validateProfile(res.profile);
  assert.equal(validation.valid, true, validation.errors.join("; "));
});

test("clamps DLSS and DLSS-FG off on Intel to XeSS + VRR tearing with explicit change reasons", () => {
  const flagship = getBuiltinPreset("nvidia-rtx-flagship");
  flagship.settings.present_mode = "mailbox";
  flagship.settings.vrr_tearing = false;

  const res = clampProfileForVendor(flagship, { vendor: "intel" });

  assert.equal(res.clamped, true);
  assert.equal(res.profile.settings.upscaler, "xess");
  assert.equal(res.profile.settings.frame_gen, "none");
  assert.equal(res.profile.settings.present_mode, "vrr-tearing");
  assert.equal(res.profile.settings.vrr_tearing, true);
  assert.deepEqual(res.profile.target_vendors, ["intel"]);

  const upscalerChange = res.changes.find((c) => c.key === "settings.upscaler");
  const fgChange = res.changes.find((c) => c.key === "settings.frame_gen");
  assert.ok(upscalerChange && /XeSS/i.test(upscalerChange.reason));
  assert.ok(fgChange && /unsupported on Intel/i.test(fgChange.reason));

  const validation = validateProfile(res.profile);
  assert.equal(validation.valid, true, validation.errors.join("; "));
});

test("clamps 16 GB RAM PSO workers and <=12 GB VRAM headroom automatically", () => {
  const custom = getBuiltinPreset("nvidia-rtx-flagship");
  custom.settings.vram_headroom_mb = 256;
  custom.settings.pso_workers = 12;
  custom.settings.pso_cache_budget_mb = 2048;
  custom.settings.uma_eviction_policy = "aggressive";

  const res12 = clampProfileForVendor(custom, {
    vendor: "nvidia",
    vramGb: 12,
    ramGb: 16,
  });

  assert.equal(res12.clamped, true);
  assert.equal(res12.profile.settings.pso_workers, 2);
  assert.equal(res12.profile.settings.pso_cache_budget_mb, 512);
  assert.equal(res12.profile.settings.uma_eviction_policy, "clean-only");
  assert.ok(res12.profile.settings.vram_headroom_mb >= 512);
  assert.ok(res12.profile.settings.stream_budget_mb <= 4096);
  assert.ok(res12.changes.some((c) => c.key === "settings.pso_workers"));
  assert.ok(res12.changes.some((c) => c.key === "settings.vram_headroom_mb"));

  // 8 GB VRAM also disables DLSS Frame Generation and caps streaming budget to 2048 MiB
  const res8 = clampProfileForVendor(custom, {
    vendor: "nvidia",
    vramGb: 8,
    ramGb: 16,
  });
  assert.equal(res8.profile.settings.frame_gen, "none");
  assert.equal(res8.profile.settings.stream_budget_mb, 2048);
  assert.equal(
    res8.changes.filter((c) => c.key === "settings.stream_budget_mb").length,
    1,
    "stream_budget_mb should be recorded once without duplicate clamps"
  );
  assert.equal(validateProfile(res8.profile).valid, true);
});

test("clamps frame_cap_hz to valid rational and monitor refresh rate range", () => {
  const flagship = getBuiltinPreset("nvidia-rtx-flagship");

  const rational60 = clampProfileForVendor(flagship, { refreshHz: 59.94 });
  assert.equal(rational60.clamped, true);
  assert.equal(rational60.profile.settings.frame_cap_hz, 59.94);
  assert.equal(validateProfile(rational60.profile).valid, true);

  const rational144 = clampProfileForVendor(flagship, { refreshHz: 143.998 });
  assert.equal(rational144.clamped, true);
  assert.equal(rational144.profile.settings.frame_cap_hz, 144);

  const lowCap = getBuiltinPreset("nvidia-rtx-balanced");
  lowCap.settings.frame_cap_hz = 12;
  const fixedLow = clampProfileForVendor(lowCap, { refreshHz: 144 });
  assert.equal(fixedLow.profile.settings.frame_cap_hz, 30);

  assert.throws(() => clampProfileForVendor(flagship, { refreshHz: 15 }), RangeError);
  assert.throws(() => clampProfileForVendor(flagship, { vendor: "matrox" }), RangeError);
});

test("rejects invalid schemas, unknown properties, out-of-range values, and vendor mismatches", () => {
  assert.equal(validateProfile(null).valid, false);
  assert.equal(validateProfile([]).valid, false);

  const badSchema = getBuiltinPreset("amd-radeon-rdna");
  badSchema.schema = "nohitch.profile.v999";
  const r1 = validateProfile(badSchema);
  assert.equal(r1.valid, false);
  assert.ok(r1.errors.some((e) => /schema/.test(e)));

  const outOfRange = getBuiltinPreset("nvidia-rtx-balanced");
  outOfRange.settings.pso_workers = 999;
  outOfRange.settings.frame_cap_hz = 15;
  outOfRange.settings.vram_headroom_mb = 64;
  outOfRange.settings.extra_unknown_key = true;
  const r2 = validateProfile(outOfRange);
  assert.equal(r2.valid, false);
  assert.ok(r2.errors.some((e) => /pso_workers/.test(e)));
  assert.ok(r2.errors.some((e) => /frame_cap_hz/.test(e)));
  assert.ok(r2.errors.some((e) => /vram_headroom_mb/.test(e)));
  assert.ok(r2.errors.some((e) => /unknown setting/.test(e)));

  const vendorMismatch = getBuiltinPreset("amd-radeon-rdna");
  vendorMismatch.settings.upscaler = "dlss";
  vendorMismatch.settings.frame_gen = "dlss-fg";
  const r3 = validateProfile(vendorMismatch);
  assert.equal(r3.valid, false);
  assert.ok(r3.errors.some((e) => /vendor-upscaler conflict/.test(e)));
  assert.ok(r3.errors.some((e) => /vendor-frame_gen conflict/.test(e)));
});

test("rejects path traversal and reserved Windows device names", () => {
  const baseDir = makeTempDir();
  try {
    const validProfile = getBuiltinPreset("amd-radeon-rdna");

    assert.throws(() => assertSafePath("../escape"), /path traversal/i);
    assert.throws(() => assertSafePath("foo\\..\\bar"), /path traversal/i);
    assert.throws(() => assertSafePath(path.join(baseDir, "CON")), /reserved Windows device name/i);
    assert.throws(() => assertSafePath(path.join(baseDir, "NUL.json")), /reserved Windows device name/i);
    assert.throws(() => assertSafePath(path.join(baseDir, "COM1", "state")), /reserved Windows device name/i);
    assert.throws(() => assertSafeIdentifier("LPT1"), /reserved Windows device name/i);
    assert.throws(() => assertSafeIdentifier("../nvidia-rtx-flagship"), /path traversal/i);

    assert.throws(() => applyProfileAtomic(`${baseDir}${path.sep}..${path.sep}outside`, validProfile), /path traversal/i);
    assert.throws(() => applyProfileAtomic(path.join(baseDir, "AUX"), validProfile), /reserved Windows device name/i);
    assert.throws(() => revertProfileAtomic(path.join(baseDir, "PRN")), /reserved Windows device name/i);
  } finally {
    fs.rmSync(baseDir, { recursive: true, force: true });
  }
});

test("applyProfileAtomic -> second applyProfileAtomic -> revertProfileAtomic restores exact prior profile with zero .tmp. leftovers", () => {
  const stateDir = makeTempDir();
  try {
    const first = getBuiltinPreset("nvidia-rtx-flagship");
    const second = getBuiltinPreset("competitive-low-latency");

    const res1 = applyProfileAtomic(stateDir, first);
    assert.equal(res1.previousPath, null);
    assert.deepEqual(JSON.parse(fs.readFileSync(res1.activePath, "utf8")), first);

    const res2 = applyProfileAtomic(stateDir, second);
    assert.ok(res2.previousPath);
    assert.deepEqual(JSON.parse(fs.readFileSync(res2.activePath, "utf8")), second);
    assert.deepEqual(JSON.parse(fs.readFileSync(res2.previousPath, "utf8")), first);
    assert.ok(res2.diff.length > 0);

    const reverted = revertProfileAtomic(stateDir);
    assert.deepEqual(reverted.restored, first);
    assert.deepEqual(JSON.parse(fs.readFileSync(reverted.activePath, "utf8")), first);

    const profilesDir = path.join(stateDir, "profiles");
    const remainingFiles = fs.readdirSync(profilesDir);
    assert.equal(
      remainingFiles.some((name) => name.includes(".tmp.")),
      false,
      `Found unexpected temp files: ${remainingFiles.join(", ")}`
    );
    assert.deepEqual(remainingFiles, ["active.json"]);

    // Reverting a second time with no previous.json must fail cleanly
    assert.throws(() => revertProfileAtomic(stateDir), /No previous profile/i);
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("diffProfiles accurately reports modified keys and ignores identical fields", () => {
  const a = getBuiltinPreset("nvidia-rtx-flagship");
  const b = getBuiltinPreset("nvidia-rtx-flagship");
  assert.deepEqual(diffProfiles(a, b), []);

  b.settings.upscaler = "fsr3";
  b.settings.frame_gen = "none";
  b.settings.pso_workers = 2;
  b.target_vendors = ["amd"];

  const diff = diffProfiles(a, b);
  assert.deepEqual(
    diff,
    [
      { key: "settings.frame_gen", before: "dlss-fg", after: "none" },
      { key: "settings.pso_workers", before: 8, after: 2 },
      { key: "settings.upscaler", before: "dlss", after: "fsr3" },
      { key: "target_vendors", before: ["nvidia"], after: ["amd"] },
    ]
  );
});

test("CLI end-to-end: list --json and show --json", () => {
  const listRun = runCliSubprocess(["list", "--json"]);
  assert.equal(listRun.status, 0, listRun.stderr);
  const listData = JSON.parse(listRun.stdout);
  assert.equal(listData.ok, true);
  assert.equal(listData.count, 7);
  assert.equal(listData.presets.length, 7);

  const showRun = runCliSubprocess(["show", "low-ram-16gb-safe", "--json"]);
  assert.equal(showRun.status, 0, showRun.stderr);
  const showData = JSON.parse(showRun.stdout);
  assert.equal(showData.ok, true);
  assert.equal(showData.profile.id, "low-ram-16gb-safe");
  assert.equal(showData.profile.settings.pso_workers, 2);
});

test("CLI end-to-end: apply with hardware clamping -> second apply -> revert --json", () => {
  const stateDir = makeTempDir();
  try {
    const apply1 = runCliSubprocess([
      "apply",
      "nvidia-rtx-flagship",
      "--state-dir",
      stateDir,
      "--vendor",
      "amd",
      "--vram-gb",
      "12",
      "--ram-gb",
      "16",
      "--refresh-hz",
      "144",
      "--json",
    ]);
    assert.equal(apply1.status, 0, apply1.stderr);
    const data1 = JSON.parse(apply1.stdout);
    assert.equal(data1.ok, true);
    assert.equal(data1.clamped, true);
    assert.equal(data1.profile.settings.upscaler, "fsr3");
    assert.equal(data1.profile.settings.frame_gen, "none");
    assert.equal(data1.profile.settings.pso_workers, 2);
    assert.equal(data1.profile.settings.frame_cap_hz, 144);
    assert.ok(data1.profile.settings.vram_headroom_mb >= 512);

    const apply2 = runCliSubprocess([
      "apply",
      "competitive-low-latency",
      "--state-dir",
      stateDir,
      "--json",
    ]);
    assert.equal(apply2.status, 0, apply2.stderr);
    const data2 = JSON.parse(apply2.stdout);
    assert.equal(data2.ok, true);
    assert.equal(data2.preset, "competitive-low-latency");
    assert.ok(data2.diff.length > 0);

    const revertRun = runCliSubprocess(["revert", "--state-dir", stateDir, "--json"]);
    assert.equal(revertRun.status, 0, revertRun.stderr);
    const revertData = JSON.parse(revertRun.stdout);
    assert.equal(revertData.ok, true);
    assert.deepEqual(revertData.restored, data1.profile);

    const files = fs.readdirSync(path.join(stateDir, "profiles"));
    assert.equal(files.some((f) => f.includes(".tmp.")), false);
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("CLI end-to-end: validate and diff commands plus path safety errors", () => {
  const workDir = makeTempDir();
  try {
    const fileA = path.join(workDir, "a.json");
    const fileB = path.join(workDir, "b.json");
    const badFile = path.join(workDir, "bad.json");

    fs.writeFileSync(fileA, JSON.stringify(getBuiltinPreset("amd-radeon-rdna"), null, 2));
    fs.writeFileSync(fileB, JSON.stringify(getBuiltinPreset("intel-arc-xess"), null, 2));

    const broken = getBuiltinPreset("intel-arc-xess");
    broken.settings.upscaler = "dlss";
    fs.writeFileSync(badFile, JSON.stringify(broken, null, 2));

    const okVal = runCliSubprocess(["validate", fileA, "--json"]);
    assert.equal(okVal.status, 0, okVal.stderr);
    assert.equal(JSON.parse(okVal.stdout).valid, true);

    const badVal = runCliSubprocess(["validate", badFile, "--json"]);
    assert.equal(badVal.status, 1);
    const badValData = JSON.parse(badVal.stdout);
    assert.equal(badValData.valid, false);
    assert.ok(badValData.errors.length > 0);

    const diffRun = runCliSubprocess(["diff", fileA, fileB, "--json"]);
    assert.equal(diffRun.status, 0, diffRun.stderr);
    const diffData = JSON.parse(diffRun.stdout);
    assert.equal(diffData.ok, true);
    assert.ok(diffData.changes.some((c) => c.key === "settings.upscaler" && c.before === "fsr3" && c.after === "xess"));

    const traversalRun = runCliSubprocess([
      "apply",
      "amd-radeon-rdna",
      "--state-dir",
      `${workDir}${path.sep}..${path.sep}escape`,
      "--json",
    ]);
    assert.equal(traversalRun.status, 1);
    assert.equal(JSON.parse(traversalRun.stderr).ok, false);
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
});

test("CLI --vrr off and --vrr on update vrr_tearing and present_mode cleanly", () => {
  const stateDir = makeTempDir();
  try {
    const offRun = runCliSubprocess([
      "apply",
      "nvidia-rtx-balanced",
      "--state-dir",
      stateDir,
      "--vendor",
      "nvidia",
      "--refresh-hz",
      "144",
      "--vrr",
      "off",
      "--json",
    ]);
    assert.equal(offRun.status, 0, offRun.stderr);
    const offData = JSON.parse(offRun.stdout);
    assert.equal(offData.profile.settings.vrr_tearing, false);
    assert.equal(offData.profile.settings.present_mode, "fifo");

    const onRun = runCliSubprocess([
      "apply",
      "nvidia-rtx-balanced",
      "--state-dir",
      stateDir,
      "--vendor",
      "nvidia",
      "--refresh-hz",
      "144",
      "--vrr",
      "on",
      "--json",
    ]);
    assert.equal(onRun.status, 0, onRun.stderr);
    const onData = JSON.parse(onRun.stdout);
    assert.equal(onData.profile.settings.vrr_tearing, true);
    assert.equal(onData.profile.settings.present_mode, "vrr-tearing");

    const badVrr = runCliSubprocess([
      "apply",
      "nvidia-rtx-balanced",
      "--state-dir",
      stateDir,
      "--vrr",
      "maybe",
      "--json",
    ]);
    assert.equal(badVrr.status, 1);
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});
