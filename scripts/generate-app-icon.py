"""Generate multi-resolution resources/lightcommander.ico using Pillow."""

from pathlib import Path
from PIL import Image, ImageDraw


def draw_icon(size: int) -> Image.Image:
    ss = 4
    w = size * ss
    img = Image.new("RGBA", (w, w), (0, 0, 0, 0))
    draw = ImageDraw.Draw(img)

    # Outer sage-green squircle badge (#2F523D -> #3A614A with subtle border #5B876C)
    pad = int(w * 0.06)
    rad = int(w * 0.22)
    draw.rounded_rectangle(
        [pad, pad, w - pad, w - pad],
        radius=rad,
        fill=(47, 82, 61, 255),
        outline=(91, 135, 108, 255),
        width=max(2, ss),
    )

    inner_pad = int(w * 0.095)
    draw.rounded_rectangle(
        [inner_pad, inner_pad, w - inner_pad, w - inner_pad],
        radius=max(4, rad - int(w * 0.03)),
        fill=(58, 97, 74, 255),
    )

    # Back folder tab (warm gold darker tone #B9802B)
    fx0 = int(w * 0.19)
    fx1 = int(w * 0.81)
    fy_tab = int(w * 0.26)
    fy0 = int(w * 0.33)
    fy1 = int(w * 0.77)
    tab_x1 = int(w * 0.48)
    r_f = max(4, int(w * 0.07))

    draw.rounded_rectangle(
        [fx0, fy_tab, tab_x1, fy0 + r_f * 2],
        radius=max(3, int(w * 0.05)),
        fill=(193, 136, 46, 255),
    )
    draw.rounded_rectangle(
        [fx0, int(w * 0.31), fx1, fy0 + r_f * 2],
        radius=r_f,
        fill=(193, 136, 46, 255),
    )

    # Front warm gold folder body (#E8AD4B)
    draw.rounded_rectangle(
        [fx0, fy0 + int(w * 0.03), fx1, fy1],
        radius=r_f,
        fill=(232, 173, 75, 255),
    )

    # Crisp cream commander chevron '>' (#FAF9F5) centered inside folder body
    cx0 = int(w * 0.41)
    cx_tip = int(w * 0.59)
    cy_top = int(w * 0.46)
    cy_mid = int(w * 0.56)
    cy_bot = int(w * 0.66)
    stroke = max(3, int(w * 0.065))
    draw.line([(cx0, cy_top), (cx_tip, cy_mid), (cx0, cy_bot)], fill=(250, 249, 245, 255), width=stroke, joint="curve")
    # Small circle caps on chevron ends for clean antialiasing at small sizes
    r_cap = stroke // 2
    for px, py in [(cx0, cy_top), (cx_tip, cy_mid), (cx0, cy_bot)]:
        draw.ellipse([px - r_cap, py - r_cap, px + r_cap, py + r_cap], fill=(250, 249, 245, 255))

    return img.resize((size, size), Image.Resampling.LANCZOS)


def main() -> None:
    root = Path(__file__).resolve().parent.parent
    out = root / "resources" / "lightcommander.ico"
    out.parent.mkdir(parents=True, exist_ok=True)
    sizes = [16, 24, 32, 48, 64, 128, 256]
    # Draw 256px master and save explicit multi-size ICO frames
    base = draw_icon(256)
    base.save(
        out,
        format="ICO",
        sizes=[(s, s) for s in sizes],
        bitmap_format="bmp",
    )
    print(f"Generated {out} ({out.stat().st_size} bytes)")


if __name__ == "__main__":
    main()
