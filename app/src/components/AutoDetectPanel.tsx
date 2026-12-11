import { useEffect, useMemo, useRef, useState } from 'react';
import {
  recommendForHost,
  type AutoDetectBias,
  type AutoDetectProbe,
  type VrrAnswer,
} from '../contracts/autoDetect';
import type { LaunchSettingId, SettingsState } from '../contracts/settingOrigins';
import {
  applyTicked,
  buildSetupSheet,
  defaultTicks,
  reconcileTicks,
  toggleTick,
  vrrChangesTarget,
  type ApplyResult,
  type SheetRow,
} from '../contracts/setupSheet';
import type { HardwareVendor } from '../contracts/telemetry';

const BIAS_CHOICES: ReadonlyArray<[AutoDetectBias, string]> = [
  ['performance', 'Performance'],
  ['balanced', 'Balanced'],
  ['quality', 'Quality'],
];

const VRR_CHOICES: ReadonlyArray<[VrrAnswer, string]> = [
  ['yes', 'Yes'],
  ['no', 'No'],
  ['unsure', 'Not sure'],
];

export interface SetupSheetViewProps {
  hardwareSummary: string;
  rows: readonly SheetRow[];
  ticked: readonly LaunchSettingId[];
  bias: AutoDetectBias;
  vrr: VrrAnswer;
  /** The display answer changes the FPS target (false on the safe fallback). Default true. */
  vrrMatters?: boolean;
  notWired: readonly string[];
  onToggle: (id: LaunchSettingId) => void;
  onBias: (bias: AutoDetectBias) => void;
  onVrr: (vrr: VrrAnswer) => void;
  onApply: () => void;
  onKeep: () => void;
}

function Detents<T extends string>({
  label,
  choices,
  value,
  onPick,
}: {
  label: string;
  choices: ReadonlyArray<[T, string]>;
  value: T;
  onPick: (v: T) => void;
}) {
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 6 }}>
      <span className="kd-label">{label}</span>
      <div className="kd-detent-group" role="group" aria-label={label}>
        {choices.map(([id, text]) => (
          <button
            key={id}
            type="button"
            aria-pressed={value === id}
            className={`kd-detent-btn ${value === id ? 'is-active' : ''}`}
            onClick={() => onPick(id)}
          >
            {text}
          </button>
        ))}
      </div>
    </div>
  );
}

/** The setup sheet itself: current against recommended, one row per launch setting. */
export function SetupSheetView(p: SetupSheetViewProps) {
  const tickedCount = p.ticked.length;
  return (
    <div style={{ display: 'flex', flexDirection: 'column', gap: 16 }}>
      <div>
        <span className="kd-label">Detected</span>
        <div style={{ fontWeight: 600, marginTop: 4 }}>{p.hardwareSummary}</div>
      </div>

      <div style={{ display: 'flex', flexWrap: 'wrap', gap: 24 }}>
        <Detents label="Aim for" choices={BIAS_CHOICES} value={p.bias} onPick={p.onBias} />
        <Detents label="Is G-SYNC or FreeSync on for this display?" choices={VRR_CHOICES} value={p.vrr} onPick={p.onVrr} />
      </div>

      <div style={{ overflowX: 'auto' }}>
        <table className="kd-table">
          <thead>
            <tr>
              <th scope="col">Setting</th>
              <th scope="col">Now</th>
              <th scope="col">Recommended</th>
              <th scope="col">Why</th>
              <th scope="col">Basis</th>
              <th scope="col">Use</th>
            </tr>
          </thead>
          <tbody>
            {p.rows.map((row) => {
              const on = p.ticked.includes(row.id);
              return (
                <tr key={row.id} className={on ? 'is-selected' : ''}>
                  <th scope="row">{row.label}</th>
                  <td>
                    {row.now}
                    {row.userSet && (
                      <div style={{ fontSize: 12, fontWeight: 600, color: 'var(--kd-kerosene)', marginTop: 2 }}>
                        You set this
                      </div>
                    )}
                    {row.forced && (
                      <div style={{ fontSize: 12, fontWeight: 600, color: 'var(--kd-text-hi)', marginTop: 2 }}>
                        {row.forced}
                      </div>
                    )}
                  </td>
                  <td style={{ fontWeight: 600 }}>
                    {row.recommended}
                    {row.id === 'target-fps' && !row.same && p.vrr === 'unsure' && p.vrrMatters !== false && (
                      <div style={{ fontSize: 12, fontWeight: 400, color: 'var(--kd-text-mid)', marginTop: 2 }}>
                        Answer the G-SYNC or FreeSync question first
                      </div>
                    )}
                  </td>
                  <td style={{ color: 'var(--kd-text-mid)', maxWidth: 460 }}>{row.reason}</td>
                  <td>
                    <span
                      style={{
                        display: 'inline-block',
                        padding: '2px 6px',
                        border: row.certainty === 'certain' ? '1px solid var(--kd-kerosene)' : 'var(--kd-rule)',
                        fontSize: 12,
                        fontWeight: 600,
                        color: row.certainty === 'certain' ? 'var(--kd-text-hi)' : 'var(--kd-text-mid)',
                      }}
                      title={
                        row.certainty === 'certain'
                          ? 'From a hard fact about this hardware'
                          : 'A rule of thumb: try it and adjust'
                      }
                    >
                      {row.certainty === 'certain' ? 'Certain' : 'Estimate'}
                    </span>
                  </td>
                  <td>
                    {row.same ? (
                      <span style={{ fontSize: 12, color: 'var(--kd-text-mid)' }}>Already set</span>
                    ) : (
                      <button
                        type="button"
                        role="switch"
                        aria-checked={on}
                        aria-label={`Use the recommended ${row.label}`}
                        className={`kd-rocker ${on ? 'is-on' : ''}`}
                        disabled={row.forced !== null}
                        title={row.forced ?? undefined}
                        onClick={() => p.onToggle(row.id)}
                      >
                        <span className="kd-rocker-block" />
                      </button>
                    )}
                  </td>
                </tr>
              );
            })}
          </tbody>
        </table>
      </div>

      <div style={{ display: 'flex', flexWrap: 'wrap', alignItems: 'center', gap: 12 }}>
        <button type="button" className="kd-key" disabled={tickedCount === 0} onClick={p.onApply}>
          {`Apply ${tickedCount} ticked`}
        </button>
        <button type="button" className="kd-key is-muted" onClick={p.onKeep}>
          Keep my settings
        </button>
        <span className="kd-subtitle" style={{ margin: 0 }}>
          Only ticked rows change. The rest stay as you have them.
        </span>
      </div>

      {p.notWired.length > 0 && (
        <div>
          <span className="kd-label">Not sent yet: advised, but the Runtime has no setting for these</span>
          <ul className="kd-subtitle" style={{ margin: '6px 0 0', paddingLeft: 18 }}>
            {p.notWired.map((line) => (
              <li key={line}>{line}</li>
            ))}
          </ul>
        </div>
      )}
    </div>
  );
}

export interface AutoDetectPanelProps {
  current: SettingsState;
  touched: readonly LaunchSettingId[];
  vendor: HardwareVendor;
  /** Reads this PC's hardware (the backend host probe); null when it is not available. */
  detectProbe: () => Promise<AutoDetectProbe | null>;
  /** Called after each detect, with the probe (null when the probe was not available). */
  onDetected: (probe: AutoDetectProbe | null) => void;
  onApply: (result: ApplyResult) => void;
  /** Start detecting as soon as the panel shows (the Detect key on the Compact Play deck). */
  autoStart?: boolean;
}

type Phase = 'idle' | 'detecting' | 'sheet';

/** Auto-Detect: reads the hardware, proposes a setup, and applies only the ticked rows. */
export function AutoDetectPanel(props: AutoDetectPanelProps) {
  const [phase, setPhase] = useState<Phase>('idle');
  const [probe, setProbe] = useState<AutoDetectProbe | null>(null);
  const [bias, setBias] = useState<AutoDetectBias>('balanced');
  const [vrr, setVrr] = useState<VrrAnswer>('unsure');
  const [ticked, setTicked] = useState<LaunchSettingId[]>([]);
  // Rows the user ticked on purpose; unticking another row never releases these.
  const [picks, setPicks] = useState<LaunchSettingId[]>([]);
  const [resultLine, setResultLine] = useState<string | null>(null);

  const rec = useMemo(() => recommendForHost(probe, { bias, vrr }), [probe, bias, vrr]);
  const rows = useMemo(
    () => buildSetupSheet(props.current, rec, props.touched, props.vendor),
    [props.current, rec, props.touched, props.vendor]
  );

  // Settings changed in All Settings while the sheet is open: untick what the user just set by
  // hand and what now matches, so the ticks never apply over a fresh hand-set value.
  const seenTouched = useRef<readonly LaunchSettingId[]>(props.touched);
  const seenRows = useRef<readonly SheetRow[] | null>(null);
  // The ref holds the hand-set list the ticks were built from: set when a detect starts, and
  // moved on only while the sheet shows, so an edit made during a detect is still caught.
  useEffect(() => {
    if (phase !== 'sheet') return;
    const prevRows = seenRows.current ?? rows;
    const opts = { vrrAnswered: vrr !== 'unsure' || !vrrChangesTarget(probe, bias) };
    setTicked((t) =>
      reconcileTicks(rows, t, seenTouched.current, props.touched, prevRows, picks.filter((p) => t.includes(p)), opts)
    );
    seenTouched.current = props.touched;
    seenRows.current = rows;
  }, [rows, phase]);

  const vrrMatters = useMemo(() => vrrChangesTarget(probe, bias), [probe, bias]);

  // One detect at a time: the banner's Review can arrive while a detect is running.
  const detecting = useRef(false);
  const detect = async () => {
    if (detecting.current) return;
    detecting.current = true;
    seenTouched.current = props.touched;
    seenRows.current = rows;
    try {
      setPhase('detecting');
      setResultLine(null);
      const found = await props.detectProbe();
      setProbe(found);
      props.onDetected(found);
      const next = recommendForHost(found, { bias, vrr });
      setPicks([]);
      setTicked(
        defaultTicks(buildSetupSheet(props.current, next, props.touched, props.vendor), {
          vrrAnswered: vrr !== 'unsure' || !vrrChangesTarget(found, bias),
        })
      );
      setPhase('sheet');
    } finally {
      detecting.current = false;
    }
  };

  // A Detect key elsewhere (Compact Play, the hardware-change banner) sets autoStart; the
  // panel detects when it shows with it set, or when it is set while the panel is open.
  useEffect(() => {
    if (props.autoStart) void detect();
  }, [props.autoStart]);

  // A new aim or display answer is a new recommendation: its ticks start fresh.
  const reaim = (nextBias: AutoDetectBias, nextVrr: VrrAnswer) => {
    setBias(nextBias);
    setVrr(nextVrr);
    const next = recommendForHost(probe, { bias: nextBias, vrr: nextVrr });
    setPicks([]);
    setTicked(
      defaultTicks(buildSetupSheet(props.current, next, props.touched, props.vendor), {
        vrrAnswered: nextVrr !== 'unsure' || !vrrChangesTarget(probe, nextBias),
      })
    );
  };

  return (
    <div className="kd-panel">
      <div className="kd-panel-head">
        <div>
          <h2 className="kd-panel-title">Auto-Detect</h2>
          <div className="kd-subtitle">
            Reads this PC's graphics card, memory, processor and display, then proposes a setup with a reason for
            every value. Nothing changes until you press Apply.
          </div>
        </div>
        {phase !== 'sheet' && (
          <button type="button" className="kd-key" disabled={phase === 'detecting'} onClick={() => void detect()}>
            {phase === 'detecting' ? 'Detecting…' : resultLine ? 'Detect again' : 'Detect my hardware'}
          </button>
        )}
      </div>
      {(phase === 'sheet' || resultLine) && (
        <div className="kd-panel-body">
          {phase === 'sheet' ? (
            <SetupSheetView
              hardwareSummary={rec.hardwareSummary}
              rows={rows}
              ticked={ticked}
              bias={bias}
              vrr={vrr}
              vrrMatters={vrrMatters}
              notWired={rec.notWired}
              onToggle={(id) => {
                const turningOn = !ticked.includes(id);
                // A pick no longer ticked (unticked by an edit in All Settings) is no pick.
                const livePicks = picks.filter((p) => ticked.includes(p));
                setPicks(turningOn ? [...livePicks, id] : livePicks.filter((p) => p !== id));
                setTicked((t) =>
                  toggleTick(rows, t, id, livePicks, { vrrAnswered: vrr !== 'unsure' || !vrrMatters })
                );
              }}
              onBias={(b) => reaim(b, vrr)}
              onVrr={(v) => reaim(bias, v)}
              onApply={() => {
                const result = applyTicked(
                  props.current,
                  rec,
                  reconcileTicks(rows, ticked, props.touched, props.touched),
                  props.touched,
                  props.vendor
                );
                props.onApply(result);
                setResultLine(result.summary);
                setPhase('idle');
              }}
              onKeep={() => {
                setResultLine('Kept your settings. Nothing changed.');
                setPhase('idle');
              }}
            />
          ) : (
            <div role="status" style={{ fontWeight: 600 }}>
              {resultLine}
            </div>
          )}
        </div>
      )}
    </div>
  );
}
