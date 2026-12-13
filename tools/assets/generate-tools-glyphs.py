"""Update the launcher glyph atlas, optionally rebuilding it in the synopsis style."""
from pathlib import Path
import argparse
import re
from PIL import Image, ImageDraw, ImageFont
p = argparse.ArgumentParser(description=__doc__)
p.add_argument('--atlas', type=Path)
p.add_argument('--story-font', type=Path, help='Rebuild the atlas with the synopsis font (msyh.ttc)')
a = p.parse_args()
root = Path(__file__).resolve().parents[2]
atlas_path = a.atlas or root / 'vita/launcher/glyphs.png'
source = root / 'src/vita_launcher_text.rs'
text = source.read_text(encoding='utf-8')
raw = re.search(r'pub const GLYPHS: &str = "([^"]+)";', text).group(1)
chars = ''.join(chr(int(cp, 16)) for cp in re.findall(r'\\u\{([0-9a-fA-F]+)\}', raw))
advances = [int(n) for n in re.search(r'pub const ADVANCES: &\[u8\] = &\[(.*?)\];', text, re.S).group(1).replace('\n','').split(',') if n.strip()]
extra = ''.join((root / name).read_text(encoding='utf-8') for name in ['src/vita_launcher.rs', 'src/vita_launcher_refactored.rs', 'src/vita_launcher_tools.rs', 'src/vita_launcher_ui_enhanced.rs', 'crates/days-gpk/src/maintenance.rs', 'crates/days-gpk/src/packdecryptor.rs'])
new = ''.join(sorted(set(c for c in extra if c.isprintable()) - set(chars)))
cell = 36
atlas = Image.new('RGBA', (16 * cell, ((len(chars + new) + 15) // 16) * cell))
if a.story_font:
    chars += new
    font = ImageFont.truetype(str(a.story_font), 52)
    advances = []
    for index, character in enumerate(chars):
        tile = Image.new('RGBA', (2 * cell, 2 * cell))
        ImageDraw.Draw(tile).text(
            (7, 50), character, anchor='ls', font=font, fill='white',
            stroke_width=5, stroke_fill=(5, 5, 8, 245),
        )
        atlas.paste(tile.resize((cell, cell), Image.Resampling.LANCZOS),
                    ((index % 16) * cell, (index // 16) * cell))
        advances.append(round(font.getlength(character) * 16 / (cell - 2)) + 2)
else:
    old = Image.open(atlas_path).convert('RGBA')
    atlas.paste(old, (0, 0))
    font = ImageFont.truetype(str(root / 'assets/NotoSansSC-Regular.otf'), 25)
    draw = ImageDraw.Draw(atlas)
    for index, character in enumerate(new, start=len(chars)):
        draw.text(((index % 16) * cell + 4, (index // 16) * cell + 2),
                  character, font=font, fill='white', stroke_width=1, stroke_fill='black')
        advances.append(round(font.getlength(character)) + 2)
    chars += new
# Clear each cell's outermost pixel so linear filtering cannot sample a
# neighbouring glyph, including when a newly added glyph touches its box.
for y in range(0, atlas.height, cell):
    for x in range(0, atlas.width, cell):
        for offset in range(cell):
            atlas.putpixel((x + offset, y), (0, 0, 0, 0))
            atlas.putpixel((x + offset, y + cell - 1), (0, 0, 0, 0))
            atlas.putpixel((x, y + offset), (0, 0, 0, 0))
            atlas.putpixel((x + cell - 1, y + offset), (0, 0, 0, 0))
atlas.save(atlas_path)
text = re.sub(r'pub const GLYPHS: &str = "[^"]+";', lambda m: 'pub const GLYPHS: &str = "' + ''.join('\\u{%x}' % ord(c) for c in chars) + '";', text)
text = re.sub(r'pub const ADVANCES: &\[u8\] = &\[.*?\];', 'pub const ADVANCES: &[u8] = &[' + ', '.join(map(str, advances)) + '];', text, flags=re.S)
source.write_text(text, encoding='utf-8')
print(f'{len(chars)} glyphs ({len(new)} added); atlas size {atlas.size}')
