#!/usr/bin/env python3
"""Copy the terms of use and the privacy policy from the website into the app, where they can be read without internet.

Run it after a change to website/terms.html or website/privacy.html. `--check` only says whether the app's copies are up
to date; a release build does that (scripts/build_android.py --release).
"""
import argparse
from html import escape
from html.parser import HTMLParser
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
ASSETS = ROOT / "android/app/src/main/assets"
SITE = "https://pathweft.com/"
PAGES = {"terms": "terms.html", "privacy": "privacy.html"}
# What Android's Html.fromHtml shows: our tag, and what to write for its start and its end.
TAGS = {"h1": ("<h2>", "</h2>\n"), "h2": ("<h4>", "</h4>\n"), "p": ("<p>", "</p>\n"), "ul": ("<ul>\n", "</ul>\n"),
        "li": ("<li>", "</li>\n"), "dt": ("<p><b>", "</b><br>"), "dd": ("", "</p>\n"), "b": ("<b>", "</b>"),
        "br": ("<br>", ""), "dl": ("", ""), "section": ("", ""), "em": ("", ""), "main": ("", "")}


class Page(HTMLParser):
    """The text of <main>, with only the tags above and links."""

    def __init__(self):
        super().__init__()
        self.inside, self.out = False, []

    def handle_starttag(self, tag, attrs):
        if tag == "main":
            self.inside = True
        if not self.inside:
            return
        if tag == "a":
            target = dict(attrs)["href"]
            if ":" not in target:
                target = SITE + target.removesuffix(".html")
            self.out.append(f'<a href="{escape(target)}">')
        elif tag in TAGS:
            self.out.append(TAGS[tag][0])
        else:
            raise SystemExit(f"<{tag}> is new in the text; add it to TAGS in {Path(__file__).name}")

    def handle_endtag(self, tag):
        if not self.inside:
            return
        self.out.append("</a>" if tag == "a" else TAGS[tag][1])
        self.inside = tag != "main"

    def handle_data(self, data):
        # Line breaks and indents between the tags mean nothing.
        if self.inside and data.strip():
            self.out.append(escape(" ".join(data.split("\n")) if "\n" in data else data, quote=False))


def text_of(page):
    parser = Page()
    parser.feed((ROOT / "website" / page).read_text(encoding="utf-8"))
    return f"<!-- Written by scripts/app_texts.py from website/{page}. -->\n" + "".join(parser.out)


if __name__ == "__main__":
    options = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    options.add_argument("--check", action="store_true")
    check = options.parse_args().check
    for name, page in PAGES.items():
        target, text = ASSETS / f"{name}.html", text_of(page)
        if not check:
            target.write_text(text, encoding="utf-8")
        elif not target.is_file() or target.read_text(encoding="utf-8") != text:
            raise SystemExit(f"{target.relative_to(ROOT)} differs from website/{page}: run scripts/app_texts.py")
