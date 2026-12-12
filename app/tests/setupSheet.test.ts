import { describe, expect, it } from 'vitest';
import { recommendForHost, type AutoDetectProbe, type AutoDetectResult } from '../src/contracts/autoDetect';
import { launchSettingsFor, planRuntimeEnv } from '../src/contracts/launch';
import { LAUNCH_SETTING_IDS, hardwareFingerprint, launchValue, type LaunchSettingId, type SettingsState } from '../src/contracts/settingOrigins';
import {
  applyTicked,
  buildSetupSheet,
  defaultTicks,
  hardwareChanged,
  normalizeTicks,
  reconcileTicks,
  toggleTick,
  vrrChangesTarget,
} from '../src/contracts/setupSheet';
import { STOCK_PROFILES, clampProfileForHardware, type HardwareVendor } from '../src/contracts/telemetry';

function probe(over: Partial<AutoDetectProbe> = {}): AutoDetectProbe {
  return {
    adapter_name: 'Example GeForce RTX 4070',
    vendor_id: 0x10de,
    vendor_profile: 'nvidia-rtx',
    dedicated_vram_mb: 12 * 1024,
    dxr_tier: '1.1',
    cpu_logical_cores: 16,
    display_refresh_hz: 144,
    total_ram_mb: 32 * 1024,
    ...over,
  };
}

const PROBES: Record<string, AutoDetectProbe | null> = {
  rtx40: probe(),
  rtx20: probe({ adapter_name: 'Example GeForce RTX 2060', dedicated_vram_mb: 6 * 1024, display_refresh_hz: 60, cpu_logical_cores: 8 }),
  amd: probe({ adapter_name: 'Example Radeon RX 7800 XT', vendor_id: 0x1002, vendor_profile: 'amd-rdna', dedicated_vram_mb: 16 * 1024 }),
  intel: probe({ adapter_name: 'Example Arc B580', vendor_id: 0x8086, vendor_profile: 'intel-arc', dxr_tier: '1.1' }),
  integrated: probe({ adapter_name: 'Example UHD Graphics', vendor_id: 0x8086, dedicated_vram_mb: 128 }),
  none: null,
};

/** A hand-made recommendation so the sheet logic is tested apart from the tuning rules. */
function fakeRec(over: Partial<AutoDetectResult['profile']> = {}, vendor: AutoDetectResult['vendor'] = 'nvidia-rtx'): AutoDetectResult {
  const base = recommendForHost(PROBES.rtx40);
  const profile = { ...base.profile, ...over };
  return { ...base, vendor, profile };
}

const current = (over: Partial<SettingsState['profile']> = {}, overrides: Record<string, string> = {}): SettingsState => ({
  profile: { ...STOCK_PROFILES[1], ...over },
  overrides,
});

describe('the setup sheet: one row per launch setting, now against recommended', () => {
  it('lists the nine launch settings in order, each with a reason and a Certain or Estimate tag', () => {
    for (const [name, p] of Object.entries(PROBES)) {
      const rows = buildSetupSheet(current(), recommendForHost(p), []);
      expect(rows.map((r) => r.id), name).toEqual(LAUNCH_SETTING_IDS);
      for (const r of rows) {
        expect(r.label.length, `${name} ${r.id}`).toBeGreaterThan(0);
        expect(r.now.length, `${name} ${r.id}`).toBeGreaterThan(0);
        expect(r.recommended.length, `${name} ${r.id}`).toBeGreaterThan(0);
        expect(r.reason.length, `${name} ${r.id}`).toBeGreaterThan(10);
        expect(['certain', 'estimate'], `${name} ${r.id}`).toContain(r.certainty);
      }
    }
  });

  it('marks a row the same when the value already matches, and shows values in words', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', targetFps: 141, targetFrameMs: 7.09, presentMode: 'frame_gen_dlss_g' });
    const rows = buildSetupSheet(current({ upscalerMode: 'dlss_sr', targetFps: 60, presentMode: 'vsync' }), rec, []);
    const by = Object.fromEntries(rows.map((r) => [r.id, r]));
    expect(by.upscaler.same).toBe(true);
    expect(by.upscaler.now).toBe('DLSS');
    expect(by['target-fps'].same).toBe(false);
    expect(by['target-fps'].now).toBe('60 FPS');
    expect(by['target-fps'].recommended).toBe('141 FPS');
    expect(by['frame-generation'].now).toBe('Off');
    expect(by['frame-generation'].recommended).toBe('On (DLSS 2x)');
  });

  it('starts changed rows ticked, but a value the user set by hand starts unticked and says so', () => {
    const rec = fakeRec({ targetFps: 141, compileWorkersCap: 9 });
    const rows = buildSetupSheet(current({ targetFps: 60, compileWorkersCap: 4 }), rec, ['target-fps']);
    const fps = rows.find((r) => r.id === 'target-fps')!;
    expect(fps.userSet).toBe(true);
    const ticks = defaultTicks(rows);
    expect(ticks).toContain('compile-workers');
    expect(ticks).not.toContain('target-fps');
    for (const r of rows) if (r.same) expect(ticks).not.toContain(r.id);
  });

  it('holds the FPS cap unticked until the G-SYNC/FreeSync question is answered', () => {
    const rec = fakeRec({ targetFps: 141, compileWorkersCap: 9 });
    const rows = buildSetupSheet(current({ targetFps: 60, compileWorkersCap: 4 }), rec, []);
    expect(defaultTicks(rows, { vrrAnswered: false })).not.toContain('target-fps');
    expect(defaultTicks(rows, { vrrAnswered: false })).toContain('compile-workers');
    expect(defaultTicks(rows, { vrrAnswered: true })).toContain('target-fps');
  });
});

describe('Apply changes only the ticked rows', () => {
  const rec = fakeRec({ targetFps: 141, targetFrameMs: 7.09, compileWorkersCap: 9, subrenderWorkers: 7, upscalerMode: 'dlss_sr' });
  const before = current({ targetFps: 60, targetFrameMs: 16.67, compileWorkersCap: 4, subrenderWorkers: 5, upscalerMode: 'fsr' });

  it('leaves every unticked value as it was and moves the frame budget with the FPS', () => {
    const out = applyTicked(before, rec, ['target-fps'], ['target-fps', 'compile-workers'], 'nvidia-rtx');
    expect(out.state.profile.targetFps).toBe(141);
    expect(out.state.profile.targetFrameMs).toBeCloseTo(1000 / 141, 1);
    expect(out.state.profile.compileWorkersCap).toBe(4);
    expect(out.state.profile.subrenderWorkers).toBe(5);
    expect(out.state.profile.upscalerMode).toBe('fsr');
    expect(out.applied).toEqual(['target-fps']);
  });

  it('applied rows stop counting as hand-set; the others stay hand-set', () => {
    const out = applyTicked(before, rec, ['target-fps'], ['target-fps', 'compile-workers'], 'nvidia-rtx');
    expect(out.touched).toEqual(['compile-workers']);
  });

  it('names the profile Auto-Detected once anything is applied, and keeps it when nothing is', () => {
    expect(applyTicked(before, rec, ['compile-workers'], [], 'nvidia-rtx').state.profile.id).toBe('auto-detected');
    expect(applyTicked(before, rec, [], [], 'nvidia-rtx').state.profile.id).toBe(before.profile.id);
  });

  it('says how many were applied and which LARP_ values the next launch sends', () => {
    const out = applyTicked(before, rec, ['target-fps', 'compile-workers'], [], 'nvidia-rtx');
    expect(out.summary).toBe('Applied 2 of 13. Sent at the next launch: LARP_FRAME_RATE=141, LARP_PIPELINE_WORKERS=9.');
    expect(applyTicked(before, rec, [], [], 'nvidia-rtx').summary).toBe('Nothing applied. Your settings are unchanged.');
  });

  it('applies commit reserve and pre-warm mode when ticked and names their LARP_ vars', () => {
    const start = current({ commitReserveGb: 8 }, { 'shader-prewarm': 'Full Pre-warm' });
    const out = applyTicked(start, rec, ['commit-reserve', 'prewarm-mode'], [], 'nvidia-rtx');
    expect(out.state.profile.commitReserveGb).toBe(4);
    expect(out.state.overrides['shader-prewarm']).toBe('Smart Pre-warm');
    expect(out.summary).toBe(
      'Applied 2 of 13. Sent at the next launch: LARP_COMMIT_RESERVE_GB=4, LARP_PREWARM_MODE=smart.'
    );
  });

  it('a value turned off shows as not sent', () => {
    const on = current({}, { 'dred-mode': 'Always On (Diag)' });
    const out = applyTicked(on, rec, ['dred'], [], 'nvidia-rtx');
    expect(out.state.overrides['dred-mode']).toBe('Off');
    expect(out.summary).toBe('Applied 1 of 13. Not sent at the next launch: LARP_D3D12_DRED.');
  });

  it('takes the detected GPU vendor, and keeps the current one when detection failed', () => {
    expect(applyTicked(before, fakeRec({}, 'amd-rdna'), [], [], 'nvidia-rtx').vendor).toBe('amd-rdna');
    expect(applyTicked(before, fakeRec({}, 'unknown'), [], [], 'intel-arc').vendor).toBe('intel-arc');
  });
});

describe('frame generation and the upscaler tick together', () => {
  const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
  // Same FPS target as the recommendation, so only the upscaler link is in play here.
  const native = current({ upscalerMode: 'native', presentMode: 'vsync', targetFps: rec.profile.targetFps });

  it('ticking frame generation while the upscaler is off ticks the upscaler too', () => {
    const rows = buildSetupSheet(native, rec, ['upscaler', 'frame-generation']);
    expect(toggleTick(rows, [], 'frame-generation').sort()).toEqual(['frame-generation', 'upscaler']);
  });

  it('unticking the upscaler then unticks frame generation', () => {
    const rows = buildSetupSheet(native, rec, []);
    expect(toggleTick(rows, ['frame-generation', 'upscaler'], 'upscaler')).toEqual([]);
  });

  it('turning the upscaler off while frame generation is on also turns frame generation off', () => {
    const safe = recommendForHost(PROBES.none);
    const fg = current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
    const rows = buildSetupSheet(fg, safe, []);
    expect(toggleTick(rows, [], 'upscaler').sort()).toEqual(['frame-generation', 'upscaler']);
  });
});

describe('a hand-set value is never pulled in, and a value the detected GPU cannot run is shown, not hidden', () => {
  it('frame generation does not tick a hand-set upscaler: it stays off instead', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
    const rows = buildSetupSheet(current({ upscalerMode: 'native', presentMode: 'vsync' }), rec, ['upscaler']);
    const ticks = defaultTicks(rows);
    expect(ticks).not.toContain('upscaler');
    expect(ticks).not.toContain('frame-generation');
  });

  it('a DLSS value on a detected AMD card is a forced row: ticked, locked, counted and no longer hand-set', () => {
    const amd = recommendForHost(PROBES.amd);
    const start = current({ upscalerMode: 'dlss_sr', presentMode: 'vsync' });
    const rows = buildSetupSheet(start, amd, ['upscaler'], 'nvidia-rtx');
    const up = rows.find((r) => r.id === 'upscaler')!;
    expect(up.forced).toBe('This AMD card cannot run DLSS, so Apply changes it either way.');
    const fg = buildSetupSheet(current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' }), amd, [], 'nvidia-rtx').find((r) => r.id === 'frame-generation')!;
    expect(fg.forced).toBe('This AMD card cannot run DLSS Frame Generation, so Apply changes it either way.');
    const rr = buildSetupSheet(current({ upscalerMode: 'dlss_rr' }), amd, [], 'nvidia-rtx').find((r) => r.id === 'upscaler')!;
    expect(rr.forced).toBe('This AMD card cannot run DLSS Ray Reconstruction, so Apply changes it either way.');
    expect(defaultTicks(rows)).toContain('upscaler');
    expect(toggleTick(rows, defaultTicks(rows), 'upscaler')).toContain('upscaler');
    const out = applyTicked(start, amd, ['target-fps'], ['upscaler'], 'nvidia-rtx');
    expect(out.state.profile.upscalerMode).toBe('fsr');
    expect(out.applied).toContain('upscaler');
    expect(out.touched).not.toContain('upscaler');
    expect(out.summary).toMatch(new RegExp(`Applied ${out.applied.length} of 13`));
  });

  it('the same vendor, or a vendor detection could not confirm, forces nothing', () => {
    const start = current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
    for (const r of buildSetupSheet(start, recommendForHost(PROBES.rtx40), [], 'nvidia-rtx')) expect(r.forced).toBeNull();
    for (const r of buildSetupSheet(start, recommendForHost(PROBES.none), [], 'nvidia-rtx')) expect(r.forced).toBeNull();
  });
});

describe('frame generation and the FPS target change together', () => {
  // With frame generation on, the target is the game's own rate (half the cap), so the two are one decision.
  const detectAndApply = (state: SettingsState, bias: 'quality' | 'balanced', vrr: 'yes' | 'unsure') => {
    const rec = recommendForHost(PROBES.rtx40, { bias, vrr });
    const rows = buildSetupSheet(state, rec, [], 'nvidia-rtx');
    const out = applyTicked(state, rec, defaultTicks(rows, { vrrAnswered: vrr !== 'unsure' }), [], 'nvidia-rtx');
    return { rec, state: out.state, env: new Map(planRuntimeEnv(launchSettingsFor(out.state.profile, true, out.state.overrides)).set) };
  };

  it('while the display answer is Not sure, frame generation waits with the FPS row (no 2x at the full cap)', () => {
    const first = detectAndApply(current(), 'quality', 'yes');
    const second = detectAndApply(first.state, 'balanced', 'unsure');
    expect(second.env.get('LARP_FRAME_GENERATION')).toBe(first.env.get('LARP_FRAME_GENERATION'));
    expect(second.env.get('LARP_FRAME_RATE')).toBe(first.env.get('LARP_FRAME_RATE'));
  });

  it('while the display answer is Not sure, frame generation does not go off and leave the halved rate', () => {
    const first = detectAndApply(current(), 'balanced', 'yes');
    const second = detectAndApply(first.state, 'quality', 'unsure');
    expect(second.env.get('LARP_FRAME_GENERATION')).toBe(first.env.get('LARP_FRAME_GENERATION'));
    expect(second.env.get('LARP_FRAME_RATE')).toBe(first.env.get('LARP_FRAME_RATE'));
  });

  it('ticking frame generation ticks the FPS row; unticking the FPS row unticks frame generation', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 70 });
    const rows = buildSetupSheet(current({ upscalerMode: 'dlss_sr', presentMode: 'vsync', targetFps: 141 }), rec, []);
    expect(toggleTick(rows, [], 'frame-generation').sort()).toEqual(['frame-generation', 'target-fps']);
    expect(toggleTick(rows, ['frame-generation', 'target-fps'], 'target-fps')).toEqual([]);
  });

  it('a hand-set FPS target keeps frame generation unticked', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 70 });
    const rows = buildSetupSheet(current({ upscalerMode: 'dlss_sr', presentMode: 'vsync', targetFps: 141 }), rec, ['target-fps']);
    expect(defaultTicks(rows)).not.toContain('frame-generation');
  });
});

describe('the display question only matters when it changes the FPS target', () => {
  it('a confirmed RTX card: yes and no give different targets', () => {
    expect(vrrChangesTarget(PROBES.rtx40, 'balanced')).toBe(true);
  });
  it('an integrated GPU, or no probe: the safe 60 FPS either way', () => {
    expect(vrrChangesTarget(PROBES.integrated, 'balanced')).toBe(false);
    expect(vrrChangesTarget(PROBES.none, 'balanced')).toBe(false);
  });
});

describe('unticking a row releases the hand-set rows its links pulled in', () => {
  it('FPS route: tick then untick the FPS row leaves a hand-set upscaler alone', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 70 });
    const rows = buildSetupSheet(current({ upscalerMode: 'native', presentMode: 'vsync', targetFps: 141 }), rec, ['upscaler'], 'nvidia-rtx');
    const open = defaultTicks(rows);
    const on = toggleTick(rows, open, 'target-fps', []);
    expect(on).toEqual(expect.arrayContaining(['target-fps', 'frame-generation', 'upscaler']));
    expect(toggleTick(rows, on, 'target-fps', [])).toEqual(open);
  });

  it('safe fallback: tick then untick the upscaler leaves hand-set frame generation and FPS alone', () => {
    const rec = recommendForHost(null);
    const rows = buildSetupSheet(current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 120 }), rec, ['frame-generation', 'target-fps'], 'nvidia-rtx');
    const open = defaultTicks(rows);
    const on = toggleTick(rows, open, 'upscaler', []);
    expect(on).toEqual(expect.arrayContaining(['upscaler', 'frame-generation', 'target-fps']));
    expect(toggleTick(rows, on, 'upscaler', [])).toEqual(open);
  });

  it('a hand-set row the user ticked on purpose stays ticked when another row is unticked', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 70 });
    const rows = buildSetupSheet(current({ upscalerMode: 'native', presentMode: 'vsync', targetFps: 141 }), rec, ['upscaler'], 'nvidia-rtx');
    const withUpscaler = toggleTick(rows, defaultTicks(rows), 'upscaler', []);
    const both = toggleTick(rows, withUpscaler, 'target-fps', ['upscaler']);
    expect(toggleTick(rows, both, 'target-fps', ['upscaler'])).toContain('upscaler');
  });

  it('over every probe, start and hand-set pair: tick then untick any unticked row gives back the opening ticks', () => {
    const starts = [current(), current({ upscalerMode: 'native', presentMode: 'vsync', targetFps: 144 }), current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 120 })];
    const handSets: LaunchSettingId[][] = [[], ['upscaler'], ['frame-generation', 'target-fps'], ['upscaler', 'target-fps']];
    for (const [name, p] of Object.entries(PROBES)) {
      for (const vrr of ['yes', 'unsure'] as const) {
        const rec = recommendForHost(p, { vrr });
        for (const start of starts) {
          for (const hand of handSets) {
            const rows = buildSetupSheet(start, rec, hand, 'nvidia-rtx');
            const open = defaultTicks(rows, { vrrAnswered: vrr !== 'unsure' });
            for (const r of rows) {
              if (r.same || open.includes(r.id)) continue;
              const opts = { vrrAnswered: vrr !== 'unsure' };
              const on = toggleTick(rows, open, r.id, [], opts);
              expect(toggleTick(rows, on, r.id, [], opts), `${name}/${vrr}/${hand}/${r.id}`).toEqual(open);
            }
          }
        }
      }
    }
  });
});

describe('a row the user ticked on purpose stays ticked', () => {
  it('unticking an unrelated row keeps a picked frame generation and the partners it needs', () => {
    const rec = recommendForHost(PROBES.rtx40, { vrr: 'yes' });
    const start = current({ upscalerMode: 'dlss_sr', presentMode: 'vsync', targetFps: 50 });
    const rows = buildSetupSheet(start, rec, ['target-fps'], 'nvidia-rtx');
    const open = defaultTicks(rows);
    const withFg = toggleTick(rows, open, 'frame-generation', []);
    expect(withFg).toEqual(expect.arrayContaining(['frame-generation', 'target-fps']));
    const after = toggleTick(rows, withFg, 'compile-workers', ['frame-generation']);
    expect(after).toEqual(expect.arrayContaining(['frame-generation', 'target-fps']));
    expect(after).not.toContain('compile-workers');
  });

  it('an All Settings edit that makes the pick match releases the hand-set partner it had pulled in', () => {
    const rec = recommendForHost(PROBES.rtx20, { vrr: 'yes' });
    const startState = current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 120 });
    const rows = buildSetupSheet(startState, rec, ['target-fps'], 'nvidia-rtx');
    const ticked = toggleTick(rows, defaultTicks(rows), 'frame-generation', []);
    expect(ticked).toContain('target-fps');
    // The user turns frame generation off in All Settings: that row now matches.
    const edited = { ...startState, profile: { ...startState.profile, presentMode: 'vsync' as const } };
    const after = buildSetupSheet(edited, rec, ['target-fps', 'frame-generation'], 'nvidia-rtx');
    const next = reconcileTicks(after, ticked, ['target-fps'], ['target-fps', 'frame-generation'], rows, ['frame-generation']);
    expect(next).not.toContain('target-fps');
  });

  it('random tick/untick sequences: picks outside the linked group survive, and every hand-set tick is a pick, forced, or a pick\'s partner', () => {
    let seed = 12345;
    const rand = (n: number) => {
      seed = (seed * 1103515245 + 12345) % 2147483648;
      return seed % n;
    };
    const LINKED = new Set<LaunchSettingId>(['upscaler', 'frame-generation', 'target-fps']);
    const starts = [current(), current({ upscalerMode: 'native', presentMode: 'vsync', targetFps: 50 }), current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g', targetFps: 120 })];
    const handSets: LaunchSettingId[][] = [[], ['upscaler'], ['target-fps'], ['frame-generation', 'target-fps'], ['compile-workers', 'upscaler']];
    for (let run = 0; run < 1500; run++) {
      const p = Object.values(PROBES)[rand(6)];
      const vrr = (['yes', 'no', 'unsure'] as const)[rand(3)];
      const opts = { vrrAnswered: vrr !== 'unsure' };
      const rows = buildSetupSheet(starts[rand(3)], recommendForHost(p, { vrr }), handSets[rand(5)], (['nvidia-rtx', 'amd-rdna'] as const)[rand(2)]);
      let ticked = defaultTicks(rows, opts);
      let picks: LaunchSettingId[] = [];
      for (let step = 0; step < 8; step++) {
        const changeable = rows.filter((r) => !r.same);
        if (changeable.length === 0) break;
        const id = changeable[rand(changeable.length)].id;
        const turningOn = !ticked.includes(id);
        const livePicks = picks.filter((x) => ticked.includes(x));
        const before = ticked;
        ticked = toggleTick(rows, ticked, id, livePicks, opts);
        picks = turningOn ? [...livePicks, id] : livePicks.filter((x) => x !== id);
        const tag = `run ${run} step ${step} ${turningOn ? '+' : '-'}${id}`;
        if (!turningOn) {
          for (const pk of livePicks) {
            if (pk === id || !before.includes(pk)) continue;
            if (LINKED.has(pk) && LINKED.has(id)) continue;
            expect(ticked, `${tag}: pick ${pk} lost`).toContain(pk);
          }
        }
        const allowed = normalizeTicks(rows, picks.filter((x) => ticked.includes(x)));
        for (const r of rows) {
          if (r.userSet && !r.forced && ticked.includes(r.id)) {
            const detail = rows.map((x) => `${x.id}:${x.nowValue}->${x.recValue}${x.userSet ? ' hand' : ''}${x.forced ? ' forced' : ''}${x.same ? ' same' : ''}`).join('; ');
            expect(allowed, `${tag}: hand-set ${r.id} ticked | before ${before} | picks ${livePicks} | ${JSON.stringify(opts)} | ${detail}`).toContain(r.id);
          }
        }
      }
    }
  });
});

describe('a start with frame generation on and no upscaler (selectable in All Settings)', () => {
  it('unticking the upscaler leaves nothing ticked: an "Already set" row is never pulled in', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
    const rows = buildSetupSheet(current({ upscalerMode: 'native', presentMode: 'frame_gen_dlss_g', targetFps: rec.profile.targetFps }), rec, []);
    expect(rows.find((r) => r.id === 'frame-generation')!.same).toBe(true);
    expect(toggleTick(rows, ['upscaler'], 'upscaler')).toEqual([]);
  });

  it('both set by hand: frame generation is neither ticked nor locked', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'tearing_vrr' });
    const rows = buildSetupSheet(current({ upscalerMode: 'native', presentMode: 'frame_gen_dlss_g', targetFps: rec.profile.targetFps }), rec, ['upscaler', 'frame-generation']);
    expect(defaultTicks(rows)).not.toContain('frame-generation');
    expect(toggleTick(rows, ['frame-generation'], 'frame-generation')).not.toContain('frame-generation');
  });
});

describe('ticks stay true while settings change under an open sheet', () => {
  it('a hand-set row the user ticked, then changed again in All Settings, is unticked', () => {
    // Frame generation and the upscaler already match, so no link is in play: only the re-edit.
    const rec = fakeRec({ targetFps: 141, upscalerMode: 'dlss_sr', presentMode: 'vsync' });
    const before = buildSetupSheet(current({ targetFps: 60, upscalerMode: 'dlss_sr', presentMode: 'vsync' }), rec, ['target-fps']);
    const after = buildSetupSheet(current({ targetFps: 90, upscalerMode: 'dlss_sr', presentMode: 'vsync' }), rec, ['target-fps']);
    expect(reconcileTicks(after, ['target-fps'], ['target-fps'], ['target-fps'], after)).toContain('target-fps');
    expect(reconcileTicks(after, ['target-fps'], ['target-fps'], ['target-fps'], before)).not.toContain('target-fps');
  });

  it('a row the user sets by hand while the sheet is open is unticked; a row that now matches drops out', () => {
    const rec = fakeRec({ targetFps: 141, compileWorkersCap: 12, upscalerMode: 'native', presentMode: 'vsync' });
    const before = buildSetupSheet(current({ targetFps: 60, compileWorkersCap: 2, upscalerMode: 'native', presentMode: 'vsync' }), rec, []);
    const ticked = defaultTicks(before);
    expect(ticked).toEqual(expect.arrayContaining(['target-fps', 'compile-workers']));
    // In All Settings the user types 90 FPS (hand-set) and sets compile workers to 12 (now matches).
    const after = buildSetupSheet(current({ targetFps: 90, compileWorkersCap: 12, upscalerMode: 'native', presentMode: 'vsync' }), rec, ['target-fps', 'compile-workers']);
    const next = reconcileTicks(after, ticked, [], ['target-fps', 'compile-workers']);
    expect(next).not.toContain('target-fps');
    expect(next).not.toContain('compile-workers');
  });

  it('keeps frame generation and the upscaler whole after reconciling', () => {
    const rec = fakeRec({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' });
    const start = current({ upscalerMode: 'native', presentMode: 'vsync' });
    const ticked = defaultTicks(buildSetupSheet(start, rec, []));
    expect(ticked).toEqual(expect.arrayContaining(['upscaler', 'frame-generation']));
    // The user hand-sets the upscaler while the sheet is open: frame generation cannot go on alone.
    const after = buildSetupSheet(start, rec, ['upscaler']);
    const next = reconcileTicks(after, ticked, [], ['upscaler']);
    expect(next).not.toContain('upscaler');
    expect(next).not.toContain('frame-generation');
  });
});

describe('every tick combination gives a setup the Runtime takes whole', () => {
  const ids = LAUNCH_SETTING_IDS;
  const starts: Array<[string, SettingsState, HardwareVendor]> = [
    ['stock baseline', current({ ...STOCK_PROFILES[0] }), 'nvidia-rtx'],
    ['native vsync', current({ upscalerMode: 'native', presentMode: 'vsync' }), 'amd-rdna'],
    ['dlss fg', current({ upscalerMode: 'dlss_sr', presentMode: 'frame_gen_dlss_g' }, { 'dred-mode': 'Always On (Diag)' }), 'nvidia-rtx'],
  ];
  for (const [probeName, p] of Object.entries(PROBES)) {
    for (const [startName, start, vendor] of starts) {
      it(`${probeName} from ${startName}`, () => {
        const rec = recommendForHost(p);
        const rows = buildSetupSheet(start, rec, [], vendor);
        for (let mask = 0; mask < 1 << ids.length; mask++) {
          const picked: LaunchSettingId[] = ids.filter((_, i) => mask & (1 << i));
          const ticked = normalizeTicks(rows, picked);
          const out = applyTicked(start, rec, ticked, [], vendor);
          const tag = `${probeName}/${startName}/${picked.join(',')}`;
          // Frame generation and the FPS target change together when both differ.
          const fgRow = rows.find((r) => r.id === 'frame-generation')!;
          const fpsRow = rows.find((r) => r.id === 'target-fps')!;
          if (!fgRow.same && !fpsRow.same) {
            expect(ticked.includes('frame-generation'), `${tag}: FG without its FPS`).toBe(ticked.includes('target-fps'));
          }
          // Nothing changes that the sheet did not show as ticked (by the user, or forced).
          for (const id of ids) {
            if (launchValue(id, start) !== launchValue(id, out.state)) {
              expect(ticked, `${tag}: ${id} changed unticked`).toContain(id);
              expect(out.applied, `${tag}: ${id} changed but not counted`).toContain(id);
            }
          }
          expect(clampProfileForHardware(out.state.profile, out.vendor), tag).toEqual(out.state.profile);
          const plan = planRuntimeEnv(launchSettingsFor(out.state.profile, true, out.state.overrides));
          expect(plan.warnings, tag).toEqual([]);
          const sent = Object.fromEntries(plan.set);
          if (sent.LARP_FRAME_GENERATION) expect(['dlss', 'fsr'], tag).toContain(sent.LARP_UPSCALER);
          expect(sent.LARP_UPSCALER ?? 'off', tag).not.toMatch(/xess|rr/i);
        }
        // 2^13 tick combinations per case: under 1 s locally, but over the
        // 5 s default on a shared CI runner. Same checks, longer limit.
      }, 60_000);
    }
  }
});

describe('hardware change since the last Auto-Detect', () => {
  const p = probe();
  it('is only flagged when a saved fingerprint differs from this PC', () => {
    expect(hardwareChanged(null, p)).toBe(false);
    expect(hardwareChanged(hardwareFingerprint(p), p)).toBe(false);
    expect(hardwareChanged(hardwareFingerprint(p), probe({ dedicated_vram_mb: 16 * 1024 }))).toBe(true);
    expect(hardwareChanged(hardwareFingerprint(p), null)).toBe(false);
  });
});
