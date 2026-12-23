#!/usr/bin/env python3
"""Build Rust libraries and an Android debug APK (arm64 phone by default), and the files of a release."""
import argparse
import os
from pathlib import Path
import platform
import re
import shutil
import subprocess
import sys
import zipfile

ROOT = Path(__file__).resolve().parent.parent
NDK_VERSION = "28.2.13676358"
ABIS = {"arm64-v8a": "aarch64-linux-android", "x86_64": "x86_64-linux-android"}
# delivery check (D-94)
CHECK_APP_KEY_FILE = Path.home() / ".local/share/pathweft-checks/app-key.txt"


def check_app_key_args(release=False, no_delivery_check=False, key_file=CHECK_APP_KEY_FILE):
    """delivery check (D-94): Gradle property for the app key file, or fail a release if missing."""
    if no_delivery_check:
        return []
    key_file = Path(key_file)
    if key_file.is_file():
        return [f"-PpathweftCheckAppKeyFile={key_file}"]
    if release:
        raise SystemExit(
            f"A release build requires the delivery check app key at {key_file}. "
            "Put the 32-hex key there or pass --no-delivery-check to build without it."
        )
    return []


def source_folders(target):
    """The folders of this computer that Rust writes into panic messages, and what a release says instead. They hold the
    user's name. If two fit, Rust takes the last one."""
    def rustc(*options):
        return subprocess.check_output(["rustc", *options], cwd=ROOT, text=True)
    commit = re.search(r"^commit-hash: (\w+)$", rustc("--version", "--verbose"), re.M).group(1)
    cargo = os.environ.get("CARGO_HOME", Path.home() / ".cargo")
    return {str(ROOT): "/pathweft", str(target): "/target", str(cargo): "/cargo",
            str(Path(rustc("--print", "sysroot").strip()) / "lib/rustlib/src/rust"): f"/rustc/{commit}"}


def traces(path, folders=()):
    """What a release file tells about the computer it was built on: these folders, or any home folder."""
    found = set()
    with zipfile.ZipFile(path) as archive:
        for name in archive.namelist():
            data = archive.read(name)
            found |= {f"{name}: {word}" for word in ["/home/", "/Users/", *folders]
                      if any(word.encode(code) in data for code in ["utf-8", "utf-16-le"])}
    return sorted(found)


def build(sdk, gradle, abis, release=False, no_delivery_check=False):
    # delivery check (D-94): fail fast on missing release key before building Rust.
    key_args = check_app_key_args(release=release, no_delivery_check=no_delivery_check)
    if release:
        if "CARGO_TARGET_DIR" in os.environ:
            raise SystemExit("Unset CARGO_TARGET_DIR for a release. In a folder that several checkouts share, Cargo can "
                             "take a library that was built from another one")
        for script in ["third_party_licenses.py", "app_texts.py"]:
            subprocess.run([sys.executable, str(ROOT / "scripts" / script), "--check"], check=True)
    sdk = sdk.resolve()
    ndk = Path(os.environ.get("ANDROID_NDK_HOME", sdk / "ndk" / NDK_VERSION))
    host = "darwin-x86_64" if platform.system() == "Darwin" else "linux-x86_64"
    tools = ndk / "toolchains/llvm/prebuilt" / host / "bin"
    if not (tools / "llvm-ar").is_file():
        raise SystemExit(f"Install NDK {NDK_VERSION} in {sdk}, or set ANDROID_NDK_HOME")
    if release and f"Pkg.Revision = {NDK_VERSION}\n" not in (ndk / "source.properties").read_text() + "\n":
        raise SystemExit(f"A release needs NDK {NDK_VERSION}, which the licence notices name. {ndk} is another version")
    env = os.environ.copy()
    env["ANDROID_HOME"] = str(sdk)
    env["ANDROID_SDK_ROOT"] = str(sdk)
    # libsodium's Autoconf build reads unqualified AR/RANLIB. Target-specific
    # cc-rs variables alone let it fall back to Apple's archiver on macOS.
    env["AR"] = str(tools / "llvm-ar")
    env["RANLIB"] = str(tools / "llvm-ranlib")
    env["STRIP"] = str(tools / "llvm-strip")
    env["SODIUM_DISABLE_PIE"] = "1"
    env["PATH"] = str(tools) + os.pathsep + env["PATH"]
    env["RUSTFLAGS"] = (env.get("RUSTFLAGS", "") +
                        " -C link-arg=-Wl,-z,max-page-size=16384 -C link-arg=-Wl,--no-undefined").strip()
    target = Path(env.get("CARGO_TARGET_DIR", ROOT / "target"))
    if not target.is_absolute():
        target = ROOT / target
    folders = source_folders(target) if release else {}
    if release:
        # The build ID tells Google Play which symbols belong to a crash.
        env["RUSTFLAGS"] += " -C link-arg=-Wl,--build-id=sha1" + "".join(
            f" --remap-path-prefix={folder}={name}" for folder, name in folders.items())
    for abi in abis:
        triple = ABIS[abi]
        clang = tools / f"{triple}26-clang"
        key = triple.replace("-", "_")
        target_env = env.copy()
        target_env[f"CARGO_TARGET_{key.upper()}_LINKER"] = str(clang)
        target_env[f"CC_{key}"] = str(clang)
        target_env[f"AR_{key}"] = str(tools / "llvm-ar")
        target_env[f"RANLIB_{key}"] = str(tools / "llvm-ranlib")
        subprocess.run(["cargo", "build", "--locked", "--release", "-p", "pathweft-android",
                        "--target", triple], cwd=ROOT, env=target_env, check=True)
        library = target / triple / "release/libpathweft_android.so"
        symbols = subprocess.check_output([str(tools / "llvm-nm"), "-D", "--undefined-only", str(library)], text=True)
        if any(prefix in symbols for prefix in ["crypto_", "sodium_", "randombytes"]):
            raise SystemExit(f"{abi} library contains unresolved libsodium symbols")
        destination = ROOT / "android/app/src/main/jniLibs" / abi
        destination.mkdir(parents=True, exist_ok=True)
        shutil.copy2(library, destination)
    command = [str(gradle.resolve())] if gradle else [str(ROOT / "android/gradlew")]
    tasks = ["assembleDebug", "assembleDebugAndroidTest", "lintDebug"]
    if release:
        tasks += ["assembleRelease", "bundleRelease", "lintRelease", "bundleDebug"]
    subprocess.run([*command, "--no-daemon", f"-PpathweftAbis={','.join(abis)}", *key_args, *tasks],
                   cwd=ROOT / "android", env=env, check=True)
    outputs = ROOT / "android/app/build/outputs"
    print("APK:", outputs / "apk/debug/app-debug.apk")
    if release:
        files = {"APK": outputs / "apk/release/app-release-unsigned.apk",
                 "bundle for Google Play": outputs / "bundle/release/app-release.aab"}
        for kind, path in files.items():
            if found := traces(path, folders):
                raise SystemExit(f"Do not publish {path}. It names folders of this computer: {found}")
            print(f"Release {kind}, not signed yet (docs/release.md): {path}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--sdk", type=Path, default=os.environ.get("ANDROID_HOME"))
    parser.add_argument("--gradle", type=Path, help="use an existing Gradle 9.4.1 executable instead of the wrapper")
    parser.add_argument("--abi", action="append", choices=ABIS,
                        help="repeat to package both supported ABIs; default: arm64-v8a, and both for a release")
    parser.add_argument("--release", action="store_true",
                        help="also build the release APK and the bundle for Google Play, which the owner then signs")
    # delivery check (D-94)
    parser.add_argument("--no-delivery-check", action="store_true",
                        help="build without the delivery check app key (also allowed with --release)")
    args = parser.parse_args()
    if not args.sdk:
        parser.error("provide --sdk or ANDROID_HOME")
    abis = args.abi or (list(ABIS) if args.release else ["arm64-v8a"])
    build(args.sdk, args.gradle, list(dict.fromkeys(abis)), args.release, args.no_delivery_check)
