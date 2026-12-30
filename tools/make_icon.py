"""Draws the Rubric icon and writes rubric.ico and rubric.png.

The design: the RUA star in white on a dark rounded square. Every size is
drawn on its own, so the gaps in the star stay sharp. Pure Python, no image
libraries. Run: python tools/make_icon.py
"""
import struct
import zlib
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "crates" / "app" / "assets" / "icon"

DARK = (0x11, 0x11, 0x14)
WHITE = (0xFF, 0xFF, 0xFF)
# The star of the RUA logo, 64 units wide and 60.86 high.
STAR_WIDTH = 64
STAR_CENTER = (32, 32)
STAR = [
    [(32.00, 1.57), (40.76, 19.92), (39.63, 29.53), (28.62, 8.66)],
    [(27.38, 11.25), (22.81, 20.84), (35.51, 26.68)],
    [(64.00, 24.82), (49.25, 38.81), (39.76, 40.71), (56.21, 23.79)],
    [(53.36, 23.41), (42.83, 22.03), (41.20, 35.91)],
    [(51.78, 62.43), (33.90, 52.73), (29.17, 44.29), (50.35, 54.71)],
    [(49.82, 51.88), (47.89, 41.44), (34.18, 44.18)],
    [(12.22, 62.43), (15.93, 42.44), (22.49, 35.33), (19.13, 58.69)],
    [(21.66, 57.31), (30.99, 52.25), (24.14, 40.05)],
    [(0.00, 24.82), (20.16, 22.16), (28.95, 26.20), (5.70, 30.22)],
    [(7.79, 32.20), (15.49, 39.51), (24.97, 29.24)],
]
SAMPLES = 4


def in_square(x, y, margin, radius):
    """Whether a point is in the rounded square, in units of 1/256."""
    half = 128 - margin
    dx, dy = abs(x - 128), abs(y - 128)
    if dx > half or dy > half:
        return False
    dx = max(dx - (half - radius), 0)
    dy = max(dy - (half - radius), 0)
    return dx * dx + dy * dy <= radius * radius


def in_star(x, y, width):
    x = (x - 128) * STAR_WIDTH / width + STAR_CENTER[0]
    y = (y - 128) * STAR_WIDTH / width + STAR_CENTER[1]
    for points in STAR:
        hit = False
        for (x0, y0), (x1, y1) in zip(points, points[1:] + points[:1]):
            if (y0 > y) != (y1 > y) and x < (x1 - x0) * (y - y0) / (y1 - y0) + x0:
                hit = not hit
        if hit:
            return True
    return False


def render(size):
    scale = 256 / size
    # Small icons use the whole square, or the star would be a blot.
    margin, radius, star = (0, 52, 224) if size <= 32 else (12, 52, 180)
    rows = []
    for py in range(size):
        row = bytearray()
        for px in range(size):
            acc = [0.0, 0.0, 0.0, 0.0]
            for sy in range(SAMPLES):
                for sx in range(SAMPLES):
                    x = (px + (sx + 0.5) / SAMPLES) * scale
                    y = (py + (sy + 0.5) / SAMPLES) * scale
                    color = None
                    if in_square(x, y, margin, radius):
                        color = WHITE if in_star(x, y, star) else DARK
                    if color is not None:
                        acc[0] += color[0]
                        acc[1] += color[1]
                        acc[2] += color[2]
                        acc[3] += 255
            n = SAMPLES * SAMPLES
            alpha = acc[3] / n
            if alpha > 0:
                # Average the color over covered samples only.
                covered = acc[3] / 255
                row += bytes((round(acc[0] / covered), round(acc[1] / covered), round(acc[2] / covered), round(alpha)))
            else:
                row += bytes((0, 0, 0, 0))
        rows.append(bytes(row))
    return rows


def png(size, rows):
    raw = b"".join(b"\x00" + row for row in rows)

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body) & 0xFFFFFFFF)

    header = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    return b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(raw, 9)) + chunk(b"IEND", b"")


def ico(images):
    count = len(images)
    header = struct.pack("<HHH", 0, 1, count)
    entries = b""
    data = b""
    offset = 6 + 16 * count
    for size, blob in images:
        dim = 0 if size >= 256 else size
        entries += struct.pack("<BBBBHHII", dim, dim, 0, 0, 1, 32, len(blob), offset)
        data += blob
        offset += len(blob)
    return header + entries + data


def main():
    OUT.mkdir(parents=True, exist_ok=True)
    images = []
    for size in (16, 20, 24, 32, 40, 48, 64, 128, 256):
        blob = png(size, render(size))
        images.append((size, blob))
        if size == 256:
            (OUT / "rubric.png").write_bytes(blob)
    (OUT / "rubric.ico").write_bytes(ico(images))
    print("wrote", OUT / "rubric.ico")


if __name__ == "__main__":
    main()
