import type { PlayStationShapeId } from '../contracts/controls';

export interface PlayStationGlyphProps {
  shape: PlayStationShapeId;
  /** Localized screen-reader label (e.g. "PlayStation Cross"). */
  label: string;
  size?: number;
}

/**
 * Custom inline SVG vector glyphs for PlayStation controller prompts.
 * Contains strictly geometric vector paths/shapes — never `<text>` inside `<svg>` —
 * so localization needs only dictionary strings and every symbol scales crisply.
 */
export function PlayStationGlyph({ shape, label, size = 24 }: PlayStationGlyphProps) {
  const common = {
    width: size,
    height: size,
    viewBox: '0 0 24 24',
    role: 'img' as const,
    'aria-label': label,
    className: `kd-controls-ps-svg kd-controls-ps-${shape}`,
  };

  switch (shape) {
    case 'cross':
      return (
        <svg {...common}>
          <rect x="2" y="2" width="20" height="20" fill="#14181E" stroke="#364254" strokeWidth="1.5" />
          <line x1="7.5" y1="7.5" x2="16.5" y2="16.5" stroke="#7FB8FF" strokeWidth="2.2" strokeLinecap="square" />
          <line x1="16.5" y1="7.5" x2="7.5" y2="16.5" stroke="#7FB8FF" strokeWidth="2.2" strokeLinecap="square" />
        </svg>
      );

    case 'circle':
      return (
        <svg {...common}>
          <rect x="2" y="2" width="20" height="20" fill="#14181E" stroke="#4A3236" strokeWidth="1.5" />
          <circle cx="12" cy="12" r="5.5" fill="none" stroke="#FF6B6B" strokeWidth="2.2" />
        </svg>
      );

    case 'square':
      return (
        <svg {...common}>
          <rect x="2" y="2" width="20" height="20" fill="#14181E" stroke="#4A3544" strokeWidth="1.5" />
          <rect x="7" y="7" width="10" height="10" fill="none" stroke="#F48FB1" strokeWidth="2.2" />
        </svg>
      );

    case 'triangle':
      return (
        <svg {...common}>
          <rect x="2" y="2" width="20" height="20" fill="#14181E" stroke="#2D4A3A" strokeWidth="1.5" />
          <polygon points="12,6.2 17.8,16.8 6.2,16.8" fill="none" stroke="#4ADE80" strokeWidth="2.1" strokeLinejoin="miter" />
        </svg>
      );

    case 'l1':
    case 'r1': {
      const isLeft = shape === 'l1';
      return (
        <svg {...common}>
          <path
            d={isLeft ? 'M4 16V9C4 7.3 5.3 6 7 6H20V16H4Z' : 'M20 16V9C20 7.3 18.7 6 17 6H4V16H20Z'}
            fill="#1A1D22"
            stroke="#9AA0A6"
            strokeWidth="1.6"
          />
          <line x1={isLeft ? 7 : 13} y1="11" x2={isLeft ? 11 : 17} y2="11" stroke="#FF9E1B" strokeWidth="2" />
        </svg>
      );
    }

    case 'l2':
    case 'r2': {
      const isLeft = shape === 'l2';
      return (
        <svg {...common}>
          <path
            d={isLeft ? 'M5 18L7 5H19V18H5Z' : 'M19 18L17 5H5V18H19Z'}
            fill="#1A1D22"
            stroke="#9AA0A6"
            strokeWidth="1.6"
          />
          <line x1={isLeft ? 9 : 11} y1="9.5" x2={isLeft ? 15 : 15} y2="9.5" stroke="#FF9E1B" strokeWidth="1.8" />
          <line x1={isLeft ? 9 : 11} y1="13.5" x2={isLeft ? 15 : 15} y2="13.5" stroke="#FF9E1B" strokeWidth="1.8" />
        </svg>
      );
    }

    case 'l3':
    case 'r3': {
      return (
        <svg {...common}>
          <circle cx="12" cy="12" r="8.5" fill="#1A1D22" stroke="#9AA0A6" strokeWidth="1.6" />
          <circle cx="12" cy="12" r="4.2" fill="none" stroke="#FF9E1B" strokeWidth="1.8" />
          <polyline points="9,4.5 12,2.2 15,4.5" fill="none" stroke="#E8EAEC" strokeWidth="1.5" />
        </svg>
      );
    }

    case 'options':
      return (
        <svg {...common}>
          <rect x="3" y="4" width="18" height="16" fill="#1A1D22" stroke="#9AA0A6" strokeWidth="1.5" />
          <line x1="7" y1="8.5" x2="17" y2="8.5" stroke="#E8EAEC" strokeWidth="1.8" />
          <line x1="7" y1="12" x2="17" y2="12" stroke="#E8EAEC" strokeWidth="1.8" />
          <line x1="7" y1="15.5" x2="17" y2="15.5" stroke="#E8EAEC" strokeWidth="1.8" />
        </svg>
      );

    case 'create':
      return (
        <svg {...common}>
          <rect x="3" y="4" width="18" height="16" fill="#1A1D22" stroke="#9AA0A6" strokeWidth="1.5" />
          <line x1="12" y1="7" x2="12" y2="12" stroke="#FF9E1B" strokeWidth="1.8" />
          <line x1="8" y1="8.5" x2="10.2" y2="12.5" stroke="#FF9E1B" strokeWidth="1.6" />
          <line x1="16" y1="8.5" x2="13.8" y2="12.5" stroke="#FF9E1B" strokeWidth="1.6" />
          <rect x="8.5" y="14.5" width="7" height="2.2" fill="#E8EAEC" />
        </svg>
      );

    case 'dpad-up':
    case 'dpad-down':
    case 'dpad-left':
    case 'dpad-right': {
      const fillFor = (dir: PlayStationShapeId) => (shape === dir ? '#FF9E1B' : '#252930');
      return (
        <svg {...common}>
          <polygon points="9.5,3 14.5,3 14.5,9.5 12,11.5 9.5,9.5" fill={fillFor('dpad-up')} stroke="#686F77" strokeWidth="1.1" />
          <polygon points="9.5,21 14.5,21 14.5,14.5 12,12.5 9.5,14.5" fill={fillFor('dpad-down')} stroke="#686F77" strokeWidth="1.1" />
          <polygon points="3,9.5 3,14.5 9.5,14.5 11.5,12 9.5,9.5" fill={fillFor('dpad-left')} stroke="#686F77" strokeWidth="1.1" />
          <polygon points="21,9.5 21,14.5 14.5,14.5 12.5,12 14.5,9.5" fill={fillFor('dpad-right')} stroke="#686F77" strokeWidth="1.1" />
        </svg>
      );
    }

    case 'l-stick-up':
    case 'l-stick-down':
    case 'l-stick-left':
    case 'l-stick-right':
    case 'r-stick-up':
    case 'r-stick-down':
    case 'r-stick-left':
    case 'r-stick-right': {
      const arrowPoints = shape.endsWith('-up')
        ? '12,5 15.5,9.5 8.5,9.5'
        : shape.endsWith('-down')
          ? '12,19 15.5,14.5 8.5,14.5'
          : shape.endsWith('-left')
            ? '5,12 9.5,8.5 9.5,15.5'
            : '19,12 14.5,8.5 14.5,15.5';
      const isRight = shape.startsWith('r-');
      return (
        <svg {...common}>
          <circle cx="12" cy="12" r="9" fill="#1A1D22" stroke={isRight ? '#3D8BFF' : '#9AA0A6'} strokeWidth="1.6" />
          <circle cx="12" cy="12" r="2.2" fill="#E8EAEC" />
          <polygon points={arrowPoints} fill="#FF9E1B" />
        </svg>
      );
    }
  }
}
