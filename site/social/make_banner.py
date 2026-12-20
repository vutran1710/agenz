"""Render banner.html to site/assets/social.png, the image link previews show (og:image).

    uv run --no-project --with playwright python site/social/make_banner.py

Uses the installed Google Chrome; set AGENZ_GIF_BROWSER=chromium to use Playwright's own Chromium.
"""

import os
import sys
from pathlib import Path

from playwright.sync_api import sync_playwright

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "assets" / "social.png"


def main() -> int:
    with sync_playwright() as p:
        channel = os.environ.get("AGENZ_GIF_BROWSER", "chrome")
        browser = p.chromium.launch(channel=None if channel == "chromium" else channel)
        page = browser.new_page(viewport={"width": 1200, "height": 630}, device_scale_factor=2)
        page.goto((HERE / "banner.html").as_uri())
        page.wait_for_load_state("networkidle")
        page.evaluate("document.fonts.ready")
        page.frames[1].evaluate("document.fonts.ready")
        page.locator(".banner").screenshot(path=str(OUT))
        browser.close()
    print(f"wrote {OUT} ({OUT.stat().st_size // 1024} KB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
