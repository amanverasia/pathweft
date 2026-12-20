#!/usr/bin/env python3
"""Write the licence notices of all software compiled into the Android app.

Run it after a dependency, Rust or the NDK changes. `--check` changes nothing and fails when the saved notices are out
of date. A crate whose licence is not in ACCEPTED stops the script: read that licence first, then add it.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import tarfile
import tempfile
import tomllib

from build_android import ABIS, NDK_VERSION

ROOT = Path(__file__).resolve().parent.parent
OUTPUT = ROOT / "android/app/src/main/assets/licenses.txt"
TARGETS = list(ABIS.values())
# A crate's licence expression, and the licence Pathweft uses it under.
ACCEPTED = {"CC0-1.0 OR MIT-0 OR Apache-2.0": "MIT-0",
            "BSD-3-Clause": "BSD-3-Clause",
            "Apache-2.0 AND ISC": "Apache-2.0 AND ISC",
            "ISC": "ISC",
            "CDLA-Permissive-2.0": "CDLA-Permissive-2.0",
            **dict.fromkeys(["MIT", "Unlicense OR MIT", "MIT OR Apache-2.0", "Apache-2.0 OR MIT", "MIT/Apache-2.0",
                             "Apache-2.0/MIT", "0BSD OR MIT OR Apache-2.0", "MIT OR Zlib OR Apache-2.0",
                             "Apache-2.0 OR ISC OR MIT", "BSD-2-Clause OR Apache-2.0 OR MIT"], "MIT")}
# Whose code is in the Rust source tree, as its copyright page says, and the licence of that code.
RUST_TREE = {"The Rust Project Developers (see https://thanks.rust-lang.org)": "MIT", "2014 Alex Crichton": "MIT",
             "2019 The Crossbeam Project Developers": "MIT", "1991-2024 Unicode, Inc": "Unicode-3.0",
             "2003-2019 University of Illinois at Urbana-Champaign": "LLVM",
             "2016 The Fuchsia Authors": "not on Android"}
GRADLE = ROOT / "android/app/build.gradle.kts"
# The font of the Network screen: the file in res/font is the website's DM Sans, converted from woff2 to ttf.
FONT_NOTICE = ROOT / "website/assets/fonts/dm-sans.txt"
AT_THE_END = "The text of the Apache licence is at the end."
# The libraries Gradle adds, as GRADLE names them. The Kotlin library comes with every Kotlin app.
JAVA = {
    None: ("Kotlin standard library and JetBrains annotations",
           "Copyright 2010-2026 JetBrains s.r.o. and Kotlin Programming Language contributors"),
    "com.google.zxing:core:3.5.4": (
        "ZXing core 3.5.4",
        "Copyright ZXing authors\n\nIt contains parts of Barcode4J:\nCopyright 2002-2010 Jeremias Märki\n"
        "Copyright 2005-2006 Dietmar Bürkle\nPortions of this software were contributed under section 5 of the\n"
        "Apache License. Contributors are listed under:\nhttp://barcode4j.sourceforge.net/contributors.html"),
}


def output(*command):
    return subprocess.check_output(command, cwd=ROOT, text=True)


def linked_crates():
    """Every crate compiled into the native library. Build tools and macros run only on the build computer."""
    found = {}
    for target in TARGETS:
        data = json.loads(output("cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target))
        packages = {package["id"]: package for package in data["packages"]}
        nodes = {node["id"]: node["deps"] for node in data["resolve"]["nodes"]}
        waiting = [key for key, package in packages.items() if package["name"] == "pathweft-android"]
        seen = set()
        while waiting:
            key = waiting.pop()
            if key in seen or any("proc-macro" in part["kind"] for part in packages[key]["targets"]):
                continue
            seen.add(key)
            waiting += [dep["pkg"] for dep in nodes[key] if any(kind["kind"] is None for kind in dep["dep_kinds"])]
        found.update({key: packages[key] for key in seen if packages[key]["source"]})
    return sorted(found.values(), key=lambda package: (package["name"], package["version"]))


def licence_file(package):
    folder = Path(package["manifest_path"]).parent
    names = sorted(path.name for path in folder.iterdir())
    for pattern in [r"LICENSE-MIT0?(\.\w+)?", r"LICENSE(\.\w+)?", r"COPYRIGHT.*"]:
        for name in names:
            if re.fullmatch(pattern, name):
                return folder / name
    raise SystemExit(f"{package['name']} has no licence file; find its notice and add it by hand")


def standard_library_crates(sysroot):
    """The crates from crates.io inside the standard library on Android. Its copyright page does not name all of them."""
    libraries = sysroot / "lib/rustlib"
    lock = libraries / "src/rust/library/Cargo.lock"
    if not lock.is_file() or not all((libraries / target / "lib").is_dir() for target in TARGETS):
        raise SystemExit("These parts of Rust are missing. Install them once with:\n  rustup component add rust-src\n"
                         f"  rustup target add {' '.join(TARGETS)}")
    packages = {package["name"]: package for package in tomllib.loads(lock.read_text())["package"]}
    built = {path.name.rsplit("-", 1)[0].removeprefix("lib")
             for target in TARGETS for path in (libraries / target / "lib").glob("lib*.rlib")}
    waiting, found = ["std"], {}
    while waiting:
        name = waiting.pop()
        if name in found or name.replace("-", "_") not in built:
            continue
        found[name] = packages[name]["version"]
        waiting += [dependency.split()[0] for dependency in packages[name].get("dependencies", [])]
    crates = {name: version for name, version in found.items() if "source" in packages[name]}
    with tempfile.TemporaryDirectory() as folder:
        # Cargo downloads exactly these versions, with their licence files.
        (Path(folder) / "lib.rs").touch()
        manifest = Path(folder) / "Cargo.toml"
        manifest.write_text('[package]\nname = "notices"\nversion = "0.0.0"\n[lib]\npath = "lib.rs"\n[dependencies]\n' +
                            "".join(f'{name} = "={version}"\n' for name, version in sorted(crates.items())))
        data = json.loads(output("cargo", "metadata", "--quiet", "--format-version", "1", "--manifest-path", str(manifest)))
    packages = [package for package in data["packages"] if crates.get(package["name"]) == package["version"]]
    assert len(packages) == len(crates), f"Cargo did not find all of {crates}"
    return sorted(packages, key=lambda package: package["name"])


def runtime(sysroot):
    """The other parts of the Rust standard library, and what the NDK links into every native library."""
    documents = sysroot / "share/doc/rust"
    page = (documents / "COPYRIGHT-library.html").read_text()
    tree = page[page.index("In-tree files</h2>"):page.index("Out-of-tree dependencies</h2>")]
    if set(re.findall(r"<b>Copyright:</b> (.*?)</p>", tree)) != RUST_TREE.keys():
        raise SystemExit("The Rust source tree has other authors than RUST_TREE in this script. Read its COPYRIGHT-library.html")

    def licence(name):
        return (documents / f"licenses/{name}.txt").read_text()

    def holders(kind):
        return "\n".join(f"Copyright (c) {holder}" for holder, licence in RUST_TREE.items() if licence == kind)

    version = output("rustc", "--version").split()[1]
    yield f"Rust standard library {version}", "MIT", (
        holders("MIT") + "\n\n" + re.sub(r"\A.*?(?=Permission is)", "", licence("MIT"), flags=re.S))
    yield f"Unicode data in the Rust standard library {version}", "Unicode-3.0", licence("Unicode-3.0")
    yield (f"LLVM compiler-rt in the Rust standard library {version}, LLVM libunwind and compiler-rt in the Android NDK "
           f"{NDK_VERSION}"), "Apache-2.0 WITH LLVM-exception", f"{holders('LLVM')}\n\n{licence('LLVM-exception')}\n{AT_THE_END}"
    yield f"Start and end code (crtbegin, crtend) of the Android NDK {NDK_VERSION}", "BSD-2-Clause", (
        "Copyright (C) 2012-2015 The Android Open Source Project\nAll rights reserved.\n\n" +
        re.sub(r"\A.*?(?=Redistribution and use)", "", licence("BSD-2-Clause"), flags=re.S))


def components():
    sysroot = Path(output("rustc", "--print", "sysroot").strip())
    for package in linked_crates() + standard_library_crates(sysroot):
        licence = ACCEPTED.get(package["license"])
        if licence is None:
            raise SystemExit(f"{package['name']}: check the licence {package['license']!r} before shipping it")
        if package["name"] == "ring":
            crate_root = Path(package["manifest_path"]).parent
            notice = "\n\n".join((crate_root / rel).read_text().strip() for rel in (
                "LICENSE",
                "LICENSE-other-bits",
                "LICENSE-BoringSSL",
                "src/polyfill/once_cell/LICENSE-MIT",
            ))
            yield f"{package['name']} {package['version']}", licence, notice
        else:
            yield f"{package['name']} {package['version']}", licence, licence_file(package).read_text()
        if package["name"] == "libsodium-sys-stable":
            with tarfile.open(Path(package["manifest_path"]).parent / "LATEST.tar.gz") as archive:
                text = archive.extractfile("libsodium-stable/LICENSE").read().decode()
            yield "libsodium", "ISC", re.sub(r"^ ?[/*]+ ?/?", "", text, flags=re.M)
    yield from runtime(sysroot)
    libraries = set(re.findall(r'^\s*implementation\("([^"]+)"\)', GRADLE.read_text(), re.M))
    if libraries != JAVA.keys() - {None}:
        raise SystemExit(f"{GRADLE.relative_to(ROOT)} has other libraries than JAVA in this script: {sorted(libraries)}")
    for name, notice in JAVA.values():
        yield name, "Apache-2.0", f"{notice}\n\n{AT_THE_END}"
    yield "DM Sans font", "OFL-1.1", FONT_NOTICE.read_text()
    yield "Apache License 2.0", "Apache-2.0", (sysroot / "share/doc/rust/licenses/Apache-2.0.txt").read_text()


def notices():
    """One section per licence text. Crates that share a text share its section."""
    sections = {}
    for name, licence, text in components():
        text = "\n".join(line.rstrip() for line in text.strip().splitlines())
        names = sections.setdefault((licence, " ".join(text.split())), (text, []))[1]
        if name not in names:
            names.append(name)
    line = "\n\n" + "-" * 60 + "\n\n"
    intro = ("Pathweft is an Estudely project, licensed under the Apache License 2.0.\n\n"
             "It contains the software below, written by other people. Thank you to all of them.")
    return line.join([intro, *(f"{', '.join(names)}\nLicence: {licence}\n\n{text}"
                               for (licence, _), (text, names) in sections.items())]) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--check", action="store_true", help="compare only")
    arguments = parser.parse_args()
    text = notices()
    if arguments.check:
        if not OUTPUT.is_file() or OUTPUT.read_text() != text:
            raise SystemExit(f"{OUTPUT.relative_to(ROOT)} is out of date: run python3 scripts/third_party_licenses.py")
    else:
        OUTPUT.parent.mkdir(parents=True, exist_ok=True)
        OUTPUT.write_text(text)
        print(OUTPUT.relative_to(ROOT), len(text.encode()), "bytes")
