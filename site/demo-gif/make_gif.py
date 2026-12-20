"""Render frame.html's four frames and assemble site/assets/demo.gif (the README's demo).

    uv run --no-project --with playwright --with pillow python site/demo-gif/make_gif.py

Needs ffmpeg. Uses the installed Google Chrome; set AGENZ_GIF_BROWSER=chromium to use Playwright's own
Chromium (`playwright install chromium`).
"""

import io
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from PIL import Image
from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "assets" / "demo.gif"
FRAMES = 4
HOLD_MS = [1600, 1700, 1300, 2600]  # the last frame stays longest before the loop restarts
SCALE = 1.5


def main() -> int:
    shots = []
    with sync_playwright() as p:
        channel = os.environ.get("AGENZ_GIF_BROWSER", "chrome")
        browser = p.chromium.launch(channel=None if channel == "chromium" else channel)
        page = browser.new_page(viewport={"width": 1120, "height": 380}, device_scale_factor=SCALE)
        for f in range(FRAMES):
            page.goto((HERE / "frame.html").as_uri() + f"?f={f}")
            page.wait_for_load_state("networkidle")
            page.evaluate("document.fonts.ready")
            shots.append(Image.open(io.BytesIO(page.locator(".frame").screenshot())).convert("RGB"))
        browser.close()
    # ffmpeg's two-pass palette (palettegen, then paletteuse) keeps the colours exact.
    with tempfile.TemporaryDirectory() as tmp:
        listing = []
        for i, (shot, hold) in enumerate(zip(shots, HOLD_MS)):
            shot.save(f"{tmp}/{i}.png")
            listing += [f"file '{tmp}/{i}.png'", f"duration {hold / 1000}"]
        listing.append(f"file '{tmp}/{len(shots) - 1}.png'")  # the concat demuxer needs the last frame twice
        Path(f"{tmp}/frames.txt").write_text("\n".join(listing) + "\n")
        graph = "split[a][b];[a]palettegen=max_colors=128:stats_mode=full[p];[b][p]paletteuse=dither=none"
        subprocess.run(
            ["ffmpeg", "-loglevel", "error", "-y", "-f", "concat", "-safe", "0", "-i", f"{tmp}/frames.txt",
             "-filter_complex", graph, "-loop", "0", str(OUT)],
            check=True,
        )
    print(f"wrote {OUT} ({OUT.stat().st_size // 1024} KB, {shots[0].width}x{shots[0].height})")
    return 0


if __name__ == "__main__":
    sys.exit(main())
