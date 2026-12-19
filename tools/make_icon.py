"""Draws the Rubric icon and writes rubric.ico and rubric.png.

The design: a dark rounded square (the editor), a red bar (a rubric is a
heading written in red ink) and three lines of text. Pure Python, no
image libraries. Run: python tools/make_icon.py
"""
import struct
import zlib
from pathlib import Path

OUT = Path(__file__).resolve().parent.parent / "crates" / "app" / "assets" / "icon"

# Shapes in a 256 unit square: (x0, y0, x1, y1, radius, rgb).
SHAPES = [
    (16, 16, 240, 240, 52, (0x1E, 0x21, 0x27)),
    (54, 58, 80, 198, 9, (0xD9, 0x47, 0x3F)),
    (100, 72, 206, 96, 12, (0xE6, 0xE8, 0xEC)),
    (100, 116, 176, 140, 12, (0x8E, 0x96, 0xA4)),
    (100, 160, 192, 184, 12, (0xE6, 0xE8, 0xEC)),
]
SAMPLES = 4


def inside(x, y, shape):
    x0, y0, x1, y1, r, _ = shape
    cx, cy = (x0 + x1) / 2, (y0 + y1) / 2
    hw, hh = (x1 - x0) / 2, (y1 - y0) / 2
    dx = max(abs(x - cx) - (hw - r), 0)
    dy = max(abs(y - cy) - (hh - r), 0)
    if abs(x - cx) > hw or abs(y - cy) > hh:
        return False
    return dx * dx + dy * dy <= r * r


def render(size):
    scale = 256 / size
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
                    for shape in SHAPES:
                        if inside(x, y, shape):
                            color = shape[5]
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
