// NoHitch all-hardware auto-tuner: the pure core. No Node or browser imports, so the
// Node CLI (tools/autoTune.mjs) and the Control Deck app (app/src/contracts/autoDetect.ts)
// run the very same logic on the very same tools/hardwareProfiles.json.
//
// createAutoTuner(profileData) -> { PROFILE_DATA, recommendHardwareProfile }
// recommendHardwareProfile({ vendor, vramGb, ramGb, logicalCores, displayHz, dxrTier, gpuName? })
// gpuName (optional, e.g. the DXGI adapter description) lets the tuner tell RTX 20/30/40/50,
// RDNA 2/3/4 and Arc A/B apart; without it NVIDIA never guesses Frame Generation.
// vramGb should come from DXGI DedicatedVideoMemory. Do not use WMI AdapterRAM: it is a
// 32-bit field and caps every card at 4 GB.

const deepFreeze = (o) => {
  for (const v of Object.values(o)) if (v && typeof v === 'object') deepFreeze(v);
  return Object.freeze(o);
};

export function createAutoTuner(profileData) {
  if (profileData === null || typeof profileData !== 'object' || !profileData.vendors || !profileData.thresholds) {
    throw new TypeError('createAutoTuner expects the parsed tools/hardwareProfiles.json');
  }
  // Own frozen copy: the caller's object (for example a bundler's JSON module) is never frozen or changed.
  const PROFILE_DATA = deepFreeze(JSON.parse(JSON.stringify(profileData)));

  const T = PROFILE_DATA.thresholds;
  const D = PROFILE_DATA.defaults;

  const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v));
  const posNum = (v, def) => (typeof v === 'number' && Number.isFinite(v) && v > 0 ? v : def);
  const fmtGb = (v) => `${Number.isInteger(v) ? v : Number(v.toFixed(2))} GB`;

  // Matches "0x10DE", "10de", "VEN_10DE", "4318" (decimal) or the number 0x10DE.
  function vendorFromId(raw) {
    let id = null;
    if (typeof raw === 'number' && Number.isInteger(raw)) id = raw;
    else if (typeof raw === 'string') {
      const s = raw.trim().toLowerCase();
      const hex = s.match(/^(?:0x|ven_)?([0-9a-f]{4})$/);
      if (hex) id = parseInt(hex[1], 16);
      if (/^\d{4,5}$/.test(s)) {
        const dec = parseInt(s, 10);
        const decHit = Object.entries(PROFILE_DATA.vendors).find(([, v]) => parseInt(v.pciVendorId, 16) === dec);
        if (decHit) return decHit[0];
      }
    }
    if (id === null) return null;
    const hit = Object.entries(PROFILE_DATA.vendors).find(([, v]) => parseInt(v.pciVendorId, 16) === id);
    return hit ? hit[0] : null;
  }

  function vendorFromText(text) {
    if (typeof text !== 'string' || !text.trim()) return null;
    const s = text.toLowerCase();
    const hit = Object.entries(PROFILE_DATA.vendors)
      .find(([, v]) => v.aliases.some((a) => new RegExp(`\\b${a}\\b`).test(s)));
    return hit ? hit[0] : null;
  }

  function normalizeVendor(vendor, gpuName) {
    return vendorFromId(vendor) ?? vendorFromText(vendor) ?? vendorFromText(gpuName) ?? 'unknown';
  }

  // DXGI reports e.g. 8100 MiB for an 8 GB card: snap to the marketed size when within tolerance.
  function snapVram(gb) {
    const whole = Math.round(gb);
    return whole > 0 && Math.abs(gb - whole) <= T.vramSnapToleranceGb ? whole : gb;
  }

  function normalizeDxrTier(v) {
    if (typeof v !== 'number' || !Number.isFinite(v) || v < 0) return D.dxrTier;
    return v >= 10 ? v / 10 : v; // accepts 1.1 or the D3D12 enum value 11
  }

  function detectArch(vendorKey, gpuName, dxrTier) {
    const v = PROFILE_DATA.vendors[vendorKey];
    const name = typeof gpuName === 'string' ? gpuName : '';
    const rule = v.archRules.find((r) => new RegExp(r.pattern, 'i').test(name));
    if (rule) return rule;
    if (vendorKey === 'nvidia') {
      return dxrTier >= T.dxrTierRtClass ? v.unknownArch.rtClass : v.unknownArch.noRt;
    }
    return v.unknownArch;
  }

  function vramBucket(gb) {
    if (gb <= 8) return 'vram8';
    if (gb <= 10) return 'vram10';
    if (gb <= 12) return 'vram12';
    if (gb <= 16) return 'vram16';
    if (gb <= 20) return 'vram20';
    return 'vram24plus';
  }

  function cpuAndMemory(ramGb, cores) {
    const lowRam = ramGb <= T.lowRamMaxGb;
    const halfCores = Math.floor(cores / 2);
    const normalCompile = clamp(Math.floor(cores * T.compileWorkers.factor), T.compileWorkers.min, T.compileWorkers.max);
    const compileWorkersCap = lowRam ? Math.max(1, Math.min(T.lowRamCompileWorkersMax, halfCores)) : normalCompile;
    const subrenderWorkers = clamp(Math.floor(cores / T.subrenderWorkers.divisor), T.subrenderWorkers.min, T.subrenderWorkers.max);
    const commitReserveGb = lowRam ? T.lowCommitReserveGb : T.standardCommitReserveGb;
    const ramReason = lowRam
      ? `${fmtGb(ramGb)} RAM (16 GB or less): Low-Commit Safe Compile, with a ${commitReserveGb} GiB commit reserve, compile workers capped at min(4, cores/2) = ${compileWorkersCap} and sparse tiled-UMA eviction on, so shader compiles cannot run the PC out of memory.`
      : `${fmtGb(ramGb)} RAM: standard compile with a ${commitReserveGb} GiB commit reserve; sparse tiled-UMA eviction is not needed.`;
    const cpuReason = `${cores} logical cores: ${subrenderWorkers} subrender workers (half the cores, kept between 5 and 8, the range the Runtime accepts)` +
      (lowRam ? `; compile workers set by the low-RAM cap above.` : `, ${compileWorkersCap} compile workers (half the cores, kept between 2 and 12).`);
    return { lowRam, compileWorkersCap, subrenderWorkers, commitReserveGb, ramReason, cpuReason };
  }

  function recommendHardwareProfile(input) {
    if (input === null || typeof input !== 'object' || Array.isArray(input)) {
      throw new TypeError('recommendHardwareProfile expects an object like { vendor, vramGb, ramGb, logicalCores, displayHz, dxrTier }');
    }
    const gpuName = typeof input.gpuName === 'string' ? input.gpuName : '';
    const vendor = normalizeVendor(input.vendor, gpuName);
    const vramGiven = typeof input.vramGb === 'number' && Number.isFinite(input.vramGb) && input.vramGb >= 0;
    const vramGb = vramGiven ? snapVram(input.vramGb) : D.vramGb;
    const ramGb = posNum(input.ramGb, D.ramGb);
    const logicalCores = Math.floor(posNum(input.logicalCores, D.logicalCores)) || D.logicalCores;
    const rawHz = posNum(input.displayHz, D.displayHz);
    const displayHzExact = rawHz >= T.minValidDisplayHz ? rawHz : D.displayHz; // gates use the exact rate
    const displayHz = Math.round(displayHzExact); // fps targets and text use the rounded rate
    const dxrTier = normalizeDxrTier(input.dxrTier);

    const cm = cpuAndMemory(ramGb, logicalCores);
    const ramTag = cm.lowRam ? 'lowcommit' : 'std';
    const integratedByName = new RegExp(T.integratedNamePattern, 'i').test(gpuName);
    const discrete = vendor !== 'unknown' && vramGb >= T.discreteMinVramGb && !integratedByName;

    if (!discrete) {
      const F = PROFILE_DATA.fallback;
      let why;
      if (vendor === 'unknown') why = 'GPU vendor not recognised as NVIDIA, AMD or Intel';
      else if (integratedByName) why = `${PROFILE_DATA.vendors[vendor].label} GPU "${gpuName}" is an integrated chip by name (its ${fmtGb(vramGb)} is shared system memory)`;
      else if (!vramGiven) why = `${PROFILE_DATA.vendors[vendor].label} GPU with VRAM not given, so it is treated as integrated`;
      else why = `${PROFILE_DATA.vendors[vendor].label} GPU looks integrated (${fmtGb(vramGb)} dedicated VRAM, under ${T.discreteMinVramGb} GB)`;
      const targetFps = Math.min(F.targetFps, displayHz);
      return {
        profileId: `fallback-${vendor}-safe-${ramTag}`,
        upscalerMode: F.upscalerMode,
        presentMode: F.presentMode,
        targetFps,
        commitReserveGb: cm.commitReserveGb,
        compileWorkersCap: cm.compileWorkersCap,
        subrenderWorkers: cm.subrenderWorkers,
        vramShieldEnabled: true,
        sparseUmaEnabled: true,
        reason: [
          `${why}: safe fallback profile.`,
          'No vendor upscaler and no frame generation, so nothing depends on hardware we cannot confirm.',
          `Vsync flip-discard presentation at a steady ${targetFps} fps.`,
          `VRAM Budget Shield on (${F.vramShieldMiB} MiB kept free) and sparse tiled-UMA eviction on, because shared or unknown video memory comes out of system RAM.`,
          cm.ramReason.replace(/; sparse tiled-UMA eviction is not needed\./, '.'),
          cm.cpuReason,
        ].join(' '),
        vendor,
        arch: 'unknown',
        archLabel: 'Unknown or integrated GPU',
        frameGenEnabled: false,
        descriptorHeapMode: F.descriptorHeapMode,
        vramShieldMiB: F.vramShieldMiB,
        lowCommitSafeCompile: cm.lowRam,
      };
    }

    const V = PROFILE_DATA.vendors[vendor];
    const arch = detectArch(vendor, gpuName, dxrTier);
    const tier = vramGb >= T.upscalerQualityMinVramGb ? 'Quality' : 'Balanced';
    const tierWhy = tier === 'Quality'
      ? `${T.upscalerQualityMinVramGb} GB or more VRAM, so the sharper Quality mode fits`
      : `under ${T.upscalerQualityMinVramGb} GB VRAM, so Balanced renders at a lower internal resolution and saves memory`;
    const highRefresh = displayHzExact >= T.highRefreshMinHz;
    const reasons = [];

    // Upscaler and frame generation.
    let upscalerMode;
    let frameGenEnabled = false;
    if (vendor === 'nvidia' && arch.dlss) {
      upscalerMode = `DLSS SR ${tier}`;
      reasons.push(`${V.label} ${arch.label} with ${fmtGb(vramGb)} VRAM: DLSS Super Resolution ${tier} (${tierWhy}).`);
      if (arch.frameGen && displayHzExact >= T.frameGenMinDisplayHz) {
        frameGenEnabled = true;
        upscalerMode += ' + DLSS Frame Gen';
        reasons.push(`DLSS Frame Generation on: ${arch.label} supports it and the ${displayHz} Hz display is ${T.frameGenMinDisplayHz} Hz or more.`);
      } else if (arch.frameGen) {
        reasons.push(`DLSS Frame Generation off: the ${Number(displayHzExact.toFixed(2))} Hz display is below ${T.frameGenMinDisplayHz} Hz, where generated frames add latency for no visible gain.`);
      } else if (arch.arch === 'rtx-unknown') {
        reasons.push('DLSS Frame Generation off: the GPU generation was not given, and Frame Generation is only enabled on confirmed Ada (RTX 40) or Blackwell (RTX 50).');
      } else {
        reasons.push(`DLSS Frame Generation off: ${arch.label} is not Ada (RTX 40) or Blackwell (RTX 50).`);
      }
    } else if (vendor === 'nvidia') {
      upscalerMode = `${V.fallbackUpscaler} ${tier}`;
      reasons.push(`${V.label} ${arch.label} with ${fmtGb(vramGb)} VRAM: no tensor cores confirmed, so FSR 3.1 ${tier} (${tierWhy}); DLSS and DLSS Frame Generation stay off.`);
    } else {
      upscalerMode = `${V.upscaler} ${tier}`;
      const name = vendor === 'amd' ? 'AMD FSR 3.1' : 'Intel XeSS';
      reasons.push(`${V.label} ${arch.label} with ${fmtGb(vramGb)} VRAM: ${name} ${tier} (${tierWhy}).`);
      reasons.push(`DLSS and DLSS Frame Generation are never used on ${V.label}: they are NVIDIA-only.`);
    }

    // Presentation and frame pacing.
    let presentMode;
    if (frameGenEnabled) {
      presentMode = 'reflex-framegen-vrr';
      reasons.push('Present: Reflex low-latency mode with VRR, which Frame Generation needs for even pacing.');
    } else if (vendor !== 'nvidia' || highRefresh) {
      presentMode = 'vrr-tearing-qpc';
      reasons.push('Present: VRR with tearing allowed, frames paced by the monotonic QPC clock so frame times stay even.');
    } else {
      presentMode = 'flip-discard-vsync';
      reasons.push(`Present: flip-discard locked to vsync on the ${displayHz} Hz display.`);
    }

    let targetFps;
    if (!highRefresh || frameGenEnabled) {
      targetFps = displayHz;
    } else {
      const cap = vramGb >= T.upscalerQualityMinVramGb ? T.highRefreshFpsCapLargeVram : T.highRefreshFpsCapSmallVram;
      targetFps = Math.min(displayHz, cap);
    }
    reasons.push(targetFps === displayHz
      ? `Target ${targetFps} fps, matching the display.`
      : `Target ${targetFps} fps inside the VRR range: a steady rate this VRAM class can hold, rather than chasing ${displayHz} Hz.`);

    // Descriptor heap.
    const descriptorHeapMode = V.descriptorHeapMode;
    if (descriptorHeapMode === 'unified-2M') {
      reasons.push('Descriptor heap set to unified 2M for RDNA.');
    }

    // VRAM Budget Shield.
    let vramShieldMiB = 0;
    if (vendor === 'intel' && vramGb <= T.intelConservativeShieldMaxVramGb) {
      vramShieldMiB = T.intelConservativeShieldMiB;
      reasons.push(`VRAM Budget Shield on, conservative ${vramShieldMiB} MiB kept free: ${fmtGb(vramGb)} Arc cards run close to their memory limit.`);
    } else if (vramGb <= T.vramShieldMaxVramGb) {
      vramShieldMiB = T.vramShieldMiB;
      reasons.push(`VRAM Budget Shield on, ${vramShieldMiB} MiB kept free: ${fmtGb(vramGb)} is at or below the ${T.vramShieldMaxVramGb} GB line.`);
    } else {
      reasons.push(`VRAM Budget Shield off: ${fmtGb(vramGb)} is above the ${T.vramShieldMaxVramGb} GB line.`);
    }

    reasons.push(cm.ramReason, cm.cpuReason);

    return {
      profileId: `${vendor}-${arch.arch}-${vramBucket(vramGb)}-${ramTag}`,
      upscalerMode,
      presentMode,
      targetFps,
      commitReserveGb: cm.commitReserveGb,
      compileWorkersCap: cm.compileWorkersCap,
      subrenderWorkers: cm.subrenderWorkers,
      vramShieldEnabled: vramShieldMiB > 0,
      sparseUmaEnabled: cm.lowRam,
      reason: reasons.join(' '),
      vendor,
      arch: arch.arch,
      archLabel: arch.label,
      frameGenEnabled,
      descriptorHeapMode,
      vramShieldMiB,
      lowCommitSafeCompile: cm.lowRam,
    };
  }

  return Object.freeze({ PROFILE_DATA, recommendHardwareProfile });
}
