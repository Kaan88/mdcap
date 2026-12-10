"""Generate mdcap's app and tray icons from the owner's PNG master.

Run: python -I packaging/logo/make-icons.py
Requires Pillow. The master is never modified. Tray files contain top-down,
straight-alpha BGRA pixels; preview.png is a non-shipping inspection sheet.
"""
from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

HERE = Path(__file__).resolve().parent
WINDOWS = HERE.parent / "windows"
TRAY = HERE / "tray"
SIZES = (16, 20, 24, 32)
ICO_SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


def resize(image, size):
    return image.resize((size, size), Image.Resampling.LANCZOS)


def tray_icon(master, size, state):
    # Render badges at high resolution before downsampling together with the logo.
    scale = 8
    n = size * scale
    image = resize(master, n)
    if state != "normal":
        draw = ImageDraw.Draw(image)
        # Two contrasting outlines keep the badge distinct on either taskbar.
        def circle(bounds, fill):
            draw.ellipse(tuple(round(v * n) for v in bounds), fill=fill)
        circle((.625, .625, .99, .99), (245, 245, 245, 255))
        circle((.65, .65, .965, .965), (32, 32, 32, 255))
        circle((.685, .685, .93, .93),
               (232, 17, 35, 255) if state == "recording" else (255, 201, 40, 255))
        if state == "warning":
            draw.line((round(.808*n), round(.735*n), round(.808*n), round(.825*n)),
                      fill=(32, 32, 32, 255), width=max(2, round(.035*n)))
            circle((.79, .855, .826, .891), (32, 32, 32, 255))
    return resize(image, size)


def preview(icons, master):
    font = ImageFont.load_default()
    # Wide layout preserves true 8x scale, even for 32px icons.
    out = Image.new("RGB", (2300, 1080), "white")
    d = ImageDraw.Draw(out)
    d.text((12, 8), "Tray icons: 1x and 8x on dark and light backgrounds", fill="black", font=font)
    for row, state in enumerate(("normal", "recording", "warning")):
        y = 30 + row * 340
        d.text((12, y), state, fill="black", font=font)
        for col, size in enumerate(SIZES):
            x = 80 + col * 550
            d.text((x, y), f"{size}px", fill="black", font=font)
            icon = icons[state, size]
            big = icon.resize((size * 8, size * 8), Image.Resampling.NEAREST)
            for j, bg in enumerate(("#202020", "#F3F3F3")):
                xx = x + j * 270
                d.rectangle((xx, y + 18, xx + 260, y + 325), fill=bg)
                out.paste(icon, (xx + 3, y + 20), icon)
                out.paste(big, (xx + 3, y + 60), big)
    d.text((12, 1055), "App icons: 48 / 128 / 256", fill="black", font=font)
    # The 256 icon extends the sheet height.
    out2 = Image.new("RGB", (2300, 1350), "white")
    out2.paste(out, (0, 0))
    for x, size in ((80, 48), (200, 128), (400, 256)):
        icon = resize(master, size)
        out2.paste(icon, (x, 1080), icon)
    out2.save(HERE / "preview.png")


def main():
    source = Image.open(HERE / "mdcap-master.png").convert("RGBA")
    bounds = source.getchannel("A").getbbox()
    if bounds is None:
        raise ValueError("master has no visible pixels")
    master = source.crop(bounds)
    if master.width != master.height:
        raise ValueError(f"master tile must be square: {bounds}")
    resize(master, 1024).save(HERE / "mdcap-1024.png")
    resize(master, 128).save(HERE / "mdcap-128.png")
    frames = [resize(master, size) for size in ICO_SIZES]
    frames[-1].save(WINDOWS / "mdcap.ico", format="ICO",
                    sizes=[(n, n) for n in ICO_SIZES], append_images=frames[:-1])
    TRAY.mkdir(exist_ok=True)
    icons = {}
    for state in ("normal", "recording", "warning"):
        for size in SIZES:
            icon = tray_icon(master, size, state)
            icons[state, size] = icon
            (TRAY / f"{state}-{size}.bgra").write_bytes(icon.tobytes("raw", "BGRA"))
    preview(icons, master)


if __name__ == "__main__":
    main()
