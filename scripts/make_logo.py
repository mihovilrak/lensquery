"""Regenerate assets/logo*.svg.

Glyphs are converted to outlines so the SVGs render identically without the
font installed. Needs fontTools and DejaVu Sans Bold (Bitstream Vera license,
which permits this).

    python3 scripts/make_logo.py [--font /path/to/DejaVuSans-Bold.ttf]
"""

import argparse
import pathlib

from fontTools import ttLib
from fontTools.pens import svgPathPen
from fontTools.pens import transformPen

BLUE = "#A9D8F5"
ORANGE = "#F7963B"
NAVY = "#15212F"

DEFAULT_FONT = "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf"
ROOT = pathlib.Path(__file__).resolve().parent.parent


def word_path(font, text, x, baseline, size):
    """Returns (svg path data, advance in px) for text set at (x, baseline)."""
    glyphs = font.getGlyphSet()
    cmap = font.getBestCmap()
    scale = size / font["head"].unitsPerEm
    pen = svgPathPen.SVGPathPen(glyphs)
    cursor = x
    for ch in text:
        name = cmap[ord(ch)]
        # Font units are y-up; SVG is y-down.
        glyphs[name].draw(
            transformPen.TransformPen(pen, (scale, 0, 0, -scale, cursor, baseline))
        )
        cursor += glyphs[name].width * scale
    return pen.getCommands(), cursor - x


def capsule(x, y, length, width):
    """A round-capped bar from (x, y) running down-right at 45 degrees."""
    d = length / 2**0.5
    o = width / 2 / 2**0.5
    rad = width / 2
    return (
        f"M{x + o:.1f},{y - o:.1f}L{x + d + o:.1f},{y + d - o:.1f}"
        f"A{rad:.1f},{rad:.1f} 0 0,1 {x + d - o:.1f},{y + d + o:.1f}"
        f"L{x - o:.1f},{y + o:.1f}"
        f"A{rad:.1f},{rad:.1f} 0 0,1 {x + o:.1f},{y - o:.1f}z"
    )


def lens_icon(cx, cy, r):
    """A magnifier over three lines of text, the middle one a hit."""
    ring = r * 0.24
    inner = r - ring / 2
    hx = cx + r * 0.72
    hy = cy + r * 0.72
    line_h = inner * 0.2
    lines = []
    for i, (w, color, opacity) in enumerate(
        [(1.15, BLUE, 0.55), (1.3, ORANGE, 1.0), (0.85, BLUE, 0.55)]
    ):
        y = cy - line_h * 0.5 + (i - 1) * line_h * 1.9
        half = inner * 0.62 * w / 1.3
        lines.append(
            f'<rect x="{cx - half:.1f}" y="{y:.1f}" width="{2 * half:.1f}" '
            f'height="{line_h:.1f}" rx="{line_h / 2:.1f}" fill="{color}" '
            f'opacity="{opacity}"/>'
        )
    # Filled shapes rather than strokes: some renderers drop SVG strokes.
    handle_w = ring * 1.35
    handle_len = r * 0.73 * 2**0.5
    outer_r = r
    inner_r = r - ring
    ring_d = (
        f"M{cx - outer_r:.1f},{cy}a{outer_r:.1f},{outer_r:.1f} 0 1,0 "
        f"{2 * outer_r:.1f},0a{outer_r:.1f},{outer_r:.1f} 0 1,0 "
        f"{-2 * outer_r:.1f},0z"
        f"M{cx - inner_r:.1f},{cy}a{inner_r:.1f},{inner_r:.1f} 0 1,0 "
        f"{2 * inner_r:.1f},0a{inner_r:.1f},{inner_r:.1f} 0 1,0 "
        f"{-2 * inner_r:.1f},0z"
    )
    return "\n  ".join(
        lines
        + [
            f'<path fill="{ORANGE}" d="{capsule(hx, hy, handle_len, handle_w)}"/>',
            f'<path fill="{BLUE}" fill-rule="evenodd" d="{ring_d}"/>',
        ]
    )


def svg(width, height, body, background):
    bg = (
        f'<rect width="{width}" height="{height}" rx="{height * 0.18:.0f}" '
        f'fill="{NAVY}"/>\n  '
        if background
        else ""
    )
    return (
        f'<svg xmlns="http://www.w3.org/2000/svg" width="{width}" '
        f'height="{height}" viewBox="0 0 {width} {height}" role="img" '
        f'aria-label="LensQuery">\n  {bg}{body}\n</svg>\n'
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--font", default=DEFAULT_FONT)
    args = parser.parse_args()
    font = ttLib.TTFont(args.font)

    height = 160
    size = 84
    baseline = 108
    text_x = 152
    lens_d, lens_w = word_path(font, "lens", text_x, baseline, size)
    query_d, query_w = word_path(font, "query", text_x + lens_w, baseline, size)
    width = round(text_x + lens_w + query_w + 40)
    wordmark = (
        f"{lens_icon(70, 70, 42)}\n"
        f'  <path fill="{BLUE}" d="{lens_d}"/>\n'
        f'  <path fill="{ORANGE}" d="{query_d}"/>'
    )

    assets = ROOT / "assets"
    (assets / "logo.svg").write_text(svg(width, height, wordmark, True))
    (assets / "logo-transparent.svg").write_text(
        svg(width, height, wordmark, False)
    )
    (assets / "icon.svg").write_text(svg(256, 256, lens_icon(116, 116, 66), True))


if __name__ == "__main__":
    main()
