#!/usr/bin/env python3
"""Make the 88x31 "POWERED BY AKUMA HTTPD" web badge, 1999-button style.

Outputs:
  bootstrap/public/badges/akuma-httpd.gif  -- animated, loops forever
  .glm/badge-preview.png                   -- all frames side by side, 6x, no smoothing

Run from the repo root:  python3 scripts/make_badge.py

No fonts or images are loaded. The logo is the lying cat of the SSH banner
(userspace/sshd/src/banner.txt), read from that file: one character is one
pixel wide and two tall, and its density gives the shade. The type is a 3x5
pixel font with only the letters the badge needs. Three frames, about a
second each, with the same text; only the small cat winks.
"""

from pathlib import Path

from PIL import Image

W, H = 88, 31
ROOT = Path(__file__).resolve().parent.parent
GIF_OUT = ROOT / "bootstrap" / "public" / "badges" / "akuma-httpd.gif"
PREVIEW_OUT = ROOT / ".glm" / "badge-preview.png"

# ----------------------------------------------------------------------------
# Palette (indices are what the frames are painted with; 12 colours total,
# far below the 256-colour GIF ceiling).
# ----------------------------------------------------------------------------
PAL = [
    (206, 200, 224),  # 0 background, lavender grey
    (92, 80, 130),    # 1 border dark
    (244, 240, 255),  # 2 border light
    (178, 170, 200),  # 3 fur edge, faint
    (110, 102, 132),  # 4 fur edge
    (38, 34, 48),     # 5 fur
    (12, 10, 18),     # 6 fur, darkest
    (92, 80, 130),    # 7 "POWERED BY"
    (60, 20, 120),    # 8 "AKUMA HTTPD"
    (196, 60, 20),    # 9 small cat
]

BG, BD, BL, F1, F2, F3, F4, GY, AM, GN = range(10)

# ----------------------------------------------------------------------------
# 3x5 pixel font, only the glyphs this badge needs. Each row is one string.
# ----------------------------------------------------------------------------
FONT = {
    "A": ["111", "101", "111", "101", "101"],
    "B": ["110", "101", "110", "101", "110"],
    "D": ["110", "101", "101", "101", "110"],
    "E": ["111", "100", "111", "100", "111"],
    "H": ["101", "101", "111", "101", "101"],
    "K": ["101", "110", "100", "110", "101"],
    "M": ["101", "111", "111", "101", "101"],
    "O": ["111", "101", "101", "101", "111"],
    "P": ["111", "101", "111", "100", "100"],
    "R": ["111", "101", "111", "110", "101"],
    "T": ["111", "010", "010", "010", "010"],
    "U": ["101", "101", "101", "101", "111"],
    "W": ["101", "101", "101", "111", "101"],
    "Y": ["101", "101", "010", "010", "010"],
    "=": ["000", "111", "000", "111", "000"],
    "^": ["010", "101", "000", "000", "000"],
    ".": ["0", "0", "0", "0", "1"],
    "-": ["000", "000", "111", "000", "000"],
    " ": ["000", "000", "000", "000", "000"],
}

CHAR_ADVANCE = 4  # 3 glyph columns + 1 spacing column


def draw_text(img, x, y, text, color):
    """Draw `text` with the 3x5 font at (x, y); returns the pen x after it."""
    for ch in text:
        glyph = FONT[ch]
        gw = len(glyph[0])
        for row, bits in enumerate(glyph):
            for col, bit in enumerate(bits):
                if bit == "1":
                    img.putpixel((x + col, y + row), color)
        x += gw + (CHAR_ADVANCE - 3)
    return x


def text_width(text):
    return len(text) * CHAR_ADVANCE - (CHAR_ADVANCE - 3)


BANNER = ROOT / "userspace" / "sshd" / "src" / "banner.txt"
SHADE = {".": F1, ":": F1, "-": F2, "=": F2, "+": F2, "*": F3, "#": F3, "%": F3, "@": F4}


def draw_logo(img, ox, oy):
    """The cat: the banner's lines up to the first empty one after it."""
    lines = BANNER.read_text().strip("\n").split("\n\n")[0].splitlines()
    for row, line in enumerate(lines):
        for col, ch in enumerate(line):
            if ch in SHADE:
                for dy in (0, 1):
                    img.putpixel((ox + col, oy + 2 * row + dy), SHADE[ch])


TEXT_GREY = "POWERED BY"
TEXT_NAME = "AKUMA HTTPD"

FRAME_MS = [1100, 900, 1100]


def make_frame(cat_right_eye):
    img = Image.new("P", (W, H), BG)
    img.putpalette([c for rgb in PAL for c in rgb])

    # Border: 1px bevel -- light on top/left, dark on bottom/right, with the
    # four corners in the dark tone (the classic 88x31 look).
    for x in range(W):
        img.putpixel((x, 0), BD if x in (0, W - 1) else BL)
        img.putpixel((x, H - 1), BD)
    for y in range(H):
        img.putpixel((0, y), BD if y in (0, H - 1) else BL)
        img.putpixel((W - 1, y), BD)

    draw_logo(img, 2, 2)
    tx = 43
    ty = 4
    draw_text(img, tx, ty, TEXT_GREY, GY)
    draw_text(img, tx, ty + 8, TEXT_NAME, AM)
    # The cat, below the name and centred in the text zone:
    # =^.^= (or =^.-= when winking).
    cat = "=^." + ("^" if cat_right_eye else "-") + "="
    cat_x = tx + (86 - tx - text_width(cat)) // 2
    draw_text(img, cat_x, ty + 17, cat, GN)

    return img


def main():
    frames = [
        make_frame(cat_right_eye=True),
        make_frame(cat_right_eye=False),
        make_frame(cat_right_eye=True),
    ]

    GIF_OUT.parent.mkdir(parents=True, exist_ok=True)
    PREVIEW_OUT.parent.mkdir(parents=True, exist_ok=True)

    frames[0].save(
        GIF_OUT,
        save_all=True,
        append_images=frames[1:],
        duration=FRAME_MS,
        loop=0,  # forever
        disposal=1,
        optimize=False,
    )

    # Preview: all frames side by side at 6x, nearest neighbour (no
    # smoothing), with a 4px black gutter between frames.
    scale = 6
    fw, fh = W * scale, H * scale
    preview = Image.new("RGB", (fw * len(frames) + 4 * (len(frames) - 1), fh), (0, 0, 0))
    for i, fr in enumerate(frames):
        big = fr.convert("RGB").resize((fw, fh), Image.NEAREST)
        preview.paste(big, (i * (fw + 4), 0))
    preview.save(PREVIEW_OUT)

    # Text check: render each frame as characters so the layout can be
    # verified without a viewer.
    for i, fr in enumerate(frames):
        print(f"--- frame {i} ---")
        for y in range(H):
            line = ""
            for x in range(W):
                line += str(fr.getpixel((x, y))) if fr.getpixel((x, y)) else "."
            print(line)

    kb = GIF_OUT.stat().st_size / 1024
    print(f"\nwrote {GIF_OUT} ({kb:.1f} KiB) and {PREVIEW_OUT}")


if __name__ == "__main__":
    main()
