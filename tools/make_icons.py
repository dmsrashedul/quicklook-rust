#!/usr/bin/env python3
"""Original QuickLookRS app icon (v0.1.3 professional redesign).

Lens ring + iris + handle on an indigo->teal gradient rounded tile,
matching the in-app Brand category icon (src/lib.rs render_icon).
Bold geometry only: legible at 16px tray size, no thin eye outline.
Supersampled 8x per size, antialiased. Generates assets/app.ico
(16/24/32/48/64/128/256) + assets/app-256.png. Run once; build.rs
embeds the .ico via windres, installer.nsi uses it for Setup/uninstall.
"""
import math
import os
from PIL import Image, ImageDraw

ROOT = os.path.join(os.path.dirname(__file__), "..", "assets")
os.makedirs(ROOT, exist_ok=True)


def lerp(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))


def draw(size):
    ss = 8
    n = size * ss
    img = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    # Diagonal-ish vertical gradient tile, rounded corners.
    top, bottom = (79, 70, 229), (13, 148, 136)  # indigo -> teal
    tile = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    td = ImageDraw.Draw(tile)
    for y in range(n):
        td.line([(0, y), (n, y)], fill=lerp(top, bottom, y / n) + (255,))
    mask = Image.new("L", (n, n), 0)
    ImageDraw.Draw(mask).rounded_rectangle(
        [n * 0.015, n * 0.015, n * 0.985, n * 0.985], radius=n * 0.235, fill=255)
    img.paste(tile, (0, 0), mask)
    # Soft top highlight via overlay composite (Draw would replace alpha).
    overlay = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    ImageDraw.Draw(overlay).polygon(
        [(0, 0), (n, 0), (n, n * 0.20), (0, n * 0.40)],
        fill=(255, 255, 255, 26))
    img.alpha_composite(overlay)
    d = ImageDraw.Draw(img, "RGBA")
    # Handle first (ring overlaps its root).
    d.line([(n * 0.625, n * 0.625), (n * 0.815, n * 0.815)],
           fill=(255, 255, 255, 255), width=int(n * 0.115))
    for cx, cy in [(0.625, 0.625), (0.815, 0.815)]:
        r = n * 0.0575
        d.ellipse([n * cx - r, n * cy - r, n * cx + r, n * cy + r],
                  fill=(255, 255, 255, 255))
    # Lens ring.
    cx = cy = n * 0.455
    r = n * 0.235
    d.ellipse([cx - r, cy - r, cx + r, cy + r],
              outline=(255, 255, 255, 255), width=int(n * 0.105))
    # Iris + pupil + glint.
    ir = n * 0.105
    d.ellipse([cx - ir, cy - ir, cx + ir, cy + ir], fill=(255, 255, 255, 255))
    pr = n * 0.052
    d.ellipse([cx - pr, cy - pr, cx + pr, cy + pr], fill=(30, 27, 75, 255))
    gr = n * 0.020
    gx, gy = n * 0.425, n * 0.420
    d.ellipse([gx - gr, gy - gr, gx + gr, gy + gr], fill=(255, 255, 255, 230))
    # Hairline edge.
    d.rounded_rectangle([n * 0.015, n * 0.015, n * 0.985, n * 0.985],
                        radius=n * 0.235, outline=(255, 255, 255, 56),
                        width=max(1, int(n * 0.012)))
    # Clip everything to the tile.
    out = Image.new("RGBA", (n, n), (0, 0, 0, 0))
    out.paste(img, (0, 0), mask)
    return out.resize((size, size), Image.LANCZOS)


sizes = [16, 24, 32, 48, 64, 128, 256]
imgs = [draw(s) for s in sizes]
imgs[-1].save(os.path.join(ROOT, "app-256.png"))
imgs[-1].save(os.path.join(ROOT, "app.ico"), format="ICO",
              sizes=[(s, s) for s in sizes], append_images=imgs[:-1])
print("icon written", os.path.getsize(os.path.join(ROOT, "app.ico")))
