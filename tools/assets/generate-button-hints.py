"""Rasterize the original JK2VITA SVGs into the launcher's transparent atlas.

Requires Pillow and resvg-py (pip install Pillow resvg-py).
The independent SVG assets are GPLv2; see assets/button-icons/NOTICE.md.
The first eight cells retain the renderer's existing index order.
"""

import io
import json
from pathlib import Path
import xml.etree.ElementTree as ET
import zipfile

from PIL import Image
import resvg_py

ROOT = Path(__file__).resolve().parents[2]
SOURCE = ROOT / "assets" / "button-icons"
OUT = ROOT / "vita" / "launcher"
CELL = 48
NAMES = [
    "dpad-up", "dpad-right", "dpad-down", "dpad-left",
    "triangle", "circle", "cross", "square",
    "l", "r", "lstick", "rstick", "select", "start", "touch-front",
]


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    ET.register_namespace("", "http://www.w3.org/2000/svg")
    svg = ET.Element("{http://www.w3.org/2000/svg}svg", {
        "width": str(CELL * len(NAMES)), "height": str(CELL),
        "viewBox": f"0 0 {CELL * len(NAMES)} {CELL}",
    })
    title = ET.SubElement(svg, "{http://www.w3.org/2000/svg}title")
    title.text = "JK2VITA controller icons - GPLv2 - see licenses/JK2VITA-icons-NOTICE.md"
    for index, name in enumerate(NAMES):
        icon = ET.parse(SOURCE / f"{name}.svg").getroot()
        if icon.tag != "{http://www.w3.org/2000/svg}svg":
            raise ValueError(f"Invalid SVG source: {name}")
        icon.set("x", str(index * CELL))
        icon.set("y", "0")
        icon.set("width", str(CELL))
        icon.set("height", str(CELL))
        icon.set("preserveAspectRatio", "xMidYMid meet")
        svg.append(icon)
    markup = ET.tostring(svg, encoding="unicode")
    (OUT / "button_hints.svg").write_text(markup + "\n", encoding="utf-8")
    # Render the SVG geometry itself, including its strokes, curves and colors.
    rendered = resvg_py.svg_to_bytes(svg_string=markup, zoom=4.0)
    atlas = Image.open(io.BytesIO(rendered)).convert("RGBA")
    atlas = atlas.resize((CELL * len(NAMES), CELL), Image.Resampling.LANCZOS)
    atlas.save(OUT / "button_hints.png")
    manifest = {name: [index * CELL, 0, CELL, CELL] for index, name in enumerate(NAMES)}
    (OUT / "button_hints.json").write_text(json.dumps(manifest, indent=2) + "\n")
    # Supply the preferred modification form together with the raster output.
    with zipfile.ZipFile(OUT / "button_hints_sources.zip", "w", zipfile.ZIP_DEFLATED) as archive:
        for path in sorted(SOURCE.iterdir()):
            if path.is_file():
                archive.write(path, path.relative_to(ROOT).as_posix())
        archive.write(__file__, "tools/assets/generate-button-hints.py")
    print(f"Generated {len(NAMES)} icons; {atlas.width}x{atlas.height} RGBA atlas and SVG source bundle")


if __name__ == "__main__":
    main()
