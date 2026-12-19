"""Builds the pictures the window is drawn with, from the layers in assets/source:

    pair.webp        both characters, cut out
    pair_still.png   small: in red who stands still, in green where light runs over the water
    sea.webp         the sea in front of them, which goes on at its other end
    hero.webp        Dewey AS and his swirl of water, cut out
    still.png        where he himself is (small and gray): the water moves around him
    wave.webp        the breaking wave that borders his column
    foam.webp        the 12 frames of the splash at the head of the progress

    python assets/make_art.py [pair] [sea] [hero] [wave] [foam]

Needs Pillow and NumPy. It also prints the points of light that src/scene sparkles on.
"""
import sys
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFilter

HERE = Path(__file__).resolve().parent
SOURCE = HERE / "source"
NAVY = (11, 17, 36)


def source(name: str) -> Image.Image:
    return Image.open(SOURCE / f"{name}.webp").convert("RGBA")


def save(img: Image.Image, name: str, quality: int) -> None:
    path = HERE / f"{name}.webp"
    img.save(path, quality=quality, alpha_quality=95, method=6)
    print(f"{path.name}: {img.width}x{img.height}, {path.stat().st_size // 1024} KB")


def resize(img: Image.Image, size: tuple[int, int]) -> Image.Image:
    """Scales with the colors weighted by their opacity, so that no edge turns dark."""
    a = np.asarray(img).astype(np.float32) / 255.0
    pre = np.dstack([a[..., :3] * a[..., 3:], a[..., 3:]])
    out = np.dstack([
        np.asarray(Image.fromarray(pre[..., k]).resize(size, Image.LANCZOS)) for k in range(4)
    ]).clip(0.0, 1.0)
    alpha = out[..., 3:]
    rgb = np.where(alpha > 1 / 255, out[..., :3] / np.maximum(alpha, 1e-4), 0.0).clip(0.0, 1.0)
    return Image.fromarray((np.dstack([rgb, alpha]) * 255).round().astype(np.uint8), "RGBA")


def highlights(img: Image.Image, count: int, apart: float, keep=None) -> list[tuple[float, float]]:
    """The brightest solid spots, at least `apart` (a fraction of the width) from each other, as
    fractions of the picture."""
    a = np.asarray(img).astype(np.float32) / 255.0
    light = a[..., :3].min(axis=2) * (a[..., 3] > 0.98)
    if keep is not None:
        light = light * keep
    gray = Image.fromarray((light * 255).astype(np.uint8), "L")
    soft = np.array(gray.filter(ImageFilter.GaussianBlur(img.width / 500))).astype(np.float32) / 255.0
    h, w = soft.shape
    yy, xx = np.mgrid[0:h, 0:w]
    found = []
    while len(found) < count:
        y, x = np.unravel_index(int(soft.argmax()), soft.shape)
        if soft[y, x] < 0.5:
            break
        found.append((round(float(x / w), 3), round(float(y / h), 3)))
        soft[np.hypot(xx - x, yy - y) < apart * w] = 0.0
    return found


# Who stands still in pair.webp, in a picture 1800 x 1200: the pointing hand, the head and the body
# of the one in front, and the head, the body and the glove of the other.
STILL = [
    [(185, 900), (195, 870), (250, 870), (250, 800), (275, 710), (320, 690), (300, 640), (255, 600), (200, 540),
     (205, 490), (250, 478), (300, 490), (350, 560), (430, 640), (425, 560), (440, 510), (475, 483), (515, 500),
     (512, 690), (590, 700), (640, 760), (700, 1200), (380, 1200), (430, 1090), (330, 1030), (300, 940), (200, 960)],
    [(500, 400), (560, 390), (515, 365), (600, 330), (550, 230), (620, 270), (630, 165), (700, 190), (780, 100),
     (895, 60), (880, 140), (965, 120), (925, 190), (1010, 240), (1060, 320), (1115, 385), (1125, 475), (1090, 540),
     (1080, 600), (1010, 760), (640, 760), (600, 620), (550, 560), (520, 470)],
    [(1010, 220), (1035, 150), (1100, 140), (1110, 110), (1165, 60), (1240, 70), (1350, 75), (1420, 90), (1500, 180),
     (1560, 215), (1580, 290), (1610, 330), (1570, 380), (1560, 470), (1480, 495), (1425, 530), (1380, 570),
     (1300, 612), (1290, 680), (1340, 720), (1368, 780), (1330, 1080), (1220, 1200), (640, 1200), (640, 760),
     (1010, 760), (1080, 500)],
    [(1200, 1200), (1290, 1120), (1380, 1080), (1365, 1010), (1400, 1000), (1470, 1030), (1480, 910), (1500, 900),
     (1525, 960), (1555, 880), (1600, 880), (1610, 1030), (1560, 1110), (1440, 1200)],
]
# The ribbons of water that cross them.
RIBBONS = [
    [(250, 640), (290, 750), (320, 840), (400, 940)], [(425, 685), (530, 790), (640, 900)],
    [(560, 825), (700, 890), (840, 940)], [(470, 950), (530, 1050), (580, 1110)], [(550, 1005), (580, 1080), (680, 1130)],
    [(790, 990), (880, 1050), (1070, 1110)], [(930, 990), (1140, 1030)], [(1230, 1075), (1450, 1110)],
    [(630, 240), (760, 245), (960, 290)],
]


def pair() -> None:
    art = resize(source("pair"), (2560, 1707))
    save(art, "pair", 90)

    small = (180, 120)
    still = Image.new("L", (1800, 1200))
    for outline in STILL:
        ImageDraw.Draw(still).polygon(outline, fill=255)
    still = still.filter(ImageFilter.MaxFilter(25)).filter(ImageFilter.GaussianBlur(14))
    ribbons = Image.new("L", still.size)
    for line in RIBBONS:
        ImageDraw.Draw(ribbons).line(line, fill=255, width=56, joint="curve")
    ribbons = ribbons.filter(ImageFilter.GaussianBlur(10))
    body = np.asarray(still).astype(np.float32) / 255.0
    over = np.asarray(ribbons).astype(np.float32) / 255.0
    lit = np.maximum(1.0 - body, over)
    mask = np.dstack([body, lit, np.zeros_like(body)])
    mask = Image.fromarray((mask * 255).round().astype(np.uint8), "RGB")
    mask.resize(small, Image.BOX).save(HERE / "pair_still.png", optimize=True)

    # The light sparkles on the water only: what is blue, and neither the cloth nor the mist.
    a = np.asarray(art).astype(np.float32) / 255.0
    water = (a[..., 2] > a[..., 0] + 0.06) & (np.asarray(Image.fromarray(lit).resize(art.size, Image.BILINEAR)) > 0.9)
    print("PAIR_LIGHTS", highlights(art, 26, 0.04, water))


def sea() -> None:
    img = resize(source("sea"), (4096, 1024))
    a = np.asarray(img).astype(np.float32) / 255.0
    h, w = a.shape[:2]
    # Its two ends are painted alike, but not to the last shade: they meet halfway.
    near = np.clip(1.0 - np.arange(w) / (0.10 * w), 0.0, 1.0) ** 2
    gap = a[:, 0] - a[:, -1]
    gap = np.dstack([np.asarray(Image.fromarray(gap[:, None, k]).resize((1, h // 32)).resize((1, h), Image.BICUBIC)) for k in range(4)])
    a = a - gap * 0.5 * near[None, :, None] + gap * 0.5 * near[None, ::-1, None]

    # Where the water starts in each column (drops fly above it), and the line of foam in front.
    solid = a[..., 3] > 0.5
    top = np.array([h - np.argmin(solid[::-1, x]) if not solid[:, x].all() else 0 for x in range(w)])
    white = a[..., :3].min(axis=2) * a[..., 3] > 0.6
    front = top.copy()
    for x in range(w):
        rows = np.flatnonzero(white[top[x]: top[x] + h // 5, x])
        front[x] = top[x] + (rows.max() if len(rows) else 0)
    wide = 81
    front = np.median(np.lib.stride_tricks.sliding_window_view(np.pad(front, wide // 2, mode="wrap"), wide), axis=1)

    # It was painted a little green: its blue is the one of the water around them. (The foam has
    # next to no color, and stays white.)
    most = a[..., :3].max(axis=2)
    color = np.clip((most - a[..., :3].min(axis=2)) / np.maximum(most, 0.05) * 1.6 - 0.25, 0.0, 1.0)
    green = np.clip(a[..., 1] - a[..., 2] * 0.80, 0.0, 1.0) * color
    a[..., 1] -= green * 0.50
    a[..., 2] += green * 0.55

    # Under the foam the water is clear, and then deeper and deeper.
    down = (np.arange(h)[:, None] - front[None, :]) / h
    clear = np.interp(down, [-1.0, -0.06, 0.01, 0.10, 0.30, 1.0], [0.92, 0.86, 0.66, 0.74, 0.96, 1.0])
    bright = a[..., :3].max(axis=2)
    clear = np.maximum(clear, np.clip((bright - 0.55) / 0.25, 0.0, 1.0))
    a[..., 3] *= clear
    crop = int(0.25 * h)
    out = Image.fromarray((a[crop:].clip(0.0, 1.0) * 255).round().astype(np.uint8), "RGBA")
    save(out, "sea", 90)
    v = lambda y: round(float((y - crop) / (h - crop)), 3)
    print("SEA_TOP", [v(top[i * w // 48]) for i in range(48)])
    print("foam down to", v(front.max()), "from", v(top.min()))
    print("SEA_LIGHTS", highlights(Image.fromarray((np.dstack([a[crop:, :, :3], np.ones((h - crop, w))]).clip(0, 1) * 255).astype(np.uint8), "RGBA"), 24, 0.02))


def hero() -> None:
    art = resize(source("hero"), (2048, round(2048 * 3264 / 5020)))
    save(art, "hero", 90)

    # The hero, without his loose straps (they sway with the water), and a soft border around him.
    boy = source("boy").getchannel("A").resize((502, 326), Image.LANCZOS)
    solid = boy.point(lambda v: 255 if v > 100 else 0)
    solid = solid.filter(ImageFilter.MinFilter(9)).filter(ImageFilter.MaxFilter(9))
    still = solid.filter(ImageFilter.MaxFilter(9)).filter(ImageFilter.GaussianBlur(7))
    still.resize((126, 82), Image.LANCZOS).save(HERE / "still.png", optimize=True)

    free = 1.0 - np.asarray(still.resize(art.size, Image.BILINEAR)).astype(np.float32) / 255.0
    print("HERO_LIGHTS", highlights(art, 34, 0.045, free > 0.9))


def wave() -> None:
    img = resize(source("wave"), (1800, 1200))
    a = np.asarray(img).astype(np.float32)
    h, w = a.shape[:2]
    # The calm left part is the window's own color: the wave rises out of it. (By its color and
    # not by its opacity, which would round to faint stripes.)
    u = np.arange(w) / w
    ramp = np.clip((u - 0.15) / 0.14, 0.0, 1.0)
    ramp = (ramp * ramp * (3.0 - 2.0 * ramp))[None, :, None]
    navy = np.array(NAVY, dtype=np.float32)
    a[..., :3] = navy + (a[..., :3] - navy) * ramp
    out = Image.fromarray(a.round().astype(np.uint8), "RGBA")
    save(out, "wave", 90)
    print("WAVE_LIGHTS", highlights(out, 30, 0.03))
    alpha = np.asarray(img.getchannel("A"))
    edge = []
    for v in np.linspace(0.10, 0.84, 38):
        row = np.flatnonzero(alpha[int(v * h), : int(0.6 * w)] > 200)
        edge.append((round(float(v), 3), round(float(row.max() / w), 3)))
    print("WAVE_EDGE", edge)


def foam() -> None:
    sheet = source("foam")
    cell = sheet.width // 4
    cells = [
        sheet.crop((c * cell, r * cell, (c + 1) * cell, (r + 1) * cell))
        for r in range(3) for c in range(4)
    ]
    # (The last columns belong to the next cell's stream.)
    inside = (0, 0, int(0.96 * cell), cell)
    boxes = [c.crop(inside).getchannel("A").point(lambda v: 255 if v > 24 else 0).getbbox() for c in cells]
    top = min(b[1] for b in boxes) - 4
    bottom = max(b[3] for b in boxes) + 2
    right = max(b[2] for b in boxes) + 4
    left = int(0.16 * cell)
    print("foam cell", cell, "crop", (left, top, right, bottom))
    size = (200, round(200 * (bottom - top) / (right - left)))
    out = Image.new("RGBA", (size[0] * 4, size[1] * 3))
    for i, c in enumerate(cells):
        frame = resize(c.crop((left, top, right, bottom)), size)
        a = np.asarray(frame).astype(np.float32)
        # The stream fades in from the left: it comes out of the water that is drawn there.
        ramp = np.clip(np.arange(size[0]) / size[0] / 0.35, 0.0, 1.0)
        a[..., 3] *= (ramp * ramp * (3.0 - 2.0 * ramp))[None, :]
        frame = Image.fromarray(a.round().astype(np.uint8), "RGBA")
        out.paste(frame, ((i % 4) * size[0], (i // 4) * size[1]))
    save(out, "foam", 92)
    # Where the stream's surface and bed are in a frame, and where the splash starts.
    f = np.asarray(resize(cells[0].crop((left, top, right, bottom)), size).getchannel("A"))
    col = np.flatnonzero(f[:, size[0] // 4] > 128)
    print("foam frame", size, "stream from", round(float(col.min() / size[1]), 3), "to", round(float(col.max() / size[1]), 3))


ALL = {"pair": pair, "sea": sea, "hero": hero, "wave": wave, "foam": foam}
for picture in sys.argv[1:] or ALL:
    ALL[picture]()
