// NoHitch all-hardware auto-tuner: the pure core. No Node or browser imports, so the
// Node CLI (tools/autoTune.mjs) and the Control Deck app (app/src/contracts/autoDetect.ts)
// run the very same logic on the very same tools/hardwareProfiles.json.
//
// createAutoTuner(profileData) -> { PROFILE_DATA, recommendHardwareProfile }
// recommendHardwareProfile({ vendor, vramGb, ramGb, logicalCores, displayHz, dxrTier, gpuName?, bias?, vrr? })
// gpuName (optional, e.g. the DXGI adapter description) lets the tuner tell RTX 20/30/40/50,
// RDNA 2/3/4 and Arc A/B apart; without it NVIDIA never guesses Frame Generation.
// bias: 'performance' | 'balanced' | 'quality'. vrr (variable refresh rate): 'yes' | 'no' | 'unsure'.
// targetFps is the title's own frame rate; with 2x Frame Generation the screen shows twice that.
// vramGb should come from DXGI DedicatedVideoMemory. Do not use WMI AdapterRAM: it is a
// 32-bit field and caps every card at 4 GB.

// Accepted answers; anything else becomes the default.
const BIASES = ['performance', 'balanced', 'quality'];
const VRR_ANSWERS = ['yes', 'no', 'unsure'];
// Upscaler quality tiers, sharpest first: a bias moves one place along this list.
const QUALITY_TIERS = ['Native AA', 'Quality', 'Balanced', 'Performance'];
const BIAS_STEP = { quality: -1, balanced: 0, performance: 1 };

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

  // Real monitors often report exact rates a hair under the nominal whole Hz (e.g. 239.972 Hz for 240 Hz):
  // snap within tolerance when comparing refresh-rate gate thresholds.
  function snapDisplayHz(hz) {
    const whole = Math.round(hz);
    const tol = T.displayHzSnapToleranceHz ?? 0.1;
    return whole > 0 && Math.abs(hz - whole) <= tol + 1e-9 ? whole : hz;
  }

  function normalizeDxrTier(v) {
    if (typeof v !== 'number' || !Number.isFinite(v) || v < 0) return D.dxrTier;
    return v >= 10 ? v / 10 : v; // accepts 1.1 or the D3D12 enum value 11
  }

  function detectArch(vendorKey, gpuName, dxrTier) {
    const v = PROFILE_DATA.vendors[vendorKey];
    const name = typeof gpuName === 'string' ? gpuName : '';
    const rule = v.archRules.find((r) => new RegExp(r.pattern, 'i').test(name));
    if (rule) return { ...rule, fromNameRule: true };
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

  // The table row for this core count, and the core range it covers, as words.
  function subrenderRow(cores) {
    const rows = T.subrenderWorkers;
    const i = rows.findIndex((r) => r.maxLogicalCores === undefined || cores <= r.maxLogicalCores);
    const { workers, maxLogicalCores } = rows[i];
    const above = i > 0 ? rows[i - 1].maxLogicalCores : 0;
    let coresText = `${above + 1} to ${maxLogicalCores}`;
    if (i === 0) coresText = `${maxLogicalCores} or fewer`;
    else if (maxLogicalCores === undefined) coresText = `more than ${above}`;
    return { workers, coresText };
  }

  function cpuAndMemory(ramGb, cores) {
    const lowRam = ramGb <= T.lowRamMaxGb;
    const C = T.compileWorkers;
    const compileWorkersByCores = clamp(Math.min(Math.floor(cores * C.coreFraction), cores - C.coresKeptFree), C.min, C.max);
    const compileWorkersCap = lowRam ? Math.min(T.lowRamCompileWorkersMax, compileWorkersByCores) : compileWorkersByCores;
    const sub = subrenderRow(cores);
    const commitReserveGb = lowRam ? T.lowCommitReserveGb : T.standardCommitReserveGb;
    const ramReason = lowRam
      ? `${fmtGb(ramGb)} RAM (${T.lowRamMaxGb} GB or less): Low-Commit Safe Compile, with a ${commitReserveGb} GiB commit reserve, compile workers capped at ${T.lowRamCompileWorkersMax} and sparse tiled-UMA eviction on, so shader compiles cannot run the PC out of memory.`
      : `${fmtGb(ramGb)} RAM: standard compile with a ${commitReserveGb} GiB commit reserve; sparse tiled-UMA eviction is not needed.`;
    const compileRule = `${Math.round(C.coreFraction * 100)}% of the cores with ${C.coresKeptFree} left free, kept between ${C.min} and ${C.max}`;
    const cpuReason = `${cores} logical cores: ${sub.workers} subrender workers (the setting for ${sub.coresText} cores), ` +
      `${compileWorkersCap} compile workers (${compileRule}${lowRam ? `, then the low-RAM cap of ${T.lowRamCompileWorkersMax}` : ''}).`;
    return {
      lowRam, compileWorkersCap, compileWorkersByCores, subrenderWorkers: sub.workers,
      subrenderCoresText: sub.coresText, commitReserveGb, ramReason, cpuReason,
    };
  }

  // The highest on-screen rate to ask for. With VRR off it is the display itself; otherwise it
  // stays under the refresh so the display does not leave its VRR range.
  function fpsCap(displayHz, displayHzGate, vrr) {
    if (vrr === 'no') return displayHz;
    const under = displayHz - T.vrrCapHeadroomFps;
    if (displayHzGate < T.vrrCapFormulaMinHz) return under;
    const k = T.vrrCapFormulaConstant;
    return Math.min(under, Math.floor((displayHz * k) / (displayHz + k)));
  }

  // "certain": the hardware or the user's answer settles it. "estimate": a sensible starting
  // point that was not measured on this PC.
  function certaintyOf({ upscalerKnown, gpuGenConfirmed, frameGenBlock, targetFps, displayHz, displayDetected, ramDetected, vrr, vramGiven }) {
    const sure = (yes) => (yes ? 'certain' : 'estimate');
    const frameGenHardwareCertain = frameGenBlock === 'fallback'
      || frameGenBlock === 'vendor'
      || (gpuGenConfirmed && (frameGenBlock === 'no-dlss' || frameGenBlock === 'arch'));
    return {
      upscaler: sure(upscalerKnown),
      upscalerQuality: 'estimate', // the output resolution is not detected yet
      frameGeneration: sure(frameGenHardwareCertain),
      targetFps: sure(vrr === 'no' && frameGenBlock !== null && displayDetected && targetFps === displayHz),
      compileWorkers: 'estimate',
      commitReserve: sure(ramDetected),
      prewarmMode: 'certain',
      subrenderWorkers: 'estimate',
      dred: 'certain',
      reflex: sure(frameGenHardwareCertain),
      anisotropy: 'certain',
      textureDetail: sure(vramGiven),
      cores: 'certain',
    };
  }

  function recommendHardwareProfile(input) {
    if (input === null || typeof input !== 'object' || Array.isArray(input)) {
      throw new TypeError('recommendHardwareProfile expects an object like { vendor, vramGb, ramGb, logicalCores, displayHz, dxrTier }');
    }
    const gpuName = typeof input.gpuName === 'string' ? input.gpuName : '';
    const vendor = normalizeVendor(input.vendor, gpuName);
    const vramGiven = typeof input.vramGb === 'number' && Number.isFinite(input.vramGb) && input.vramGb >= 0;
    const vramGb = vramGiven ? snapVram(input.vramGb) : D.vramGb;
    const ramDetected = typeof input.ramGb === 'number' && Number.isFinite(input.ramGb) && input.ramGb > 0;
    const ramGb = ramDetected ? input.ramGb : D.ramGb;
    const logicalCores = Math.floor(posNum(input.logicalCores, D.logicalCores)) || D.logicalCores;
    const rawHz = posNum(input.displayHz, D.displayHz);
    const rawHzNominal = snapDisplayHz(rawHz);
    const displayDetected = snapDisplayHz(posNum(input.displayHz, 0)) >= T.minValidDisplayHz;
    const displayHzExact = rawHzNominal >= T.minValidDisplayHz ? rawHz : D.displayHz;
    const displayHzGate = rawHzNominal >= T.minValidDisplayHz ? rawHzNominal : D.displayHz; // gates use the nominal rate within tolerance
    const displayHz = Math.round(displayHzExact); // fps targets and text use the rounded rate
    const dxrTier = normalizeDxrTier(input.dxrTier);
    const bias = BIASES.includes(input.bias) ? input.bias : 'balanced';
    const vrr = VRR_ANSWERS.includes(input.vrr) ? input.vrr : 'unsure';

    const cm = cpuAndMemory(ramGb, logicalCores);
    const ramTag = cm.lowRam ? 'lowcommit' : 'std';
    const integratedByName = new RegExp(T.integratedNamePattern, 'i').test(gpuName);
    const discrete = vendor !== 'unknown' && vramGb >= T.discreteMinVramGb && !integratedByName;
    const dred = PROFILE_DATA.dred.mode;
    const prewarmMode = 'smart';
    const anisotropy = bias === 'performance' ? 8 : 16;
    const cores = 'fast';
    const dredReason = `DRED ${dred}: its GPU crash breadcrumbs cost about ${PROFILE_DATA.dred.costPercentMin} to ${PROFILE_DATA.dred.costPercentMax}% of performance, so they are only worth it while diagnosing GPU crashes.`;

    if (!discrete) {
      const F = PROFILE_DATA.fallback;
      let why;
      if (vendor === 'unknown') why = 'GPU vendor not recognised as NVIDIA, AMD or Intel';
      else if (integratedByName) why = `${PROFILE_DATA.vendors[vendor].label} GPU "${gpuName}" is an integrated chip by name (its ${fmtGb(vramGb)} is shared system memory)`;
      else if (!vramGiven) why = `${PROFILE_DATA.vendors[vendor].label} GPU with VRAM not given, so it is treated as integrated`;
      else why = `${PROFILE_DATA.vendors[vendor].label} GPU looks integrated (${fmtGb(vramGb)} dedicated VRAM, under ${T.discreteMinVramGb} GB)`;
      const targetFps = Math.min(F.targetFps, displayHz);
      const textureDetail = '1';
      const reflex = 'on';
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
          dredReason,
        ].join(' '),
        vendor,
        arch: 'unknown',
        archLabel: 'Unknown or integrated GPU',
        frameGenEnabled: false,
        descriptorHeapMode: F.descriptorHeapMode,
        vramShieldMiB: F.vramShieldMiB,
        lowCommitSafeCompile: cm.lowRam,
        bias,
        vrr,
        displayHz,
        outputFpsCap: targetFps,
        frameGenBlock: 'fallback',
        upscalerQuality: 'Native AA',
        baseUpscalerQuality: 'Native AA',
        compileWorkersByCores: cm.compileWorkersByCores,
        subrenderCoresText: cm.subrenderCoresText,
        prewarmMode,
        dred,
        reflex,
        anisotropy,
        textureDetail,
        cores,
        certainty: certaintyOf({ upscalerKnown: true, gpuGenConfirmed: false, frameGenBlock: 'fallback', targetFps, displayHz, displayDetected, ramDetected, vrr, vramGiven: false }),
      };
    }

    const V = PROFILE_DATA.vendors[vendor];
    const arch = detectArch(vendor, gpuName, dxrTier);
    const baseTier = vramGb >= T.upscalerQualityMinVramGb ? 'Quality' : 'Balanced';
    const tier = QUALITY_TIERS[QUALITY_TIERS.indexOf(baseTier) + BIAS_STEP[bias]];
    const vramWhy = baseTier === 'Quality'
      ? `${T.upscalerQualityMinVramGb} GB or more VRAM, so the sharper Quality mode fits`
      : `under ${T.upscalerQualityMinVramGb} GB VRAM, so Balanced renders at a lower internal resolution and saves memory`;
    const tierWhy = tier === baseTier
      ? vramWhy
      : `${vramWhy}; the ${bias} bias moves it one step ${bias === 'quality' ? 'sharper' : 'lower'} to ${tier}`;
    const highRefresh = displayHzGate >= T.highRefreshMinHz;
    const reasons = [];

    // Upscaler. Frame generation needs DLSS on an architecture that has it, no quality bias,
    // and a frame rate before generation that is still playable; the hardware is checked first.
    const dlss = vendor === 'nvidia' && arch.dlss === true;
    const outputFpsCap = fpsCap(displayHz, displayHzGate, vrr);
    const baseFps = Math.floor(outputFpsCap / T.frameGenMultiplier);
    let frameGenBlock = null;
    if (vendor !== 'nvidia') frameGenBlock = 'vendor';
    else if (!dlss) frameGenBlock = 'no-dlss';
    else if (!arch.frameGen) frameGenBlock = 'arch';
    else if (bias === 'quality') frameGenBlock = 'bias';
    else if (baseFps < T.frameGenMinBaseFps) frameGenBlock = 'refresh';
    const frameGenEnabled = frameGenBlock === null;

    let upscalerMode;
    if (dlss) {
      upscalerMode = `DLSS SR ${tier}`;
      reasons.push(`${V.label} ${arch.label} with ${fmtGb(vramGb)} VRAM: DLSS Super Resolution ${tier} (${tierWhy}).`);
      if (frameGenEnabled) {
        upscalerMode += ' + DLSS Frame Gen';
        reasons.push(`DLSS Frame Generation on: ${arch.label} supports it and the display leaves room for ${baseFps} fps before generation (${T.frameGenMinBaseFps} or more is needed).`);
      } else if (frameGenBlock === 'bias') {
        reasons.push('DLSS Frame Generation off: the quality bias keeps every frame fully rendered.');
      } else if (frameGenBlock === 'refresh') {
        reasons.push(`DLSS Frame Generation off: the ${displayHz} Hz display allows a ${outputFpsCap} fps cap, so the game would run at only ${baseFps} fps before generation, below the ${T.frameGenMinBaseFps} fps it needs.`);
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
      reasons.push(vrr === 'no'
        ? 'Present: Reflex low-latency mode, paired with Frame Generation (this display has no VRR).'
        : 'Present: Reflex low-latency mode with VRR, which Frame Generation needs for even pacing.');
    } else if (vrr === 'yes' || (vrr === 'unsure' && (vendor !== 'nvidia' || highRefresh))) {
      presentMode = 'vrr-tearing-qpc';
      reasons.push('Present: VRR with tearing allowed, frames paced by the monotonic QPC clock so frame times stay even.');
    } else {
      presentMode = 'flip-discard-vsync';
      reasons.push(`Present: flip-discard locked to vsync on the ${displayHz} Hz display.`);
    }

    // The Runtime's frame rate is the title's own: with Frame Generation on, the screen shows more.
    const targetFps = frameGenEnabled ? baseFps : outputFpsCap;
    if (frameGenEnabled) {
      reasons.push(`Target ${targetFps} fps for the game itself; Frame Generation shows about ${targetFps * T.frameGenMultiplier} fps on the ${displayHz} Hz display.`);
    } else if (targetFps === displayHz) {
      reasons.push(`Target ${targetFps} fps, matching the display.`);
    } else {
      reasons.push(`Target ${targetFps} fps, ${displayHz - targetFps} under the ${displayHz} Hz refresh so a VRR display stays inside its range.`);
    }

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

    reasons.push(cm.ramReason, cm.cpuReason, dredReason);

    // Only an NVIDIA card whose generation is not in its name is a guess.
    const gpuGenConfirmed = arch.fromNameRule === true;
    const upscalerKnown = vendor !== 'nvidia' || gpuGenConfirmed;
    const reflex = vendor === 'nvidia' && frameGenEnabled ? 'boost' : 'on';
    const textureDetail = vramGb <= 8 ? '1' : 'full';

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
      bias,
      vrr,
      displayHz,
      outputFpsCap,
      frameGenBlock,
      upscalerQuality: tier,
      baseUpscalerQuality: baseTier,
      compileWorkersByCores: cm.compileWorkersByCores,
      subrenderCoresText: cm.subrenderCoresText,
      prewarmMode,
      dred,
      reflex,
      anisotropy,
      textureDetail,
      cores,
      certainty: certaintyOf({ upscalerKnown, gpuGenConfirmed, frameGenBlock, targetFps, displayHz, displayDetected, ramDetected, vrr, vramGiven }),
    };
  }

  return Object.freeze({ PROFILE_DATA, recommendHardwareProfile });
}
