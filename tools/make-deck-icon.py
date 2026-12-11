"""Make the Control Deck's Windows icon from the NoHitch logo.

Writes app/src-tauri/icons/icon.ico with 16-256 px pictures. 64 px and up use the full
logo (assets/nohitch-logo.svg); 16-48 px use the plain "N" mark the Deck's own page uses
as its tab icon (app/index.html), because the logo's grid and ghost spike blur that small.

Needs: pip install cairosvg pillow.   Run: python tools/make-deck-icon.py
"""
import io
from pathlib import Path

import cairosvg
from PIL import Image

ROOT = Path(__file__).resolve().parent.parent
LOGO = ROOT / "assets/nohitch-logo.svg"
OUT = ROOT / "app/src-tauri/icons/icon.ico"

SMALL_MARK = """<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 128 128'>
<rect x='4' y='4' width='120' height='120' rx='20' fill='#0B0C0D' stroke='#2A2F36' stroke-width='4'/>
<path d='M32 94V34h13l38 44V34h13v60H83L45 50v44Z' fill='#F3F4F6'/>
<line x1='18' y1='64' x2='110' y2='64' stroke='#0B0C0D' stroke-width='10' stroke-linecap='round'/>
<line x1='18' y1='64' x2='110' y2='64' stroke='#F59E0B' stroke-width='5' stroke-linecap='round'/>
<circle cx='18' cy='64' r='4' fill='#F59E0B'/><circle cx='110' cy='64' r='4' fill='#22C55E'/>
</svg>"""

SIZES = [16, 24, 32, 48, 64, 128, 256]


def render(svg: bytes, size: int) -> Image.Image:
    png = cairosvg.svg2png(bytestring=svg, output_width=size, output_height=size)
    assert png is not None
    return Image.open(io.BytesIO(png)).convert("RGBA")


def main() -> None:
    logo = LOGO.read_bytes()
    small = SMALL_MARK.encode()
    pictures = [render(small if s <= 48 else logo, s) for s in SIZES]
    largest = pictures[-1]
    largest.save(OUT, format="ICO", sizes=[(s, s) for s in SIZES], append_images=pictures[:-1])
    print(f"wrote {OUT.relative_to(ROOT).as_posix()} ({', '.join(map(str, SIZES))} px)")


if __name__ == "__main__":
    main()
