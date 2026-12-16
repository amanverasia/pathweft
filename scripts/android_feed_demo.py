#!/usr/bin/env python3
"""Opt-in proof that an Android emulator phone catches up on feed posts it missed, from a relay.

See docs/android.md, "Feed catch-up on an emulator". Run it on the Linux host that has adb and a
disposable emulator. The desktop `pathweft` node here is both the publisher and the catch-up relay: it
serves list/get (feeds.serve_neighbours) and listens on 127.0.0.1 only, which the emulator reaches as
10.0.2.2. It has no neighbours, so the phone is never pushed to. The instrumentation test
(FeedCatchupHardwareTest) follows the feed by card in the real UI, sets "Catch-up relays" to the relay,
restarts the network and must show the three visible posts.

Handset mode (--isolated --handset) targets one physical Moto g52 ("moto g52", device "rhode") running the
isolated test build (package com.pathweft.app.approvaltest, built with -PpathweftIsolatedApproval=true).
The relay still listens on 127.0.0.1 on the host only; the coordinator runs `adb -s <serial> reverse
tcp:<port> tcp:<port>` so the phone's own 127.0.0.1:<port> reaches it over USB/adb, and removes that reverse
afterwards. No Wi-Fi, Bluetooth or other phone setting is touched. The phone must be unlocked and awake.

Mode --selftest replaces the emulator with a Python stand-in "phone" and never calls adb, so the relay,
card and publishing steps can be checked on any machine.
"""
import argparse
import base64
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import signal
import socket
import struct
import subprocess
import tempfile
import time

ROOT = Path(__file__).resolve().parent.parent
PACKAGE = "com.pathweft.app.debug"
ISOLATED_PACKAGE = "com.pathweft.app.approvaltest"  # applicationIdSuffix of -PpathweftIsolatedApproval=true
TEST_CLASS = "org.estudely.pathweft.FeedCatchupHardwareTest"  # the test namespace does not change with the application id
HANDSET_MODEL, HANDSET_DEVICE = "moto g52", "rhode"
MAX_FRAME = 32768
MAX_GET_NUMBERS = 5
MAX_CLOCK_SKEW_SECONDS = 300  # the phone refuses posts dated more than 10 minutes ahead of its clock

# Keep these identical to FeedCatchupHardwareTest.kt (plain ASCII, no spaces trouble for adb).
FEED_NAME = "catchup"
POST_1 = "Welcome to the catch-up demo"
POST_2_ORIGINAL = "Room 12 is open at noon"
POST_2_CORRECTED = "Room 14 is open at noon"
POST_3_RETRACTED = "Picnic on Friday"
POST_4 = "Bus leaves at 9"
EXPECTED_VISIBLE = [(1, POST_1, False), (2, POST_2_CORRECTED, True), (4, POST_4, False)]
EXPECTED_NUMBERS = [1, 2, 4, 5, 6]  # post 3 is retracted: the relay keeps the marker (6), not the text


def stamp(message):
    print(message, flush=True)


class Failure(AssertionError):
    pass


def free_port():
    with socket.socket() as available:
        available.bind(("127.0.0.1", 0))
        return available.getsockname()[1]


def run(command, timeout=30, check=True):
    result = subprocess.run([str(x) for x in command], capture_output=True, text=True, timeout=timeout)
    if check and result.returncode:
        raise RuntimeError(f"{' '.join(str(x) for x in command[:4])} failed: {result.stderr.strip() or result.stdout.strip()}")
    return result


def exact(stream, length):
    data = bytearray()
    while len(data) < length:
        block = stream.recv(length - len(data))
        if not block:
            raise RuntimeError("connection closed before the frame was complete")
        data.extend(block)
    return bytes(data)


def send_frame(stream, body):
    stream.sendall(struct.pack(">I", len(body)) + body)


def read_frame(stream):
    length = struct.unpack(">I", exact(stream, 4))[0]
    if not 1 <= length <= MAX_FRAME:
        raise RuntimeError(f"reply frame of {length} bytes")
    return json.loads(exact(stream, length))


def feed_exchange(port, body):
    """One PWF1 request and reply on loopback, framed like crates/pathweft-node/src/feednet/protocol.rs."""
    with socket.create_connection(("127.0.0.1", port), timeout=8) as stream:
        send_frame(stream, b"PWF1" + json.dumps(body).encode())
        return read_frame(stream)


def decode_post(post_hex):
    """version(1) key(32) number(8) kind(1) target(8) published(8) expires(8) text length(2) text signature(64)."""
    raw = bytes.fromhex(post_hex)
    version, key = raw[0], raw[1:33]
    number, kind, target, published, expires, length = struct.unpack(">QBQQQH", raw[33:68])
    text = raw[68:68 + length].decode("utf-8")
    assert version == 1 and len(raw) == 68 + length + 64, "post does not parse exactly"
    return {"key": key.hex(), "number": number, "kind": kind, "target": target,
            "published_ms": published, "expires_ms": expires, "text": text}


class Relay:
    """A real `pathweft` node that publishes one feed and serves catch-up. 127.0.0.1 only."""

    def __init__(self, binary, root):
        self.binary, self.root = Path(binary), root
        self.port = free_port()
        self.socket = root / "relay.sock"
        self.log = root / "relay.log"
        self.process = None
        self.feed_dir = root / "relay-feeds"

    def cli(self, *args, timeout=30):
        return run([self.binary, *args], timeout=timeout).stdout.strip()

    def create_feed(self):
        created = json.loads(self.cli("feed", "new", "--dir", self.feed_dir, "--name", FEED_NAME))
        self.card = created["card"]
        self.key = self.card.split("/")[2]
        # The card must also be what the directory reports before the node holds it.
        assert self.cli("feed", "card", "--dir", self.feed_dir) == self.card, "card changed between new and card"
        return self.card

    def start(self):
        identity = self.root / "relay.id"
        self.cli("identity", "new", "--out", identity)
        config = self.root / "relay.json"
        config.write_text(json.dumps({
            "name": "FeedRelay", "identity": str(identity), "control_socket": str(self.socket),
            "listen": f"127.0.0.1:{self.port}", "protected_links": False, "forward_secrecy": False,
            "feeds": {"dir": str(self.feed_dir), "serve_neighbours": True, "trusted_wall_clock": True}}))
        with self.log.open("w") as output:
            self.process = subprocess.Popen([str(self.binary), "node", "--config", str(config)],
                                            stdout=output, stderr=subprocess.STDOUT)
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            if self.process.poll() is not None:
                raise RuntimeError("relay exited: " + self.log.read_text()[-2000:])
            try:
                return self.status()
            except (OSError, RuntimeError, Failure):
                time.sleep(0.1)
        raise Failure("relay did not start")

    def control(self, command):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(8)
            stream.connect(str(self.socket))
            send_frame(stream, json.dumps(command).encode())
            reply = read_frame(stream)
        if not reply["ok"]:
            raise Failure(f"relay rejected {command}: {reply.get('error')}")
        return reply["result"]

    def status(self):
        return self.control({"command": "status"})

    def feeds(self):
        return self.status()["feeds"]

    def publish(self, *args):
        return self.cli("feed", *args, "--socket", self.socket)

    def publish_all(self):
        """4 posts, a correction of post 2 and a retraction of post 3: the phone should show 3 posts, 1 corrected."""
        sent = [
            ("post", decode_post(self.publish("post", "--text", POST_1))),
            ("post", decode_post(self.publish("post", "--text", POST_2_ORIGINAL))),
            ("post", decode_post(self.publish("post", "--text", POST_3_RETRACTED))),
            ("post", decode_post(self.publish("post", "--text", POST_4))),
            ("correct", decode_post(self.publish("correct", "--target", "2", "--text", POST_2_CORRECTED))),
            ("retract", decode_post(self.publish("retract", "--target", "3"))),
        ]
        numbers = [item["number"] for _, item in sent]
        assert numbers == [1, 2, 3, 4, 5, 6], f"unexpected post numbers {numbers}"
        assert [item["kind"] for _, item in sent] == [0, 0, 0, 0, 1, 2]
        return sent

    def stop(self):
        process, self.process = self.process, None
        if process and process.poll() is None:
            process.send_signal(signal.SIGINT)
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)


class Checks:
    def __init__(self, report):
        self.report = report

    def __call__(self, name, success, detail=None):
        entry = {"name": name, "passed": bool(success)}
        if detail is not None:
            entry["detail"] = detail
        self.report["checks"].append(entry)
        stamp(("PASS " if success else "FAIL ") + name + ("" if success or detail is None else f"  ({detail})"))
        if not success:
            raise Failure(name)


def relay_serving_checks(check, before, after, expect_phone):
    """What the relay itself saw. The phone must have been served list and get and never pushed to."""
    check("relay_is_publisher_serving_loopback_only",
          after["publisher"] and after["serve_neighbours"] and after["trusted_wall_clock"]
          and after["neighbours"] == 0 and after["sync_from"] == [])
    check("relay_counters_started_at_zero", all(before[name] == 0 for name in
          ["lists_served", "gets_served", "pushes_received", "forwarded", "catchup_refused", "rate_limited"]), before)
    check("relay_served_list_requests", after["lists_served"] >= 1, after["lists_served"])
    check("relay_served_get_requests", after["gets_served"] >= 1, after["gets_served"])
    if expect_phone:
        check("relay_served_exactly_the_catch_up_pair", after["lists_served"] == 1 and after["gets_served"] == 1,
              {"lists": after["lists_served"], "gets": after["gets_served"]})
    check("relay_received_no_pushes", after["pushes_received"] == 0 and after["pushes_stored"] == 0, after["pushes_received"])
    check("relay_pushed_nothing", after["forwarded"] == 0)
    check("relay_refused_nothing_and_was_not_rate_limited",
          after["catchup_refused"] == 0 and after["rate_limited"] == 0 and after["exchanges_failed"] == 0)


def relay_own_view_checks(relay, check):
    """The relay's control-socket view of its own feed, in the JSON shape the phone's node answers with."""
    listed = json.loads(relay.cli("feed", "list", "--socket", relay.socket))
    mine = [feed for feed in listed if feed["key"] == relay.key]
    check("relay_lists_its_feed_with_3_visible_posts", len(mine) == 1 and mine[0]["posts"] == 3 and mine[0]["name"] == FEED_NAME, listed)
    read = json.loads(relay.cli("feed", "read", "--socket", relay.socket, "--key", relay.key))
    shown = [(post["number"], post["text"], post["corrected"]) for post in read["posts"]]
    check("relay_reads_3_visible_posts_post_2_corrected", shown == EXPECTED_VISIBLE and read["warning"] is None, shown)


# ---- selftest: a Python "phone" that does exactly what the node's catch-up round does -----------------------

def standin_phone(relay, root, check):
    """list, then get (at most 5 numbers each), then ingest in ascending order with the real verifier."""
    listed = feed_exchange(relay.port, {"kind": "list", "feed": relay.key})
    check("standin_list_ok", listed.get("ok") is True and isinstance(listed.get("numbers"), list), listed)
    numbers = listed["numbers"]
    check("standin_list_numbers", numbers == EXPECTED_NUMBERS, numbers)
    items = []
    for start in range(0, len(numbers), MAX_GET_NUMBERS):
        chunk = numbers[start:start + MAX_GET_NUMBERS]
        reply = feed_exchange(relay.port, {"kind": "get", "feed": relay.key, "numbers": chunk})
        check("standin_get_ok", reply.get("ok") is True and len(reply["items"]) == len(chunk), reply.get("error"))
        items.extend(reply["items"])
    decoded = [(item, decode_post(item["post"])) for item in items]
    check("standin_items_are_the_listed_numbers", [post["number"] for _, post in decoded] == numbers)
    check("standin_items_are_signed_by_the_feed_key", all(post["key"] == relay.key for _, post in decoded))
    check("standin_hops_left_is_the_publisher_reach_of_3", all(item["hops_left"] == 3 for item, _ in decoded),
          [item["hops_left"] for item, _ in decoded])
    ages = [item["age_ms"] for item, _ in decoded]
    lifetimes = [post["expires_ms"] - post["published_ms"] for _, post in decoded]
    check("standin_age_ms_is_small_and_below_every_lifetime",
          all(isinstance(age, int) and 0 <= age < 120_000 and age < life for age, life in zip(ages, lifetimes)), ages)
    check("standin_older_items_are_not_younger", all(a >= b for a, b in zip(ages, ages[1:])), ages)
    kinds = {post["number"]: (post["kind"], post["target"]) for _, post in decoded}
    check("standin_kinds_are_posts_one_correction_one_retraction",
          kinds == {1: (0, 0), 2: (0, 0), 4: (0, 0), 5: (1, 2), 6: (2, 3)}, kinds)
    check("standin_retracted_text_is_not_served", all(post["text"] != POST_3_RETRACTED for _, post in decoded))

    phone = root / "phone-feeds"
    relay.cli("feed", "follow", "--dir", phone, "--card", relay.card)
    for item, post in decoded:  # ascending order, like the node's sync
        outcome = json.loads(relay.cli("feed", "ingest", "--dir", phone, "--hex", item["post"]))["outcome"]
        check(f"standin_ingest_{post['number']}_verifies_and_is_accepted",
              outcome in ("Stored", "Corrected", "Retracted"), outcome)
    read = json.loads(relay.cli("feed", "read", "--dir", phone, "--key", relay.key))
    shown = [(post["number"], post["text"], post["corrected"]) for post in read["posts"]]
    check("standin_phone_would_show_3_visible_posts_one_corrected", shown == EXPECTED_VISIBLE, shown)
    check("standin_retracted_and_original_texts_absent",
          all(POST_3_RETRACTED not in text and POST_2_ORIGINAL not in text for _, text, _ in shown))


# ---- the emulator run ------------------------------------------------------------------------------------------

class Phone:
    """adb -s <serial> only: never -d and never -e. An emulator, or with handset=True one Moto g52 (isolated build)."""

    def __init__(self, serial, isolated=False, handset=False):
        if handset:
            if not isolated or not serial or serial.startswith("-") or re.fullmatch(r"emulator-\d+", serial):
                raise SystemExit("--handset needs --isolated and an explicit non-emulator --serial")
        elif not re.fullmatch(r"emulator-\d+", serial or ""):
            raise SystemExit("--serial must be an emulator serial such as emulator-5580")
        self.serial, self.handset = serial, handset
        self.package = ISOLATED_PACKAGE if isolated else PACKAGE
        self.runner = f"{self.package}.test/androidx.test.runner.AndroidJUnitRunner"
        self.adb = ["adb", "-s", serial]

    def shell(self, *args, timeout=25):
        return run([*self.adb, "shell", *args], timeout=timeout).stdout

    def prop(self, name):
        return self.shell("getprop", name).strip()

    def control(self, operation, payload=None):
        encoded = base64.b64encode(json.dumps(payload or {}).encode()).decode()
        output = self.shell("content", "call", "--uri", f"content://{self.package}.debug", "--method", operation, "--arg", encoded)
        match = re.search(r"result=([A-Za-z0-9+/=]+)", output)
        if not match:
            raise RuntimeError(f"Missing control response: {output}")
        reply = json.loads(base64.b64decode(match[1]))
        if not reply["ok"]:
            raise RuntimeError(f"{operation}: {reply}")
        return reply["result"]


def emulator_preflight(phone, report, check):
    model, device = phone.prop("ro.product.model"), phone.prop("ro.product.device")
    qemu = phone.prop("ro.kernel.qemu") == "1"
    if phone.handset:
        check("serial_is_not_an_emulator", not qemu and not model.startswith("sdk_"), model)
        check("handset_is_a_moto_g52_rhode", model == HANDSET_MODEL and device == HANDSET_DEVICE, f"{model} / {device}")
    else:
        check("serial_is_an_emulator", qemu or model.startswith("sdk_"))
    key = "handset" if phone.handset else "emulator"
    report[key] = {"serial": phone.serial, "model": model, "device": device,
                   "api": phone.prop("ro.build.version.sdk"), "release": phone.prop("ro.build.version.release"),
                   "abi": phone.prop("ro.product.cpu.abi")}
    packages = phone.shell("pm", "list", "packages", "--user", "0")
    listed = set(packages.split())
    check("app_and_test_apks_installed_for_user_0",
          f"package:{phone.package}" in listed and f"package:{phone.package}.test" in listed, "install both debug APKs first")
    if phone.handset:
        check("normal_pathweft_package_is_not_installed", f"package:{PACKAGE}" not in listed)
    skew = abs(int(phone.shell("date", "+%s").strip()) - time.time())
    report[key]["clock_skew_seconds"] = round(skew, 1)
    check("phone_clock_matches_host_within_5_minutes", skew < MAX_CLOCK_SKEW_SECONDS, round(skew, 1))


def emulator_run(args, root, relay, report, check):
    phone = Phone(args.serial, isolated=args.isolated, handset=args.handset)
    emulator_preflight(phone, report, check)
    check("phone_initially_stopped", not phone.control("status").get("running", False))
    original = phone.control("settings")
    report["phone_settings_before"] = original
    log = root / "instrumentation.log"
    process = None
    reverse_made = False
    reverse = f"tcp:{relay.port}"
    try:
        if phone.handset:
            # The phone's 127.0.0.1:<port> now reaches the relay on the host's 127.0.0.1:<port>.
            before_reverse = run([*phone.adb, "reverse", "--list"]).stdout
            check("no_existing_adb_reverse_for_the_relay_port", reverse not in before_reverse, before_reverse.strip())
            run([*phone.adb, "reverse", reverse, reverse])
            reverse_made = True
            report["adb_reverse"] = {"created": f"{reverse} -> {reverse}",
                                     "list_after_create": run([*phone.adb, "reverse", "--list"]).stdout.strip()}
        relay_address = f"127.0.0.1:{relay.port}" if phone.handset else f"10.0.2.2:{relay.port}"
        before = relay.feeds()
        command = [*phone.adb, "shell", "am", "instrument", "-w", "--user", "0",
                   "-e", "class", TEST_CLASS, "-e", "feedCatchup", "true",
                   "-e", "feedCard", relay.card, "-e", "relay", relay_address, phone.runner]
        report["instrumentation_command"] = " ".join(command)
        with log.open("w") as output:
            process = subprocess.Popen(command, stdout=output, stderr=subprocess.STDOUT)
            try:
                process.wait(timeout=args.timeout)
            except subprocess.TimeoutExpired:
                raise Failure(f"instrumentation did not finish within {args.timeout} s")
        transcript = log.read_text()
        report["instrumentation_tail"] = transcript[-4000:]
        check("instrumentation_passed", "OK (1 test)" in transcript and "FAILURES" not in transcript
              and "INSTRUMENTATION_FAILED" not in transcript)
        report["feed_catchup_marker_seen"] = "FEED_CATCHUP_OK" in transcript  # informational; counters below prove it ran
        after = relay.feeds()
        report["relay_status"] = {"before": before, "after": after}
        relay_serving_checks(check, before, after, expect_phone=False)
        check("phone_service_stopped", not phone.control("status").get("running", True))
        check("phone_settings_restored", phone.control("settings") == original)
    finally:
        if process is not None and process.poll() is None:
            # Stopping the host adb process alone leaves instrumentation running on the device.
            subprocess.run([*phone.adb, "shell", "am", "force-stop", phone.package], capture_output=True, timeout=10)
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
        if log.exists():
            report.setdefault("instrumentation_tail", log.read_text()[-4000:])
        if reverse_made:
            try:
                run([*phone.adb, "reverse", "--remove", reverse])
                remaining = run([*phone.adb, "reverse", "--list"]).stdout
                report["adb_reverse"]["removed"] = reverse not in remaining
                report["adb_reverse"]["list_after_remove"] = remaining.strip()
                if reverse in remaining:
                    raise RuntimeError(f"adb reverse {reverse} is still present")
            except Exception as error:
                report["cleanup_error"] = f"adb reverse removal: {error}"
                report["passed"] = False
        try:
            # Always stop the service, even when the settings look unchanged: a failed or killed test can leave it running.
            phone.control("stop")
            if phone.control("settings") != original:
                phone.control("configure", original)
                report["phone_settings_restored_by_cleanup"] = True
        except Exception as error:
            report["cleanup_error"] = str(error)
            report["passed"] = False


def main():
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("--binary", type=Path, help="desktop pathweft binary (selftest default: cargo build -p pathweft --locked)")
    parser.add_argument("--serial", help="emulator serial such as emulator-5580, or with --isolated --handset the one "
                        "Moto g52's adb serial (from `adb devices -l`); required except with --selftest")
    parser.add_argument("--isolated", action="store_true",
                        help="target the isolated test build (com.pathweft.app.approvaltest, built with "
                        "-PpathweftIsolatedApproval=true)")
    parser.add_argument("--handset", action="store_true",
                        help="allow one physical Moto g52 (ro.product.model 'moto g52', device 'rhode'); only with "
                        "--isolated. The relay stays on host 127.0.0.1 and `adb -s <serial> reverse` carries it to the "
                        "phone's 127.0.0.1; the reverse is removed afterwards")
    parser.add_argument("--report", type=Path, required=True)
    parser.add_argument("--timeout", type=int, default=300, help="seconds to wait for the instrumentation test")
    parser.add_argument("--selftest", action="store_true",
                        help="replace the emulator with a Python stand-in phone; never calls adb")
    args = parser.parse_args()
    if not args.selftest:
        if args.handset and not args.isolated:
            parser.error("--handset is only allowed together with --isolated (the normal app must not be used on a handset)")
        if args.handset:
            if not args.serial or args.serial.startswith("-") or re.fullmatch(r"emulator-\d+", args.serial):
                parser.error("--handset needs an explicit non-emulator --serial (never -d)")
        elif not args.serial or not re.fullmatch(r"emulator-\d+", args.serial):
            parser.error("--serial is required and must be an emulator serial (emulator-NNNN); "
                         "a physical phone is allowed only with --isolated --handset")
        if not args.binary:
            parser.error("--binary is required unless --selftest")
    elif args.serial or args.isolated or args.handset:
        parser.error("--selftest never uses a device; drop --serial, --isolated and --handset")
    if args.binary:
        binary = args.binary.resolve()
    else:
        subprocess.run(["cargo", "build", "--locked", "-p", "pathweft"], cwd=ROOT, check=True, timeout=900)
        binary = ROOT / "target/debug/pathweft"
    report = {"test": "android-feed-catchup" + ("-selftest" if args.selftest else ""), "passed": False,
              "utc": datetime.now(timezone.utc).isoformat(), "checks": [],
              "topology": ("desktop relay+publisher on 127.0.0.1; the handset reaches it as its own 127.0.0.1 through "
                           "`adb reverse`; relay has no neighbours (no push)" if args.handset else
                           "desktop relay+publisher on 127.0.0.1; emulator reaches it as 10.0.2.2; relay has no neighbours (no push)"),
              "limits": ("one physical handset over adb-reversed loopback; relay-served catch-up, no Wi-Fi/LAN path, not "
                         "Bluetooth, no camera scan; the phone is not contacted directly" if args.handset else
                         "emulator only; relay-served catch-up, not Bluetooth; the phone is not contacted directly")}
    if args.isolated:
        report["package"] = ISOLATED_PACKAGE
    check = Checks(report)
    relay = None
    # Unix socket paths are short on macOS: keep the directory name short and under /tmp.
    with tempfile.TemporaryDirectory(prefix="pw-fd-", dir="/tmp") as directory:
        root = Path(directory)
        try:
            relay = Relay(binary, root)
            relay.create_feed()
            status = relay.start()
            check("relay_listener_is_loopback_only", status["listen"].startswith("127.0.0.1:"), status["listen"])
            check("relay_feed_is_published_by_the_relay", status["feeds"]["publisher"] is True)
            sent = relay.publish_all()
            report["relay"] = {"card": relay.card, "port": relay.port,
                               "posts": [{"kind": kind, "number": item["number"], "target": item["target"], "text": item["text"]}
                                         for kind, item in sent]}
            check("relay_published_4_posts_1_correction_1_retraction", len(sent) == 6)
            relay_own_view_checks(relay, check)
            if args.selftest:
                before = relay.feeds()
                standin_phone(relay, root, check)
                relay_serving_checks(check, before, relay.feeds(), expect_phone=True)
                report["relay_status"] = {"before": before, "after": relay.feeds()}
            else:
                emulator_run(args, root, relay, report, check)
            report["passed"] = "cleanup_error" not in report
        except BaseException as failure:
            report["error"] = f"{type(failure).__name__}: {failure}"
            if relay is not None and relay.log.exists():
                report["relay_log_tail"] = relay.log.read_text()[-4000:]
            raise
        finally:
            if relay is not None:
                relay.stop()
            args.report.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n")
            if report.get("cleanup_error"):
                stamp("Phone cleanup failed: " + report["cleanup_error"])
    stamp("PASSED" if report["passed"] else "FAILED")
    if not report["passed"]:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
