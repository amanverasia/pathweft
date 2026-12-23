#!/usr/bin/env python3
"""Stage only the public pages for Cloudflare Workers Static Assets."""
from pathlib import Path
import shutil

SITE = Path(__file__).resolve().parent
OUTPUT = SITE.parent / "target" / "pathweft-web"
FILES = (
    "index.html", "home.css", "palettes.css", "home.js",
    "privacy.html", "terms.html", "page.css", "page.js",
    # Invite links: served as /i with no redirect, its headers, and the App Link fingerprints.
    "i.html", "_headers", ".well-known/assetlinks.json",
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
        (OUTPUT / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(SITE / name, OUTPUT / name)
    shutil.copyfile(SITE.parent / "LICENSE", OUTPUT / "LICENSE")

    # The private design gallery shares fonts.css, with one face per line.
    faces = (SITE / "fonts.css").read_text(encoding="utf-8").splitlines()
    with (OUTPUT / "fonts.css").open("w", encoding="utf-8") as out:
        for font in FILES:
            if font.endswith(".woff2"):
                face, = (line for line in faces if f"url({font})" in line)
                print(face, file=out)
    print(f"Staged {len(FILES) + 2} files in {OUTPUT}")


if __name__ == "__main__":
    build()
