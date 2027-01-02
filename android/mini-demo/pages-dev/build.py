#!/usr/bin/env python3
"""Minify readable pages from pages-dev/ into the app's pages/ folder.

Strips comments and unnecessary whitespace, checks the gzipped size limits and
writes pages-dev/sim-pages.js for the desktop simulator.
"""
import gzip
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
OUT = HERE.parent / "src" / "main" / "assets" / "pages"
PAGES = {
    "chess.html": 6144,
    "poll.html": 2048,
    "hello.html": 2048,
    "tictac.html": 2048,
    "draw.html": 3072,
    "quiz.html": 3072,
    "bill.html": 4096,
    "board.html": 6144,
    "trek.html": 6144,
    "dots.html": 6144,
}


def strip_css(css: str) -> str:
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    css = re.sub(r"\s+", " ", css)
    css = re.sub(r"\s*([{}:;,>])\s*", r"\1", css)
    css = css.replace(";}", "}")
    return css.strip()


def strip_js(js: str) -> str:
    pieces = []
    code = []

    def flush():
        if code:
            pieces.append(("c", "".join(code)))
            code.clear()

    i = 0
    n = len(js)
    while i < n:
        c = js[i]
        if c in "'\"`":
            flush()
            q = c
            buf = [c]
            i += 1
            while i < n:
                ch = js[i]
                buf.append(ch)
                i += 1
                if ch == "\\" and i < n:
                    buf.append(js[i])
                    i += 1
                    continue
                if ch == q:
                    break
            pieces.append(("s", "".join(buf)))
            continue
        if c == "/" and i + 1 < n and js[i + 1] == "/":
            i += 2
            while i < n and js[i] not in "\r\n":
                i += 1
            code.append(" ")
            continue
        if c == "/" and i + 1 < n and js[i + 1] == "*":
            i += 2
            while i + 1 < n and not (js[i] == "*" and js[i + 1] == "/"):
                i += 1
            i += 2
            code.append(" ")
            continue
        code.append(c)
        i += 1
    flush()

    def min_code(text: str) -> str:
        text = re.sub(r"\s+", " ", text)
        text = re.sub(r"\s*(&&|\|\||=>)\s*", r"\1", text)
        text = re.sub(r"\s*([{}()\[\];,:<>=!&|?*])\s*", r"\1", text)
        text = re.sub(r"(?<!\+)\s*\+\s*(?!\+)", "+", text)
        return text.strip()

    return "".join(min_code(v) if t == "c" else v for t, v in pieces)


def strip_html(html: str) -> str:
    html = re.sub(r"<!--.*?-->", "", html, flags=re.S)
    parts = re.split(r"(<(?:style|script)\b[^>]*>)(.*?)(</(?:style|script)>)", html, flags=re.S | re.I)
    out = []
    for i, part in enumerate(parts):
        if i % 4 == 0:
            part = re.sub(r"\s+", " ", part).strip()
            part = re.sub(r">\s+<", "><", part)
            out.append(part)
        elif i % 4 == 1:
            out.append(part)
        elif i % 4 == 2:
            tag = parts[i - 1].lower()
            out.append(strip_css(part) if tag.startswith("<style") else strip_js(part))
        else:
            out.append(part)
    return "".join(out).strip()


def main() -> int:
    OUT.mkdir(parents=True, exist_ok=True)
    built = {}
    ok = True
    for name, limit in PAGES.items():
        src = (HERE / name).read_text(encoding="utf-8")
        mini = strip_html(src)
        if not mini.startswith("<!doctype html>"):
            mini = "<!doctype html>" + mini if not mini.lower().startswith("<!doctype") else mini
        if not mini.endswith("\n"):
            mini += "\n"
        raw = mini.encode("utf-8")
        gz = len(gzip.compress(raw, 9))
        built[name] = mini
        (OUT / name).write_bytes(raw)
        status = "ok" if gz <= limit else "OVER"
        if gz > limit:
            ok = False
        print(f"{name}: raw={len(raw)} gz={gz} limit={limit} {status}")
    sim = "window.SIM_PAGES=" + json.dumps({k[:-5]: v for k, v in built.items()}, ensure_ascii=False) + ";\n"
    (HERE / "sim-pages.js").write_text(sim, encoding="utf-8")
    print(f"sim-pages.js: {len(sim.encode('utf-8'))} bytes (dev only)")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
