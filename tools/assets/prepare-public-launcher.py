"""Generate original, neutral menu resources without commercial artwork."""
from pathlib import Path
import re
from PIL import Image, ImageDraw, ImageFont

root = Path(__file__).resolve().parents[2]
out = root / 'vita/launcher'
out.mkdir(parents=True, exist_ok=True)
font_path = root / 'assets/NotoSansSC-Regular.otf'
font = ImageFont.truetype(str(font_path), 25)

def tile(name, size, label='', transparent=False):
    image = Image.new('RGBA', size, (0, 0, 0, 0) if transparent else (19, 30, 48, 255))
    if label:
        draw = ImageDraw.Draw(image)
        draw.text((size[0] / 2, size[1] / 2), label, font=font, anchor='mm', fill='white')
    path = out / name
    path.parent.mkdir(parents=True, exist_ok=True)
    image.save(path)

for name, size, label in [
    ('background.png', (960, 544), ''), ('station.png', (960, 544), ''),
    ('hq_portrait.png', (308, 451), 'School Days HQ'),
    ('logo.png', (540, 113), 'School Days HQ'),
    ('sd2005/cover.png', (301, 451), 'School Days 2005'),
    ('sd2005/logo.png', (540, 113), 'School Days 2005'),
    ('school_days_hq.png', (192, 288), 'School Days HQ'),
    ('shiny_days.png', (192, 288), 'Shiny Days'),
    ('cross_days.png', (192, 288), 'Cross Days'),
]:
    tile(name, size, label)
for game, label in [('shiny', 'Shiny Days'), ('cross', 'Cross Days')]:
    tile(f'{game}/background.png', (960, 544))
    tile(f'{game}/overlay.png', (960, 544), transparent=True)
    tile(f'{game}/logo.png', (477, 86), label)
    tile(f'{game}/story.png', (960, 544), transparent=True)
tile('shiny/title.png', (326, 52), 'Shiny Days')
tile('hq_story.png', (960, 544), transparent=True)

# Preserve glyph ordering while adapting advances to the redistributable font.
source = root / 'src/vita_launcher_text.rs'
text = source.read_text(encoding='utf-8')
raw = re.search(r'pub const GLYPHS: &str = "([^"]+)";', text).group(1)
chars = ''.join(chr(int(cp, 16)) for cp in re.findall(r'\\u\{([0-9a-fA-F]+)\}', raw))
atlas = Image.new('RGBA', (512, ((len(chars) + 15) // 16) * 32))
draw = ImageDraw.Draw(atlas)
for i, char in enumerate(chars):
    draw.text(((i % 16) * 32 + 2, (i // 16) * 32), char, font=font,
              fill='white', stroke_width=1, stroke_fill='black')
atlas.save(out / 'glyphs.png')
advances = ', '.join(str(round(font.getlength(c)) + 2) for c in chars)
text = re.sub(r'pub const ADVANCES: &\[u8\] = &\[.*?\];',
              f'pub const ADVANCES: &[u8] = &[{advances}];', text, flags=re.S)
source.write_text(text, encoding='utf-8')

sce = root / 'vita/sce_sys'
(sce / 'livearea/contents').mkdir(parents=True, exist_ok=True)
for name, size in [('icon0.png', (128, 128)),
                   ('livearea/contents/bg.png', (840, 500)),
                   ('livearea/contents/startup.png', (280, 158))]:
    img = Image.new('RGB', size, (19, 30, 48))
    if name != 'livearea/contents/bg.png':
        ImageDraw.Draw(img).text((size[0] / 2, size[1] / 2), 'DaysVita',
                                 font=ImageFont.truetype(str(font_path), 18), anchor='mm', fill='white')
    img.convert('P', palette=Image.Palette.ADAPTIVE, colors=128).save(sce / name)
(sce / 'livearea/contents/template.xml').write_text('''<?xml version="1.0" encoding="utf-8"?>
<livearea style="ad0" format-ver="01.00" content-rev="1">
  <livearea-background>
    <image>bg.png</image>
  </livearea-background>

  <frame id="frame1" multi="o" autoflip="1">
    <liveitem>
      <target>psla:eboot</target>
      <image y="0" width="560" height="297">startup.png</image>
    </liveitem>
  </frame>

  <frame id="frame3">
    <liveitem>
      <text valign="bottom" align="left" text-align="left" text-valign="bottom"
            word-wrap="off" ellipsis="on">
        <str size="22" color="#9fd8ff" shadow="on">v1.0.0</str>
      </text>
    </liveitem>
  </frame>
</livearea>''', encoding='utf-8')
print(f'Generated neutral launcher and LiveArea resources under {root / "vita"}')
