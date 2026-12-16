#!/usr/bin/env python3
"""Stage only the public pages for Cloudflare Workers Static Assets."""
from pathlib import Path
import shutil

SITE = Path(__file__).resolve().parent
OUTPUT = SITE.parent / "target" / "pathweft-web"
FILES = (
    "index.html", "home.css", "palettes.css", "fonts.css", "home.js",
    "privacy.html", "terms.html", "page.css", "page.js",
    "assets/pathweft-light.svg", "assets/pathweft-dark.svg",
    "assets/interlace-light-16.png", "assets/interlace-light-32.png",
    "assets/interlace-dark-16.png", "assets/interlace-dark-32.png",
    "assets/lake.webp", "assets/lake-tall.webp",
    "assets/lake-aurora.webp", "assets/lake-aurora-tall.webp",
    "assets/fonts/dm-sans.woff2", "assets/fonts/dm-sans.txt",
    "assets/fonts/newsreader-italic.woff2", "assets/fonts/newsreader.txt",
    "assets/fonts/ibm-plex-mono.woff2", "assets/fonts/ibm-plex-mono.txt",
)


def build():
    # Rebuild from scratch so stale files cannot be uploaded with the site.
    if OUTPUT.exists():
        shutil.rmtree(OUTPUT)
    (OUTPUT / "assets" / "fonts").mkdir(parents=True)
    for name in FILES:
        shutil.copyfile(SITE / name, OUTPUT / name)
    shutil.copyfile(SITE.parent / "LICENSE", OUTPUT / "LICENSE")

    print(f"Staged {len(FILES) + 1} files in {OUTPUT}")


if __name__ == "__main__":
    build()
