"""Static layout preview using packaged images and the launcher's glyph atlas."""
import re
import math
from pathlib import Path
from PIL import Image, ImageDraw, ImageOps

repo = Path(__file__).resolve().parents[2]
assets = repo.parent / 'DaysEngine-vita-skeleton' / 'launcher'
out = repo.parent.parent / 'release' / 'DaysEngine-launcher-glow-2026-10-28'
out.mkdir(exist_ok=True)
source = (repo / 'src/vita_launcher_text.rs').read_text(encoding='utf-8')
chars = ''.join(chr(int(c, 16)) for c in re.findall(r'\\u\{([0-9a-f]+)\}', source))
advances = list(map(int, re.search(r'ADVANCES: &\[u8\] = &\[([^]]+)', source)[1].split(',')))
atlas = Image.open(assets / 'glyphs.png').convert('RGBA')

def fit(canvas, name, box):
    im = Image.open(assets / name).convert('RGBA')
    im = ImageOps.contain(im, box[2:], Image.Resampling.BILINEAR)
    canvas.alpha_composite(im, (box[0] + (box[2]-im.width)//2, box[1] + (box[3]-im.height)//2))

def panel(canvas, box, alpha):
    canvas.alpha_composite(Image.new('RGBA', box[2:], (12, 28, 46, alpha)), box[:2])

def text(canvas, value, x, y, size):
    for c in value:
        if c not in chars:
            x += size
            continue
        i = chars.index(c)
        cell = atlas.crop((i%16*36, i//16*36, i%16*36+36, i//16*36+36)).resize((size, size), Image.Resampling.BILINEAR)
        canvas.alpha_composite(cell, (x, y))
        x += (advances[i]*size+16)//32

def main_frame(time):
    main = Image.new('RGBA', (960, 544))
    fit(main, 'background.png', (0, 0, 960, 544))
    panel(main, (0, 0, 960, 60), 115)
    text(main, 'DaysEngine', 34, 12, 30)
    for i, (stem, cn, en) in enumerate([
    ('school_days_hq', '日在校园 HQ', 'SCHOOL DAYS HQ'),
    ('shiny_days', '日在闪耀', 'SHINY DAYS'),
    ('cross_days', '日在交错', 'CROSS DAYS'),
    ]):
        x = 70+i*294
        text(main, cn, x+8, 70, 27)
        text(main, en, x+8, 100, 20)
        text(main, '已安装' if i == 0 else '未安装', x+11, 122, 16)
        if i == 0:
            glow = Image.new('RGBA', main.size)
            for d in range(12, 0, -1):
                alpha = int(95*(1-d/13)**2*(0.75+0.25*math.sin(time*1.8)))
                ImageDraw.Draw(glow).rectangle((x+11-d, 140-d, x+11+192+d-1, 140+288+d-1), outline=(70,175,255,alpha))
            main.alpha_composite(glow)
        fit(main, stem+'.png', (x+11, 140, 192, 288))
        cover = Image.open(assets / (stem+'.png')).convert('RGBA')
        reflection = ImageOps.flip(cover.crop((0,224,192,288)))
        reflection.putalpha(Image.new('L', (192,64)))
        alpha = reflection.getchannel('A')
        for y in range(64):
            ImageDraw.Draw(alpha).line((0,y,191,y), fill=round(255*0.55*(1-y/64)))
        reflection.putalpha(alpha)
        main.alpha_composite(reflection, (x+11,428))
        if i == 0:
            particles = Image.new('RGBA', main.size)
            draw = ImageDraw.Draw(particles)
            for j in range(18):
                phase=j*2.39996
                distance=(j/18*1000+time*(12+(j%3)*3))%1000
                if distance<202: dx,dy=distance,0
                elif distance<500: dx,dy=202,distance-202
                elif distance<702: dx,dy=702-distance,298
                else: dx,dy=0,1000-distance
                px=x+6+dx+math.sin(time*1.2+phase)*2.5
                py=135+dy+math.cos(time+phase)*2.5
                radius=1.5+(j%3)*0.65
                strength=0.35+0.55*(0.5+0.5*math.sin(time*2+phase))
                for step in range(5,0,-1):
                    r=radius*step/5
                    a=int(255*strength*(1-step/6))
                    draw.polygon([(px,py-r),(px+r,py),(px,py+r),(px-r,py)],fill=(235,247,255,a))
            main.alpha_composite(particles)
    panel(main, (0, 493, 960, 51), 190)
    text(main, '← → 选择    × 确认    ○ 退出', 530, 506, 23)
    return main

main_frame(1.6).save(out / 'launcher-main-preview.png')
frames = [main_frame(i/12).convert('RGB') for i in range(48)]
frames[0].save(out / 'launcher-animation-preview.gif', save_all=True, append_images=frames[1:], duration=83, loop=0)

detail = Image.new('RGBA', (960, 544))
fit(detail, 'station.png', (0, 0, 960, 544))
panel(detail, (0, 0, 960, 544), 55)
fit(detail, 'hq_portrait.png', (35, 27, 308, 451))
fit(detail, 'logo.png', (385, 27, 540, 113))
panel(detail, (385, 151, 540, 325), 165)
intro = re.search(r'INTRO: &\[&str\] = &\[(.*?)\];', source, re.S)[1]
for i, line in enumerate(re.findall(r'"(.*?)"', intro)):
    text(detail, line, 400, 164+i*29, 20)
panel(detail, (0, 496, 960, 48), 195)
text(detail, '× 启动游戏    ○ 返回选择菜单', 585, 509, 22)
detail.save(out / 'launcher-hq-preview.png')
print(out)
