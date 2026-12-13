from pathlib import Path
from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[2] / "vita/launcher"
FONT_PATH = r"C:/Windows/Fonts/msyh.ttc"
SCALE = 2
FONT = ImageFont.truetype(FONT_PATH, 16 * SCALE)
STROKE = 5


def render(path, blocks, x, y, width, line_gap=24, blank_gap=12):
    image = Image.new("RGBA", (960 * SCALE, 544 * SCALE), (0, 0, 0, 0))
    draw = ImageDraw.Draw(image)
    cy = y * SCALE
    center_x = (x + width / 2) * SCALE
    for block in blocks:
        if block == "":
            cy += blank_gap * SCALE
            continue
        # Source lines are chosen to match the reference composition. Keep the
        # renderer deterministic and do not reflow Chinese punctuation here.
        bbox = draw.textbbox((0, 0), block, font=FONT, stroke_width=STROKE)
        text_width = bbox[2] - bbox[0]
        draw_x = center_x - text_width / 2 - bbox[0]
        draw.text((draw_x, cy), block, font=FONT, fill=(255, 255, 255, 255),
                  stroke_width=STROKE, stroke_fill=(5, 5, 8, 245))
        cy += line_gap * SCALE
    image.resize((960, 544), Image.Resampling.LANCZOS).save(path)


render(
    ROOT / "shiny/story.png",
    [
        "青梅竹马西园寺世界因患腮腺炎卧病在床，清浦刹那只好代替她，",
        "前往她打工的餐厅「Radish」兼职。",
        "",
        "餐厅附近恰好是刹那暗恋的伊藤诚的家。她明知偶遇的可能微乎其微，",
        "却还是忍不住心怀期待。",
        "",
        "然而，陌生的工作让不擅长待人接物的刹那疲惫不堪。打工结束后，",
        "她选择沿着海岸公路步行回家，没想到竟在那里遇见了诚。",
        "",
        "「咦……清浦？」",
        "",
        "与此同时，一场意外也让她与另一位女主角足利祈结下了糟糕的初遇，",
        "一段奇妙的同居生活就此展开。",
        "",
        "从鸡飞狗跳的日常，到交错纠缠的恋情，一段由偶然开启的夏日恋曲，",
        "就此拉开序幕。",
    ],
    400, 123, 520,
)

render(
    ROOT / "hq_story.png",
    [
        "主人公伊藤诚过着平凡的校园生活。每天的通勤电车上，",
        "他渐渐对同乘一班车的桂言叶萌生爱意，却始终没有勇气上前搭话。",
        "",
        "某天，邻座的西园寺世界发现了诚手机里的言叶照片，",
        "并主动提出帮他追求言叶。",
        "",
        "计划进展顺利，诚终于鼓起勇气约言叶见面。然而，",
        "三人的心意却在夕阳下悄然交错。",
        "",
        "诚茫然地伫立在月台，世界独自在电车中落泪，",
        "言叶则满怀欣喜地奔向车站。",
        "",
        "三个人，三种心情。一段命运交织的恋爱故事就此展开……",
    ],
    400, 164, 500,
)
