"""Builds the app icon from icon-source.png: writes icon.ico (16 to 256 px) and icon-256.png
next to this script. Each size is drawn on its own, 4x supersampled, with rounded corners; the
small sizes are cropped closer to the face so it still reads at 16 px.

    python assets/make_icon.py
"""
from pathlib import Path

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
SIZES = [16, 20, 24, 32, 40, 48, 64, 128, 256]
# The face, for the small sizes (left, top, right, bottom in the 400 px source).
FACE = (70, 60, 340, 330)


def rounded(img: Image.Image, radius: int) -> Image.Image:
    mask = Image.new("L", img.size, 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [0, 0, img.size[0] - 1, img.size[1] - 1], radius=radius, fill=255
    )
    out = Image.new("RGBA", img.size, (0, 0, 0, 0))
    out.paste(img, (0, 0), mask)
    return out


def draw(src: Image.Image, size: int) -> Image.Image:
    ss = 4
    crop = src.crop(FACE) if size <= 40 else src
    big = crop.resize((size * ss, size * ss), Image.LANCZOS)
    big = rounded(big, int(size * ss * 0.2))
    return big.resize((size, size), Image.LANCZOS)


def main():
    src = Image.open(HERE / "icon-source.png").convert("RGBA")
    images = [draw(src, s) for s in SIZES]
    big = images[-1]
    big.save(HERE / "icon-256.png")
    big.save(HERE / "icon.ico", sizes=[(s, s) for s in SIZES], append_images=images[:-1])
    print("wrote", HERE / "icon.ico", "and", HERE / "icon-256.png")


if __name__ == "__main__":
    main()
