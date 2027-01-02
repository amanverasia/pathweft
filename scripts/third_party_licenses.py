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
            # iroh trial (D-98), step 2: expressions from its new packages,
            # each read and chosen under a permissive alternative. Since
            # step 3 they are linked into the app (pathweft-android).
            "Apache-2.0": "Apache-2.0",
            "Apache-2.0 OR BSL-1.0": "Apache-2.0",
            "BSD-3-Clause OR MIT OR Apache-2.0": "MIT",
            "CC0-1.0 OR Apache-2.0 OR Apache-2.0 WITH LLVM-exception": "Apache-2.0",
            "Apache-2.0 / MIT": "MIT",  # fnv 1.0.7 (step 3, C7)
            "MIT OR Apache-2.0 OR Zlib": "MIT",
            "Unicode-3.0": "Unicode-3.0",
            "Zlib": "Zlib",
            "Zlib OR Apache-2.0 OR MIT": "MIT",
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
# E-133: what com.google.android.play:app-update adds, directly (the Gradle line) and pulled in from its POMs.
# Their notices are the Play Core SDK terms and the Android SDK licence, not an open-source licence.
PLAY_JAVA = {
    "com.google.android.play:app-update:2.1.0": (
        "Google Play In-App Updates Library 2.1.0",
        "Play Core Software Development Kit Terms of Service AND Android Software Development Kit License",
        ["play-core-sdk-terms.txt", "android-sdk-license.txt"]),
    "com.google.android.play:core-common:2.0.3": (
        "Google Play Core Common Library 2.0.3",
        "Play Core Software Development Kit Terms of Service",
        ["play-core-sdk-terms.txt"]),
    "com.google.android.gms:play-services-basement:18.1.0": (
        "Google Play Services Basement 18.1.0",
        "Android Software Development Kit License",
        ["android-sdk-license.txt"]),
    "com.google.android.gms:play-services-tasks:18.0.2": (
        "Google Play Services Tasks 18.0.2",
        "Android Software Development Kit License",
        ["android-sdk-license.txt"]),
}
# Apache-2.0 libraries Gradle resolves from the Play update library's POMs (all use the Apache text at the end).
PLAY_ANDROIDX = (
    "AndroidX libraries pulled in by Google Play In-App Updates 2.1.0",
    "Copyright (c) 2005-2011, The Android Open Source Project\n\n"
    "annotation 1.1.0, arch.core core-common 2.0.0, arch.core core-runtime 2.0.0, "
    "asynclayoutinflater 1.0.0, collection 1.0.0, coordinatorlayout 1.0.0, core 1.2.0, "
    "cursoradapter 1.0.0, customview 1.0.0, documentfile 1.0.0, drawerlayout 1.0.0, fragment 1.0.0, "
    "interpolator 1.0.0, legacy-support-core-ui 1.0.0, legacy-support-core-utils 1.0.0, "
    "lifecycle-common 2.0.0, lifecycle-livedata 2.0.0, lifecycle-livedata-core 2.0.0, lifecycle-runtime 2.0.0, "
    "lifecycle-viewmodel 2.0.0, loader 1.0.0, localbroadcastmanager 1.0.0, print 1.0.0, "
    "slidingpanelayout 1.0.0, swiperefreshlayout 1.0.0, versionedparcelable 1.1.0, viewpager 1.0.0")
# E-142: AndroidX WebKit (PROXY_OVERRIDE), Apache-2.0, with the libraries its POMs pull in.
WEBKIT_ANDROIDX = (
    "AndroidX WebKit 1.18.0",
    "Copyright (c) 2005-2011, The Android Open Source Project\n\n"
    "androidx.webkit:webkit:1.18.0, androidx.annotation:annotation 1.8.1, "
    "androidx.annotation:annotation-experimental 1.3.0, androidx.core:core 1.2.0, org.jspecify:jspecify 1.0.0")



# Crates whose package holds no licence file (step 3, section 7): the MIT
# text as a file here, named with the version so an update stops the script.
# Sources: iroh* 1.7.0 LICENSE-MIT at n0-computer/iroh 21eba9a79aacee3542db5ca2e820c8414e36f26f;
# netwatch 0.20.3 at n0-computer/net-tools 900a2e64d244f21bbf0dfd610506d511fae5a45a;
# jni 0.22.5 at jni-rs/jni-rs f396f5a9d21583e62df38d78bb66b705167bdde3;
# ndk-context 0.1.1 at rust-windowing/android-ndk-rs 10f2ba388fca20f7349996ebae26ccda7a6fda5c;
# dlopen2 0.8.2 LICENSE at OpenByteDev/dlopen2 cc80e4a0a90d499b677fdf7743699b4b3a43a989;
# rustls-platform-verifier-android 0.2.0: LICENSE-MIT inside rustls-platform-verifier 0.7.1.
MANUAL_TEXTS = {
    ("iroh", "1.7.0"): "iroh-1.7.0-MIT.txt",
    ("iroh-base", "1.7.0"): "iroh-1.7.0-MIT.txt",
    ("iroh-dns", "1.7.0"): "iroh-1.7.0-MIT.txt",
    ("iroh-relay", "1.7.0"): "iroh-1.7.0-MIT.txt",
    ("netwatch", "0.20.3"): "netwatch-0.20.3-MIT.txt",
    ("jni", "0.22.5"): "jni-0.22.5-MIT.txt",
    ("ndk-context", "0.1.1"): "ndk-context-0.1.1-MIT.txt",
    ("dlopen2", "0.8.2"): "dlopen2-0.8.2-MIT.txt",
    ("rustls-platform-verifier-android", "0.2.0"): "rustls-platform-verifier-android-0.2.0-MIT.txt",
}
LICENCE_TEXTS = Path(__file__).resolve().parent / "licence_texts"
# Second notices printed after a crate's main licence text (step 3, section
# 7.4): BSD-3 parts (Tailscale in iroh/iroh-relay) and third-party bundles.
SECOND_NOTICES = {
    "iroh": ["LICENSE-BSD3"],
    "iroh-relay": ["LICENSE-BSD3"],
    "atomic-waker": ["LICENSE-THIRD-PARTY"],
    "futures-lite": ["LICENSE-THIRD-PARTY"],
    "parking": ["LICENSE-THIRD-PARTY"],
}
SECOND_NOTICE_RE = re.compile(r"LICEN[CS]E.*(BSD|THIRD)|NOTICE.*")
# (name, version, file) reviewed and deliberately not printed, with the
# reason in a comment beside the entry.
REVIEWED_EXCEPTIONS = {
    # adler2's whole 0BSD alternative text; the crate is used under MIT,
    # whose text is printed. Not a notice for parts of other code.
    ("adler2", "2.0.1", "LICENSE-0BSD"),
    # BSD is an alternative in both expressions, not a notice for parts:
    # num_enum is BSD-3-Clause OR MIT OR Apache-2.0 and zerocopy is
    # BSD-2-Clause OR Apache-2.0 OR MIT; both are used under MIT, whose
    # text is printed (review finding 3).
    ("num_enum", "0.7.6", "LICENSE-BSD"),
    ("zerocopy", "0.8.66", "LICENSE-BSD"),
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


def licence_file(package, chosen="MIT"):
    folder = Path(package["manifest_path"]).parent
    names = sorted(path.name for path in folder.iterdir())
    patterns = [r"LICENSE-MIT0?(\.\w+)?", r"LICENSE(\.\w+)?", r"COPYRIGHT.*"]
    if chosen == "Apache-2.0":
        # ryu's LICENSE-APACHE and blake3's LICENSE_A2 (step 3, section 7.2).
        patterns += [r"LICENSE-APACHE", r"LICENSE_A2"]
    for pattern in patterns:
        for name in names:
            if re.fullmatch(pattern, name):
                return folder / name
    manual = MANUAL_TEXTS.get((package["name"], package["version"]))
    if manual is not None:
        path = LICENCE_TEXTS / manual
        if path.is_file():
            return path
        raise SystemExit(f"{path} (the {package['name']} text in MANUAL_TEXTS) is missing")
    raise SystemExit(f"{package['name']} {package['version']} has no licence file; "
                     "find its notice and add it by hand (a table in MANUAL_TEXTS)")


def second_notices(package, by_name):
    """Texts printed after the main licence, and the files they came from."""
    folder = Path(package["manifest_path"]).parent
    texts, printed = [], set()
    for name in SECOND_NOTICES.get(package["name"], []):
        path = folder / name
        if not path.is_file():
            raise SystemExit(f"{package['name']} {package['version']}: listed second notice {name} is missing")
        texts.append(path.read_text())
        printed.add(name)
    if package["name"] == "netwatch":
        # netwatch mentions Tailscale in its source but ships no BSD notice:
        # print iroh's Tailscale notice for it too (section 7.4).
        iroh = by_name.get("iroh")
        if iroh is None:
            raise SystemExit("netwatch needs iroh's Tailscale notice, but iroh is not among the crates")
        texts.append((Path(iroh["manifest_path"]).parent / "LICENSE-BSD3").read_text())
        printed.add("LICENSE-BSD3")
    return texts, printed


def check_second_notices(package, printed):
    """Stop when a crate folder holds a second notice this script did not print."""
    folder = Path(package["manifest_path"]).parent
    for entry in folder.iterdir():
        key = (package["name"], package["version"], entry.name)
        if SECOND_NOTICE_RE.search(entry.name) and entry.name not in printed and key not in REVIEWED_EXCEPTIONS:
            raise SystemExit(f"{package['name']} {package['version']}: unprinted second notice {entry.name}; "
                             "read it, print it (SECOND_NOTICES) or add a reviewed exception")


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
    packages = linked_crates() + standard_library_crates(sysroot)
    by_name = {package["name"]: package for package in packages}
    for package in packages:
        licence = ACCEPTED.get(package["license"])
        if licence is None:
            raise SystemExit(f"{package['name']}: check the licence {package['license']!r} before shipping it")
        extras, printed = second_notices(package, by_name)
        check_second_notices(package, printed)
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
            text = licence_file(package, licence).read_text()
            if extras:
                text = text.rstrip() + "\n\n" + "\n\n".join(extra.rstrip() for extra in extras)
                if licence == "MIT" and printed & {"LICENSE-BSD3", "LICENSE-BSD"}:
                    licence = "MIT AND BSD-3-Clause"
            yield f"{package['name']} {package['version']}", licence, text
        if package["name"] == "libsodium-sys-stable":
            with tarfile.open(Path(package["manifest_path"]).parent / "LATEST.tar.gz") as archive:
                text = archive.extractfile("libsodium-stable/LICENSE").read().decode()
            yield "libsodium", "ISC", re.sub(r"^ ?[/*]+ ?/?", "", text, flags=re.M)
    yield from runtime(sysroot)
    libraries = set(re.findall(r'^\s*implementation\("([^"]+)"\)', GRADLE.read_text(), re.M))
    expected = (JAVA.keys() | {"com.google.android.play:app-update:2.1.0",
                               "androidx.webkit:webkit:1.18.0"}) - {None}
    if libraries != expected:
        raise SystemExit(f"{GRADLE.relative_to(ROOT)} has other libraries than JAVA, PLAY_JAVA and WEBKIT_ANDROIDX "
                         f"in this script: {sorted(libraries)}")
    for name, notice in JAVA.values():
        yield name, "Apache-2.0", f"{notice}\n\n{AT_THE_END}"
    for name, licence, files in PLAY_JAVA.values():
        yield name, licence, "\n\n".join((LICENCE_TEXTS / file).read_text().strip() for file in files)
    yield WEBKIT_ANDROIDX[0], "Apache-2.0", f"{WEBKIT_ANDROIDX[1]}\n\n{AT_THE_END}"
    yield PLAY_ANDROIDX[0], "Apache-2.0", f"{PLAY_ANDROIDX[1]}\n\n{AT_THE_END}"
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
