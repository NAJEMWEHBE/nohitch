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
  toDeckProfile,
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
  assert.equal(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.commit_reserve_gb, 6);
  assert.equal(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.prewarm_mode, "smart");
  assert.ok(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.vram_headroom_mb >= 512);
  assert.equal(BUILTIN_PRESETS["low-ram-16gb-safe"].settings.uma_eviction_policy, "clean-only");

  for (const preset of presets) {
    assert.equal(preset.settings.prewarm_mode, "smart", `${preset.id} default prewarm_mode`);
    assert.ok(
      Number.isInteger(preset.settings.commit_reserve_gb) &&
        preset.settings.commit_reserve_gb >= 1 &&
        preset.settings.commit_reserve_gb <= 32,
      `${preset.id} commit_reserve_gb in 1..=32`
    );
  }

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
    // Built-in presets are written in the Control Deck's format.
    const first = toDeckProfile(getBuiltinPreset("nvidia-rtx-flagship")).profile;
    const second = toDeckProfile(getBuiltinPreset("competitive-low-latency")).profile;

    const res1 = applyProfileAtomic(stateDir, getBuiltinPreset("nvidia-rtx-flagship"));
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
    // Written in the Control Deck's format: fsr, no DLSS Frame Gen, 2 workers, 144 Hz, VRAM shield on.
    assert.equal(data1.profile.upscalerMode, "fsr");
    assert.equal(data1.profile.presentMode, "tearing_vrr");
    assert.equal(data1.profile.compileWorkersCap, 2);
    assert.equal(data1.profile.targetFps, 144);
    assert.equal(data1.profile.targetFrameMs, 6.94);
    assert.equal(data1.profile.vramShieldEnabled, true);
    assert.deepEqual(JSON.parse(fs.readFileSync(data1.activePath, "utf8")), data1.profile);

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
    // diff compares both files in the Control Deck's format.
    assert.ok(diffData.changes.some((c) => c.key === "upscalerMode" && c.before === "fsr" && c.after === "xess"));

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
    assert.equal(offData.profile.presentMode, "vsync");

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
    assert.equal(onData.profile.presentMode, "tearing_vrr");
    // --vrr on also restores tearing_vrr after a fixed-Hz profile.
    const vsyncFile = path.join(stateDir, "vsync.json");
    fs.writeFileSync(vsyncFile, JSON.stringify({ ...offData.profile, presentMode: "mailbox" }, null, 2));
    const onFromMailbox = runCliSubprocess(["apply", vsyncFile, "--state-dir", stateDir, "--vrr", "on", "--json"]);
    assert.equal(onFromMailbox.status, 0, onFromMailbox.stderr);
    assert.equal(JSON.parse(onFromMailbox.stdout).profile.presentMode, "tearing_vrr");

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

// ---------------------------------------------------------------------------
// Control Deck tuning-profile schema (source of truth: app/src/contracts/telemetry.ts)
// ---------------------------------------------------------------------------

// Exact copy of STOCK_PROFILES['60-fps-locked'] from app/src/contracts/telemetry.ts.
const DECK_FIXTURE = Object.freeze({
  id: "60-fps-locked",
  name: "60 FPS Locked",
  description: "Vendor-matched upscaling and monotonic QPC pacing for flat 16.67 ms frametimes.",
  targetFps: 60,
  targetFrameMs: 16.67,
  upscalerMode: "dlss_sr",
  presentMode: "tearing_vrr",
  commitReserveGb: 4,
  compileWorkersCap: 8,
  subrenderWorkers: 6,
  precisionGuardStrict: true,
  vramShieldEnabled: true,
  telemetryPauseWhenHidden: true,
});

// Exact copy of STOCK_PROFILES['120-fps-high-refresh'] from app/src/contracts/telemetry.ts.
const DECK_FIXTURE_120 = Object.freeze({
  id: "120-fps-high-refresh",
  name: "120 FPS High Refresh",
  description: "High-refresh target (8.33 ms) using vendor-matched frame pacing and 512 MiB VRAM headroom.",
  targetFps: 120,
  targetFrameMs: 8.33,
  upscalerMode: "dlss_sr",
  presentMode: "frame_gen_dlss_g",
  commitReserveGb: 4,
  compileWorkersCap: 6,
  subrenderWorkers: 6,
  precisionGuardStrict: true,
  vramShieldEnabled: true,
  telemetryPauseWhenHidden: true,
});

function cloneFixture() {
  return JSON.parse(JSON.stringify(DECK_FIXTURE));
}

// Writes a profile the way the Deck's save_tuning_profile does: <state>/profiles/<name>.json.
function writeDeckSavedProfile(stateDir, profileName, profile) {
  const profilesDir = path.join(stateDir, "profiles");
  fs.mkdirSync(profilesDir, { recursive: true });
  const filePath = path.join(profilesDir, `${profileName}.json`);
  fs.writeFileSync(filePath, JSON.stringify(profile, null, 2));
  return filePath;
}

function readJson(filePath) {
  return JSON.parse(fs.readFileSync(filePath, "utf8"));
}

test("Deck schema: profile-cli validates, applies and reverts a Deck-saved profile exactly in the Deck's format", async () => {
  const cli = await import("./profile-cli.mjs");
  assert.equal(typeof cli.validateDeckProfile, "function", "validateDeckProfile must be exported");
  const v = cli.validateDeckProfile(cloneFixture());
  assert.equal(v.valid, true, v.errors.join("; "));

  const stateDir = makeTempDir();
  try {
    // The Deck saved its active profile (default profile name "active").
    const deckSaved = writeDeckSavedProfile(stateDir, "active", DECK_FIXTURE);

    const valRun = runCliSubprocess(["validate", deckSaved, "--json"]);
    assert.equal(valRun.status, 0, valRun.stderr || valRun.stdout);
    const valData = JSON.parse(valRun.stdout);
    assert.equal(valData.valid, true);
    assert.equal(valData.format, "deck");

    // Apply a second Deck-format profile from a file: the Deck's profile moves to previous.json untouched.
    const otherFile = path.join(stateDir, "other.json");
    fs.writeFileSync(otherFile, JSON.stringify(DECK_FIXTURE_120, null, 2));
    const applyRun = runCliSubprocess(["apply", otherFile, "--state-dir", stateDir, "--json"]);
    assert.equal(applyRun.status, 0, applyRun.stderr);
    const applyData = JSON.parse(applyRun.stdout);
    assert.deepEqual(applyData.profile, { ...DECK_FIXTURE_120 });
    assert.deepEqual(readJson(path.join(stateDir, "profiles", "active.json")), { ...DECK_FIXTURE_120 });
    assert.deepEqual(readJson(path.join(stateDir, "profiles", "previous.json")), { ...DECK_FIXTURE });
    assert.deepEqual(
      Object.keys(readJson(path.join(stateDir, "profiles", "active.json"))),
      Object.keys(DECK_FIXTURE_120),
      "written file must use exactly the Deck's field names in the Deck's order"
    );

    // Revert restores the Deck's own file exactly.
    const revertRun = runCliSubprocess(["revert", "--state-dir", stateDir, "--json"]);
    assert.equal(revertRun.status, 0, revertRun.stderr);
    assert.deepEqual(JSON.parse(revertRun.stdout).restored, { ...DECK_FIXTURE });
    assert.deepEqual(readJson(path.join(stateDir, "profiles", "active.json")), { ...DECK_FIXTURE });
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("Deck schema: a Deck profile carrying the optional nohitch.tuning_profile.v1 tag is accepted and written back without it", async () => {
  const cli = await import("./profile-cli.mjs");
  const tagged = { schema: "nohitch.tuning_profile.v1", ...cloneFixture() };
  assert.equal(cli.validateDeckProfile(tagged).valid, true);
  assert.deepEqual(cli.toDeckProfile(tagged).profile, { ...DECK_FIXTURE });
  assert.equal(cli.validateDeckProfile({ ...tagged, schema: "nohitch.profile.v1" }).valid, false);
});

test("Deck schema: applying a built-in preset writes a profile the Deck can load (Deck field names and allowed values only)", async () => {
  const cli = await import("./profile-cli.mjs");
  const stateDir = makeTempDir();
  try {
    const run = runCliSubprocess(["apply", "nvidia-rtx-flagship", "--state-dir", stateDir, "--json"]);
    assert.equal(run.status, 0, run.stderr);
    const written = readJson(path.join(stateDir, "profiles", "active.json"));
    assert.deepEqual(Object.keys(written), Object.keys(DECK_FIXTURE));
    assert.equal(written.id, "nvidia-rtx-flagship");
    assert.equal(written.upscalerMode, "dlss_sr");
    assert.equal(written.presentMode, "frame_gen_dlss_g");
    assert.equal(written.targetFps, 240);
    assert.equal(written.targetFrameMs, 4.17);
    assert.equal(written.compileWorkersCap, 8);
    const v = cli.validateDeckProfile(written);
    assert.equal(v.valid, true, v.errors.join("; "));
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("Deck schema: an old snake_case profile file is still read, and rewritten in the Deck schema", async () => {
  const cli = await import("./profile-cli.mjs");
  const stateDir = makeTempDir();
  try {
    // An old CLI-written active.json (legacy nohitch.profile.v1 format).
    const legacy = getBuiltinPreset("low-ram-16gb-safe");
    const profilesDir = path.join(stateDir, "profiles");
    fs.mkdirSync(profilesDir, { recursive: true });
    fs.writeFileSync(path.join(profilesDir, "active.json"), JSON.stringify(legacy, null, 2));

    const deckFile = path.join(stateDir, "deck.json");
    fs.writeFileSync(deckFile, JSON.stringify(DECK_FIXTURE, null, 2));
    const run = runCliSubprocess(["apply", deckFile, "--state-dir", stateDir, "--json"]);
    assert.equal(run.status, 0, run.stderr);

    const previous = readJson(path.join(profilesDir, "previous.json"));
    assert.deepEqual(Object.keys(previous), Object.keys(DECK_FIXTURE));
    assert.equal(previous.id, "low-ram-16gb-safe");
    assert.equal(previous.upscalerMode, "fsr");
    assert.equal(previous.presentMode, "tearing_vrr");
    assert.equal(previous.compileWorkersCap, 2);
    assert.equal(previous.targetFps, 120);
    assert.equal(cli.validateDeckProfile(previous).valid, true);

    const migrated = cli.toDeckProfile(legacy);
    assert.equal(migrated.format, "legacy");
    assert.deepEqual(migrated.profile, previous);
    assert.ok(migrated.droppedFields.includes("settings.stream_budget_mb"));

    // validate on an old file still works and says it is the legacy format.
    const legacyFile = path.join(stateDir, "legacy.json");
    fs.writeFileSync(legacyFile, JSON.stringify(legacy, null, 2));
    const valRun = runCliSubprocess(["validate", legacyFile, "--json"]);
    assert.equal(valRun.status, 0, valRun.stderr);
    assert.equal(JSON.parse(valRun.stdout).format, "legacy");
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("Deck schema: rejects snake_case keys, legacy enum values and values outside the Deck's ranges", async () => {
  const { validateDeckProfile } = await import("./profile-cli.mjs");
  const bad = {
    ...cloneFixture(),
    upscalerMode: "fsr3",
    presentMode: "vrr-tearing",
    compileWorkersCap: 25,
    commitReserveGb: 33,
    compile_workers_cap: 4,
  };
  const r = validateDeckProfile(bad);
  assert.equal(r.valid, false);
  assert.ok(r.errors.some((e) => /upscalerMode/.test(e)));
  assert.ok(r.errors.some((e) => /presentMode/.test(e)));
  assert.ok(r.errors.some((e) => /compileWorkersCap/.test(e)));
  assert.ok(r.errors.some((e) => /commitReserveGb/.test(e)));
  assert.ok(r.errors.some((e) => /unknown property "compile_workers_cap"/.test(e)));

  const missing = cloneFixture();
  delete missing.telemetryPauseWhenHidden;
  assert.ok(validateDeckProfile(missing).errors.some((e) => /telemetryPauseWhenHidden/.test(e)));
});

test("Deck schema: hardware clamps on a Deck profile use Deck values (AMD -> fsr, no DLSS Frame Gen, 16 GB RAM worker cap, refresh ceiling)", async () => {
  const { clampDeckProfileForHardware, validateDeckProfile } = await import("./profile-cli.mjs");
  const amd = clampDeckProfileForHardware({ ...DECK_FIXTURE_120 }, { vendor: "amd", ramGb: 16, refreshHz: 59.94, vrr: false });
  assert.equal(amd.profile.upscalerMode, "fsr");
  assert.equal(amd.profile.presentMode, "vsync");
  assert.equal(amd.profile.compileWorkersCap, 2);
  assert.equal(amd.profile.targetFps, 59.94);
  assert.equal(amd.profile.targetFrameMs, 16.68);
  assert.equal(validateDeckProfile(amd.profile).valid, true);

  const intel = clampDeckProfileForHardware({ ...DECK_FIXTURE_120 }, { vendor: "intel" });
  // Same rule as the Deck (clampProfileForHardware): the Runtime has no XeSS, so Intel gets FSR.
  assert.equal(intel.profile.upscalerMode, "fsr");
  assert.equal(intel.profile.presentMode, "tearing_vrr");
  assert.ok(intel.changes.some((c) => c.key === "upscalerMode"));

  const nvidia = clampDeckProfileForHardware({ ...DECK_FIXTURE_120 }, { vendor: "nvidia", vramGb: 24 });
  assert.equal(nvidia.clamped, false);
  assert.deepEqual(nvidia.profile, { ...DECK_FIXTURE_120 });

  // The Deck and the Runtime take a target of 1-1000 FPS: a low cap the user chose stays.
  const low = clampDeckProfileForHardware({ ...DECK_FIXTURE_120, targetFps: 24, targetFrameMs: 41.67 }, { vendor: "nvidia", vramGb: 24 });
  assert.equal(low.profile.targetFps, 24);
  assert.equal(low.clamped, false);
  const zero = clampDeckProfileForHardware({ ...DECK_FIXTURE_120, targetFps: 0.4 }, { vendor: "nvidia", vramGb: 24 });
  assert.equal(zero.profile.targetFps, 1);
});

test("Deck schema: profile-cli field list and allowed values match TuningProfile in app/src/contracts/telemetry.ts", async () => {
  const { DECK_PROFILE_FIELDS, DECK_UPSCALER_MODES, DECK_PRESENT_MODES } = await import("./profile-cli.mjs");
  const tsPath = fileURLToPath(new URL("../app/src/contracts/telemetry.ts", import.meta.url));
  const src = fs.readFileSync(tsPath, "utf8");

  const iface = /export interface TuningProfile \{([\s\S]*?)\n\}/.exec(src);
  assert.ok(iface, "TuningProfile interface not found");
  const fields = [...iface[1].matchAll(/^\s*(\w+)\??:/gm)].map((m) => m[1]);
  assert.deepEqual([...(DECK_PROFILE_FIELDS ?? [])], fields);

  const unionOf = (name) => {
    const m = new RegExp(`export type ${name} =([\\s\\S]*?);`).exec(src);
    assert.ok(m, `${name} union not found`);
    return [...m[1].matchAll(/'([^']+)'/g)].map((x) => x[1]);
  };
  assert.deepEqual([...(DECK_UPSCALER_MODES ?? [])], unionOf("UpscalerMode"));
  assert.deepEqual([...(DECK_PRESENT_MODES ?? [])], unionOf("PresentMode"));
  assert.deepEqual(Object.keys(DECK_FIXTURE), fields, "fixture must carry every Deck field");
});

test("Deck schema: every value the Deck's editors and the Runtime take is valid, and nothing else", async () => {
  const { validateDeckProfile, listBuiltinPresets, applyProfileAtomic } = await import("./profile-cli.mjs");
  const ok = (patch) => validateDeckProfile({ ...DECK_FIXTURE, ...patch }).valid;
  // ProfilesPanel: compile workers 1..24, commit reserve 1..32, Target FPS 1..1000, sub-render 5..8 (the Runtime's ranges).
  for (const n of [1, 24]) assert.ok(ok({ compileWorkersCap: n }), `compile workers ${n}`);
  for (const n of [1, 6, 32]) assert.ok(ok({ commitReserveGb: n }), `commit reserve ${n}`);
  for (const fps of [1, 24, 1000]) assert.ok(ok({ targetFps: fps, targetFrameMs: Number((1000 / fps).toFixed(2)) }), `${fps} FPS`);
  for (const n of [5, 8]) assert.ok(ok({ subrenderWorkers: n }), `sub-render ${n}`);
  for (const n of [0, 25]) assert.ok(!ok({ compileWorkersCap: n }), `compile workers ${n}`);
  for (const n of [0, 33]) assert.ok(!ok({ commitReserveGb: n }), `commit reserve ${n}`);
  for (const n of [4, 9]) assert.ok(!ok({ subrenderWorkers: n }), `sub-render ${n}`);
  assert.ok(!ok({ targetFps: 1001, targetFrameMs: 1 }), "1001 FPS");
  // What the CLI writes must be what the Deck's launch code sends (it refuses sub-render 4).
  const stateDir = fs.mkdtempSync(path.join(os.tmpdir(), "nohitch-ranges-"));
  try {
    for (const p of listBuiltinPresets()) {
      const n = applyProfileAtomic(stateDir, p).applied.subrenderWorkers;
      assert.ok(n >= 5 && n <= 8, `${p.id} writes sub-render ${n}`);
    }
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("Deck schema: without --state-dir, apply writes to the Deck's own state folder (resolved like dxgi_probe::state_dir)", async () => {
  const { resolveDeckStateDir } = await import("./profile-cli.mjs");
  assert.equal(resolveDeckStateDir({ NOHITCH_STATE_DIR: " X:\\nh ", KEROSENE_STATE_DIR: "Y:\\k" }, "win32"), "X:\\nh");
  // The legacy KEROSENE_STATE_DIR is not read, as in the Deck and the Runtime.
  assert.equal(resolveDeckStateDir({ KEROSENE_STATE_DIR: "Y:\\k", LOCALAPPDATA: "Z:\\L" }, "win32"), "Z:\\L\\NoHitch");
  assert.equal(resolveDeckStateDir({ LOCALAPPDATA: "Z:\\L" }, "win32"), "Z:\\L\\NoHitch");
  assert.equal(resolveDeckStateDir({ XDG_STATE_HOME: "/s", HOME: "/h" }, "linux"), "/s/nohitch");
  assert.equal(resolveDeckStateDir({ HOME: "/h" }, "linux"), "/h/.local/state/nohitch");
  assert.equal(resolveDeckStateDir({}, "win32", "T"), path.join("T", "NoHitch"));

  const stateDir = makeTempDir();
  try {
    const deckFile = path.join(stateDir, "deck.json");
    fs.writeFileSync(deckFile, JSON.stringify(DECK_FIXTURE, null, 2));
    const run = spawnSync(process.execPath, [CLI_PATH, "apply", deckFile, "--json"], {
      encoding: "utf8",
      env: { ...process.env, NOHITCH_STATE_DIR: stateDir },
    });
    assert.equal(run.status, 0, run.stderr);
    assert.deepEqual(readJson(path.join(stateDir, "profiles", "active.json")), { ...DECK_FIXTURE });
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("CLI profiles support prewarm_mode (smart/full/on_demand, default smart) and commit_reserve_gb (1..=32)", () => {
  for (const mode of ["smart", "full", "on_demand"]) {
    const p = getBuiltinPreset("nvidia-rtx-balanced");
    p.settings.prewarm_mode = mode;
    p.settings.commit_reserve_gb = 16;
    const res = validateProfile(p);
    assert.equal(res.valid, true, `${mode}: ${res.errors.join("; ")}`);
  }

  const badPrewarm = getBuiltinPreset("nvidia-rtx-balanced");
  badPrewarm.settings.prewarm_mode = "turbo";
  const rBadPrewarm = validateProfile(badPrewarm);
  assert.equal(rBadPrewarm.valid, false);
  assert.ok(rBadPrewarm.errors.some((e) => /prewarm_mode/.test(e)));

  for (const badReserve of [0, 33, 4.5, -1]) {
    const p = getBuiltinPreset("nvidia-rtx-balanced");
    p.settings.commit_reserve_gb = badReserve;
    const r = validateProfile(p);
    assert.equal(r.valid, false, `commit_reserve_gb=${badReserve} should fail`);
    assert.ok(r.errors.some((e) => /commit_reserve_gb/.test(e)));
  }

  const lowRamDeck = toDeckProfile(getBuiltinPreset("low-ram-16gb-safe")).profile;
  assert.equal(lowRamDeck.commitReserveGb, 6);

  const clamped16 = clampProfileForVendor(getBuiltinPreset("nvidia-rtx-flagship"), { ramGb: 16 });
  assert.equal(clamped16.profile.settings.commit_reserve_gb, 6);
  assert.equal(validateProfile(clamped16.profile).valid, true);
});

test("Deck schema: apply rejects an unsupported schema tag instead of stripping it, and keeps the v1 tag", () => {
  const stateDir = makeTempDir();
  try {
    assert.throws(
      () => applyProfileAtomic(stateDir, { schema: "nohitch.tuning_profile.v999", ...DECK_FIXTURE }),
      /schema/
    );
    assert.equal(fs.existsSync(path.join(stateDir, "profiles", "active.json")), false, "nothing written");
    assert.throws(() => toDeckProfile({ schema: "nohitch.tuning_profile.v999", ...DECK_FIXTURE }), /schema/);

    const ok = applyProfileAtomic(stateDir, { schema: "nohitch.tuning_profile.v1", ...DECK_FIXTURE });
    assert.deepEqual(ok.applied, { ...DECK_FIXTURE });
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("apply and revert keep an unknown stored value such as [] and finish without an object diff", () => {
  const stateDir = makeTempDir();
  try {
    const profilesDir = path.join(stateDir, "profiles");
    fs.mkdirSync(profilesDir, { recursive: true });
    fs.writeFileSync(path.join(profilesDir, "active.json"), "[]\n");

    const applied = applyProfileAtomic(stateDir, DECK_FIXTURE);
    assert.deepEqual(applied.previous, []);
    assert.deepEqual(applied.diff, []);
    assert.deepEqual(readJson(path.join(profilesDir, "previous.json")), []);
    assert.deepEqual(readJson(path.join(profilesDir, "active.json")), { ...DECK_FIXTURE });

    // Revert from an unknown active value back to a valid previous profile.
    fs.writeFileSync(path.join(profilesDir, "previous.json"), JSON.stringify(DECK_FIXTURE));
    fs.writeFileSync(path.join(profilesDir, "active.json"), "[]\n");
    const reverted = revertProfileAtomic(stateDir);
    assert.deepEqual(reverted.revertedFrom, []);
    assert.deepEqual(reverted.diff, []);
    assert.deepEqual(readJson(path.join(profilesDir, "active.json")), { ...DECK_FIXTURE });
  } finally {
    fs.rmSync(stateDir, { recursive: true, force: true });
  }
});

test("CLI: an option after --state-dir (or any value flag) is a missing value, not a folder named --json", async () => {
  const { parseCliArgs } = await import("./profile-cli.mjs");
  assert.throws(() => parseCliArgs(["apply", "amd-radeon-rdna", "--state-dir", "--json"]), /Missing value for --state-dir/);
  assert.throws(() => parseCliArgs(["apply", "amd-radeon-rdna", "--vendor", "--json"]), /Missing value for --vendor/);
  assert.equal(parseCliArgs(["apply", "x", "--state-dir=--odd"]).flags.stateDir, "--odd");
  assert.equal(parseCliArgs(["apply", "x", "--state-dir", "D:\\state"]).flags.stateDir, "D:\\state");

  const cwd = makeTempDir();
  try {
    const run = spawnSync(process.execPath, [CLI_PATH, "apply", "amd-radeon-rdna", "--state-dir", "--json"], {
      encoding: "utf8",
      cwd,
    });
    assert.notEqual(run.status, 0);
    assert.match(run.stderr, /Missing value for --state-dir/);
    assert.deepEqual(fs.readdirSync(cwd), [], "no --json folder written");
  } finally {
    fs.rmSync(cwd, { recursive: true, force: true });
  }
});
