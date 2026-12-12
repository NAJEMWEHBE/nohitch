/// <reference types="vite/client" />
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { App } from '../src/App';
import { PreflightPanel } from '../src/components/PreflightPanel';
import { ShaderInspectorPanel } from '../src/components/ShaderInspectorPanel';
import { StallDiagnosticsPanel } from '../src/components/StallDiagnosticsPanel';
import { TelemetryOscilloscope } from '../src/components/TelemetryOscilloscope';
import {
  describeCommit,
  describeRuntimeStatus,
  executeUserStop,
  isRuntimeErrorStatus,
  resolvePrimaryControls,
  type RuntimeProcessStatus,
} from '../src/contracts/launch';
import {
  adaptRuntimeStall,
  adaptRuntimeTelemetry,
  formatCpuGpuSplit,
  formatVramReadout,
  interpretStallEnvelope,
  interpretTelemetryEnvelope,
} from '../src/contracts/runtimeFeed';
import { NO_REPLACEMENT_SHADERS_LABEL, STOCK_PROFILES, type PreflightCheck } from '../src/contracts/telemetry';
import rawShaderInventory from '../src/data/shaderInventory.json';
import {
  pickTitleExeResult,
  probeHostEnvironmentResult,
  stopRuntimeResult,
  type HostProbeReport,
} from '../src/services/tauriBridge';
import {
  allowSimulatedControls,
  applyLiveTelemetryPoll,
  createEmptyTelemetryState,
  createInitialLiveCursor,
  describeConnectionBadge,
  evaluatePreflightChecks,
  resetLiveTelemetryForLaunch,
  shouldPollLiveTelemetry,
} from '../src/services/telemetryFeed';
import hostProbeFixture from './fixtures/ipc/HostProbeReport.json';
import appSource from '../src/App.tsx?raw';
import deckCssSource from '../src/styles/deck.css?raw';
import preflightSource from '../src/components/PreflightPanel.tsx?raw';

type InvokeMock = ReturnType<typeof vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>>;

function stubWindow(opts: { desktop?: boolean; invoke?: InvokeMock; storage?: Record<string, string> } = {}) {
  const map = new Map(Object.entries(opts.storage ?? {}));
  const win: Record<string, unknown> = {
    matchMedia: () => ({ matches: false, addEventListener() {}, removeEventListener() {} }),
    localStorage: {
      getItem: (k: string) => map.get(k) ?? null,
      setItem: (k: string, v: string) => void map.set(k, v),
    },
  };
  if (opts.desktop) {
    win.__TAURI_INTERNALS__ = {
      invoke: opts.invoke ?? vi.fn(async () => null),
    };
  }
  vi.stubGlobal('window', win);
  return map;
}

afterEach(() => {
  vi.unstubAllGlobals();
});

const fullProbe: HostProbeReport = {
  ...hostProbeFixture,
  state_dir_writable: true,
  cache_save_isolated: true,
  cache_save_isolation_reason: null,
  adapter_name: 'Example Discrete GPU 12G',
  vendor_profile: 'nvidia-rtx',
  dedicated_vram_mb: 12_288,
  dxr_tier: '1.1',
  probe_mode: 'real_dxgi',
  runtime_exe_found: true,
  streamline_dlls_present: true,
  dlss_dll_present: true,
  fsr_dll_present: true,
  shader_replace_dir_count: 85,
};

describe('Bug 1: Honest desktop telemetry, connection badges, and gaming-mode polling', () => {
  it('createEmptyTelemetryState starts with 0 frames, 0 stalls, and no invented PID', () => {
    const empty = createEmptyTelemetryState();
    expect(empty.samples).toHaveLength(0);
    expect(empty.historyMs).toHaveLength(0);
    expect(empty.stalls).toHaveLength(0);
    expect(empty.frameIndex).toBe(0);
    expect(empty.shadersCompiled).toBe(0);
  });

  it('Tauri desktop opens with Compact Play visible, honest idle badge, and zero invented telemetry/stalls', () => {
    stubWindow({ desktop: true });
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toContain('Compact Play Deck');
    expect(html).toContain('Desktop Ready · Runtime idle');
    expect(html).not.toContain('Simulated Replay');
    expect(html).not.toContain('Attach Tauri Runtime');
    expect(html).not.toContain('STALL-1861');
    expect(html).not.toContain('54.8 ms');
    expect(html).not.toContain('18420');
    expect(html).toContain('Waiting for game runtime');
  });

  it('Browser preview clearly labels itself Browser Preview (Simulated)', () => {
    stubWindow({ desktop: false });
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toContain('Browser Preview (Simulated)');
    expect(html).not.toContain('Attach Tauri Runtime');
  });

  it('describeConnectionBadge matches every desktop and browser state honestly', () => {
    expect(
      describeConnectionBadge({
        isDesktop: false,
        liveRuntimeConnected: false,
        runtimeRunning: false,
        launchState: 'standby',
      })
    ).toBe('Browser Preview (Simulated)');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: true,
        runtimeRunning: true,
        launchState: 'standby',
      })
    ).toBe('Live Runtime');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: false,
        runtimeRunning: true,
        launchState: 'hidden-gaming',
      })
    ).toBe('Runtime Active · Waiting for frames');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: false,
        runtimeRunning: true,
        launchState: 'standby',
      })
    ).toBe('Runtime Active · Waiting for frames');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: false,
        runtimeRunning: false,
        launchState: 'launching',
      })
    ).toBe('Runtime Launching...');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: false,
        runtimeRunning: true,
        launchState: 'launching',
      })
    ).toBe('Runtime Launching...');

    expect(
      describeConnectionBadge({
        isDesktop: true,
        liveRuntimeConnected: false,
        runtimeRunning: false,
        launchState: 'standby',
      })
    ).toBe('Desktop Ready · Runtime idle');
  });

  it('disconnect / >5 s idle gap in desktop mode preserves last real capture as last-run and never reseeds fake frames', () => {
    const state = createEmptyTelemetryState();
    const realFrame = adaptRuntimeTelemetry({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 58.2,
      low_01pct_fps: 55.1,
      p95_jitter_ms: 0.4,
      last: {
        frame: 42,
        timestamp_us: 1_000_000,
        frame_time_us: 16_500,
        cpu_submit_us: 3_000,
        gpu_busy_us: 8_000,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 4_096,
        vram_budget_mib: 12_288,
        commit_avail_mib: 10_240,
        warnings: [],
        upscaler: 'dlss',
        present: 'allow_tearing',
        watchdog: 'fed',
      },
    })!;

    const liveRes = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: realFrame, ageMs: 100, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      createInitialLiveCursor()
    );
    expect(liveRes.connected).toBe(true);
    expect(liveRes.sessionMode).toBe('live');
    expect(state.samples).toHaveLength(1);
    expect(state.samples[0].frame.frame_index).toBe(42);

    // Now telemetry goes stale / disconnects (>5 s gap).
    const idleRes = applyLiveTelemetryPoll(
      state,
      { status: 'idle-last', frame: realFrame, ageMs: 6500, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      liveRes.cursor
    );
    expect(idleRes.connected).toBe(false);
    expect(idleRes.sessionMode).toBe('last-run');
    // Preserves the real capture rather than reseeding 1,000 fake frames or fake PID 18420.
    expect(state.samples).toHaveLength(1);
    expect(state.samples[0].frame.frame_index).toBe(42);
    expect(state.samples.some((s) => s.frame.pid === 18420)).toBe(false);
  });

  it('keeps existing real session samples and stalls across a >5 s quiet gap within the same run', () => {
    const state = createEmptyTelemetryState();
    const makeFrame = (frameIndex: number) =>
      adaptRuntimeTelemetry({
        schema: 'nohitch.telemetry.v1',
        target_ms: 16.667,
        low_1pct_fps: 58.0,
        low_01pct_fps: 54.0,
        p95_jitter_ms: 0.4,
        last: {
          frame: frameIndex,
          timestamp_us: frameIndex * 16_667,
          frame_time_us: 16_600,
          cpu_submit_us: 3_000,
          gpu_busy_us: 8_000,
          pso_queue: 0,
          pso_in_flight: 0,
          vram_used_mib: 4_096,
          vram_budget_mib: 12_288,
          commit_avail_mib: 10_240,
          warnings: [],
          upscaler: 'dlss',
          present: 'allow_tearing',
          watchdog: 'fed',
        },
      })!;
    const stallAt102 = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 102 * 16_667,
      frame: 102,
      stalled_ms: 120,
      kind: 'shader_compile_saturation',
      compiles_queued: 12,
      compiles_in_flight: 4,
      commit_avail_bytes: 8 * 1024 * 1024 * 1024,
      reason: 'PSO burst at frame 102',
    })!;

    let cursor = createInitialLiveCursor();
    for (let f = 100; f <= 104; f += 1) {
      const res = applyLiveTelemetryPoll(
        state,
        { status: 'live', frame: makeFrame(f), ageMs: 100, error: null },
        f === 102
          ? { status: 'live', stall: stallAt102, ageMs: 100, error: null }
          : { status: 'empty', stall: null, ageMs: null, error: null },
        cursor
      );
      cursor = res.cursor;
    }
    expect(state.samples).toHaveLength(5);
    expect(state.stalls).toHaveLength(1);

    // Same run goes quiet for 6.5 s (e.g. pause menu not presenting -> stale telemetry).
    const quietRes = applyLiveTelemetryPoll(
      state,
      { status: 'idle-last', frame: makeFrame(104), ageMs: 6_500, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      cursor
    );
    expect(quietRes.connected).toBe(false);
    expect(quietRes.sessionMode).toBe('last-run');
    expect(quietRes.cursor.wasLive).toBe(false);
    expect(state.samples).toHaveLength(5);
    expect(state.stalls).toHaveLength(1);

    // Same run resumes presenting at frame 105 (continuing frame counter, no restart).
    const resumeRes = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: makeFrame(105), ageMs: 80, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      quietRes.cursor
    );
    expect(resumeRes.connected).toBe(true);
    expect(resumeRes.sessionMode).toBe('live');
    expect(resumeRes.resetSelectedStall).toBe(false);
    expect(state.samples).toHaveLength(6);
    expect(state.stalls).toHaveLength(1);
    expect(state.samples[0].frame.frame_index).toBe(100);
    expect(state.samples[5].frame.frame_index).toBe(105);

    // A genuine restart (frame counter resets to 1) still clears previous run samples & stalls.
    const restartRes = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: makeFrame(1), ageMs: 50, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      resumeRes.cursor
    );
    expect(restartRes.connected).toBe(true);
    expect(restartRes.resetSelectedStall).toBe(true);
    expect(state.samples).toHaveLength(1);
    expect(state.samples[0].frame.frame_index).toBe(1);
    expect(state.stalls).toHaveLength(0);
  });

  it('loads stale last-run telemetry.v1.json and stall.v1.json on startup as last-run (idle) and clears when live connects', () => {
    const state = createEmptyTelemetryState();
    const staleFrame = adaptRuntimeTelemetry({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 55.0,
      low_01pct_fps: 49.0,
      p95_jitter_ms: 0.6,
      last: {
        frame: 90,
        timestamp_us: 2_000_000,
        frame_time_us: 16_700,
        cpu_submit_us: 0,
        gpu_busy_us: 0,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 0,
        vram_budget_mib: 0,
        commit_avail_mib: 0,
        warnings: [],
        upscaler: 'dlss',
        present: 'allow_tearing',
        watchdog: 'fed',
      },
    })!;
    const staleStall = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 1_900_000,
      frame: 88,
      stalled_ms: 140,
      kind: 'gpu_hang',
      compiles_queued: 0,
      compiles_in_flight: 0,
      commit_avail_bytes: 0,
      reason: 'previous run hitch',
    })!;

    const startup = applyLiveTelemetryPoll(
      state,
      { status: 'idle-last', frame: staleFrame, ageMs: 120_000, error: null },
      { status: 'idle-last', stall: staleStall, ageMs: 120_000, error: null },
      createInitialLiveCursor()
    );
    expect(startup.connected).toBe(false);
    expect(startup.sessionMode).toBe('last-run');
    expect(startup.lastRunAgeMs).toBe(120_000);
    expect(state.samples).toHaveLength(1);
    expect(state.stalls).toHaveLength(1);

    // Next live run starts clean and replaces stale last-run data.
    const liveFrame = { ...staleFrame, frame_index: 1 };
    const live = applyLiveTelemetryPoll(
      state,
      { status: 'live', frame: liveFrame, ageMs: 50, error: null },
      { status: 'empty', stall: null, ageMs: null, error: null },
      startup.cursor
    );
    expect(live.connected).toBe(true);
    expect(live.sessionMode).toBe('live');
    expect(state.samples).toHaveLength(1);
    expect(state.samples[0].frame.frame_index).toBe(1);
    expect(state.stalls).toHaveLength(0);
  });

  it('Round 3 run-isolation matrix: keeps same-run quiet gap, wipes restart lower/higher-PID/startup-idle-higher/timestamp-regression, and resets on Deck launch', () => {
    const makePayload = (frame: number, timestampUs = frame * 16_667) => ({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 58.0,
      low_01pct_fps: 54.0,
      p95_jitter_ms: 0.4,
      last: {
        frame,
        timestamp_us: timestampUs,
        frame_time_us: 16_600,
        cpu_submit_us: 3_000,
        gpu_busy_us: 8_000,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 4_096,
        vram_budget_mib: 12_288,
        commit_avail_mib: 10_240,
        warnings: [],
        upscaler: 'dlss',
        present: 'allow_tearing',
        watchdog: 'fed',
      },
    });
    const makeEnvRead = (
      status: 'live' | 'idle-last',
      frame: number,
      runtimePid: number | null,
      timestampUs = frame * 16_667
    ) =>
      interpretTelemetryEnvelope({
        connected: status === 'live',
        fresh: status === 'live',
        stale: status !== 'live',
        age_ms: status === 'live' ? 80 : 6_500,
        runtime_pid: runtimePid,
        error: null,
        payload: makePayload(frame, timestampUs),
      });
    const makeStall = (frame: number, takenUs = frame * 16_667) =>
      adaptRuntimeStall({
        schema: 'nohitch.stall.v1',
        taken_us: takenUs,
        frame,
        stalled_ms: 125,
        kind: 'shader_compile_saturation',
        compiles_queued: 10,
        compiles_in_flight: 4,
        commit_avail_bytes: 8 * 1024 * 1024 * 1024,
        reason: `PSO burst at frame ${frame}`,
      })!;
    const noStall = { status: 'empty' as const, stall: null, ageMs: null, error: null };

    // Case 1: Same run quiet gap (live 100, 102+stall, 104 -> idle-last 104 -> live 105, same pid 1001)
    {
      const state = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      for (const [frame, stall] of [
        [100, noStall],
        [102, { status: 'live' as const, stall: makeStall(102), ageMs: 80, error: null }],
        [104, noStall],
      ] as const) {
        cursor = applyLiveTelemetryPoll(state, makeEnvRead('live', frame, 1001), stall, cursor).cursor;
      }
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([100, 102, 104]);
      expect(state.stalls).toHaveLength(1);

      // >5 s quiet gap; even if runtime_pid is null/0 on idle-last, lastPid stays 1001.
      const quiet = applyLiveTelemetryPoll(state, makeEnvRead('idle-last', 104, null), noStall, cursor);
      expect(quiet.connected).toBe(false);
      expect(quiet.sessionMode).toBe('last-run');
      expect(quiet.cursor.lastPid).toBe(1001);

      // Same process resumes at frame 105 -> all 4 frames & 1 stall preserved!
      const resumed = applyLiveTelemetryPoll(state, makeEnvRead('live', 105, 1001), noStall, quiet.cursor);
      expect(resumed.connected).toBe(true);
      expect(resumed.resetSelectedStall).toBe(false);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([100, 102, 104, 105]);
      expect(state.stalls).toHaveLength(1);
    }

    // Case 2: Restart lower (live 100+stall -> idle-last 100 -> live 3) -> resets cleanly
    {
      const state = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      cursor = applyLiveTelemetryPoll(
        state,
        makeEnvRead('live', 100, 1001),
        { status: 'live', stall: makeStall(100), ageMs: 80, error: null },
        cursor
      ).cursor;
      cursor = applyLiveTelemetryPoll(state, makeEnvRead('idle-last', 100, null), noStall, cursor).cursor;
      const restarted = applyLiveTelemetryPoll(state, makeEnvRead('live', 3, 1001), noStall, cursor);
      expect(restarted.connected).toBe(true);
      expect(restarted.resetSelectedStall).toBe(true);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([3]);
      expect(state.stalls).toHaveLength(0);
    }

    // Case 3: Restart higher A via new PID (live 2, 12+stall pid=1001 -> idle-last 12 pid=0 -> live 15 pid=2002)
    {
      const state = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      cursor = applyLiveTelemetryPoll(state, makeEnvRead('live', 2, 1001), noStall, cursor).cursor;
      cursor = applyLiveTelemetryPoll(
        state,
        makeEnvRead('live', 12, 1001),
        { status: 'live', stall: makeStall(12), ageMs: 80, error: null },
        cursor
      ).cursor;
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([2, 12]);
      expect(state.stalls).toHaveLength(1);

      // Old run crashes/exits: idle-last arrives with runtime_pid=null (pid=0) across multiple polls.
      cursor = applyLiveTelemetryPoll(state, makeEnvRead('idle-last', 12, null), noStall, cursor).cursor;
      cursor = applyLiveTelemetryPoll(state, makeEnvRead('idle-last', 12, null), noStall, cursor).cursor;
      expect(cursor.lastPid).toBe(1001);

      // New external run starts and first seen frame is higher (15) with new PID 2002 -> old frames & stall wiped!
      const newRun = applyLiveTelemetryPoll(state, makeEnvRead('live', 15, 2002), noStall, cursor);
      expect(newRun.connected).toBe(true);
      expect(newRun.resetSelectedStall).toBe(true);
      expect(newRun.cursor.lastPid).toBe(2002);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([15]);
      expect(state.stalls).toHaveLength(0);
    }

    // Case 4: Restart higher B from startup idle-last (idle-last 500 -> live 9000) -> frame 500 wiped!
    {
      const state = createEmptyTelemetryState();
      const startup = applyLiveTelemetryPoll(
        state,
        makeEnvRead('idle-last', 500, null),
        { status: 'idle-last', stall: makeStall(498), ageMs: 90_000, error: null },
        createInitialLiveCursor()
      );
      expect(startup.sessionMode).toBe('last-run');
      expect(startup.cursor.hadLiveFrame).toBe(false);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([500]);
      expect(state.stalls).toHaveLength(1);

      // New run arrives with higher frame index 9000 (even with pid=0) -> startup snapshot is wiped!
      const liveHigher = applyLiveTelemetryPoll(state, makeEnvRead('live', 9000, null), noStall, startup.cursor);
      expect(liveHigher.connected).toBe(true);
      expect(liveHigher.resetSelectedStall).toBe(true);
      expect(liveHigher.cursor.hadLiveFrame).toBe(true);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([9000]);
      expect(state.stalls).toHaveLength(0);
    }

    // Case 4b: Timestamp regression restart (even with pid=0 and higher frame index)
    {
      const state = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      cursor = applyLiveTelemetryPoll(
        state,
        makeEnvRead('live', 12, null, 20_000_000),
        { status: 'live', stall: makeStall(12, 20_000_000), ageMs: 80, error: null },
        cursor
      ).cursor;
      cursor = applyLiveTelemetryPoll(state, makeEnvRead('idle-last', 12, null, 20_000_000), noStall, cursor).cursor;
      const tsRestart = applyLiveTelemetryPoll(state, makeEnvRead('live', 15, null, 250_000), noStall, cursor);
      expect(tsRestart.resetSelectedStall).toBe(true);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([15]);
      expect(state.stalls).toHaveLength(0);
    }

    // Case 5: Deck launch reset wipes previous session state, cursor, and selected stall immediately
    {
      let simState = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      const stall12 = makeStall(12);
      cursor = applyLiveTelemetryPoll(
        simState,
        makeEnvRead('live', 12, 1001),
        { status: 'live', stall: stall12, ageMs: 80, error: null },
        cursor
      ).cursor;
      let selectedStall: ReturnType<typeof makeStall> | null = stall12;
      let sessionMode: 'empty' | 'live' | 'last-run' | 'simulated' = 'live';
      let connected = true;

      resetLiveTelemetryForLaunch({
        setSimState: (s) => {
          simState = s;
        },
        setCursor: (c) => {
          cursor = c;
        },
        clearSelectedStall: () => {
          selectedStall = null;
        },
        setLiveConnected: (v) => {
          connected = v;
        },
        setSessionMode: (m) => {
          sessionMode = m;
        },
      });

      expect(simState.samples).toHaveLength(0);
      expect(simState.historyMs).toHaveLength(0);
      expect(simState.stalls).toHaveLength(0);
      expect(cursor).toEqual({ ...createInitialLiveCursor(), awaitingFreshLaunch: true });
      expect(selectedStall).toBeNull();
      expect(connected).toBe(false);
      expect(sessionMode).toBe('empty');

      // App.tsx wires handleLaunchRuntime through resetLiveTelemetryForLaunch and createInitialLiveCursor.
      expect(appSource).toContain('resetLiveTelemetryForLaunch');
      expect(appSource).toContain('createInitialLiveCursor');
    }
  });

  it('rethink: awaitingFreshLaunch blocks stale idle-last from repopulating samples/stalls after Deck launch', () => {
    const makePayload = (frame: number) => ({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 58.0,
      low_01pct_fps: 54.0,
      p95_jitter_ms: 0.4,
      last: {
        frame,
        timestamp_us: frame * 16_667,
        frame_time_us: 16_600,
        cpu_submit_us: 3_000,
        gpu_busy_us: 8_000,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 4_096,
        vram_budget_mib: 12_288,
        commit_avail_mib: 10_240,
        warnings: [],
        upscaler: 'dlss',
        present: 'allow_tearing',
        watchdog: 'fed',
      },
    });
    const makeStallPayload = (frame: number) => ({
      schema: 'nohitch.stall.v1',
      taken_us: frame * 16_667,
      frame,
      stalled_ms: 140,
      kind: 'shader_compile_saturation',
      compiles_queued: 12,
      compiles_in_flight: 4,
      commit_avail_bytes: 8 * 1024 * 1024 * 1024,
      reason: `PSO burst at frame ${frame}`,
    });

    let simState = createEmptyTelemetryState();
    let cursor = createInitialLiveCursor();
    cursor = applyLiveTelemetryPoll(
      simState,
      interpretTelemetryEnvelope({
        connected: true,
        fresh: true,
        stale: false,
        age_ms: 80,
        runtime_pid: 1001,
        error: null,
        payload: makePayload(12),
      }),
      interpretStallEnvelope({
        present: true,
        fresh: true,
        age_ms: 80,
        runtime_pid: 1001,
        error: null,
        payload: makeStallPayload(12),
      }),
      cursor
    ).cursor;
    expect(simState.samples).toHaveLength(1);
    expect(simState.stalls).toHaveLength(1);

    // User clicks Launch in Deck -> resets state and sets awaitingFreshLaunch.
    resetLiveTelemetryForLaunch({
      setSimState: (s) => {
        simState = s;
      },
      setCursor: (c) => {
        cursor = c;
      },
      clearSelectedStall: () => {},
    });
    expect(cursor.awaitingFreshLaunch).toBe(true);

    // Before Run 2 writes its first frame, backend rejects Run 1's pre-start files as stale (idle-last).
    const preStartPoll = applyLiveTelemetryPoll(
      simState,
      interpretTelemetryEnvelope({
        connected: false,
        fresh: false,
        stale: true,
        age_ms: 1_200,
        runtime_pid: null,
        error: null,
        payload: makePayload(12),
      }),
      interpretStallEnvelope({
        present: true,
        fresh: false,
        age_ms: 1_200,
        runtime_pid: null,
        error: null,
        payload: makeStallPayload(12),
      }),
      cursor
    );
    cursor = preStartPoll.cursor;
    expect(preStartPoll.connected).toBe(false);
    expect(preStartPoll.sessionMode).toBe('empty');
    expect(preStartPoll.changed).toBe(false);
    expect(cursor.awaitingFreshLaunch).toBe(true);
    expect(simState.samples).toHaveLength(0);
    expect(simState.stalls).toHaveLength(0);

    // Run 2 writes frame 15 from PID 2002 while stall.v1.json is still Run 1's pre-start file.
    const run2Poll = applyLiveTelemetryPoll(
      simState,
      interpretTelemetryEnvelope({
        connected: true,
        fresh: true,
        stale: false,
        age_ms: 100,
        runtime_pid: 2002,
        error: null,
        payload: makePayload(15),
      }),
      interpretStallEnvelope({
        present: true,
        fresh: false,
        age_ms: 2_000,
        runtime_pid: null,
        error: null,
        payload: makeStallPayload(12),
      }),
      cursor
    );
    expect(run2Poll.connected).toBe(true);
    expect(run2Poll.sessionMode).toBe('live');
    expect(run2Poll.cursor.awaitingFreshLaunch).toBe(false);
    expect(simState.samples.map((s) => s.frame.frame_index)).toEqual([15]);
    expect(simState.stalls).toHaveLength(0);
  });

  it('rethink: Round 3 t.ts 5-second relaunch race (Deck launch + external restart + stall PID guard) keeps only [15] and 0 stalls', () => {
    const makePayload = (frame: number) => ({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 58.0,
      low_01pct_fps: 54.0,
      p95_jitter_ms: 0.4,
      last: {
        frame,
        timestamp_us: frame * 16_667,
        frame_time_us: 16_600,
        cpu_submit_us: 3_000,
        gpu_busy_us: 8_000,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 4_096,
        vram_budget_mib: 12_288,
        commit_avail_mib: 10_240,
        warnings: [],
        upscaler: 'dlss',
        present: 'allow_tearing',
        watchdog: 'fed',
      },
    });
    const makeStallPayload = (frame: number) => ({
      schema: 'nohitch.stall.v1',
      taken_us: frame * 16_667,
      frame,
      stalled_ms: 125,
      kind: 'shader_compile_saturation',
      compiles_queued: 10,
      compiles_in_flight: 4,
      commit_avail_bytes: 8 * 1024 * 1024 * 1024,
      reason: `PSO burst at frame ${frame}`,
    });

    // External restart within 5 s: Run 1 (PID 1001) writes frames 2, 12 + stall -> exits -> Run 2 (PID 2002) starts.
    // Backend write-time gate rejects old files as stale/idle-last (runtime_pid: null) during startup,
    // then Run 2 writes frame 15 (PID 2002) while old stall remains rejected -> final [15] and 0 stalls.
    {
      const state = createEmptyTelemetryState();
      let cursor = createInitialLiveCursor();
      cursor = applyLiveTelemetryPoll(
        state,
        interpretTelemetryEnvelope({
          connected: true,
          fresh: true,
          stale: false,
          age_ms: 80,
          runtime_pid: 1001,
          error: null,
          payload: makePayload(2),
        }),
        interpretStallEnvelope({ present: false, fresh: false, age_ms: null, runtime_pid: null, error: null, payload: null }),
        cursor
      ).cursor;
      cursor = applyLiveTelemetryPoll(
        state,
        interpretTelemetryEnvelope({
          connected: true,
          fresh: true,
          stale: false,
          age_ms: 80,
          runtime_pid: 1001,
          error: null,
          payload: makePayload(12),
        }),
        interpretStallEnvelope({
          present: true,
          fresh: true,
          age_ms: 80,
          runtime_pid: 1001,
          error: null,
          payload: makeStallPayload(12),
        }),
        cursor
      ).cursor;
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([2, 12]);
      expect(state.stalls).toHaveLength(1);

      // Run 2 starts within 2 seconds; backend rejects pre-start Run 1 files as idle-last (fresh: false, runtime_pid: null).
      cursor = applyLiveTelemetryPoll(
        state,
        interpretTelemetryEnvelope({
          connected: false,
          fresh: false,
          stale: true,
          age_ms: 1_500,
          runtime_pid: null,
          error: null,
          payload: makePayload(12),
        }),
        interpretStallEnvelope({
          present: true,
          fresh: false,
          age_ms: 1_500,
          runtime_pid: null,
          error: null,
          payload: makeStallPayload(12),
        }),
        cursor
      ).cursor;
      expect(cursor.lastPid).toBe(1001);

      // Run 2 emits frame 15 (PID 2002); even if a stale/mismatched-PID stall envelope arrives, it is ignored.
      const run2 = applyLiveTelemetryPoll(
        state,
        interpretTelemetryEnvelope({
          connected: true,
          fresh: true,
          stale: false,
          age_ms: 100,
          runtime_pid: 2002,
          error: null,
          payload: makePayload(15),
        }),
        interpretStallEnvelope({
          present: true,
          fresh: false,
          age_ms: 2_000,
          runtime_pid: null,
          error: null,
          payload: makeStallPayload(12),
        }),
        cursor
      );
      expect(run2.connected).toBe(true);
      expect(run2.resetSelectedStall).toBe(true);
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([15]);
      expect(state.stalls).toHaveLength(0);

      // Direct frontend stall PID mismatch guard: a live stall tagged with old PID 1001 cannot attach to PID 2002.
      const mismatchedStallRead = interpretStallEnvelope({
        present: true,
        fresh: true,
        age_ms: 50,
        runtime_pid: 1001,
        error: null,
        payload: makeStallPayload(12),
      });
      expect(mismatchedStallRead.runtimePid).toBe(1001);
      applyLiveTelemetryPoll(
        state,
        interpretTelemetryEnvelope({
          connected: true,
          fresh: true,
          stale: false,
          age_ms: 50,
          runtime_pid: 2002,
          error: null,
          payload: makePayload(16),
        }),
        mismatchedStallRead,
        run2.cursor
      );
      expect(state.samples.map((s) => s.frame.frame_index)).toEqual([15, 16]);
      expect(state.stalls).toHaveLength(0);
    }
  });

  it('continues polling live telemetry while hidden-gaming or hidden with a running runtime', () => {
    expect(
      shouldPollLiveTelemetry({
        isDesktop: true,
        manualPaused: false,
        hiddenPaused: true,
        launchState: 'hidden-gaming',
        runtimeRunning: true,
      })
    ).toBe(true);
    expect(
      shouldPollLiveTelemetry({
        isDesktop: true,
        manualPaused: false,
        hiddenPaused: false,
        launchState: 'hidden-gaming',
        runtimeRunning: true,
      })
    ).toBe(true);
    expect(
      shouldPollLiveTelemetry({
        isDesktop: false,
        manualPaused: false,
        hiddenPaused: false,
        launchState: 'standby',
        runtimeRunning: false,
      })
    ).toBe(false);
  });
});

describe('Bug 2: Unpopulated 0 runtime metrics display N/A / — and Pit-Wall does not claim 60 Hz for live feed', () => {
  it('never displays 0.0 GiB free when commit_avail_mib is 0', () => {
    const r = describeCommit({ commit_used_mb: 0, commit_budget_mb: 0, commit_available_mb: 0 });
    expect(r.value).not.toContain('0.0 GiB');
    expect(r.value).toBe('Not reported');
  });

  it('adapts zeroed live telemetry fields without fabricating VRAM, commit, or CPU/GPU ms', () => {
    const frame = adaptRuntimeTelemetry({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 59.0,
      low_01pct_fps: 58.0,
      p95_jitter_ms: 0.2,
      last: {
        frame: 10,
        timestamp_us: 200_000,
        frame_time_us: 16_600,
        cpu_submit_us: 0,
        gpu_busy_us: 0,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 0,
        vram_budget_mib: 0,
        commit_avail_mib: 0,
        warnings: [],
        upscaler: 'off',
        present: 'vsync',
        watchdog: 'fed',
      },
    })!;

    expect(describeCommit(frame).value).toBe('Not reported');
    expect(formatVramReadout(frame).primary).toBe('N/A');
    expect(formatVramReadout(frame).unit).toBe('');
    expect(formatCpuGpuSplit(frame.cpu_ms, frame.gpu_ms)).toBe('— / —');
  });

  it('StallDiagnosticsPanel shows real stall fields and — / — instead of 0 ms / 0 ms or 0.0 GiB free', () => {
    const stall = adaptRuntimeStall({
      schema: 'nohitch.stall.v1',
      taken_us: 7_000_000,
      frame: 410,
      stalled_ms: 950,
      kind: 'shader_compile_saturation',
      compiles_queued: 40,
      compiles_in_flight: 8,
      commit_avail_bytes: 0,
      reason: 'pipeline compile queue full',
    })!;

    const html = renderToStaticMarkup(
      createElement(StallDiagnosticsPanel, {
        stalls: [stall],
        selectedStall: stall,
        onSelectStall: () => {},
      })
    );
    expect(html).toContain('950.0 ms');
    expect(html).toContain('48 pending');
    expect(html).toContain('— / —');
    expect(html).not.toContain('0 ms / 0 ms');
    expect(html).not.toContain('0.0 GiB free');
  });

  it('TelemetryOscilloscope cursor chip displays — for unreported 0 CPU/GPU ms', () => {
    const frame = adaptRuntimeTelemetry({
      schema: 'nohitch.telemetry.v1',
      target_ms: 16.667,
      low_1pct_fps: 60,
      low_01pct_fps: 60,
      p95_jitter_ms: 0.1,
      last: {
        frame: 12,
        timestamp_us: 250_000,
        frame_time_us: 16_600,
        cpu_submit_us: 0,
        gpu_busy_us: 0,
        pso_queue: 0,
        pso_in_flight: 0,
        vram_used_mib: 0,
        vram_budget_mib: 0,
        commit_avail_mib: 0,
        warnings: [],
        upscaler: 'off',
        present: 'vsync',
        watchdog: 'fed',
      },
    })!;
    const html = renderToStaticMarkup(
      createElement(TelemetryOscilloscope, {
        samples: [{ frame, stallFlag: null, shaderEvent: false }],
        targetFrameMs: 16.67,
        selectedFrameIndex: null,
        onSelectStall: () => {},
        onSelectFrameIndex: () => {},
        persistenceMode: false,
      })
    );
    expect(html).toContain('CPU —');
    expect(html).toContain('GPU —');
    expect(html).not.toContain('CPU 0.0 ms');
    expect(html).not.toContain('GPU 0.0 ms');
  });

  it('Pit-Wall subtitle does not claim 60 Hz for live desktop telemetry', () => {
    expect(appSource).not.toMatch(/60 Hz Frame Pacing oscilloscope/);
  });
});

describe('Bug 3: Dev-only fake/inject buttons hidden and guarded in desktop/production UI', () => {
  it('allowSimulatedControls is false in Tauri desktop (dev or prod) and in web prod', () => {
    expect(allowSimulatedControls(true, true)).toBe(false);
    expect(allowSimulatedControls(true, false)).toBe(false);
    expect(allowSimulatedControls(false, false)).toBe(false);
    expect(allowSimulatedControls(false, true)).toBe(true);
  });

  it('PreflightPanel omits Test blocked state button when onToggleSimulateFault is omitted', () => {
    const html = renderToStaticMarkup(
      createElement(PreflightPanel, {
        verdict: 'READY',
        checks: [],
        simulateFault: false,
        onRerunPreflight: () => {},
        lastCheckedLabel: 'Just now',
      })
    );
    expect(html).not.toContain('Test blocked state');
  });

  it('StallDiagnosticsPanel omits Inject diagnostic scenario buttons when onInjectStall is omitted', () => {
    const html = renderToStaticMarkup(
      createElement(StallDiagnosticsPanel, {
        stalls: [],
        selectedStall: null,
        onSelectStall: () => {},
      })
    );
    expect(html).not.toContain('Inject diagnostic scenario');
    expect(html).not.toContain('GPU spike');
    expect(html).not.toContain('Shader burst');
  });
});

describe('Bug 4: Honest Preflight Health from startup, real GPU/vendor/DLLs, shader manifest, clickable actions', () => {
  it('in Tauri desktop while initial probe is pending, Preflight is NOT READY and shows Checking host', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, null, {
      isDesktop: true,
      probePending: true,
    });
    expect(out.verdict).not.toBe('READY');
    const host = out.checks.find((c) => c.id === 'd3d12-agility')!;
    expect(host.status).toBe('check');
    expect(host.detail).toMatch(/Checking host/i);
    expect(host.detail).not.toMatch(/Browser preview/i);
  });

  it('shows real probed GPU adapter, VRAM, and DXR tier instead of hardcoded attach text', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, fullProbe, {
      isDesktop: true,
    });
    const host = out.checks.find((c) => c.id === 'd3d12-agility')!;
    expect(host.status).toBe('pass');
    expect(host.detail).toContain('Example Discrete GPU 12G');
    expect(host.detail).toContain('12.0 GiB');
    expect(host.detail).toContain('DXR 1.1');
    expect(host.detail).not.toContain('GPU D3D12 check runs when Runtime attaches');
  });

  it('warns honestly when DXGI probe fell back instead of showing pass', () => {
    const fallbackProbe: HostProbeReport = {
      ...fullProbe,
      adapter_name: 'Unknown GPU Adapter',
      vendor_profile: 'unknown',
      dedicated_vram_mb: 0,
      dxr_tier: 'None',
      probe_mode: 'fallback',
    };
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, fallbackProbe, {
      isDesktop: true,
    });
    const host = out.checks.find((c) => c.id === 'd3d12-agility')!;
    expect(host.status).toBe('check');
    expect(host.detail).toMatch(/fallback|DXGI/i);
    expect(host.action).toBeDefined();
  });

  it('uses real probed GPU vendor from hostProbe even if UI toggle stayed on nvidia-rtx', () => {
    const amdProbe: HostProbeReport = {
      ...fullProbe,
      adapter_name: 'Example Radeon RX 7800',
      vendor_id: 0x1002,
      vendor_profile: 'amd-rdna',
    };
    // STOCK_PROFILES[1] uses dlss_sr; UI toggle is still nvidia-rtx, but real GPU is AMD!
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, amdProbe, {
      isDesktop: true,
    });
    const vendorCheck = out.checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(vendorCheck.status).toBe('blocked');
    expect(out.verdict).toBe('BLOCKED');
    expect(vendorCheck.detail).toMatch(/amd-rdna/i);
  });

  it('DLSS SR passes cleanly via NVIDIA driver NGX core without local nvngx_dlss.dll, while missing Streamline or FSR uses exact Runtime paths', () => {
    // DLSS Super Resolution (without Frame Gen) uses NVIDIA driver's _nvngx.dll automatically:
    // no local nvngx_dlss.dll or Streamline DLLs are required, so Preflight MUST pass cleanly!
    const noLocalDlls: HostProbeReport = {
      ...fullProbe,
      dlss_dll_present: false,
      streamline_dlls_present: false,
    };
    const dlssOut = evaluatePreflightChecks(85, 0, STOCK_PROFILES[1], 'nvidia-rtx', false, noLocalDlls, {
      isDesktop: true,
    });
    const dlssCheck = dlssOut.checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(dlssOut.verdict).toBe('READY');
    expect(dlssCheck.status).toBe('pass');
    expect(dlssCheck.detail).toMatch(/NVIDIA driver NGX core/i);
    expect(dlssCheck.detail).not.toMatch(/nvngx_dlss\.dll not found/i);

    // When an optional LARP_DLSS_PATH override is set, still pass and note it.
    const withDlssOverride: HostProbeReport = { ...noLocalDlls, dlss_dll_present: true };
    const dlssOverrideCheck = evaluatePreflightChecks(
      85,
      0,
      STOCK_PROFILES[1],
      'nvidia-rtx',
      false,
      withDlssOverride,
      { isDesktop: true }
    ).checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(dlssOverrideCheck.status).toBe('pass');
    expect(dlssOverrideCheck.detail).toMatch(/LARP_DLSS_PATH/);

    // Only DLSS Frame Generation (frame_gen_dlss_g) requires Streamline (LARP_STREAMLINE_DIR or streamline/).
    const noStreamline: HostProbeReport = { ...fullProbe, streamline_dlls_present: false };
    const fgCheck = evaluatePreflightChecks(85, 0, STOCK_PROFILES[2], 'nvidia-rtx', false, noStreamline, {
      isDesktop: true,
    }).checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(fgCheck.status).toBe('check');
    expect(fgCheck.detail).toMatch(/sl\.interposer\.dll/i);
    expect(fgCheck.detail).toMatch(/LARP_STREAMLINE_DIR/);
    expect(fgCheck.detail).toMatch(/streamline/i);
    expect(fgCheck.detail).not.toMatch(/beside Runtime/i);

    // FSR ONLY loads from LARP_FSR_PATH, NEVER from beside the Runtime exe.
    const noFsr: HostProbeReport = { ...fullProbe, fsr_dll_present: false };
    const fsrProfile = { ...STOCK_PROFILES[1], upscalerMode: 'fsr' as const };
    const fsrCheck = evaluatePreflightChecks(85, 0, fsrProfile, 'nvidia-rtx', false, noFsr, {
      isDesktop: true,
    }).checks.find((c) => c.id === 'vendor-upscaler')!;
    expect(fsrCheck.status).toBe('check');
    expect(fsrCheck.detail).toMatch(/amd_fidelityfx_loader_dx12\.dll/i);
    expect(fsrCheck.detail).toMatch(/LARP_FSR_PATH/);
    expect(fsrCheck.detail).not.toMatch(/beside Runtime/i);
  });

  it('labels Shader Precision Guards as bundled shader manifest with exact breakdown and compiled DXIL install folder count', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, fullProbe, {
      isDesktop: true,
      shaderBreakdown: { verified: 7, guarded: 77, standard: 1 },
    });
    const shaderCheck = out.checks.find((c) => c.id === 'shader-precision')!;
    expect(shaderCheck.detail).toContain('Bundled shader manifest (85 shaders: 7 RGB9E5-verified, 77 guarded, 1 standard)');
    expect(shaderCheck.detail).toContain('85 compiled DXIL files found beside Runtime');
    expect(shaderCheck.detail).not.toContain('HLSL');

    const zeroDxilProbe: HostProbeReport = {
      ...fullProbe,
      runtime_exe_found: true,
      shader_replace_dir_count: 0,
    };
    const zeroCheck = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, zeroDxilProbe, {
      isDesktop: true,
    }).checks.find((c) => c.id === 'shader-precision')!;
    expect(zeroCheck.detail).toContain('0 compiled DXIL files found beside Runtime');
    expect(zeroCheck.detail).not.toContain('HLSL');
  });

  it('removes misleading Live audit label from Shader Inspector', () => {
    expect(appSource).not.toMatch(/Live audit of NoHitch/);
    const html = renderToStaticMarkup(
      createElement(ShaderInspectorPanel, { inventory: rawShaderInventory as never })
    );
    expect(html).toMatch(/Bundled shader manifest/i);
    expect(html).not.toMatch(/Live audit/i);
  });

  it('Shader Inspector says plainly that no replacement shaders ship and every program runs as translated', () => {
    const empty = {
      ...rawShaderInventory,
      totalShaders: 0,
      byStage: {},
      withViews: 0,
      withInterface: 0,
      withRayQuery: 0,
      withPrecisionGuard: 0,
      totalPreciseQualifiers: 0,
      precisionFaults: 0,
      items: [],
    };
    const html = renderToStaticMarkup(createElement(ShaderInspectorPanel, { inventory: empty as never }));
    const text = html.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ');
    expect(text).toContain(NO_REPLACEMENT_SHADERS_LABEL);
    expect(text).toMatch(/Bundled shader manifest/i);
    // No empty table, filters or zero-count metric cards standing in for a statement.
    expect(html).not.toContain('<table');
    expect(text).not.toMatch(/All \(0\)/);
    expect(text).not.toMatch(/RGB9E5 faults detected/);
    // The shipped inventory is that empty one.
    expect(rawShaderInventory.totalShaders).toBe(0);
    const shipped = renderToStaticMarkup(createElement(ShaderInspectorPanel, { inventory: rawShaderInventory as never }));
    expect(shipped.replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ')).toContain(NO_REPLACEMENT_SHADERS_LABEL);
  });

  it('Preflight says no replacement shaders ship when the bundled manifest is empty', () => {
    const zeroDxilProbe: HostProbeReport = { ...fullProbe, runtime_exe_found: true, shader_replace_dir_count: 0 };
    const check = evaluatePreflightChecks(0, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, zeroDxilProbe, {
      isDesktop: true,
      shaderBreakdown: { verified: 0, guarded: 0, standard: 0 },
    }).checks.find((c) => c.id === 'shader-precision')!;
    expect(check.status).toBe('pass');
    expect(check.detail).toContain(NO_REPLACEMENT_SHADERS_LABEL);
    expect(check.detail).not.toMatch(/\(0 shaders/);
    expect(check.detail).toContain('0 compiled DXIL files found beside Runtime');
  });

  it('the Shader Inspector tab heading names the empty manifest too', () => {
    const tab = appSource.slice(appSource.indexOf("activeTab === 'shaders'"));
    expect(tab.slice(0, tab.indexOf('<ShaderInspectorPanel'))).toContain('NO_REPLACEMENT_SHADERS_LABEL');
  });

  it('PreflightPanel renders non-pass actions as real clickable buttons, not plain spans', () => {
    const checks: PreflightCheck[] = [
      {
        id: 'vendor-upscaler',
        label: 'GPU Vendor & Upscaler/FG Match',
        status: 'blocked',
        detail: 'DLSS unsupported on amd-rdna',
        action: 'Switch to vendor-supported mode',
        actionKind: 'open-settings',
      },
      {
        id: 'clean-paths',
        label: 'Cache & Save Isolation',
        status: 'pass',
        detail: 'Separate folders',
      },
    ];
    const html = renderToStaticMarkup(
      createElement(PreflightPanel, {
        verdict: 'BLOCKED',
        checks,
        simulateFault: false,
        onRerunPreflight: () => {},
        onAction: () => {},
        lastCheckedLabel: 'Just now',
      })
    );
    expect(html).toMatch(/<button[^>]*type="button"[^>]*>Switch to vendor-supported mode<\/button>/);
    expect(preflightSource).toContain('onAction');
  });

  it('labels Commit Budget and Independent Flip honestly as configured settings', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, fullProbe, {
      isDesktop: true,
    });
    const commit = out.checks.find((c) => c.id === 'commit-headroom')!;
    const flip = out.checks.find((c) => c.id === 'flip-isolation')!;
    expect(commit.detail).toMatch(/Configured/i);
    expect(flip.detail).toMatch(/Configured/i);
  });

  it('surfaces desktop probeError in Preflight Health instead of falling back to preview copy', () => {
    const out = evaluatePreflightChecks(85, 0, STOCK_PROFILES[0], 'nvidia-rtx', false, null, {
      isDesktop: true,
      probePending: false,
      probeError: 'backend probe timed out',
    });
    expect(out.verdict).toBe('BLOCKED');
    const host = out.checks.find((c) => c.id === 'd3d12-agility')!;
    expect(host.status).toBe('blocked');
    expect(host.detail).toContain('backend probe timed out');
    expect(host.actionKind).toBe('rerun-probe');
  });

  it('Preflight Health never overwrites the saved Auto-Detect hardwareFingerprint (only Auto-Detect does)', () => {
    // Only AutoDetectPanel's onDetected callback may call setHardwareFingerprint.
    const calls = appSource.match(/setHardwareFingerprint\(/g) ?? [];
    expect(calls).toHaveLength(1);
    const probeFnStart = appSource.indexOf('const runRealHostProbe');
    const probeFnEnd = appSource.indexOf('const sim = simRef.current', probeFnStart);
    expect(appSource.slice(probeFnStart, probeFnEnd)).not.toContain('setHardwareFingerprint');
  });
});

describe('Bug 5: Launch/Stop separation, Blocked+Running safety, Stopped by user neutral status, IPC error surfacing', () => {
  it('separates Resume Deck from Stop Runtime when hidden-gaming and running', () => {
    const controls = resolvePrimaryControls({
      launchState: 'hidden-gaming',
      runtimeRunning: true,
      preflightVerdict: 'READY',
    });
    expect(controls.canStop).toBe(true);
    expect(controls.canResumeDeck).toBe(true);
    expect(controls.compactAction).toBe('stop-runtime');
  });

  it('when Preflight is BLOCKED while runtime is running, Fix Preflight Block navigates to preflight and NEVER stops the game', () => {
    const controls = resolvePrimaryControls({
      launchState: 'standby',
      runtimeRunning: true,
      preflightVerdict: 'BLOCKED',
    });
    expect(controls.compactAction).toBe('inspect-block');
    expect(controls.compactLabel).toBe('Fix Preflight Block');
    expect(controls.canStop).toBe(true);
  });

  it('user-initiated Stop Runtime produces neutral Stopped by user status and NOT an error state', () => {
    const stoppedStatus = { running: false, pid: 4242, exit_code: 1, log_tail: [], log_path: 'x' };
    expect(describeRuntimeStatus(stoppedStatus, { stoppedByUser: true })).toBe('Stopped by user.');
    expect(isRuntimeErrorStatus(stoppedStatus, { stoppedByUser: true })).toBe(false);
    // Genuine non-user crash with exit code 1 IS still an error state.
    expect(isRuntimeErrorStatus(stoppedStatus, { stoppedByUser: false })).toBe(true);
  });

  it('surfaces real IPC errors in Tauri desktop instead of silently returning null / preview mode', async () => {
    stubWindow({
      desktop: true,
      invoke: vi.fn(async () => Promise.reject('IPC channel broken')),
    });

    const probeRes = await probeHostEnvironmentResult();
    expect(probeRes.report).toBeNull();
    expect(probeRes.error).toContain('IPC channel broken');

    const pickRes = await pickTitleExeResult();
    expect(pickRes.path).toBeNull();
    expect(pickRes.error).toContain('IPC channel broken');

    const stopRes = await stopRuntimeResult();
    expect(stopRes.status).toBeNull();
    expect(stopRes.error).toContain('IPC channel broken');
  });

  it('sets user-stop guard BEFORE awaiting stopRuntime IPC so a concurrent 1 s poll cannot flash a crash banner', async () => {
    let stoppedByUser = false;
    let launchError: string | null = null;
    let status: RuntimeProcessStatus | null = {
      running: true,
      pid: 4242,
      exit_code: null,
      log_tail: [],
      log_path: 'x',
    };
    let resolveStop!: (v: { status: RuntimeProcessStatus | null; error: string | null }) => void;
    const stopPromise = new Promise<{ status: RuntimeProcessStatus | null; error: string | null }>((r) => {
      resolveStop = r;
    });

    const pending = executeUserStop({
      setStoppedByUser: (v) => {
        stoppedByUser = v;
      },
      setLaunchError: (e) => {
        launchError = e;
      },
      setRuntimeStatus: (s) => {
        status = s;
      },
      setLaunchStateStandby: () => {},
      stopRuntime: () => stopPromise,
    });

    // While stopRuntime IPC is still in flight, a 1 s poll observes the terminated exit_code: 1.
    const pollStatus = { running: false, pid: 4242, exit_code: 1, log_tail: [], log_path: 'x' };
    expect(stoppedByUser).toBe(true);
    expect(isRuntimeErrorStatus(pollStatus, { stoppedByUser })).toBe(false);
    expect(describeRuntimeStatus(pollStatus, { stoppedByUser })).toBe('Stopped by user.');

    resolveStop({ status: pollStatus, error: null });
    expect(await pending).toBe(true);
    expect(stoppedByUser).toBe(true);
    expect(launchError).toBeNull();
    expect(status).toEqual(pollStatus);

    // If stopRuntime fails with an error or rejects, the guard is cleared back to false.
    let errStopped = false;
    let errMsg: string | null = null;
    const failed = await executeUserStop({
      setStoppedByUser: (v) => {
        errStopped = v;
      },
      setLaunchError: (e) => {
        errMsg = e;
      },
      setRuntimeStatus: () => {},
      setLaunchStateStandby: () => {},
      stopRuntime: async () => ({ status: null, error: 'access denied' }),
    });
    expect(failed).toBe(false);
    expect(errStopped).toBe(false);
    expect(errMsg).toContain('access denied');

    let throwStopped = false;
    let throwMsg: string | null = null;
    const threw = await executeUserStop({
      setStoppedByUser: (v) => {
        throwStopped = v;
      },
      setLaunchError: (e) => {
        throwMsg = e;
      },
      setRuntimeStatus: () => {},
      setLaunchStateStandby: () => {},
      stopRuntime: async () => {
        throw new Error('ipc dropped');
      },
    });
    expect(threw).toBe(false);
    expect(throwStopped).toBe(false);
    expect(throwMsg).toContain('ipc dropped');

    // App.tsx wires handleStopRuntime through executeUserStop and tracks stopRequestedRef.
    expect(appSource).toContain('executeUserStop');
    expect(appSource).toContain('stopRequestedRef');
  });

  it('keeps Detect my hardware and other panel-header keys on a single unclipped line', () => {
    const keyBlock = deckCssSource.match(/\.kd-key\s*\{[^}]*\}/)?.[0] ?? '';
    expect(keyBlock).toContain('white-space: nowrap;');
    expect(keyBlock).toContain('flex-shrink: 0;');
    expect(keyBlock).toContain('min-height: 38px;');
    expect(keyBlock).not.toMatch(/(^|\s)height:\s*38px;/);

    const headBlock = deckCssSource.match(/\.kd-panel-head\s*\{[^}]*\}/)?.[0] ?? '';
    expect(headBlock).toContain('flex-wrap: wrap;');

    const actionsBlock = deckCssSource.match(/\.kd-row-actions\s*\{[^}]*\}/)?.[0] ?? '';
    expect(actionsBlock).toContain('flex-shrink: 0;');

    stubWindow({ desktop: true });
    const html = renderToStaticMarkup(createElement(App));
    expect(html).toContain(
      '<div class="kd-row-actions"><button type="button" class="kd-key">Detect my hardware</button><button type="button" class="kd-key is-muted">All settings</button></div>'
    );
  });
});
