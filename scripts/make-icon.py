"""Draws assets/icon.png and assets/icon.ico. Needs Pillow."""
from pathlib import Path

from PIL import Image, ImageDraw

SCALE = 2  # draw large, then shrink for smooth edges
SIZE = 1024
s = lambda *v: [int(x * SCALE) for x in v]

img = Image.new("RGBA", (SIZE * SCALE, SIZE * SCALE))
d = ImageDraw.Draw(img)

# Teal tile, white page with a folded corner, text lines, one highlighted.
d.rounded_rectangle(s(64, 64, 960, 960), radius=200 * SCALE, fill="#0F766E")
d.polygon(s(292, 212, 612, 212, 732, 332, 732, 812, 292, 812), fill="#FFFFFF")
d.polygon(s(612, 212, 612, 332, 732, 332), fill="#99D5CF")
d.rounded_rectangle(s(352, 400, 672, 436), radius=18 * SCALE, fill="#94A3B8")
d.rounded_rectangle(s(336, 482, 688, 554), radius=16 * SCALE, fill="#FCD34D")
d.rounded_rectangle(s(352, 500, 672, 536), radius=18 * SCALE, fill="#475569")
d.rounded_rectangle(s(352, 600, 560, 636), radius=18 * SCALE, fill="#94A3B8")

# Pen, drawn upright and turned so its tip touches the last line.
pen = Image.new("RGBA", img.size)
p = ImageDraw.Draw(pen)
p.rounded_rectangle(s(468, 200, 556, 300), radius=24 * SCALE, fill="#F97316")
p.rectangle(s(468, 268, 556, 600), fill="#1E293B")
p.rectangle(s(468, 268, 556, 292), fill="#CBD5E1")
p.polygon(s(468, 600, 556, 600, 512, 700), fill="#FDE68A")
p.polygon(s(496, 664, 528, 664, 512, 700), fill="#1E293B")
pen = pen.rotate(-42, center=tuple(s(512, 700)), resample=Image.Resampling.BICUBIC,
                 translate=tuple(s(70, 40)))
img.alpha_composite(pen)

img = img.resize((SIZE, SIZE), Image.Resampling.LANCZOS)
assets = Path(__file__).resolve().parent.parent / "assets"
assets.mkdir(exist_ok=True)
img.save(assets / "icon.png", optimize=True)
img.save(assets / "icon.ico", sizes=[(n, n) for n in (16, 24, 32, 48, 64, 128, 256)])
