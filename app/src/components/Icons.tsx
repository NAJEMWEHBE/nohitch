interface IconProps {
  size?: number;
}

const baseProps = (size: number) => ({
  width: size,
  height: size,
  viewBox: '0 0 24 24',
  fill: 'none',
  stroke: 'currentColor',
  strokeWidth: 1.5,
  strokeLinecap: 'square' as const,
  strokeLinejoin: 'miter' as const,
  'aria-hidden': true,
});

export function IconDeck({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <rect x="3" y="4" width="18" height="16" />
      <polyline points="5,15 9,15 11,9 14,17 16,12 19,12" />
    </svg>
  );
}

export function IconSetup({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <rect x="4" y="4" width="6" height="6" />
      <rect x="14" y="4" width="6" height="6" />
      <rect x="4" y="14" width="6" height="6" />
      <line x1="14" y1="17" x2="20" y2="17" />
      <line x1="17" y1="14" x2="17" y2="20" />
    </svg>
  );
}

export function IconPreflight({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <polygon points="12,3 20,7 20,14 12,21 4,14 4,7" />
      <polyline points="8,12 11,15 16,9" />
    </svg>
  );
}

export function IconProfiles({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <line x1="4" y1="7" x2="20" y2="7" />
      <rect x="7" y="4" width="4" height="6" />
      <line x1="4" y1="17" x2="20" y2="17" />
      <rect x="13" y="14" width="4" height="6" />
    </svg>
  );
}

export function IconShaders({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <polygon points="12,3 21,8 12,13 3,8" />
      <polyline points="3,12 12,17 21,12" />
      <polyline points="3,16 12,21 21,16" />
    </svg>
  );
}

export function IconStall({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <polygon points="12,3 21,20 3,20" />
      <line x1="12" y1="9" x2="12" y2="14" />
      <rect x="11.25" y="16.5" width="1.5" height="1.5" />
    </svg>
  );
}

export function IconControls({ size = 18 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <rect x="2.5" y="6.5" width="19" height="11" />
      <line x1="6" y1="12" x2="10" y2="12" />
      <line x1="8" y1="10" x2="8" y2="14" />
      <rect x="15.25" y="9.75" width="1.5" height="1.5" />
      <rect x="17.25" y="12.25" width="1.5" height="1.5" />
    </svg>
  );
}

export function IconGlobe({ size = 15 }: IconProps) {
  return (
    <svg {...baseProps(size)}>
      <circle cx="12" cy="12" r="9" />
      <ellipse cx="12" cy="12" rx="4" ry="9" />
      <line x1="3.5" y1="9" x2="20.5" y2="9" />
      <line x1="3.5" y1="15" x2="20.5" y2="15" />
    </svg>
  );
}
