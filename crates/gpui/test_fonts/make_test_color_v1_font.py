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


def composite(mode, source, backdrop):
    return {
        "Format": PaintFormat.PaintComposite,
        "SourcePaint": source,
        "CompositeMode": mode,
        "BackdropPaint": backdrop,
    }


def translate(paint, dx):
    return {"Format": PaintFormat.PaintTranslate, "Paint": paint, "dx": dx, "dy": 0}


def radial(color_line):
    """A gradient from the center of the em to its edge."""
    return {
        "Format": PaintFormat.PaintRadialGradient,
        "ColorLine": color_line,
        "x0": 500,
        "y0": 500,
        "r0": 0,
        "x1": 500,
        "y1": 500,
        "r1": 500,
    }


def sweep(start, end):
    return {
        "Format": PaintFormat.PaintSweepGradient,
        "ColorLine": line((0, RED), (1, BLUE)),
        "centerX": 500,
        "centerY": 500,
        "startAngle": start,
        "endAngle": end,
    }


def nested(levels, wrap, paint):
    for _ in range(levels):
        paint = wrap(paint)
    return paint


def line(*stops, extend=ExtendMode.PAD):
    return {
        "Extend": extend,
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
    "C": fill("all", radial(line((0, RED), (1, BLUE)))),
    # Counterclockwise from red at the right, over the top, to blue at the left. The lower
    # half is after the end, so blue.
    "D": fill("all", sweep(0, 180)),
    # Red only where the left half is.
    "E": composite(
        CompositeMode.SRC_IN, fill("all", solid(RED)), fill("left", solid(BLUE))
    ),
    # The left half in half transparent green, moved to the right half.
    "F": translate(fill("left", solid(GREEN, 0.5)), 500),
    # From purple in the center to red at the edge. The color line begins at a radius below
    # zero.
    "G": fill("all", radial(line((-1, BLUE), (1, RED)))),
    # Counterclockwise from red at the left, under the bottom, to blue at the right. The
    # upper half is before the start, so red.
    "H": fill("all", sweep(180, 360)),
    # A whole turn from the top. The part after 360 degrees is not drawn, and the one
    # before the start is red.
    "I": fill("all", sweep(90, 450)),
    # Red. The whole color line is at radii below zero.
    "J": fill("all", radial(line((-1, BLUE), (-0.5, RED)))),
    # Rings from red to blue. The first one begins at a radius below zero.
    "K": fill(
        "all",
        radial(line((-0.25, RED), (0.25, BLUE), extend=ExtendMode.REPEAT)),
    ),
    # Rings from red to blue and back. The first one begins at a radius below zero.
    "L": fill(
        "all",
        radial(line((-0.25, RED), (0.25, BLUE), extend=ExtendMode.REFLECT)),
    ),
    # Green, outside of the bounds that the outlines of the font have.
    "M": translate(fill("left", solid(GREEN)), 1000),
    # Each level shows the next one two times, so this asks for a billion fills.
    "N": {"Format": PaintFormat.PaintColrGlyph, "Glyph": "level0"},
    # A painter that tries a clip and its fill in one step first may double the work at
    # each level.
    "O": nested(30, lambda paint: fill("all", paint), solid(RED)),
    # Green. Each level needs two more layers.
    "P": nested(
        20,
        lambda paint: composite(CompositeMode.SRC_OVER, paint, fill("all", solid(RED))),
        fill("all", solid(GREEN)),
    ),
    # The same as "M", through a source that has no bounds.
    "Q": composite(
        CompositeMode.SRC_IN, solid(GREEN), translate(fill("left", solid(RED)), 1000)
    ),
    # Green up to the middle of a pixel, through two layers.
    "R": fill("half", composite(CompositeMode.SRC, solid(GREEN), solid(RED))),
    # A thin green line where two shapes share an edge in the middle of a pixel.
    "S": composite(
        CompositeMode.SRC_IN, fill("rest", solid(GREEN)), fill("half", solid(RED))
    ),
}

LEVELS = {
    f"level{level}": {
        "Format": PaintFormat.PaintColrLayers,
        "Layers": [{"Format": PaintFormat.PaintColrGlyph, "Glyph": f"level{level + 1}"}]
        * 2,
    }
    for level in range(29)
} | {"level29": fill("all", solid(RED))}

SHAPES = {
    "all": (0, 0, 1000, 1000),
    "left": (0, 0, 500, 1000),
    "half": (0, 0, 505, 1000),
    "rest": (505, 0, 1000, 1000),
    "topLeft": (0, 500, 500, 1000),
    "topRight": (500, 500, 1000, 1000),
    "bottomLeft": (0, 0, 500, 500),
}


def main():
    builder = FontBuilder(UPEM, isTTF=True)
    order = [".notdef", *GLYPHS, *LEVELS, *SHAPES, "m"]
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
    # The size of these comes from what they draw.
    builder.font["COLR"] = buildCOLR(
        GLYPHS | LEVELS,
        version=1,
        glyphMap=builder.font.getReverseGlyphMap(),
        clipBoxes={name: (0, 0, 1000, 1000) for name in GLYPHS if name not in "BMQS"},
    )
    builder.save(OUT)


if __name__ == "__main__":
    main()
