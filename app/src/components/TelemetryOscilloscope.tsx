import { useEffect, useRef, useState } from 'react';
import type { StallDiagnostic } from '../contracts/telemetry';
import type { CommitFields } from '../contracts/launch';
import type { TelemetryStreamSample } from '../services/telemetryFeed';
import { useI18n } from '../i18n/context';
import { formatCommit } from '../i18n/formatters';

interface TelemetryOscilloscopeProps {
  samples: TelemetryStreamSample[];
  targetFrameMs: number;
  selectedFrameIndex: number | null;
  onSelectStall: (stall: StallDiagnostic) => void;
  onSelectFrameIndex: (frameIndex: number | null) => void;
  persistenceMode: boolean;
}

/** Commit use against its cap (0..1), or null when the cap is not reported (live frames give only free commit). */
export function commitTraceRatio(f: CommitFields): number | null {
  if (!(f.commit_budget_mb > 0) || !Number.isFinite(f.commit_used_mb)) return null;
  return Math.max(0, Math.min(1, f.commit_used_mb / f.commit_budget_mb));
}

/**
 * The one sample index both the cursor and the readout show: the hovered sample, else the
 * selected frame, else (no selection, or the selected frame left the window) the newest; -1 when empty.
 */
export function resolveActiveIndex(
  frameIndexes: readonly number[],
  hoverIndex: number | null,
  selectedFrameIndex: number | null
): number {
  const newest = frameIndexes.length - 1;
  if (newest < 0) return -1;
  if (hoverIndex !== null) return Math.max(0, Math.min(newest, hoverIndex));
  if (selectedFrameIndex !== null) {
    const i = frameIndexes.indexOf(selectedFrameIndex);
    if (i >= 0) return i;
  }
  return newest;
}

export function TelemetryOscilloscope({
  samples,
  targetFrameMs,
  selectedFrameIndex,
  onSelectStall,
  onSelectFrameIndex,
  persistenceMode,
}: TelemetryOscilloscopeProps) {
  const { locale, dir, t } = useI18n();
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const [hoverIndex, setHoverIndex] = useState<number | null>(null);
  const highScaleUntilRef = useRef<number>(0);

  const visibleCount = Math.min(samples.length, 360);
  const slice = samples.slice(samples.length - visibleCount);

  const activeIdx = resolveActiveIndex(
    slice.map((s) => s.frame.frame_index),
    hoverIndex,
    selectedFrameIndex
  );

  const activeSample = activeIdx >= 0 ? slice[activeIdx] : undefined;

  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const ctx = canvas.getContext('2d');
    if (!ctx) return;

    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const rect = canvas.getBoundingClientRect();
    const width = Math.max(320, Math.floor(rect.width));
    const height = Math.max(280, Math.floor(rect.height));

    if (canvas.width !== Math.floor(width * dpr) || canvas.height !== Math.floor(height * dpr)) {
      canvas.width = Math.floor(width * dpr);
      canvas.height = Math.floor(height * dpr);
    }

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    // Fixed Y-scale tiers with 5 s hold after a stall (04-direction-sheet.md)
    const now = performance.now();
    const latestFrameMs = slice[slice.length - 1]?.frame.frame_time_ms ?? 0;
    const anyRecentStall = slice.slice(-300).some((s) => s.frame.frame_time_ms > 33.3);
    if (latestFrameMs > 33.3) {
      highScaleUntilRef.current = now + 5000;
    }
    const peakVisibleMs = slice.reduce((m, s) => Math.max(m, s.frame.frame_time_ms), 0);
    const maxMs =
      peakVisibleMs > 66.7
        ? 100.0
        : anyRecentStall || now < highScaleUntilRef.current
          ? 66.7
          : 33.3;

    const flagLaneH = 18;
    const mainH = Math.floor((height - flagLaneH) * 0.54);
    const splitH = Math.floor((height - flagLaneH) * 0.16);
    const queueH = Math.floor((height - flagLaneH) * 0.15);
    const commitH = height - flagLaneH - mainH - splitH - queueH;

    const mainTop = flagLaneH;
    const splitTop = mainTop + mainH;
    const queueTop = splitTop + splitH;
    const commitTop = queueTop + queueH;

    // Alternating 1 s lap-sector bands (60 samples per second at 60 Hz) using approved tokens
    const stepX = slice.length > 1 ? width / (slice.length - 1) : width;
    for (let i = 0; i < slice.length; i += 60) {
      const x0 = i * stepX;
      const x1 = Math.min(width, (i + 60) * stepX);
      const sector = Math.floor((slice[i]?.frame.frame_index ?? i) / 60);
      ctx.fillStyle = sector % 2 === 0 ? '#0E0F10' : '#16181A';
      ctx.fillRect(x0, 0, x1 - x0, height);
    }

    // Horizontal panel dividers
    ctx.strokeStyle = '#2C3035';
    ctx.lineWidth = 1;
    [mainTop, splitTop, queueTop, commitTop].forEach((y) => {
      ctx.beginPath();
      ctx.moveTo(0, y + 0.5);
      ctx.lineTo(width, y + 0.5);
      ctx.stroke();
    });

    // Optional amber persistence density band
    if (persistenceMode && slice.length > 4) {
      const buckets = 28;
      const counts = new Array<number>(buckets).fill(0);
      for (const s of slice) {
        const b = Math.min(buckets - 1, Math.max(0, Math.floor((s.frame.frame_time_ms / maxMs) * buckets)));
        counts[b] += 1;
      }
      const peak = Math.max(1, ...counts);
      for (let b = 0; b < buckets; b += 1) {
        const alpha = (counts[b] / peak) * 0.24;
        if (alpha <= 0.01) continue;
        const yBottom = mainTop + mainH - (b / buckets) * mainH;
        const yTop = mainTop + mainH - ((b + 1) / buckets) * mainH;
        ctx.fillStyle = `rgba(255, 158, 27, ${alpha.toFixed(3)})`;
        ctx.fillRect(0, yTop, width, yBottom - yTop);
      }
    }

    // p1-p99 rolling ribbon behind main trace
    if (slice.length > 2) {
      const msVals = slice.map((s) => s.frame.frame_time_ms).sort((a, b) => a - b);
      const p1 = msVals[Math.floor(msVals.length * 0.01)];
      const p99 = msVals[Math.min(msVals.length - 1, Math.floor(msVals.length * 0.99))];
      const yLow = mainTop + mainH - Math.min(1, p1 / maxMs) * mainH;
      const yHigh = mainTop + mainH - Math.min(1, p99 / maxMs) * mainH;
      ctx.fillStyle = 'rgba(122, 74, 12, 0.32)';
      ctx.fillRect(0, yHigh, width, Math.max(2, yLow - yHigh));
    }

    // Frame Pacing target green line (16.67 ms / 8.33 ms)
    const targetY = mainTop + mainH - Math.min(1, targetFrameMs / maxMs) * mainH;
    ctx.strokeStyle = '#2BD67B';
    ctx.lineWidth = 1;
    ctx.beginPath();
    ctx.moveTo(0, Math.round(targetY) + 0.5);
    ctx.lineTo(width, Math.round(targetY) + 0.5);
    ctx.stroke();

    // Channel 1: Main frametime trace (amber in budget, red over target)
    ctx.lineWidth = 1.5;
    ctx.lineCap = 'butt';
    for (let i = 1; i < slice.length; i += 1) {
      const prev = slice[i - 1].frame.frame_time_ms;
      const curr = slice[i].frame.frame_time_ms;
      const x0 = (i - 1) * stepX;
      const y0 = mainTop + mainH - Math.min(1, prev / maxMs) * mainH;
      const x1 = i * stepX;
      const y1 = mainTop + mainH - Math.min(1, curr / maxMs) * mainH;
      ctx.strokeStyle = curr > targetFrameMs * 1.15 ? '#FF3B30' : '#FF9E1B';
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();
    }

    // Channel 2: CPU vs GPU split bars
    const barW = Math.max(1, stepX - 0.5);
    for (let i = 0; i < slice.length; i += 1) {
      const s = slice[i].frame;
      const x = i * stepX;
      const gpuH = Math.min(splitH - 2, (s.gpu_ms / maxMs) * (splitH - 4));
      const cpuH = Math.min(splitH - 2, (s.cpu_ms / maxMs) * (splitH - 4));
      ctx.fillStyle = 'rgba(255, 158, 27, 0.45)';
      ctx.fillRect(x, splitTop + splitH - gpuH, barW, gpuH);
      ctx.fillStyle = '#E8EAEC';
      ctx.fillRect(x, splitTop + splitH - cpuH, barW, 1.5);
    }

    // Channel 3: Shader compile queue & top stall flags
    for (let i = 0; i < slice.length; i += 1) {
      const entry = slice[i];
      const x = i * stepX;
      if (entry.frame.shader_queue_depth > 0) {
        const qh = Math.min(queueH - 3, (entry.frame.shader_queue_depth / 32) * (queueH - 4));
        ctx.fillStyle = '#3D8BFF';
        ctx.fillRect(x, queueTop + queueH - qh, Math.max(2, barW), qh);
      }
      if (entry.stallFlag) {
        ctx.fillStyle = '#FF3B30';
        ctx.fillRect(Math.max(0, x - 4), 2, 8, 12);
        if (entry.shaderEvent) {
          ctx.fillStyle = '#3D8BFF';
          ctx.fillRect(x + 5, 2, 3, 12);
        }
      } else if (entry.shaderEvent) {
        ctx.fillStyle = '#3D8BFF';
        ctx.fillRect(x, 6, 2, 8);
      }
    }

    // Channel 4: Windows Commit Budget pressure line
    ctx.lineWidth = 1.5;
    for (let i = 1; i < slice.length; i += 1) {
      const f0 = slice[i - 1].frame;
      const f1 = slice[i].frame;
      const r0 = commitTraceRatio(f0);
      const r1 = commitTraceRatio(f1);
      // No cap reported: draw nothing rather than a flat 0% line.
      if (r0 === null || r1 === null) continue;
      const x0 = (i - 1) * stepX;
      const x1 = i * stepX;
      const y0 = commitTop + commitH - r0 * (commitH - 4) - 2;
      const y1 = commitTop + commitH - r1 * (commitH - 4) - 2;
      ctx.strokeStyle = r1 >= 0.88 ? '#FF3B30' : '#9AA0A6';
      ctx.beginPath();
      ctx.moveTo(x0, y0);
      ctx.lineTo(x1, y1);
      ctx.stroke();
    }

    // Shared vertical time cursor spanning all 4 stacked channels
    if (activeIdx >= 0 && activeIdx < slice.length) {
      const cx = Math.round(activeIdx * stepX) + 0.5;
      ctx.strokeStyle = '#E8EAEC';
      ctx.lineWidth = 1;
      ctx.beginPath();
      ctx.moveTo(cx, 0);
      ctx.lineTo(cx, height);
      ctx.stroke();
    }

    // Inline axis labels: always anchor LTR so Arabic RTL never clips x = 8 labels off-canvas;
    // wrap RTL label strings in Unicode RLI/PDI so Arabic words + Latin units read naturally.
    const axisLabel = (text: string) => (dir === 'rtl' ? `\u2067${text}\u2069` : text);
    ctx.direction = 'ltr';
    ctx.font = '600 11px "Barlow Semi Condensed", "IBM Plex Sans Arabic", "IBM Plex Sans", sans-serif';
    ctx.textAlign = 'left';
    ctx.fillStyle = '#2BD67B';
    ctx.fillText(
      axisLabel(t('oscilloscope.axisTarget', { targetMs: targetFrameMs.toFixed(2) })),
      8,
      Math.max(mainTop + 12, targetY - 4)
    );
    ctx.fillStyle = '#9AA0A6';
    ctx.textAlign = 'right';
    ctx.fillText(axisLabel(t('oscilloscope.axisScale', { maxMs: maxMs.toFixed(1) })), width - 8, mainTop + 14);
    ctx.textAlign = 'left';
    ctx.fillText(axisLabel(t('oscilloscope.axisCpuGpu')), 8, splitTop + 13);
    ctx.fillText(axisLabel(t('oscilloscope.axisShaderQueue')), 8, queueTop + 13);
    ctx.fillText(
      axisLabel(
        slice.some((s) => commitTraceRatio(s.frame) !== null)
          ? t('oscilloscope.axisCommitBudget')
          : `${t('oscilloscope.axisCommitBudget')} (cap not reported)`
      ),
      8,
      commitTop + 13
    );
  }, [slice, targetFrameMs, activeIdx, persistenceMode, locale, dir, t]);

  const handlePointerMove = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    setHoverIndex(Math.round(ratio * Math.max(0, slice.length - 1)));
  };

  const handleClick = (e: React.MouseEvent<HTMLCanvasElement>) => {
    const rect = e.currentTarget.getBoundingClientRect();
    const ratio = Math.max(0, Math.min(1, (e.clientX - rect.left) / rect.width));
    const idx = Math.round(ratio * Math.max(0, slice.length - 1));
    const clickY = e.clientY - rect.top;
    const chosen = slice[idx];
    if (!chosen) return;

    // Pick the nearest stall flag within +/- 8 samples (always when clicking the top flag lane or directly on a stall).
    let nearestStall: TelemetryStreamSample | null = null;
    let bestDist = Infinity;
    for (let i = Math.max(0, idx - 8); i <= Math.min(slice.length - 1, idx + 8); i += 1) {
      if (slice[i].stallFlag !== null) {
        const d = Math.abs(i - idx);
        if (d < bestDist) {
          bestDist = d;
          nearestStall = slice[i];
        }
      }
    }

    if (nearestStall?.stallFlag && (clickY <= 30 || bestDist <= 2)) {
      onSelectFrameIndex(nearestStall.frame.frame_index);
      onSelectStall(nearestStall.stallFlag);
    } else {
      onSelectFrameIndex(chosen.frame.frame_index);
    }
  };

  return (
    <div className="kd-scope-wrap">
      <canvas
        ref={canvasRef}
        dir="ltr"
        className="kd-scope-canvas"
        aria-label={t('oscilloscope.canvasAria')}
        onMouseMove={handlePointerMove}
        onMouseLeave={() => setHoverIndex(null)}
        onClick={handleClick}
      />
      <div className="kd-scope-legend">
        <div>
          {activeSample
            ? t('oscilloscope.legendHint')
            : t('oscilloscope.waitingForRuntime')}
        </div>
        {activeSample && (
          <div className="kd-cursor-chip kd-scope-cursor">
            <span>
              <bdi dir="ltr">{t('oscilloscope.cursorFrame', { frame: activeSample.frame.frame_index })}</bdi>
            </span>
            <span>
              <bdi dir="ltr">{t('oscilloscope.cursorTotal', { ms: activeSample.frame.frame_time_ms.toFixed(2) })}</bdi>
            </span>
            <span>
              <bdi dir="ltr">
                {activeSample.frame.cpu_ms > 0
                  ? t('oscilloscope.cursorCpu', { ms: activeSample.frame.cpu_ms.toFixed(1) })
                  : t('oscilloscope.cursorCpuEmpty')}
              </bdi>
            </span>
            <span>
              <bdi dir="ltr">
                {activeSample.frame.gpu_ms > 0
                  ? t('oscilloscope.cursorGpu', { ms: activeSample.frame.gpu_ms.toFixed(1) })
                  : t('oscilloscope.cursorGpuEmpty')}
              </bdi>
            </span>
            <span>
              <bdi dir="ltr">
                {t('oscilloscope.cursorQueue', {
                  depth: activeSample.frame.shader_queue_depth > 0 ? activeSample.frame.shader_queue_depth : '—',
                })}
              </bdi>
            </span>
            <span>
              <bdi dir="ltr">
                {t('oscilloscope.cursorCommit', { value: formatCommit(activeSample.frame, t).value })}
              </bdi>
            </span>
          </div>
        )}
      </div>
    </div>
  );
}
