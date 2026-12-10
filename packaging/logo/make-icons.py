"""Draws the mdcap logo and writes every icon size from it.

The logo (owner-approved, 2026-12-10): a rounded tile with a diagonal gradient from indigo
#3B3FD8 (top left) to violet #B23BD8 (bottom right); four white viewfinder brackets 96 units
thick with round ends and a rounded outer corner; a coral #FF4D5E recording dot with a pale
lavender rim, slightly below centre. Coordinates are on a 1024 grid.

    python packaging/logo/make-icons.py

writes packaging/logo/mdcap-1024.png, packaging/logo/mdcap-128.png (Hub's tile) and
packaging/windows/mdcap.ico (16 to 256 px). Needs Pillow.
"""

from pathlib import Path

from PIL import Image, ImageChops, ImageDraw

SS = 4  # supersampling factor for the master drawing
N = 1024 * SS
HERE = Path(__file__).resolve().parent
WINDOWS = HERE.parent / "windows"

TOP_LEFT = (0x3B, 0x3F, 0xD8)
BOTTOM_RIGHT = (0xB2, 0x3B, 0xD8)
DOT = (0xFF, 0x4D, 0x5E)
RIM = (0xE0, 0xD4, 0xF5)


def s(v):
    return round(v * SS)


def gradient():
    # Diagonal: t = (x + y) / (2N), drawn as a small image and stretched (smooth enough).
    small = Image.new("RGB", (256, 256))
    px = small.load()
    for y in range(256):
        for x in range(256):
            t = (x + y) / 510
            px[x, y] = tuple(round(a + (b - a) * t) for a, b in zip(TOP_LEFT, BOTTOM_RIGHT))
    return small.resize((N, N), Image.BICUBIC)


def tile_mask():
    m = Image.new("L", (N, N), 0)
    ImageDraw.Draw(m).rounded_rectangle((0, 0, N - 1, N - 1), radius=s(228), fill=255)
    return m


def bracket_top_left():
    """The top-left bracket: arms 96 thick, outer edge at 192, round ends at 376 and 378."""
    m = Image.new("L", (N, N), 0)
    d = ImageDraw.Draw(m)
    half = 48
    # Corner: a quarter disc of radius 112 about (304, 304) (the outer rounding), less a quarter
    # disc of radius 16 about the same point (the inner rounding at (288, 288)).
    d.pieslice((s(304 - 112), s(304 - 112), s(304 + 112), s(304 + 112)), 180, 270, fill=255)
    d.pieslice((s(304 - 16), s(304 - 16), s(304 + 16), s(304 + 16)), 180, 270, fill=0)
    # Arms with round ends.
    d.rectangle((s(192), s(300), s(288), s(378)), fill=255)
    d.ellipse((s(240 - half), s(378 - half), s(240 + half), s(378 + half)), fill=255)
    d.rectangle((s(300), s(192), s(376), s(288)), fill=255)
    d.ellipse((s(376 - half), s(240 - half), s(376 + half), s(240 + half)), fill=255)
    return m


def brackets():
    tl = bracket_top_left()
    tr = tl.transpose(Image.FLIP_LEFT_RIGHT)
    bl = tl.transpose(Image.FLIP_TOP_BOTTOM)
    br = tr.transpose(Image.FLIP_TOP_BOTTOM)
    out = tl
    for other in (tr, bl, br):
        out = ImageChops.lighter(out, other)
    return out


def master():
    img = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    img.paste(gradient(), (0, 0), tile_mask())
    white = Image.new("RGBA", (N, N), (255, 255, 255, 255))
    img.paste(white, (0, 0), brackets())
    d = ImageDraw.Draw(img)
    cx, cy = 512, 544
    d.ellipse((s(cx - 122), s(cy - 122), s(cx + 122), s(cy + 122)), fill=RIM + (255,))
    d.ellipse((s(cx - 112), s(cy - 112), s(cx + 112), s(cy + 112)), fill=DOT + (255,))
    return img


def main():
    big = master()
    logo = big.resize((1024, 1024), Image.LANCZOS)
    logo.save(HERE / "mdcap-1024.png")
    logo.resize((128, 128), Image.LANCZOS).save(HERE / "mdcap-128.png")
    sizes = [16, 20, 24, 32, 40, 48, 64, 96, 128, 256]
    frames = [big.resize((n, n), Image.LANCZOS) for n in sizes]
    frames[-1].save(WINDOWS / "mdcap.ico", format="ICO", sizes=[(n, n) for n in sizes],
                    append_images=frames[:-1])
    print("wrote", HERE / "mdcap-1024.png", HERE / "mdcap-128.png", WINDOWS / "mdcap.ico")


if __name__ == "__main__":
    main()
