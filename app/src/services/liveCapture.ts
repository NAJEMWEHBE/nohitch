import type { StallDiagnostic, TelemetryFrame } from '../contracts/telemetry';
import type { TelemetryStreamSample } from './telemetryFeed';

/**
 * How one live poll changes the capture:
 * - idle: no Runtime, and none before (the replay feed keeps running);
 * - connect: the first live frame (the replay capture is replaced);
 * - restart: a new Runtime session (its frame counter went back);
 * - continue: more frames of the same session;
 * - disconnect: the Runtime went away (a fresh replay capture replaces the live one).
 */
export type LiveTransition = 'idle' | 'connect' | 'restart' | 'continue' | 'disconnect';

export function liveTransition(
  wasLive: boolean,
  last: { pid: number; frame: number },
  liveFrame: TelemetryFrame | null
): LiveTransition {
  if (!liveFrame) return wasLive ? 'disconnect' : 'idle';
  if (!wasLive) return 'connect';
  return liveFrame.pid !== last.pid || liveFrame.frame_index < last.frame ? 'restart' : 'continue';
}

/** A new capture replaces the old one, so an incident or frame picked in the old one no longer applies. */
export function resetsSelection(t: LiveTransition): boolean {
  return t === 'connect' || t === 'restart' || t === 'disconnect';
}

/** The oscilloscope sample for a live frame, flagged when a Stall Diagnostic names that frame. */
export function liveSampleFor(frame: TelemetryFrame, stalls: readonly StallDiagnostic[]): TelemetryStreamSample {
  return {
    frame,
    stallFlag: stalls.find((s) => s.frame_index === frame.frame_index) ?? null,
    shaderEvent: frame.shader_queue_depth > 0,
  };
}

/** Flags the retained sample a late-arriving Stall Diagnostic names; the same array when none matches. */
export function attachStallToSamples(
  samples: TelemetryStreamSample[],
  stall: StallDiagnostic
): TelemetryStreamSample[] {
  const i = samples.findIndex((s) => s.frame.frame_index === stall.frame_index);
  if (i < 0 || samples[i].stallFlag) return samples;
  const out = samples.slice();
  out[i] = { ...samples[i], stallFlag: stall };
  return out;
}
