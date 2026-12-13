from pathlib import Path
from fontTools.ttLib import TTFont
from PIL import Image, ImageDraw, ImageFont, ImageFilter

CELL = 48
TABLE = 0x10000 * 4
# Use the full Simplified Chinese CJK face.  The previous TC variable font was
# a reduced subset and silently omitted common Simplified characters used by
# Summer Days scripts.
FONT = str(Path(__file__).resolve().parents[2] / "assets" / "NotoSansSC-Regular.otf")
OUT = Path(__file__).resolve().parents[2] / "assets" / "daysengine-font.dat"

# Use the font's actual Unicode map, rather than a hand-written subset.
# In particular, translated credits use FULLWIDTH Latin (FF01..FF5E).
source = TTFont(FONT)
# Keep the BMP ranges used by the game scripts and UI.  CJK Extension planes
# account for most of the source face but do not occur in these titles; leaving
# them out keeps the decompressed Vita allocation bounded.
chars = {
    chr(cp) for cp in source.getBestCmap()
    if 0x20 <= cp < 0x10000 and (cp <= 0x9FFF or 0x3000 <= cp <= 0x30FF or 0xFF00 <= cp <= 0xFFEF)
}
font = ImageFont.truetype(FONT, 36)
if hasattr(font, "get_variation_axes"):
    try:
        axes = font.get_variation_axes()
        font.set_variation_by_axes([400 if axis["tag"] == "wght" else axis["default"] for axis in axes])
    except (OSError, KeyError):
        # Static OTF/TTF faces expose these methods in Pillow but have no
        # variation tables; their regular instance is already selected.
        pass

def stream(core, outline):
    out = bytearray(); i = 0
    flat = list(zip(core.getdata(), outline.getdata()))
    while i < CELL * CELL:
        if flat[i][1] == 0:
            j = i + 1
            while j < CELL * CELL and flat[j][1] == 0 and j - i < 127:
                j += 1
            out.append(j - i); i = j; continue
        j = i
        lum = flat[i][0]; alpha = flat[i][1]
        while j < CELL * CELL and flat[j][0] == lum and flat[j][1] == alpha and j - i < 16:
            j += 1
        # Decoder expands control byte to an even luminance and nibble alpha.
        out.append(0x80 | min(0x7f, lum // 2))
        out.append(((j - i - 1) << 4) | min(15, round(alpha / 17)))
        i = j
    out.append(0)
    return bytes(out)

data = bytearray(TABLE)
streams = []
for c in sorted(chars):
    cp = ord(c)
    if cp >= 0x10000:
        continue
    box = font.getbbox(c)
    if not box or box[2] <= box[0] or box[3] <= box[1]:
        streams.append((cp, bytes([0])))
        continue
    # A shared baseline preserves punctuation position and Latin case height.
    # Fit ink into the 36-pixel advance instead of overlapping adjacent cells.
    x = 3 - min(0, box[0])
    y = -2
    core = Image.new("L", (CELL, CELL), 0)
    ImageDraw.Draw(core).text((x, y), c, font=font, fill=255)
    outline = core.filter(ImageFilter.MaxFilter(5))
    s = stream(core, outline)
    streams.append((cp, s))

pos = TABLE
for cp, s in streams:
    data[cp * 4:cp * 4 + 4] = pos.to_bytes(4, "little")
    data.extend(s); pos += len(s)
OUT.write_bytes(data)
import zlib
OUT.with_suffix(".dat.zlib").write_bytes(zlib.compress(data, 9))
print(f"wrote {OUT} ({len(data)} bytes, {len(streams)} glyphs)")
