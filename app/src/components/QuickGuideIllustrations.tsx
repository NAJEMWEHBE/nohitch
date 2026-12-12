import type { QuickGuideStepId } from '../contracts/quickGuide';

export interface QuickGuideIllustrationProps {
  stepId: QuickGuideStepId;
  paused: boolean;
  folderState: 'preview' | 'safe' | 'warning';
  gpuDetected: boolean;
  gpuLabel?: string;
  gpuMeta?: string;
  detectedHz?: number | null;
  titlePicked: boolean;
  preflightVerdict: 'READY' | 'CHECK' | 'BLOCKED';
}

function truncateLabel(text: string, max = 28): string {
  const clean = text.trim();
  if (clean.length <= max) return clean;
  return `${clean.slice(0, max - 1)}…`;
}

function FrameChrome({ code, statusText, statusColor }: { code: string; statusText: string; statusColor: string }) {
  return (
    <g>
      <rect x="0" y="0" width="420" height="220" fill="#0B0C0D" />
      <g stroke="#202326" strokeWidth="1" opacity="0.7">
        <line x1="0" y1="36" x2="420" y2="36" />
        <line x1="0" y1="188" x2="420" y2="188" />
        <line x1="70" y1="36" x2="70" y2="188" strokeDasharray="2 6" />
        <line x1="140" y1="36" x2="140" y2="188" strokeDasharray="2 6" />
        <line x1="210" y1="36" x2="210" y2="188" strokeDasharray="2 6" />
        <line x1="280" y1="36" x2="280" y2="188" strokeDasharray="2 6" />
        <line x1="350" y1="36" x2="350" y2="188" strokeDasharray="2 6" />
      </g>
      <rect x="1" y="1" width="418" height="218" fill="none" stroke="#2C3035" strokeWidth="1" />
      {/* Corner registration ticks */}
      <polyline points="8,16 8,8 16,8" fill="none" stroke="#FF9E1B" strokeWidth="1.5" />
      <polyline points="404,8 412,8 412,16" fill="none" stroke="#2C3035" strokeWidth="1.5" />
      <polyline points="8,204 8,212 16,212" fill="none" stroke="#2C3035" strokeWidth="1.5" />
      <polyline points="404,212 412,212 412,204" fill="none" stroke="#FF9E1B" strokeWidth="1.5" />

      {/* Top status bar */}
      <rect x="16" y="13" width="6" height="10" fill="#FF9E1B" />
      <text
        x="28"
        y="22"
        fill="#E8EAEC"
        fontSize="10"
        fontWeight="700"
        letterSpacing="1.2"
        fontFamily="var(--kd-font-body)"
      >
        {code}
      </text>

      <rect x="262" y="14" width="6" height="6" fill={statusColor} />
      <text
        x="274"
        y="21"
        fill={statusColor}
        fontSize="9.5"
        fontWeight="700"
        letterSpacing="0.8"
        fontFamily="var(--kd-font-body)"
      >
        {statusText}
      </text>
    </g>
  );
}

function FolderSchematic({ folderState }: { folderState: 'preview' | 'safe' | 'warning' }) {
  const statusColor =
    folderState === 'safe' ? '#2BD67B' : folderState === 'warning' ? '#FF3B30' : '#FF9E1B';
  const statusText =
    folderState === 'safe'
      ? 'LOCAL PATH VERIFIED'
      : folderState === 'warning'
        ? 'UNSAFE FOLDER DETECTED'
        : 'LOCAL LANE TARGET';
  const laneStroke = folderState === 'warning' ? '#FF3B30' : '#2BD67B';

  return (
    <>
      <FrameChrome code="INSTALL PATH SCHEMATIC" statusText={statusText} statusColor={statusColor} />

      {/* Left blocked zone 1: OneDrive */}
      <g>
        <rect x="20" y="48" width="146" height="56" fill="#16181A" stroke="#FF3B30" strokeWidth="1" strokeOpacity="0.65" />
        <rect x="20" y="48" width="3" height="56" fill="#FF3B30" />
        {/* Cloud-sync lock ring */}
        <g transform="translate(46, 76)">
          <circle cx="0" cy="0" r="13" fill="none" stroke="#FF3B30" strokeWidth="1.5" strokeDasharray="5 3" className="qg-anim-spin" />
          <line x1="-8" y1="-8" x2="8" y2="8" stroke="#FF3B30" strokeWidth="1.8" />
          <line x1="8" y1="-8" x2="-8" y2="8" stroke="#FF3B30" strokeWidth="1.8" />
        </g>
        <text x="68" y="69" fill="#E8EAEC" fontSize="10" fontWeight="700" fontFamily="var(--kd-font-body)">
          ONEDRIVE SYNC
        </text>
        <text x="68" y="83" fill="#FF3B30" fontSize="9" fontWeight="600" fontFamily="var(--kd-font-body)">
          CLOUD FILE LOCKS
        </text>
        <text x="68" y="96" fill="#686F77" fontSize="8.5" fontFamily="var(--kd-font-body)">
          AVOID SYNC FOLDERS
        </text>
      </g>

      {/* Left blocked zone 2: Program Files */}
      <g>
        <rect x="20" y="116" width="146" height="56" fill="#16181A" stroke="#FF3B30" strokeWidth="1" strokeOpacity="0.65" />
        <rect x="20" y="116" width="3" height="56" fill="#FF3B30" />
        {/* Padlock gate */}
        <g transform="translate(36, 134)">
          <path d="M4,9 V4 H16 V9" fill="none" stroke="#FF3B30" strokeWidth="1.5" />
          <rect x="2" y="9" width="16" height="13" fill="#0B0C0D" stroke="#FF3B30" strokeWidth="1.5" />
          <rect x="8.5" y="13" width="3" height="5" fill="#FF3B30" />
        </g>
        <text x="68" y="137" fill="#E8EAEC" fontSize="10" fontWeight="700" fontFamily="var(--kd-font-body)">
          PROGRAM FILES
        </text>
        <text x="68" y="151" fill="#FF3B30" fontSize="9" fontWeight="600" fontFamily="var(--kd-font-body)">
          WRITE GATE LOCKED
        </text>
        <text x="68" y="164" fill="#686F77" fontSize="8.5" fontFamily="var(--kd-font-body)">
          ADMIN PROTECTED
        </text>
      </g>

      {/* Right safe landing bay */}
      <g>
        <polygon
          points="194,48 392,48 400,56 400,172 194,172"
          fill="#16181A"
          stroke={laneStroke}
          strokeWidth="1.2"
        />
        <rect x="194" y="48" width="206" height="22" fill="#111315" />
        <line x1="194" y1="70" x2="400" y2="70" stroke="#2C3035" strokeWidth="1" />
        <text x="206" y="63" fill={laneStroke} fontSize="10" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          SAFE LOCAL LANE
        </text>
        <text x="322" y="63" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
          C:\Games\NoHitch
        </text>

        {/* Track guide rails */}
        <line x1="208" y1="118" x2="386" y2="118" stroke="#2C3035" strokeWidth="2" />
        <line
          x1="208"
          y1="118"
          x2="386"
          y2="118"
          stroke={laneStroke}
          strokeWidth="2"
          strokeDasharray="8 10"
          className="qg-anim-dash"
        />

        {/* Target receiver dock */}
        <polygon points="336,88 386,88 386,148 336,148" fill="#0B0C0D" stroke={laneStroke} strokeWidth="1" strokeDasharray="4 3" />
        <text x="345" y="122" fill={laneStroke} fontSize="9" fontWeight="700" fontFamily="var(--kd-font-body)">
          DOCK
        </text>

        {/* Gliding folder module */}
        <g className="qg-anim-folder-glide">
          <polygon points="216,96 244,96 250,103 288,103 288,140 216,140" fill="#202326" stroke="#FF9E1B" strokeWidth="1.5" />
          <rect x="223" y="111" width="58" height="4" fill="#FF9E1B" />
          <text x="223" y="131" fill="#E8EAEC" fontSize="9" fontWeight="700" fontFamily="var(--kd-font-body)">
            NOHITCH
          </text>
        </g>
      </g>

      {/* Footer telemetry caption */}
      <text x="20" y="205" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        RECOMMENDED: C:\Games\NoHitch
      </text>
      <text x="278" y="205" fill="#686F77" fontSize="9" fontWeight="600" fontFamily="var(--kd-font-body)">
        DIRECT WRITE · ZERO SYNC LOCK
      </text>
    </>
  );
}

function buildRefreshRateRows(detectedHz?: number | null): Array<{ y: number; hz: string; barWidth: number; active: boolean }> {
  const baseTiers = [60, 120, 144, 240];
  const ys = [84, 102, 120, 138];
  const validHz = typeof detectedHz === 'number' && Number.isFinite(detectedHz) && detectedHz > 0
    ? Math.round(detectedHz)
    : null;

  let displayTiers = [...baseTiers];
  if (validHz !== null && !displayTiers.includes(validHz)) {
    let closestIdx = 0;
    let bestDist = Math.abs(displayTiers[0] - validHz);
    for (let i = 1; i < displayTiers.length; i += 1) {
      const dist = Math.abs(displayTiers[i] - validHz);
      if (dist < bestDist) {
        bestDist = dist;
        closestIdx = i;
      }
    }
    displayTiers[closestIdx] = validHz;
    displayTiers.sort((a, b) => a - b);
  }

  return displayTiers.map((hz, idx) => ({
    y: ys[idx],
    hz: `${hz} HZ`,
    barWidth: Math.max(12, Math.min(54, Math.round((hz / 240) * 54))),
    active: validHz !== null && hz === validHz,
  }));
}

function GpuSchematic({
  gpuDetected,
  gpuLabel,
  gpuMeta,
  detectedHz,
}: {
  gpuDetected: boolean;
  gpuLabel?: string;
  gpuMeta?: string;
  detectedHz?: number | null;
}) {
  const statusColor = gpuDetected ? '#2BD67B' : '#FF9E1B';
  const statusText = gpuDetected ? 'HARDWARE DETECTED' : 'DXGI RADAR STANDBY';
  const refreshRows = buildRefreshRateRows(gpuDetected ? detectedHz : null);

  return (
    <>
      <FrameChrome code="DXGI HARDWARE TELEMETRY" statusText={statusText} statusColor={statusColor} />

      {/* Main GPU PCB chassis */}
      <g>
        <polygon points="24,50 264,50 274,60 274,174 24,174" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />

        {/* VRAM bank modules */}
        {[40, 82, 124, 166].map((x, idx) => (
          <g key={x}>
            <rect x={x} y="60" width="32" height="16" fill="#0B0C0D" stroke={gpuDetected ? '#2BD67B' : '#FF9E1B'} strokeWidth="1" />
            <text x={x + 5} y="71" fill="#9AA0A6" fontSize="7.5" fontWeight="700" fontFamily="var(--kd-font-body)">
              {`VR${idx + 1}`}
            </text>
          </g>
        ))}

        {/* Central GPU silicon die */}
        <rect x="64" y="88" width="110" height="58" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1.4" />
        <rect x="74" y="96" width="90" height="42" fill="#16181A" stroke="#2C3035" strokeWidth="1" />
        <text x="84" y="114" fill="#E8EAEC" fontSize="10" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          GPU DIE
        </text>
        <text x="84" y="128" fill="#FF9E1B" fontSize="8.5" fontWeight="600" fontFamily="var(--kd-font-body)">
          {gpuDetected ? 'D3D12 READY' : 'SCANNING BUS'}
        </text>

        {/* PCB traces */}
        <g stroke="#2C3035" strokeWidth="1.2" fill="none">
          <polyline points="174,104 206,104 216,94 252,94" />
          <polyline points="174,118 252,118" />
          <polyline points="174,132 206,132 216,142 252,142" />
        </g>

        {/* Vendor rail markers */}
        <g transform="translate(36, 154)">
          <rect x="0" y="0" width="56" height="12" fill="#0B0C0D" stroke="#2BD67B" strokeWidth="1" />
          <text x="8" y="9" fill="#2BD67B" fontSize="8" fontWeight="700" fontFamily="var(--kd-font-body)">
            RTX DLSS
          </text>
          <rect x="64" y="0" width="56" height="12" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1" />
          <text x="72" y="9" fill="#FF9E1B" fontSize="8" fontWeight="700" fontFamily="var(--kd-font-body)">
            RDNA FSR
          </text>
          <rect x="128" y="0" width="56" height="12" fill="#0B0C0D" stroke="#3D8BFF" strokeWidth="1" />
          <text x="139" y="9" fill="#3D8BFF" fontSize="8" fontWeight="700" fontFamily="var(--kd-font-body)">
            ARC FSR
          </text>
        </g>

        {/* Animated amber radar sweep */}
        <g className="qg-anim-scan">
          <rect x="28" y="54" width="24" height="116" fill="url(#qgAmberSweep)" opacity="0.55" />
          <line x1="52" y1="54" x2="52" y2="170" stroke="#FF9E1B" strokeWidth="1.8" />
        </g>
      </g>

      {/* Right side display Hz & telemetry column */}
      <g>
        <rect x="288" y="50" width="112" height="124" fill="#16181A" stroke="#2C3035" strokeWidth="1" />
        <text x="298" y="66" fill="#9AA0A6" fontSize="9" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          DISPLAY RATE
        </text>
        {refreshRows.map((row) => (
          <g key={row.hz}>
            <text x="298" y={row.y} fill={row.active ? '#FF9E1B' : '#686F77'} fontSize="8.5" fontWeight="700" fontFamily="var(--kd-font-body)">
              {row.hz}
            </text>
            <rect x="336" y={row.y - 7} width="54" height="6" fill="#0B0C0D" stroke="#2C3035" strokeWidth="0.8" />
            <rect
              x="336"
              y={row.y - 7}
              width={row.barWidth}
              height="6"
              fill={row.active ? '#FF9E1B' : '#2C3035'}
            />
          </g>
        ))}
        <line x1="298" y1="152" x2="390" y2="152" stroke="#2C3035" strokeWidth="1" />
        <text x="298" y="166" fill={gpuDetected ? '#2BD67B' : '#9AA0A6'} fontSize="8.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          {gpuMeta ? truncateLabel(gpuMeta, 19) : 'BALANCED PRESET'}
        </text>
      </g>

      <text x="20" y="205" fill="#E8EAEC" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        {gpuDetected && gpuLabel ? truncateLabel(gpuLabel, 38) : 'RUN DETECT TO READ GPU · VRAM · RAM · HZ'}
      </text>
    </>
  );
}

function TitleSchematic({ titlePicked }: { titlePicked: boolean }) {
  const bayColor = titlePicked ? '#2BD67B' : '#FF9E1B';
  const statusText = titlePicked ? 'TITLE LOCKED IN BAY' : 'CLEAN-ROOM SLOT READY';

  return (
    <>
      <FrameChrome code="CLEAN-ROOM TITLE SLOT" statusText={statusText} statusColor={bayColor} />

      {/* Left local drive source */}
      <g>
        <rect x="20" y="54" width="118" height="92" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="20" y="54" width="118" height="20" fill="#111315" />
        <text x="30" y="67" fill="#9AA0A6" fontSize="9" fontWeight="700" fontFamily="var(--kd-font-body)">
          LOCAL DRIVE
        </text>
        <rect x="30" y="84" width="98" height="24" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1" />
        <text x="37" y="99" fill="#E8EAEC" fontSize="9" fontWeight="600" fontFamily="var(--kd-font-body)">
          MyTitle\title.exe
        </text>
        <text x="30" y="126" fill="#686F77" fontSize="8.5" fontFamily="var(--kd-font-body)">
          YOUR OWN LEGAL COPY
        </text>
        <text x="30" y="138" fill="#686F77" fontSize="8.5" fontFamily="var(--kd-font-body)">
          STORED LOCALLY ONLY
        </text>
      </g>

      {/* Center transfer rail */}
      <g>
        <line x1="138" y1="100" x2="276" y2="100" stroke="#2C3035" strokeWidth="3" />
        <line
          x1="138"
          y1="100"
          x2="276"
          y2="100"
          stroke="#FF9E1B"
          strokeWidth="2"
          strokeDasharray="6 8"
          className="qg-anim-dash"
        />
        {/* Sliding .exe cartridge */}
        <g className="qg-anim-cartridge">
          <polygon points="154,84 218,84 226,92 226,116 154,116" fill="#202326" stroke="#FF9E1B" strokeWidth="1.5" />
          <rect x="160" y="90" width="8" height="20" fill="#FF9E1B" />
          <text x="174" y="103" fill="#E8EAEC" fontSize="9.5" fontWeight="700" fontFamily="var(--kd-font-body)">
            .EXE
          </text>
        </g>
      </g>

      {/* Right Runtime Launch Bay */}
      <g>
        <polygon points="276,54 392,54 400,62 400,146 276,146" fill="#16181A" stroke={bayColor} strokeWidth="1.4" />
        <rect x="276" y="54" width="124" height="20" fill="#111315" />
        <text x="286" y="67" fill={bayColor} fontSize="9" fontWeight="700" fontFamily="var(--kd-font-body)">
          RUNTIME LAUNCH BAY
        </text>
        <rect x="290" y="84" width="96" height="32" fill="#0B0C0D" stroke={bayColor} strokeWidth="1.2" />
        <rect x="296" y="95" width="8" height="10" fill={bayColor} />
        <text x="310" y="103" fill="#E8EAEC" fontSize="9.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          {titlePicked ? 'SLOT LOCKED' : 'INSERT .EXE'}
        </text>
        <text x="290" y="133" fill="#9AA0A6" fontSize="8.5" fontFamily="var(--kd-font-body)">
          {titlePicked ? 'READY FOR PREFLIGHT' : 'NO FILES BUNDLED'}
        </text>
      </g>

      {/* Clean-room seal bar */}
      <g transform="translate(20, 158)">
        <rect x="0" y="0" width="380" height="22" fill="#16181A" stroke="#2C3035" strokeWidth="1" />
        <polygon points="14,5 21,8 21,14 14,18 7,14 7,8" fill="none" stroke="#2BD67B" strokeWidth="1.4" />
        <text x="30" y="14" fill="#E8EAEC" fontSize="9.5" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          CLEAN-ROOM · YOUR LEGAL COPY · ZERO ACCOUNT LOGIN
        </text>
      </g>

      <text x="20" y="205" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        EXAMPLE: C:\Games\MyTitle\title.exe
      </text>
    </>
  );
}

function PreflightSchematic({ verdict }: { verdict: 'READY' | 'CHECK' | 'BLOCKED' }) {
  const statusColor =
    verdict === 'BLOCKED' ? '#FF3B30' : verdict === 'CHECK' ? '#FF9E1B' : '#2BD67B';
  const lamps = [
    { id: 'READY' as const, x: 112, color: '#2BD67B', label: 'READY', sub: 'CLEAR TO LAUNCH' },
    { id: 'CHECK' as const, x: 210, color: '#FF9E1B', label: 'CHECK', sub: 'ADVISORY NOTE' },
    { id: 'BLOCKED' as const, x: 308, color: '#FF3B30', label: 'BLOCKED', sub: 'FIX BEFORE PLAY' },
  ];

  return (
    <>
      <FrameChrome code="PREFLIGHT STARTING GANTRY" statusText={`LIVE VERDICT: ${verdict}`} statusColor={statusColor} />

      {/* Gantry truss columns and crossbeam */}
      <g stroke="#2C3035" strokeWidth="2">
        <line x1="48" y1="54" x2="48" y2="174" />
        <line x1="372" y1="54" x2="372" y2="174" />
        <line x1="48" y1="62" x2="372" y2="62" />
      </g>

      {/* Three racing lamp pods */}
      {lamps.map((lamp) => {
        const active = verdict === lamp.id;
        return (
          <g key={lamp.id}>
            <rect
              x={lamp.x - 42}
              y="52"
              width="84"
              height="74"
              fill="#16181A"
              stroke={active ? lamp.color : '#2C3035'}
              strokeWidth={active ? 1.8 : 1}
            />
            <rect x={lamp.x - 42} y="52" width="84" height="4" fill={active ? lamp.color : '#202326'} />
            <circle
              cx={lamp.x}
              cy="82"
              r="14"
              fill={active ? lamp.color : '#0B0C0D'}
              fillOpacity={active ? 0.2 : 1}
              stroke={active ? lamp.color : '#2C3035'}
              strokeWidth={active ? 2 : 1.2}
              className={active ? 'qg-anim-lamp' : undefined}
            />
            <circle cx={lamp.x} cy="82" r="7" fill={active ? lamp.color : '#202326'} />
            <text
              x={lamp.x}
              y="112"
              textAnchor="middle"
              fill={active ? lamp.color : '#9AA0A6'}
              fontSize="10"
              fontWeight="700"
              letterSpacing="0.8"
              fontFamily="var(--kd-font-body)"
            >
              {lamp.label}
            </text>
            <text
              x={lamp.x}
              y="122"
              textAnchor="middle"
              fill="#686F77"
              fontSize="7.5"
              fontWeight="600"
              fontFamily="var(--kd-font-body)"
            >
              {lamp.sub}
            </text>
          </g>
        );
      })}

      {/* Telemetry baseline + 4 gate nodes */}
      <g>
        <line x1="60" y1="154" x2="360" y2="154" stroke="#2C3035" strokeWidth="1.5" />
        <line
          x1="60"
          y1="154"
          x2="360"
          y2="154"
          stroke={statusColor}
          strokeWidth="1.8"
          strokeDasharray="10 14"
          className="qg-anim-dash"
        />
        {[
          { x: 86, label: 'HOST' },
          { x: 168, label: 'SHADERS' },
          { x: 252, label: 'VENDOR' },
          { x: 334, label: 'CACHE' },
        ].map((gate) => (
          <g key={gate.label}>
            <rect x={gate.x - 24} y="144" width="48" height="20" fill="#0B0C0D" stroke={statusColor} strokeWidth="1" />
            <text
              x={gate.x}
              y="157"
              textAnchor="middle"
              fill="#E8EAEC"
              fontSize="8.5"
              fontWeight="700"
              fontFamily="var(--kd-font-body)"
            >
              {gate.label}
            </text>
          </g>
        ))}
      </g>

      <text x="20" y="205" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        DARK-COCKPIT GATE: QUIET WHEN CLEAN · ALERTS ONLY WHEN NEEDED
      </text>
    </>
  );
}

function ModesSchematic() {
  return (
    <>
      <FrameChrome code="DUAL-MODE CONSOLE" statusText="CTRL+1 / CTRL+2" statusColor="#FF9E1B" />

      {/* Left bay: Compact Play */}
      <g>
        <rect x="22" y="50" width="176" height="122" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="22" y="50" width="176" height="20" fill="#111315" />
        <text x="32" y="63" fill="#E8EAEC" fontSize="9.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          COMPACT PLAY
        </text>
        <text x="156" y="63" fill="#FF9E1B" fontSize="8.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          CTRL+1
        </text>

        {/* Mini preflight + preset cells */}
        <rect x="32" y="80" width="70" height="34" fill="#0B0C0D" stroke="#2BD67B" strokeWidth="1" />
        <text x="40" y="101" fill="#2BD67B" fontSize="10" fontWeight="800" fontFamily="var(--kd-font-body)">
          READY
        </text>
        <rect x="108" y="80" width="80" height="34" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1" />
        <text x="116" y="95" fill="#9AA0A6" fontSize="8" fontWeight="600" fontFamily="var(--kd-font-body)">
          TARGET
        </text>
        <text x="116" y="108" fill="#FF9E1B" fontSize="10" fontWeight="700" fontFamily="var(--kd-font-body)">
          60 FPS
        </text>

        {/* Mini launch bar */}
        <polygon points="32,126 180,126 188,134 188,158 32,158" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1.2" />
        <text x="58" y="146" fill="#FF9E1B" fontSize="9.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          LAUNCH RUNTIME
        </text>
      </g>

      {/* Right bay: Pit-Wall Bay */}
      <g>
        <rect x="222" y="50" width="176" height="122" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="222" y="50" width="176" height="20" fill="#111315" />
        <text x="232" y="63" fill="#E8EAEC" fontSize="9.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          PIT-WALL BAY
        </text>
        <text x="356" y="63" fill="#3D8BFF" fontSize="8.5" fontWeight="700" fontFamily="var(--kd-font-body)">
          CTRL+2
        </text>

        {/* Mini oscilloscope box */}
        <rect x="232" y="78" width="156" height="58" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1" />
        <line x1="232" y1="108" x2="388" y2="108" stroke="#202326" strokeWidth="1" strokeDasharray="3 3" />
        {/* Frametime waveform */}
        <polyline
          points="236,112 252,110 266,113 280,109 294,111 304,88 314,112 330,110 346,111 362,108 384,110"
          fill="none"
          stroke="#FF9E1B"
          strokeWidth="1.8"
          className="qg-anim-wave"
        />
        <line x1="304" y1="80" x2="304" y2="134" stroke="#FF3B30" strokeWidth="1" strokeDasharray="2 2" />
        <rect x="301" y="83" width="6" height="6" fill="#FF3B30" />

        {/* VRAM / Commit bars */}
        <rect x="232" y="144" width="74" height="14" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1" />
        <rect x="234" y="146" width="46" height="10" fill="#2BD67B" />
        <rect x="314" y="144" width="74" height="14" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1" />
        <rect x="316" y="146" width="38" height="10" fill="#3D8BFF" />
      </g>

      {/* Animated amber selector bracket moving between Compact Play and Pit-Wall Bay */}
      <g className="qg-anim-bracket">
        <rect x="19" y="47" width="182" height="128" fill="none" stroke="#FF9E1B" strokeWidth="2" />
        <polygon points="19,47 33,47 19,61" fill="#FF9E1B" />
        <polygon points="201,175 187,175 201,161" fill="#FF9E1B" />
      </g>

      <text x="20" y="205" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        ANIMATIONS PAUSE WHILE HIDDEN OR GAMING
      </text>
    </>
  );
}

function ControlsSchematic() {
  return (
    <>
      <FrameChrome code="INPUT & PROMPT MATRIX" statusText="AUTO · F1 PEEK" statusColor="#2BD67B" />

      {/* Bay 1: PlayStation (PS5) */}
      <g>
        <rect x="20" y="48" width="116" height="96" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="20" y="48" width="116" height="20" fill="#111315" />
        <text x="28" y="61" fill="#3D8BFF" fontSize="9" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          PS5 / PLAYSTATION
        </text>
        {/* Crisp PlayStation geometric glyphs: Triangle, Square, Circle, Cross */}
        <g transform="translate(78, 104)" fill="none" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round">
          {/* Triangle (top) */}
          <polygon points="0,-24 -7,-12 7,-12" stroke="#2BD67B" />
          {/* Cross (bottom) */}
          <line x1="-6" y1="12" x2="6" y2="24" stroke="#3D8BFF" />
          <line x1="6" y1="12" x2="-6" y2="24" stroke="#3D8BFF" />
          {/* Square (left) */}
          <rect x="-28" y="-6" width="12" height="12" stroke="#D978B6" />
          {/* Circle (right) */}
          <circle cx="22" cy="0" r="6" stroke="#FF5E57" />
        </g>
      </g>

      {/* Bay 2: Xbox */}
      <g>
        <rect x="152" y="48" width="116" height="96" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="152" y="48" width="116" height="20" fill="#111315" />
        <text x="160" y="61" fill="#2BD67B" fontSize="9" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          XBOX PAD
        </text>
        {/* Xbox A / B / X / Y diamond */}
        <g transform="translate(210, 104)" fontFamily="var(--kd-font-body)" fontSize="9" fontWeight="800" textAnchor="middle">
          <circle cx="0" cy="-18" r="9" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1.4" />
          <text x="0" y="-15" fill="#FF9E1B">Y</text>
          <circle cx="0" cy="18" r="9" fill="#0B0C0D" stroke="#2BD67B" strokeWidth="1.4" />
          <text x="0" y="21" fill="#2BD67B">A</text>
          <circle cx="-22" cy="0" r="9" fill="#0B0C0D" stroke="#3D8BFF" strokeWidth="1.4" />
          <text x="-22" y="3" fill="#3D8BFF">X</text>
          <circle cx="22" cy="0" r="9" fill="#0B0C0D" stroke="#FF3B30" strokeWidth="1.4" />
          <text x="22" y="3" fill="#FF3B30">B</text>
        </g>
      </g>

      {/* Bay 3: PC Keyboard & Mouse */}
      <g>
        <rect x="284" y="48" width="116" height="96" fill="#16181A" stroke="#2C3035" strokeWidth="1.2" />
        <rect x="284" y="48" width="116" height="20" fill="#111315" />
        <text x="292" y="61" fill="#FF9E1B" fontSize="9" fontWeight="700" letterSpacing="0.8" fontFamily="var(--kd-font-body)">
          PC KB + MOUSE
        </text>
        {/* WASD keycap cluster */}
        <g fontFamily="var(--kd-font-body)" fontSize="8.5" fontWeight="700" textAnchor="middle">
          <rect x="315" y="80" width="18" height="18" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1.2" />
          <text x="324" y="92" fill="#E8EAEC">W</text>
          <rect x="294" y="102" width="18" height="18" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1.2" />
          <text x="303" y="114" fill="#E8EAEC">A</text>
          <rect x="315" y="102" width="18" height="18" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1.2" />
          <text x="324" y="114" fill="#E8EAEC">S</text>
          <rect x="336" y="102" width="18" height="18" fill="#0B0C0D" stroke="#2C3035" strokeWidth="1.2" />
          <text x="345" y="114" fill="#E8EAEC">D</text>
        </g>
        {/* Compact mouse silhouette */}
        <g transform="translate(364, 80)">
          <rect x="0" y="0" width="24" height="40" rx="10" fill="#0B0C0D" stroke="#9AA0A6" strokeWidth="1.2" />
          <line x1="12" y1="0" x2="12" y2="16" stroke="#2C3035" strokeWidth="1" />
          <line x1="0" y1="16" x2="24" y2="16" stroke="#2C3035" strokeWidth="1" />
          <rect x="10.5" y="5" width="3" height="6" rx="1" fill="#FF9E1B" />
        </g>
      </g>

      {/* Animated amber auto-detect selector stepping across PS5 -> Xbox -> PC */}
      <g className="qg-anim-controls-rail">
        <rect x="18" y="46" width="120" height="100" fill="none" stroke="#FF9E1B" strokeWidth="1.8" />
        <polygon points="18,46 30,46 18,58" fill="#FF9E1B" />
        <polygon points="138,146 126,146 138,134" fill="#FF9E1B" />
      </g>

      {/* Bottom F1 Peek + Live Tester telemetry bar */}
      <g transform="translate(20, 156)">
        <rect x="0" y="0" width="380" height="24" fill="#16181A" stroke="#2C3035" strokeWidth="1" />
        <rect x="8" y="5" width="26" height="14" fill="#0B0C0D" stroke="#FF9E1B" strokeWidth="1.2" />
        <text x="21" y="15" textAnchor="middle" fill="#FF9E1B" fontSize="8.5" fontWeight="800" fontFamily="var(--kd-font-body)">
          F1
        </text>
        <text x="42" y="15" fill="#E8EAEC" fontSize="9" fontWeight="700" letterSpacing="0.5" fontFamily="var(--kd-font-body)">
          IN-GAME PEEK
        </text>
        <line x1="138" y1="5" x2="138" y2="19" stroke="#2C3035" strokeWidth="1" />
        <circle cx="152" cy="12" r="4" fill="#2BD67B" className="qg-anim-lamp" />
        <text x="163" y="15" fill="#9AA0A6" fontSize="9" fontWeight="700" letterSpacing="0.5" fontFamily="var(--kd-font-body)">
          LIVE BUTTON TESTER IN CONTROLS TAB
        </text>
      </g>

      <text x="20" y="205" fill="#9AA0A6" fontSize="9.5" fontWeight="600" fontFamily="var(--kd-font-body)">
        AUTO DETECTS LAST DEVICE · LOCK PS5 / XBOX / PC ANYTIME
      </text>
    </>
  );
}

export function QuickGuideIllustration({
  stepId,
  paused,
  folderState,
  gpuDetected,
  gpuLabel,
  gpuMeta,
  detectedHz,
  titlePicked,
  preflightVerdict,
}: QuickGuideIllustrationProps) {
  return (
    <div className={`qg-schematic ${paused ? 'is-paused' : ''}`}>
      <svg
        viewBox="0 0 420 220"
        width="100%"
        height="100%"
        role="img"
        aria-label={`Quick Guide schematic: ${stepId}`}
        className="qg-schematic-svg"
      >
        <defs>
          <linearGradient id="qgAmberSweep" x1="0" y1="0" x2="1" y2="0">
            <stop offset="0%" stopColor="#FF9E1B" stopOpacity="0" />
            <stop offset="100%" stopColor="#FF9E1B" stopOpacity="0.45" />
          </linearGradient>
        </defs>
        {stepId === 'folder' && <FolderSchematic folderState={folderState} />}
        {stepId === 'gpu' && (
          <GpuSchematic
            gpuDetected={gpuDetected}
            gpuLabel={gpuLabel}
            gpuMeta={gpuMeta}
            detectedHz={detectedHz}
          />
        )}
        {stepId === 'title' && <TitleSchematic titlePicked={titlePicked} />}
        {stepId === 'preflight' && <PreflightSchematic verdict={preflightVerdict} />}
        {stepId === 'modes' && <ModesSchematic />}
        {stepId === 'controls' && <ControlsSchematic />}
      </svg>
    </div>
  );
}
