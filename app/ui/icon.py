"""Draws the app icon: a down arrow into a tray. Writes icon.rgba (32 px) and icon.ico."""
import struct
from pathlib import Path

ACCENT, WHITE = (0, 105, 122), (255, 255, 255)


def colour(x, y):
    """Colour at a point of a 32 x 32 square, or None outside the rounded square."""
    dx, dy = max(8 - x, x - 24, 0), max(8 - y, y - 24, 0)
    if dx * dx + dy * dy > 64:
        return None
    arrow = (14.5 <= x <= 17.5 and 7 <= y <= 15) or (14 <= y <= 20 and abs(x - 16) <= 20 - y)
    tray = 22 <= y <= 25 and 8 <= x <= 24
    return WHITE if arrow or tray else ACCENT


def draw(size, samples=4):
    pixels = bytearray()
    for y in range(size):
        for x in range(size):
            hits = [colour((x + (i + .5) / samples) * 32 / size, (y + (j + .5) / samples) * 32 / size)
                    for i in range(samples) for j in range(samples)]
            inside = [c for c in hits if c]
            rgb = [sum(c[k] for c in inside) // len(inside) if inside else 0 for k in range(3)]
            pixels += bytes([*rgb, 255 * len(inside) // len(hits)])
    return bytes(pixels)


def bitmap(size):
    rgba, rows = draw(size), []
    for y in reversed(range(size)):
        row = rgba[y * size * 4:(y + 1) * size * 4]
        rows.append(b"".join(bytes([row[i + 2], row[i + 1], row[i], row[i + 3]]) for i in range(0, len(row), 4)))
    mask = bytes(((size + 31) // 32) * 4 * size)
    return struct.pack("<IiiHHIIiiII", 40, size, size * 2, 1, 32, 0, 0, 0, 0, 0, 0) + b"".join(rows) + mask


here = Path(__file__).parent
(here / "icon.rgba").write_bytes(draw(32))
sizes = [16, 24, 32, 48, 256]
images = [bitmap(s) for s in sizes]
offset, entries = 6 + 16 * len(sizes), b""
for size, image in zip(sizes, images):
    entries += struct.pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(image), offset)
    offset += len(image)
(here / "icon.ico").write_bytes(struct.pack("<HHH", 0, 1, len(sizes)) + entries + b"".join(images))
