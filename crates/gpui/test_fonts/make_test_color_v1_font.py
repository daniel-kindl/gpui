#!/usr/bin/env python3
"""Generate GpuiTestColorV1.ttf: COLRv1 color glyphs, one for each kind of paint.

Tests use this to verify that color glyphs of version 1 are drawn. Each glyph is one em
wide and high, on the baseline. See `GLYPHS` for what each one shows.

Run from this directory: `python3 make_test_color_v1_font.py`.
"""

from fontTools.colorLib.builder import buildCOLR, buildCPAL
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib.tables.otTables import CompositeMode, ExtendMode, PaintFormat

UPEM = 1000
OUT = "GpuiTestColorV1.ttf"
RED, GREEN, BLUE = 0, 1, 2


def box(left, bottom, right, top):
    pen = TTGlyphPen(None)
    pen.moveTo((left, bottom))
    for point in [(left, top), (right, top), (right, bottom)]:
        pen.lineTo(point)
    pen.closePath()
    return pen.glyph()


def solid(color, alpha=1.0):
    return {"Format": PaintFormat.PaintSolid, "PaletteIndex": color, "Alpha": alpha}


def fill(shape, paint):
    return {"Format": PaintFormat.PaintGlyph, "Glyph": shape, "Paint": paint}


def line(*stops):
    return {
        "Extend": ExtendMode.PAD,
        "ColorStop": [
            {"StopOffset": offset, "PaletteIndex": color, "Alpha": 1.0}
            for offset, color in stops
        ],
    }


GLYPHS = {
    # Red at the top left, green at the top right, blue at the bottom left.
    "A": {
        "Format": PaintFormat.PaintColrLayers,
        "Layers": [
            fill("topLeft", solid(RED)),
            fill("topRight", solid(GREEN)),
            fill("bottomLeft", solid(BLUE)),
        ],
    },
    # From red at the left to blue at the right.
    "B": fill(
        "all",
        {
            "Format": PaintFormat.PaintLinearGradient,
            "ColorLine": line((0, RED), (1, BLUE)),
            "x0": 0,
            "y0": 0,
            "x1": 1000,
            "y1": 0,
            "x2": 0,
            "y2": 1000,
        },
    ),
    # From red in the center to blue at the edge.
    "C": fill(
        "all",
        {
            "Format": PaintFormat.PaintRadialGradient,
            "ColorLine": line((0, RED), (1, BLUE)),
            "x0": 500,
            "y0": 500,
            "r0": 0,
            "x1": 500,
            "y1": 500,
            "r1": 500,
        },
    ),
    # Counterclockwise from red at the right, over the top, to blue at the left. The lower
    # half is after the end, so blue.
    "D": fill(
        "all",
        {
            "Format": PaintFormat.PaintSweepGradient,
            "ColorLine": line((0, RED), (1, BLUE)),
            "centerX": 500,
            "centerY": 500,
            "startAngle": 0,
            "endAngle": 180,
        },
    ),
    # Red only where the left half is.
    "E": {
        "Format": PaintFormat.PaintComposite,
        "SourcePaint": fill("all", solid(RED)),
        "CompositeMode": CompositeMode.SRC_IN,
        "BackdropPaint": fill("left", solid(BLUE)),
    },
    # The left half in half transparent green, moved to the right half.
    "F": {
        "Format": PaintFormat.PaintTranslate,
        "Paint": fill("left", solid(GREEN, 0.5)),
        "dx": 500,
        "dy": 0,
    },
    # From purple in the center to red at the edge. The color line begins at a radius below
    # zero.
    "G": fill(
        "all",
        {
            "Format": PaintFormat.PaintRadialGradient,
            "ColorLine": line((-1, BLUE), (1, RED)),
            "x0": 500,
            "y0": 500,
            "r0": 0,
            "x1": 500,
            "y1": 500,
            "r1": 500,
        },
    ),
    # Counterclockwise from red at the left, under the bottom, to blue at the right. The
    # upper half is before the start, so red.
    "H": fill(
        "all",
        {
            "Format": PaintFormat.PaintSweepGradient,
            "ColorLine": line((0, RED), (1, BLUE)),
            "centerX": 500,
            "centerY": 500,
            "startAngle": 180,
            "endAngle": 360,
        },
    ),
}

SHAPES = {
    "all": (0, 0, 1000, 1000),
    "left": (0, 0, 500, 1000),
    "topLeft": (0, 500, 500, 1000),
    "topRight": (500, 500, 1000, 1000),
    "bottomLeft": (0, 0, 500, 500),
}


def main():
    builder = FontBuilder(UPEM, isTTF=True)
    order = [".notdef", *GLYPHS, *SHAPES, "m"]
    builder.setupGlyphOrder(order)
    builder.setupCharacterMap({ord(name): name for name in [*GLYPHS, "m"]})
    empty = TTGlyphPen(None).glyph()
    glyphs = dict.fromkeys(order, empty)
    glyphs.update({name: box(*bounds) for name, bounds in SHAPES.items()})
    builder.setupGlyf(glyphs)
    # The left side bearing is where the outline begins. Another value would move it.
    builder.setupHorizontalMetrics(
        {name: (1000, SHAPES[name][0] if name in SHAPES else 0) for name in order}
    )
    builder.setupHorizontalHeader(ascent=1000, descent=-200)
    builder.setupNameTable(
        {
            "familyName": "GpuiTestColorV1",
            "styleName": "Regular",
            "uniqueFontIdentifier": "GpuiTestColorV1-Regular",
            "fullName": "GpuiTestColorV1",
            "psName": "GpuiTestColorV1-Regular",
            "version": "Version 1.0",
        }
    )
    builder.setupOS2(
        sTypoAscender=1000,
        sTypoDescender=-200,
        usWinAscent=1000,
        usWinDescent=200,
    )
    builder.setupPost()

    builder.font["CPAL"] = buildCPAL(
        [[(1.0, 0.0, 0.0, 1.0), (0.0, 1.0, 0.0, 1.0), (0.0, 0.0, 1.0, 1.0)]]
    )
    # "B" has no clip box, so its size comes from the font.
    builder.font["COLR"] = buildCOLR(
        GLYPHS,
        version=1,
        glyphMap=builder.font.getReverseGlyphMap(),
        clipBoxes={name: (0, 0, 1000, 1000) for name in GLYPHS if name != "B"},
    )
    builder.save(OUT)


if __name__ == "__main__":
    main()
