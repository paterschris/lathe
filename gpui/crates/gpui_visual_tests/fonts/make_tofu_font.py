#!/usr/bin/env python3
"""Generate GpuiVisualTofu.ttf: a font that draws every character as a crossed box.

Scenes list it as their last fallback font, after the bundled script fonts, so a
character no bundled font covers shows as this box instead of falling back to
whatever fonts the machine has installed. A format 13 `cmap` subtable maps every
code point to the one glyph, which keeps the font small. Core Text needs a
PostScript name.

Run from this directory: `python3 make_tofu_font.py`. Needs fontTools.
"""

from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables._c_m_a_p import cmap_format_13

UPEM = 1000
FAMILY = "GpuiVisualTofu"
ADVANCE = 600
LEFT, RIGHT, BOTTOM, TOP = 80, 520, 0, 700
STROKE = 50


class TofuCmap(cmap_format_13):
    def _IsInSameRun(self, glyphID, lastGlyphID, charCode, lastCharCode):
        # Start a new group at the first supplementary character. When the group
        # starts at U+E000, Core Text on macOS 15 reports only the last 0x2000
        # characters of each supplementary plane as covered (#470).
        return charCode != 0x10000 and super()._IsInSameRun(
            glyphID, lastGlyphID, charCode, lastCharCode
        )


def rectangle(pen, left, bottom, right, top, clockwise):
    corners = [(left, bottom), (left, top), (right, top), (right, bottom)]
    if not clockwise:
        corners.reverse()
    pen.moveTo(corners[0])
    for corner in corners[1:]:
        pen.lineTo(corner)
    pen.closePath()


def diagonal(pen, start, end):
    (x0, y0), (x1, y1) = start, end
    half = STROKE / 2
    pen.moveTo((x0 - half, y0))
    pen.lineTo((x1 - half, y1))
    pen.lineTo((x1 + half, y1))
    pen.lineTo((x0 + half, y0))
    pen.closePath()


def tofu():
    pen = TTGlyphPen(None)
    rectangle(pen, LEFT, BOTTOM, RIGHT, TOP, clockwise=True)
    rectangle(
        pen, LEFT + STROKE, BOTTOM + STROKE, RIGHT - STROKE, TOP - STROKE, clockwise=False
    )
    inner = (LEFT + STROKE, BOTTOM + STROKE, RIGHT - STROKE, TOP - STROKE)
    diagonal(pen, (inner[0] + STROKE / 2, inner[1]), (inner[2] - STROKE / 2, inner[3]))
    diagonal(pen, (inner[2] - STROKE / 2, inner[1]), (inner[0] + STROKE / 2, inner[3]))
    return pen.glyph()


def empty():
    return TTGlyphPen(None).glyph()


def main():
    builder = FontBuilder(UPEM, isTTF=True)
    builder.setupGlyphOrder([".notdef", "tofu"])
    builder.setupCharacterMap({})
    builder.setupGlyf({".notdef": empty(), "tofu": tofu()})
    builder.setupHorizontalMetrics({".notdef": (ADVANCE, 0), "tofu": (ADVANCE, LEFT)})
    builder.setupHorizontalHeader(ascent=800, descent=-200)
    builder.setupNameTable(
        {
            "familyName": FAMILY,
            "styleName": "Regular",
            "uniqueFontIdentifier": f"{FAMILY}-Regular",
            "fullName": f"{FAMILY} Regular",
            "version": "Version 1.000",
            "psName": f"{FAMILY}-Regular",
        }
    )
    builder.setupOS2(
        sTypoAscender=800,
        sTypoDescender=-200,
        usWinAscent=800,
        usWinDescent=200,
        sxHeight=500,
        sCapHeight=700,
    )
    builder.setupPost()

    # Every code point except the surrogates, which are never characters, and the C0
    # controls, which text systems don't draw.
    mapping = {}
    for start, end in [(0x20, 0xD7FF), (0xE000, 0x10FFFF)]:
        for code_point in range(start, end + 1):
            mapping[code_point] = "tofu"
    subtable = TofuCmap()
    subtable.platformID = 3
    subtable.platEncID = 10
    subtable.language = 0
    subtable.cmap = mapping
    builder.font["cmap"].tables = [subtable]

    builder.save(f"{FAMILY}.ttf")


if __name__ == "__main__":
    main()
