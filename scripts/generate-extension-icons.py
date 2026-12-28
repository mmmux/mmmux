#!/usr/bin/env python3
"""Generate deterministic 4-arch Porcelain gradient PNG icons for the mmmux extension.

Uses only the Python 3 standard library (zlib, struct, math, pathlib).
Renders a 4x4 supersampled (16 subsamples/pixel) SDF squircle badge in Porcelain
Dark Emerald (#0e1d18) with a crisp inner border (#284239) and the canonical
mmmux 4-arch mark from viewBox="4 0 92 32" interpolated horizontally across
#6ea8ff -> #38bdf8 -> #2dd4bf -> #3ecf8e.
"""

from __future__ import annotations

import math
import struct
import zlib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ICONS_DIR = ROOT / "extension" / "icons"

BG_COLOR = (0x0E, 0x1D, 0x18)
BORDER_COLOR = (0x28, 0x42, 0x39)
GRADIENT_STOPS = (
    (0.0, (0x6E, 0xA8, 0xFF)),
    (1.0 / 3.0, (0x38, 0xBD, 0xF8)),
    (2.0 / 3.0, (0x2D, 0xD4, 0xBF)),
    (1.0, (0x3E, 0xCF, 0x8E)),
)

# Size-tuned stroke widths (in viewBox="4 0 92 32" units) and inner border thickness (px)
ICON_SPECS = {
    16: {"stroke_vb": 7.6, "pad_frac": 0.09, "border_px": 0.85, "inset_px": 0.25},
    32: {"stroke_vb": 6.4, "pad_frac": 0.11, "border_px": 1.00, "inset_px": 0.50},
    48: {"stroke_vb": 5.4, "pad_frac": 0.12, "border_px": 1.00, "inset_px": 0.50},
    128: {"stroke_vb": 5.4, "pad_frac": 0.12, "border_px": 1.25, "inset_px": 0.50},
}

SUPERSAMPLE = 4
ARCH_LEG_XS = (10.0, 30.0, 50.0, 70.0, 90.0)
ARCH_CENTER_XS = (20.0, 40.0, 60.0, 80.0)
ARCH_TOP_Y = 15.0
ARCH_BOT_Y = 27.0
ARCH_RADIUS = 10.0
MARK_CENTER_X = 50.0
MARK_CENTER_Y = 16.0  # midpoint of viewBox="4 0 92 32"
MARK_SPAN_X = 92.0


def clamp01(value: float) -> float:
    if value <= 0.0:
        return 0.0
    if value >= 1.0:
        return 1.0
    return value


def sample_gradient(x_vb: float) -> tuple[float, float, float]:
    t = clamp01((x_vb - 10.0) / 80.0)
    for idx in range(len(GRADIENT_STOPS) - 1):
        t0, c0 = GRADIENT_STOPS[idx]
        t1, c1 = GRADIENT_STOPS[idx + 1]
        if t <= t1:
            u = 0.0 if t1 == t0 else (t - t0) / (t1 - t0)
            return (
                c0[0] + (c1[0] - c0[0]) * u,
                c0[1] + (c1[1] - c0[1]) * u,
                c0[2] + (c1[2] - c0[2]) * u,
            )
    return GRADIENT_STOPS[-1][1]


def sdf_rounded_box(px: float, py: float, half_w: float, half_h: float, radius: float) -> float:
    qx = abs(px) - half_w + radius
    qy = abs(py) - half_h + radius
    outside = math.hypot(max(qx, 0.0), max(qy, 0.0))
    inside = min(max(qx, qy), 0.0)
    return outside + inside - radius


def sdf_4_arch_mark(x_vb: float, y_vb: float) -> float:
    best = 1e9
    # 5 vertical legs: (x, 15) -> (x, 27)
    if y_vb < ARCH_TOP_Y:
        dy = ARCH_TOP_Y - y_vb
    elif y_vb > ARCH_BOT_Y:
        dy = y_vb - ARCH_BOT_Y
    else:
        dy = 0.0
    for lx in ARCH_LEG_XS:
        d = math.hypot(x_vb - lx, dy)
        if d < best:
            best = d

    # 4 upper semicircular arcs centered at (cx, 15) with radius 10 (y <= 15)
    ay = y_vb - ARCH_TOP_Y
    for cx in ARCH_CENTER_XS:
        ax = x_vb - cx
        if ay <= 0.0:
            d = abs(math.hypot(ax, ay) - ARCH_RADIUS)
        else:
            # Nearest point on the upper semicircle is one of its endpoints (cx ± 10, 15)
            d = math.hypot(abs(ax) - ARCH_RADIUS, ay)
        if d < best:
            best = d
    return best


def png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def encode_rgba_png(size: int, rgba_bytes: bytes) -> bytes:
    raw = bytearray()
    stride = size * 4
    for y in range(size):
        raw.append(0)  # filter type 0 (None)
        raw.extend(rgba_bytes[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", size, size, 8, 6, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=9)
    return (
        b"\x89PNG\r\n\x1a\n"
        + png_chunk(b"IHDR", ihdr)
        + png_chunk(b"IDAT", idat)
        + png_chunk(b"IEND", b"")
    )


def render_icon(size: int, spec: dict[str, float]) -> bytes:
    half = size * 0.5
    inset = spec["inset_px"]
    badge_half = half - inset
    corner_r = size * 0.22
    border_px = spec["border_px"]

    inner_width = size * (1.0 - 2.0 * spec["pad_frac"])
    scale = inner_width / MARK_SPAN_X
    half_stroke_vb = spec["stroke_vb"] * 0.5
    # Visual vertical centering accounts for exact stroke bounds [5 - r, 27 + r]
    mark_mid_y = (ARCH_TOP_Y - ARCH_RADIUS + ARCH_BOT_Y) * 0.5  # 16.0

    # Precompute subsample offsets (4x4 regular grid inside [0, 1)^2)
    offsets = [(i + 0.5) / SUPERSAMPLE for i in range(SUPERSAMPLE)]
    inv_samples = 1.0 / (SUPERSAMPLE * SUPERSAMPLE)

    # Anti-aliasing half-feather width in px for crisp edges at subsample level
    aa_px = 0.35

    out = bytearray(size * size * 4)
    idx = 0
    for py in range(size):
        for px in range(size):
            acc_r = 0.0
            acc_g = 0.0
            acc_b = 0.0
            acc_a = 0.0
            for oy in offsets:
                sy = py + oy
                dy = sy - half
                y_vb = mark_mid_y + dy / scale
                for ox in offsets:
                    sx = px + ox
                    dx = sx - half
                    d_box = sdf_rounded_box(dx, dy, badge_half, badge_half, corner_r)
                    if d_box >= aa_px:
                        continue
                    badge_alpha = clamp01(0.5 - d_box / (2.0 * aa_px))

                    # Base fill (#0e1d18) with crisp inner border (#284239)
                    if d_box > -border_px - aa_px:
                        border_cov = clamp01((d_box + border_px + aa_px) / (2.0 * aa_px))
                        r = BG_COLOR[0] + (BORDER_COLOR[0] - BG_COLOR[0]) * border_cov
                        g = BG_COLOR[1] + (BORDER_COLOR[1] - BG_COLOR[1]) * border_cov
                        b = BG_COLOR[2] + (BORDER_COLOR[2] - BG_COLOR[2]) * border_cov
                    else:
                        r, g, b = BG_COLOR

                    # Foreground 4-arch gradient mark
                    x_vb = MARK_CENTER_X + dx / scale
                    d_mark_px = (sdf_4_arch_mark(x_vb, y_vb) - half_stroke_vb) * scale
                    if d_mark_px < aa_px:
                        mark_cov = clamp01(0.5 - d_mark_px / (2.0 * aa_px))
                        mr, mg, mb = sample_gradient(x_vb)
                        r = r + (mr - r) * mark_cov
                        g = g + (mg - g) * mark_cov
                        b = b + (mb - b) * mark_cov

                    # Premultiplied alpha accumulation
                    acc_r += r * badge_alpha
                    acc_g += g * badge_alpha
                    acc_b += b * badge_alpha
                    acc_a += badge_alpha

            alpha = acc_a * inv_samples
            if alpha > 0.0:
                inv_a = 1.0 / acc_a
                out[idx] = max(0, min(255, int(round(acc_r * inv_a))))
                out[idx + 1] = max(0, min(255, int(round(acc_g * inv_a))))
                out[idx + 2] = max(0, min(255, int(round(acc_b * inv_a))))
                out[idx + 3] = max(0, min(255, int(round(alpha * 255.0))))
            else:
                out[idx] = 0
                out[idx + 1] = 0
                out[idx + 2] = 0
                out[idx + 3] = 0
            idx += 4

    return encode_rgba_png(size, bytes(out))


def main() -> None:
    ICONS_DIR.mkdir(parents=True, exist_ok=True)
    for size, spec in ICON_SPECS.items():
        data = render_icon(size, spec)
        target = ICONS_DIR / f"icon{size}.png"
        target.write_bytes(data)
        print(f"wrote {target.relative_to(ROOT)} ({size}x{size}, {len(data)} bytes)")


if __name__ == "__main__":
    main()
