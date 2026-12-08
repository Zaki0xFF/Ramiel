"""Pixel-compare two PNG files (no third-party dependencies).

Usage: python tools/compare_png.py actual.png expected.png
Exit code 0 when identical, 1 otherwise.
"""
import struct
import sys
import zlib


def read_png(path):
    data = open(path, "rb").read()
    assert data[:8] == b"\x89PNG\r\n\x1a\n", f"{path}: not a PNG"
    pos, idat, palette, trns = 8, b"", None, None
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos:pos + 8])
        body = data[pos + 8:pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height, depth, ctype, _, _, interlace = struct.unpack(">IIBBBBB", body)
            assert interlace == 0, "interlaced PNGs are not supported"
        elif kind == b"PLTE":
            palette = [tuple(body[i:i + 3]) for i in range(0, len(body), 3)]
        elif kind == b"IDAT":
            idat += body
    raw = zlib.decompress(idat)
    channels = {0: 1, 2: 3, 3: 1, 4: 2, 6: 4}[ctype]
    bpp = max(1, channels * depth // 8)
    stride = (width * channels * depth + 7) // 8
    rows, prev, i = [], bytearray(stride), 0
    for _ in range(height):
        f, line = raw[i], bytearray(raw[i + 1:i + 1 + stride])
        i += 1 + stride
        for x in range(stride):
            a = line[x - bpp] if x >= bpp else 0
            b = prev[x]
            c = prev[x - bpp] if x >= bpp else 0
            if f == 1:
                line[x] = (line[x] + a) & 0xFF
            elif f == 2:
                line[x] = (line[x] + b) & 0xFF
            elif f == 3:
                line[x] = (line[x] + (a + b) // 2) & 0xFF
            elif f == 4:
                p = a + b - c
                pa, pb, pc = abs(p - a), abs(p - b), abs(p - c)
                line[x] = (line[x] + (a if pa <= pb and pa <= pc else b if pb <= pc else c)) & 0xFF
        rows.append(bytes(line))
        prev = line

    pixels = []
    for row in rows:
        if depth < 8:
            values = [(row[(x * depth) // 8] >> (8 - depth - (x * depth) % 8)) & ((1 << depth) - 1) for x in range(width)]
        else:
            values = list(row)
        for x in range(width):
            if ctype == 3:
                pixels.append(palette[values[x]])
            elif ctype == 0:
                v = values[x] * 255 // ((1 << depth) - 1)
                pixels.append((v, v, v))
            elif ctype == 4:
                v = values[x * 2]
                pixels.append((v, v, v))
            else:
                pixels.append(tuple(values[x * channels:x * channels + 3]))
    return width, height, pixels


def main():
    w1, h1, a = read_png(sys.argv[1])
    w2, h2, b = read_png(sys.argv[2])
    if (w1, h1) != (w2, h2):
        print(f"size mismatch: {w1}x{h1} vs {w2}x{h2}")
        return 1
    diff = [i for i in range(len(a)) if a[i] != b[i]]
    if not diff:
        print("identical")
        return 0
    xs = [i % w1 for i in diff]
    ys = [i // w1 for i in diff]
    print(f"{len(diff)} pixels differ, x {min(xs)}-{max(xs)}, y {min(ys)}-{max(ys)}")
    return 1


if __name__ == "__main__":
    sys.exit(main())
