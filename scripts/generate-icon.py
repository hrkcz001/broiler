"""Generate Broiler's inspectable, size-tuned monitor/heat application icon."""
from pathlib import Path
from PIL import Image, ImageDraw

ROOT = Path(__file__).resolve().parents[1]

def render(size):
    scale = 4
    im = Image.new('RGBA', (size * scale, size * scale))
    d = ImageDraw.Draw(im)
    def box(coords): return tuple(round(v * size * scale / 32) for v in coords)
    amber = (244, 208, 77, 255)
    dark = (18, 14, 9, 255)
    width = max(scale, round(size * scale / 20))
    d.rounded_rectangle(box((2, 3, 30, 25)), radius=max(1, size * scale // 16), fill=dark, outline=amber, width=width)
    for x in (10, 16, 22):
        d.line([box((x, 9)), box((x - 1, 12)), box((x + 1, 15)), box((x, 18))], fill=amber, width=width)
    d.line([box((16, 25)), box((16, 29))], fill=amber, width=width)
    d.line([box((10, 29)), box((22, 29))], fill=amber, width=width)
    return im.resize((size, size), Image.Resampling.LANCZOS)

if __name__ == '__main__':
    images = [render(n) for n in (16, 20, 24, 32, 40, 48, 64, 128, 256)]
    images[-1].save(ROOT / 'res' / 'broiler.ico', append_images=images[:-1], sizes=[i.size for i in images])
    images[-1].save(ROOT / 'assets' / 'broiler-icon.png')
