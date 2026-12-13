"""Resize the supplied School Days 2005 artwork for the Vita detail page."""

import argparse
from pathlib import Path

from PIL import Image, ImageOps


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("cover", type=Path)
    parser.add_argument("logo", type=Path)
    parser.add_argument(
        "--output",
        type=Path,
        default=Path(__file__).resolve().parents[2] / "vita/launcher/sd2005",
    )
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    for source, name, bounds, mode in [
        (args.cover, "cover.png", (308, 451), "RGB"),
        (args.logo, "logo.png", (540, 113), "RGBA"),
    ]:
        with Image.open(source) as image:
            art = ImageOps.contain(
                ImageOps.exif_transpose(image).convert(mode), bounds, Image.Resampling.LANCZOS
            )
            art.save(args.output / name, optimize=True)


if __name__ == "__main__":
    main()
