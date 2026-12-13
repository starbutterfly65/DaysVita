# JK2VITA controller icons

Source: https://github.com/NDRWhun/JK2VITA/tree/0626f59874f96347e89fe95d3c0e1969b4ca4a35/docs/icons

Upstream project: JK2VITA, maintained by NDRWhun and its contributors.
Snapshot: 0626f59874f96347e89fe95d3c0e1969b4ca4a35 (gxm-renderer branch).

License: GNU General Public License, version 2 (GPLv2), as declared by
the upstream README and repository LICENSE. No separate license for
docs/icons was found in this snapshot. The original SVGs contain no
individual copyright notices; no additional attribution is invented here.
See LICENSE-GPL-2.0.txt for the full license and warranty disclaimer.

The SVGs and derived icon textures are third-party assets under GPLv2,
not under the DaysEngine core's MIT license. Redistribution must preserve
this notice and the GPLv2 license and provide the SVG sources for derived
textures. These assets do not change the license headers of independent
DaysEngine source files.

Integration by DaysEngine-Vita, 2026-11-18:
- Preserve the original SVG artwork, paths, strokes and colors.
- Assemble 15 SVGs into a transparent 48-pixel-cell atlas and rasterize it
  with resvg-py and Pillow. This is a modified arrangement/raster derivative.
- The first eight cells match the launcher's existing controller mapping.
- The supplied local r.svg was an HTTP 503 HTML error document; the project
  copy was restored from the upstream Git blob at the snapshot above.

The VPK contains button_hints_sources.zip with the original SVG files,
this notice, the GPLv2 license, provenance hashes and the generation script.
The generator requires Python, Pillow and resvg-py; run
`python tools/assets/generate-button-hints.py` from the project root after unpacking.
