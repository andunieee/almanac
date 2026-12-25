#!/usr/bin/env python3
"""Draws almanac's icon, a book in one line, in every size under icons/. Needs resvg and ImageMagick."""
import subprocess
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
INK, PAPER = "#1a1c19", "#f7f8f5"
THEMES = {"": (INK, PAPER), "-dark": ("#e2e3de", "#121412")}
LINE = [
    (272, 440), (256, 396), (204, 364), (134, 358), (70, 374), (54, 364), (52, 296), (62, 196), (60, 142),
    (76, 122), (136, 108), (200, 120), (246, 154), (260, 186), (254, 270), (258, 352), (256, 398), (270, 388),
    (320, 360), (388, 352), (446, 370), (460, 358), (462, 288), (450, 192), (454, 138), (438, 118), (380, 106),
    (314, 122), (268, 156), (240, 196),
]  # fmt: skip


def smooth(points):
    padded = [points[0], *points, points[-1]]
    path = f"M{points[0][0]} {points[0][1]}"
    for a, b, c, d in zip(padded, padded[1:], padded[2:], padded[3:]):
        path += (
            f"C{b[0] + (c[0] - a[0]) / 6:.1f} {b[1] + (c[1] - a[1]) / 6:.1f} "
            f"{c[0] - (d[0] - b[0]) / 6:.1f} {c[1] - (d[1] - b[1]) / 6:.1f} {c[0]} {c[1]}"
        )
    return path


def svg(ink, back, corner, scale, width=23, style=""):
    tile = f'<rect width="512" height="512" rx="{corner}" fill="{back}"/>' if back else ""
    line = (
        f'<path d="{smooth(LINE)}" transform="translate(256 256) scale({scale}) translate(-257 -270)" fill="none" '
        f'stroke="{ink}" stroke-width="{width}" stroke-linecap="round" stroke-linejoin="round"/>'
    )
    return f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 512 512">{style}{tile}{line if scale else ""}</svg>\n'


def png(path, side, ink, back, corner, scale):
    width = 23 if side > 96 else 28 if side > 48 else 36
    path.parent.mkdir(exist_ok=True)
    with tempfile.NamedTemporaryFile("w", suffix=".svg") as source:
        source.write(svg(ink, back, corner, scale, width))
        source.flush()
        subprocess.run(["resvg", "-w", str(side), "-h", str(side), source.name, str(path)], check=True)
    if back and not corner:
        subprocess.run(["magick", str(path), "-alpha", "off", "-strip", f"PNG24:{path}"], check=True)


def main():
    web, android = HERE / "web", HERE / "android"
    theme = f"<style>path{{stroke:{INK}}}@media(prefers-color-scheme:dark){{path{{stroke:{THEMES['-dark'][0]}}}}}</style>"
    (web / "icon.svg").write_text(svg(INK, None, 0, 1.1, 26, theme))

    for name, (ink, back) in THEMES.items():
        for side in (192, 512):
            png(web / f"icon-{side}{name}.png", side, ink, back, 112, 0.82)
        night = "-night" if name else ""
        for density, factor in {"mdpi": 1, "hdpi": 1.5, "xhdpi": 2, "xxhdpi": 3, "xxxhdpi": 4}.items():
            folder, layer = android / "res" / f"mipmap{night}-{density}", int(108 * factor)
            png(folder / "ic_launcher.png", int(48 * factor), ink, back, 256, 0.75)
            png(folder / "ic_launcher_background.png", layer, ink, back, 0, 0)
            png(folder / "ic_launcher_foreground.png", layer, ink, None, 0, 0.56)
            if not name:
                png(folder / "ic_launcher_monochrome.png", layer, ink, None, 0, 0.56)

    for side in (192, 512):
        png(web / f"icon-{side}-maskable.png", side, INK, PAPER, 0, 0.72)
    png(web / "apple-touch-icon.png", 180, INK, PAPER, 0, 0.8)
    png(android / "play_store_512.png", 512, INK, PAPER, 0, 0.8)
    with tempfile.TemporaryDirectory() as folder:
        sizes = [Path(folder) / f"{side}.png" for side in (16, 32)]
        for side, path in zip((16, 32), sizes):
            png(path, side, INK, PAPER, 96, 0.98)
        subprocess.run(["magick", *map(str, sizes), str(web / "favicon.ico")], check=True)

    for path in (HERE / "ios").glob("*.png"):
        side = subprocess.run(["magick", "identify", "-format", "%w", str(path)], check=True, capture_output=True, text=True)
        png(path, int(side.stdout), INK, PAPER, 0, 0.8)


main()
