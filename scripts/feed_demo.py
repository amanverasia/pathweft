#!/usr/bin/env python3
"""Announcement feed spreading over loopback, with real Pathweft node processes.

Checks: a three-hop post reaches C and never D (by push or by sync); a device that
does not follow never verifies, stores or forwards; corrections arrive after their
targets; a duplicate never re-forwards; hops 1 reaches only the next device;
a clockless post expires by its signed lifetime and cannot be replayed alive; a late
device catches up across a gap and a deep feed; a clockless restart discards items;
a request flood is rate limited; malformed, oversized and wrong-kind frames are rejected
while a text message still works; a file-mode command is refused while a node runs.

Every socket is 127.0.0.1 on an ephemeral port. Files live in a temporary directory.
Each check prints PASS or FAIL. The script exits non-zero on the first failure.
"""
import argparse
from concurrent.futures import ThreadPoolExecutor
import json
import signal
import socket
import struct
import subprocess
import tempfile
import time
from pathlib import Path

from demo import ProtectedStream

ROOT = Path(__file__).resolve().parent.parent
MAX_FRAME = 32768
WAIT_SECONDS = 10
NAMES = ["P", "A", "B", "C", "D", "X", "T", "P2", "A2", "L"]
# Static feed neighbours. Chain: P -> A -> B -> C, with D behind C.
NEIGHBOURS = {"P": ["A"], "A": ["P", "B"], "B": ["A", "C"], "C": ["B", "D"], "D": ["C"],
              "P2": ["A2"], "L": ["A2"]}


class Failure(Exception):
    pass


def check(condition, message):
    if not condition:
        raise Failure(message)
    print(f"PASS: {message}")


def free_ports(count):
    sockets = [socket.socket() for _ in range(count)]
    try:
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        return [sock.getsockname()[1] for sock in sockets]
    finally:
        for sock in sockets:
            sock.close()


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


def read_reply(stream):
    length = struct.unpack(">I", exact(stream, 4))[0]
    assert 1 <= length <= MAX_FRAME
    return json.loads(exact(stream, length))


def post_number(post_hex):
    """Post number from exact post bytes: version (1), feed key (32), then the number (8)."""
    return int(post_hex[66:82], 16)


class Network:
    def __init__(self, binary):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pwf-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.ports = dict(zip(NAMES, free_ports(len(NAMES))))
        self.processes, self.logs, self.identities = {}, {}, {}
        for name in NAMES:
            self.identities[name] = json.loads(
                self.cli("identity", "new", "--out", self.root / f"{name}.id"))

    def __enter__(self):
        return self

    def __exit__(self, kind, value, traceback):
        if kind:
            for name in self.logs:
                print(f"--- node {name} log ---\n{self.log_text(name)}")
        for name in list(self.processes):
            self.stop(name)
        for log in self.logs.values():
            log.close()
        self.temp.cleanup()

    def address(self, name):
        return f"127.0.0.1:{self.ports[name]}"

    def cli(self, *args, ok=True):
        result = subprocess.run([str(self.binary), *map(str, args)], capture_output=True,
                                text=True, timeout=30)
        if ok:
            if result.returncode:
                raise Failure(f"pathweft {' '.join(map(str, args[:3]))} failed: {result.stderr}")
            return result.stdout.strip()
        return result

    def socket_path(self, name):
        return self.root / f"{name}.sock"

    def start(self, name, sync_from=(), discovery=False, trusted=False, contacts=(), routes=(),
              serve=False):
        config = {
            "name": name, "identity": f"{name}.id", "control_socket": f"{name}.sock",
            "listen": self.address(name), "discovery": discovery, "forward_secrecy": False,
            "feeds": {
                "dir": f"{name}-feeds",
                "neighbours": [self.address(other) for other in NEIGHBOURS.get(name, [])],
                "trusted_wall_clock": trusted,
                "sync_from": [self.address(other) for other in sync_from],
                "sync_interval_secs": 300,
                "serve_neighbours": serve,
            },
        }
        if contacts:
            config["contacts"] = list(contacts)
        if routes:
            config["routes"] = list(routes)
        path = self.root / f"{name}.json"
        path.write_text(json.dumps(config))
        if name in self.logs:
            self.logs[name].close()
        log = (self.root / f"{name}.log").open("a")
        self.logs[name] = log
        self.processes[name] = subprocess.Popen(
            [str(self.binary), "node", "--config", str(path)], stdout=log, stderr=subprocess.STDOUT)
        self.wait_until(f"{name} starts", lambda: self.request(name, {"command": "status"}))

    def stop(self, name):
        process = self.processes.pop(name, None)
        if process and process.poll() is None:
            process.send_signal(signal.SIGINT)  # the node saves its feed state on the way out
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)

    def log_text(self, name):
        self.logs[name].flush()
        return (self.root / f"{name}.log").read_text()

    def request(self, name, command):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(8)
            stream.connect(str(self.socket_path(name)))
            send_frame(stream, json.dumps(command).encode())
            reply = read_reply(stream)
        if not reply["ok"]:
            raise Failure(f"{name} rejected {command['command']}: {reply.get('error')}")
        return reply["result"]

    def feeds(self, name):
        return self.request(name, {"command": "status"})["feeds"]

    def posts(self, name, key):
        read = json.loads(self.cli("feed", "read", "--socket", self.socket_path(name),
                                   "--key", key))
        return read["posts"]

    def numbers(self, name, key):
        return [post["number"] for post in self.posts(name, key)]

    def text(self, name, key, number):
        for post in self.posts(name, key):
            if post["number"] == number:
                return post["text"]
        return None

    def frame(self, name, body):
        """One PWF1 exchange inside a Protected Link on loopback. Raises RuntimeError if the node closes."""
        data = body if isinstance(body, bytes) else json.dumps(body).encode()
        with socket.create_connection(("127.0.0.1", self.ports[name]), timeout=8) as stream:
            link = ProtectedStream.connect_initiator(stream)
            try:
                link.send(b"PWF1" + data)
                reply = link.recv()
            finally:
                link.close()
        if reply is None:
            raise RuntimeError("connection closed before the reply")
        return json.loads(reply)

    def wait_until(self, description, predicate):
        deadline = time.monotonic() + WAIT_SECONDS
        while True:
            try:
                value = predicate()
                if value:
                    return value
            except (OSError, RuntimeError, Failure):
                pass
            if time.monotonic() > deadline:
                raise Failure(f"timed out waiting for: {description}")
            time.sleep(0.05)

    def publish(self, name, text, hops=None, lifetime_seconds=None, kind=None, target=None):
        args = ["feed", "post", "--socket", self.socket_path(name), "--text", text]
        if kind == "correct":
            args = ["feed", "correct", "--socket", self.socket_path(name), "--target",
                    str(target), "--text", text]
        if hops is not None:
            args += ["--hops", str(hops)]
        if lifetime_seconds is not None:
            args += ["--lifetime-seconds", str(lifetime_seconds)]
        return self.cli(*args)


def feed_key(card):
    return card.split("/")[2]


def scenario(binary):
    with Network(binary) as net:
        # Feed directories are created before their nodes start, so the nodes load the keys.
        p_card = net.cli("feed", "new", "--dir", net.root / "P-feeds", "--name", "news")
        p_card = json.loads(p_card)["card"]
        key = feed_key(p_card)
        p2_card = json.loads(net.cli("feed", "new", "--dir", net.root / "P2-feeds", "--name", "late"))["card"]
        key2 = feed_key(p2_card)

        # Text pair: T sends to A over the same node network, with contacts and routes.
        contacts = {
            "A": [net.identities["T"]["public_key"]],
            "T": [net.identities["A"]["public_key"]],
        }
        routes = {
            "A": [{"destination": net.identities["T"]["id"], "via": net.address("T")}],
            "T": [{"destination": net.identities["A"]["id"], "via": net.address("A")}],
        }
        # Only the nodes this script queries for outcomes or catch-up serve neighbours.
        for name in ["D", "C", "B"]:
            net.start(name, sync_from=["C"] if name == "D" else (), discovery=name == "D", serve=name == "C")
        net.start("A", contacts=contacts["A"], routes=routes["A"], serve=True)
        net.start("X")
        net.start("T", contacts=contacts["T"], routes=routes["T"])
        net.start("P")
        for name in ["A", "B", "C", "D"]:
            net.cli("feed", "follow", "--socket", net.socket_path(name), "--card", p_card)

        # 1. A three-hop post reaches C, not D.
        hello = net.publish("P", "hello")
        check(post_number(hello) == 1, "publisher numbered its first post 1")
        net.wait_until("A, B and C hold post 1", lambda: all(
            net.numbers(name, key) == [1] for name in ["A", "B", "C"]))
        time.sleep(0.3)
        check(net.numbers("D", key) == [] and net.feeds("D")["pushes_received"] == 0,
              "D never receives a hops-3 post by push")
        listed = net.frame("C", {"kind": "list", "feed": key})["numbers"]
        check(1 not in listed, "C offers no reach-less post to a sync list")
        before = net.feeds("D")["sync_rounds"]
        net.request("D", {"command": "link_up", "address": net.address("C"), "kind": "lan"})
        net.wait_until("D runs a sync round with C", lambda: net.feeds("D")["sync_rounds"] > before)
        time.sleep(0.3)
        check(net.numbers("D", key) == [] and net.feeds("D")["synced_items"] == 0,
              "D never receives it by sync either")

        # 2. Corrections arrive after their targets.
        draft = net.publish("P", "draft")
        draft_number = post_number(draft)
        net.cli("feed", "correct", "--socket", net.socket_path("P"),
                "--target", str(draft_number), "--text", "final")
        net.wait_until("C shows the corrected text", lambda: net.text("C", key, draft_number) == "final")
        check(net.text("B", key, draft_number) == "final", "B shows the correction after its target")

        # 3. A duplicate never re-forwards.
        net.wait_until("A forwarded posts 1-3 to both neighbours",
                       lambda: net.feeds("A")["forwarded"] == 6)
        forwarded = net.feeds("A")["forwarded"]
        reply = net.frame("A", {"kind": "post", "hops_left": 2, "age_ms": 0, "post": hello})
        check(reply == {"ok": True, "outcome": "duplicate"}, "A answers a repeated post as duplicate")
        time.sleep(0.3)
        check(net.feeds("A")["forwarded"] == forwarded, "a duplicate does not grow A's forwarded count")

        # 4. Hops 1 reaches only the next device.
        near = net.publish("P", "neighbour only", hops=1)
        net.wait_until("A holds the hops-1 post", lambda: len(net.numbers("A", key)) == 3)
        time.sleep(0.3)
        check(len(net.numbers("B", key)) == 2, "a hops-1 post goes no further than A")

        # 5. A device that does not follow never verifies, stores or forwards.
        # X uses the default config: every push gets the same reply, and catch-up is refused.
        reply = net.frame("X", {"kind": "post", "hops_left": 3, "age_ms": 0, "post": hello})
        check(reply == {"ok": True, "outcome": "received"},
              "X answers a push for a feed it does not follow with the uniform reply")
        x_feeds = net.feeds("X")
        check(x_feeds["feed_verifications"] == 0 and x_feeds["forwarded"] == 0 and x_feeds["followed"] == 0
              and x_feeds["serve_neighbours"] is False and x_feeds["pushes_ignored"] == 1,
              "X performed no signature check, stored or forwarded nothing, and still counts the ignore")
        check(net.frame("X", {"kind": "list", "feed": key}) == {"ok": False, "error": "not available"},
              "X refuses catch-up requests by default")

        # 6. Malformed, oversized and wrong-kind frames are rejected; text still works.
        received = net.feeds("A")["pushes_received"]
        bad_bodies = [
            b"not json",
            b'{"kind":"mystery"}',
            json.dumps({"kind": "list", "feed": key, "extra": 1}).encode(),
            json.dumps({"kind": "get", "feed": key, "numbers": [1, 2, 3, 4, 5, 6]}).encode(),
            json.dumps({"kind": "post", "hops_left": 1, "age_ms": 0, "post": "ab" * 2200}).encode(),
        ]
        for body in bad_bodies:
            check(net.frame("A", body)["ok"] is False, f"A rejects a malformed frame ({body[:24]!r}...)")
        with socket.create_connection(("127.0.0.1", net.ports["A"]), timeout=8) as stream:
            stream.sendall(struct.pack(">I", 40000) + b"x" * 16)
            try:
                read_reply(stream)
                closed = False
            except (RuntimeError, OSError):  # a reset also means the node refused the frame
                closed = True
        check(closed, "A closes a connection that announces an oversized frame")
        check(net.feeds("A")["pushes_received"] == received, "rejected frames never reach storage")
        net.cli("send", "--socket", net.socket_path("T"), "--to", net.identities["A"]["id"],
                "--message", "still here", "--timeout-ms", "3000")
        inbox = net.wait_until("A receives the text", lambda: net.request(
            "A", {"command": "inbox"})["entries"])
        check(len(inbox) >= 1, "a normal text message still works on A after bad feed frames")

        # 7. A flood of requests is rate limited. Protected handshakes cost time,
        # so several clients send at once to outrun the 40/s refill.
        started = time.monotonic()
        def flood():
            passed = 0
            for _ in range(50):
                if net.frame("A", {"kind": "list", "feed": key}).get("ok"):
                    passed += 1
            return passed
        with ThreadPoolExecutor(max_workers=6) as pool:
            ok = sum(pool.map(lambda _: flood(), range(6)))
        elapsed = time.monotonic() - started
        limited = net.feeds("A")["rate_limited"]
        allowed = 80 + 40 * elapsed + 1
        check(limited >= 1 and ok < 300 and ok <= allowed,
              f"a request flood is rate limited ({ok} of 300 passed, {limited} limited in {elapsed:.1f}s)")
        # Pushes are not retried, so let A's bucket refill (about 2 s at 40 per second) first.
        time.sleep(2.5)

        # 8. A clockless post expires by its signed lifetime and cannot be replayed alive.
        short = net.publish("P", "short lived", lifetime_seconds=1)
        short_number = post_number(short)
        net.wait_until("A holds the short-lived post", lambda: short_number in net.numbers("A", key))
        time.sleep(2.3)
        check(short_number not in net.numbers("A", key), "A drops the post after its signed lifetime")
        reply = net.frame("A", {"kind": "post", "hops_left": 3, "age_ms": 1000, "post": short})
        check(reply == {"ok": True, "outcome": "expired"}, "an expired post is refused on arrival")

        # 9. A clockless restart discards items and keeps the follow list.
        net.stop("C")
        net.start("C")
        check(net.numbers("C", key) == [], "C discards its held items on a clockless restart")
        follows = json.loads(net.cli("feed", "list", "--socket", net.socket_path("C")))
        check(len(follows) == 1, "C keeps its follow list across the restart")

        # 9b. The publisher restarts: its own posts survive, and a correction of one still goes out.
        net.stop("P")
        net.start("P")
        check(post_number(hello) in net.numbers("P", key) and short_number not in net.numbers("P", key),
              "the publisher keeps its own posts across a clockless restart and drops the expired one")
        net.publish("P", "final again", kind="correct", target=draft_number)
        net.wait_until("A shows the post-restart correction",
                       lambda: net.text("A", key, draft_number) == "final again")
        check(True, "a correction made after the publisher restarts reaches its neighbour")

        # 10. A file-mode command is refused while a node runs in that directory.
        result = net.cli("feed", "list", "--dir", net.root / "P-feeds", ok=False)
        check(result.returncode != 0 and "holds this feed directory" in result.stderr,
              "file mode refuses a feed directory a running node holds")

        # 11. A late device catches up across a gap and a deep feed.
        net.start("P2")
        net.start("A2", discovery=True, serve=True)
        net.start("L", discovery=True, sync_from=["A2"])
        for name in ["A2", "L"]:
            net.cli("feed", "follow", "--socket", net.socket_path(name), "--card", p2_card)

        def link(node, other, up):
            command = "link_up" if up else "link_down"
            request = {"command": command, "address": net.address(other)}
            if up:
                request["kind"] = "lan"
            net.request(node, request)

        link("A2", "L", up=True)
        for n in range(1, 10):
            net.publish("P2", f"late {n}")
        net.wait_until("L holds posts 1-9 by push", lambda: net.numbers("L", key2) == list(range(1, 10)))
        link("A2", "L", up=False)
        for n in range(10, 21):
            net.publish("P2", f"late {n}")
        net.wait_until("A2 holds posts 1-20", lambda: len(net.numbers("A2", key2)) == 20)
        link("A2", "L", up=True)
        for n in range(21, 27):
            net.publish("P2", f"late {n}")
        net.wait_until("L holds 21-26 by push", lambda: len(net.numbers("L", key2)) == 15)
        gap = set(net.numbers("L", key2))
        check(not gap & set(range(10, 21)) and set(range(21, 27)) <= gap,
              "L holds 21-26 by push and lacks the gap 10-20")
        before = net.feeds("L")["sync_rounds"]
        link("L", "A2", up=True)
        net.wait_until("L fills the gap by sync", lambda: len(net.numbers("L", key2)) == 26)
        check(net.feeds("L")["synced_items"] == 11 and net.feeds("L")["sync_rounds"] > before,
              "L fills the 11-item gap in one sync round")

        link("A2", "L", up=False)
        for n in range(27, 57):
            net.publish("P2", f"late {n}")
        net.cli("feed", "correct", "--socket", net.socket_path("P2"), "--target", "12",
                "--text", "late 12, corrected")
        net.wait_until("A2 holds posts 27-56", lambda: len(net.numbers("A2", key2)) == 56)
        before = net.feeds("L")["sync_rounds"]
        link("L", "A2", up=True)
        net.wait_until("L takes the first 24 of the deep feed", lambda: len(net.numbers("L", key2)) >= 50)
        link("L", "A2", up=True)
        net.wait_until("L takes the rest of the deep feed", lambda: len(net.numbers("L", key2)) == 56)
        check(net.feeds("L")["sync_rounds"] >= before + 2,
              "a deep feed of 30 posts needs several sync rounds")
        check(net.text("L", key2, 12) == "late 12, corrected",
              "the correction arrives after its target during sync")
        check(net.feeds("L")["feed_verifications"] >= 56, "L verified each item it stored")

        print("All feed demo checks passed.")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--binary", type=Path, help="use an already built executable; skip Cargo build")
    args = parser.parse_args()
    if args.binary:
        binary = args.binary.resolve()
    else:
        subprocess.run(["cargo", "build", "--locked", "-p", "pathweft"], cwd=ROOT, check=True, timeout=600)
        binary = ROOT / "target/debug/pathweft"
    try:
        scenario(binary)
    except Exception as error:  # every failure ends as FAIL with a non-zero exit
        print(f"FAIL: {error}")
        raise SystemExit(1)


if __name__ == "__main__":
    main()
