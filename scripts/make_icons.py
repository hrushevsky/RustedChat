#!/usr/bin/env python3
"""Renders the application icon (the same drawing as assets/rustedchat.svg) to
PNG files in assets/. Needs Pillow:  python3 -m pip install pillow

The PNGs are committed, so building the app does not require this script;
run it only after changing the icon design.
"""
from pathlib import Path

from PIL import Image, ImageDraw

SIZES = [16, 32, 48, 64, 128, 256, 512]
SUPER = 4  # supersampling factor for smooth edges
BASE = 512 * SUPER  # work at 2048 px, then scale down

OUT = Path(__file__).resolve().parent.parent / "assets"


def lerp(a, b, t):
    return tuple(int(round(a[i] + (b[i] - a[i]) * t)) for i in range(3))


def render() -> Image.Image:
    unit = BASE / 256  # the SVG is drawn in a 256x256 box
    s = lambda v: v * unit  # noqa: E731

    # Diagonal gradient #3b4cca -> #7b3fe4
    start, end = (0x3B, 0x4C, 0xCA), (0x7B, 0x3F, 0xE4)
    gradient = Image.new("RGB", (BASE, BASE))
    px = gradient.load()
    for y in range(BASE):
        for x in range(BASE):
            px[x, y] = lerp(start, end, (x + y) / (2 * (BASE - 1)))

    # Rounded-square mask
    mask = Image.new("L", (BASE, BASE), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [s(16), s(16), s(240), s(240)], radius=s(52), fill=255
    )
    icon = Image.new("RGBA", (BASE, BASE), (0, 0, 0, 0))
    icon.paste(gradient, (0, 0), mask)

    draw = ImageDraw.Draw(icon, "RGBA")
    white = (255, 255, 255, 242)
    # Chat bubble with a tail
    draw.rounded_rectangle([s(50), s(70), s(206), s(168)], radius=s(14), fill=white)
    draw.polygon([(s(120), s(160)), (s(86), s(198)), (s(86), s(160))], fill=white)

    # Prompt ">_"
    blue = (0x3B, 0x4C, 0xCA, 255)
    width = int(s(12))
    points = [(s(84), s(100)), (s(110), s(120)), (s(84), s(140))]
    draw.line(points, fill=blue, width=width, joint="curve")
    for x, y in (points[0], points[-1]):  # round caps
        draw.ellipse([x - width / 2, y - width / 2, x + width / 2, y + width / 2], fill=blue)
    draw.rounded_rectangle(
        [s(124), s(134), s(168), s(146)], radius=s(6), fill=(0x7B, 0x3F, 0xE4, 255)
    )
    return icon


def main() -> None:
    master = render()
    OUT.mkdir(exist_ok=True)
    for size in SIZES:
        path = OUT / f"icon-{size}.png"
        master.resize((size, size), Image.LANCZOS).save(path, optimize=True)
        print("wrote", path)


if __name__ == "__main__":
    main()
