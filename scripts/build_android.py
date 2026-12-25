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
# iroh trial (D-97) step 3: the marker a direct-test library carries. A
# release refuses the feature, and check_release.py refuses the marker.
DIRECT_TEST_MARKER = "pathweft-direct-test-build"


def check_app_key_args(release=False, no_delivery_check=False, key_file=CHECK_APP_KEY_FILE, direct_test=False):
    """delivery check (D-94): Gradle property for the app key file, or fail a release if missing."""
    # iroh trial (D-97): a test build never gets the key, so it can upload nothing.
    if no_delivery_check or direct_test:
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


def refuse_app_key_in_test_build(apk, key_file=CHECK_APP_KEY_FILE):
    """iroh trial (D-97): the key can reach Gradle by other ways than ours (gradle.properties), so a finished
    direct-test APK is searched for it. An APK that carries it is removed."""
    key_file = Path(key_file)
    if not key_file.is_file():
        return
    key = key_file.read_text().strip().encode()
    if not key:
        return
    with zipfile.ZipFile(apk) as archive:
        found = any(key in archive.read(name) for name in archive.namelist() if name.endswith(".dex"))
    if found:
        Path(apk).unlink()
        raise SystemExit("A direct-test build must not carry the delivery check app key, and this one did. "
                         "Removed the APK. Look for pathweftCheckAppKeyFile in gradle.properties or the environment")


def direct_test_enabled(flag=False, env=None):
    """iroh trial (D-97): --direct-test, or PATHWEFT_DIRECT_TEST=1 for the tools that call this script."""
    if env is None:
        env = os.environ.get("PATHWEFT_DIRECT_TEST")
    return bool(flag or env == "1")


def refuse_direct_test_release(release, direct_test):
    """iroh trial (D-97): a release refuses the direct-test feature before anything is built."""
    if release and direct_test:
        raise SystemExit(
            "A release build refuses the direct-test feature (iroh trial): "
            "drop --direct-test / PATHWEFT_DIRECT_TEST, or build without --release."
        )


def has_direct_test_marker(path):
    """iroh trial (D-97): does this library carry the direct-test marker?"""
    return DIRECT_TEST_MARKER.encode() in Path(path).read_bytes()


def check_exports(library, defined):
    """iroh trial (D-97) step 3: the shipped library exports exactly one
    Java_ function and no JNI_OnLoad (llvm-nm -D --defined-only output)."""
    java = [line for line in defined.splitlines() if " Java_" in line]
    if len(java) != 1 or "JNI_OnLoad" in defined:
        raise SystemExit(
            f"{Path(library).name} must export exactly one Java_ function and no JNI_OnLoad; "
            f"it exports {len(java)} Java_ symbols"
        )


def build(sdk, gradle, abis, release=False, no_delivery_check=False, direct_test=False):
    # iroh trial (D-97): refuse a direct-test release before building anything.
    direct_test = direct_test_enabled(direct_test)
    refuse_direct_test_release(release, direct_test)
    # delivery check (D-94): fail fast on missing release key before building Rust.
    key_args = check_app_key_args(release=release, no_delivery_check=no_delivery_check, direct_test=direct_test)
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
    if direct_test:
        env.pop("ORG_GRADLE_PROJECT_pathweftCheckAppKeyFile", None)  # iroh trial (D-97)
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
        # iroh trial (D-97): the direct-test feature exists only in test builds.
        features = ["--features", "direct-test"] if direct_test else []
        subprocess.run(["cargo", "build", "--locked", "--release", "-p", "pathweft-android",
                        *features, "--target", triple], cwd=ROOT, env=target_env, check=True)
        library = target / triple / "release/libpathweft_android.so"
        symbols = subprocess.check_output([str(tools / "llvm-nm"), "-D", "--undefined-only", str(library)], text=True)
        if any(prefix in symbols for prefix in ["crypto_", "sodium_", "randombytes"]):
            raise SystemExit(f"{abi} library contains unresolved libsodium symbols")
        # iroh trial (D-97): exactly one Java_ export, no JNI_OnLoad.
        defined = subprocess.check_output([str(tools / "llvm-nm"), "-D", "--defined-only", str(library)], text=True)
        check_exports(library, defined)
        # iroh trial (D-97) review finding 1: a direct-test build must carry
        # the marker on every ABI, and no other build may carry it (a stale
        # or mixed-up library from a shared target folder stops here).
        if has_direct_test_marker(library) != direct_test:
            raise SystemExit(
                f"{abi} library marker mismatch: direct-test={direct_test} but "
                f"marker={'present' if has_direct_test_marker(library) else 'absent'}"
            )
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
    if direct_test:
        refuse_app_key_in_test_build(outputs / "apk/debug/app-debug.apk")  # iroh trial (D-97)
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
    # iroh trial (D-97): test builds only; a release refuses it.
    parser.add_argument("--direct-test", action="store_true",
                        help="build with the iroh trial direct-test feature (test builds only, never with --release)")
    args = parser.parse_args()
    if not args.sdk:
        parser.error("provide --sdk or ANDROID_HOME")
    abis = args.abi or (list(ABIS) if args.release else ["arm64-v8a"])
    build(args.sdk, args.gradle, list(dict.fromkeys(abis)), args.release, args.no_delivery_check, args.direct_test)
