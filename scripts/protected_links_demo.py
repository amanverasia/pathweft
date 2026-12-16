#!/usr/bin/env python3
"""End-to-end verification of Protected Links v1 using real compiled `pathweft` CLI processes.

Covers:
1. Manual A -> B (public_relay: true) -> C forwarding with expected_peer verification.
2. Wrong expected_peer rejection with link_auth_failures accounting.
3. Legacy unprotected downgrade refusal in both directions (protected_links: false).
4. Discovered A -> B -> C routing over protected_links: true (zero manual routes).
5. Direct PMA1 invite redeem and PWM1 offline mailbox deposit, pickup, receipt, and impostor rejection.
6. Direct PWF1 announcement feed push and startup catch-up over protected_links: true.
7. Local 0600 Unix adapter_socket raw-pipe attach, wire-tap ciphertext check, abrupt drop, and reconnect.
"""
import argparse
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import secrets
import signal
import socket
import struct
import subprocess
import tempfile
import threading
import time

from discovery_demo import free_ports
from mailbox_invite_reference import invite_card

MAX_FRAME = 32768
ROOT = Path(__file__).resolve().parent.parent


def now_utc():
    return datetime.now(timezone.utc).isoformat()


def exact(stream, length):
    data = bytearray()
    while len(data) < length:
        block = stream.recv(length - len(data))
        if not block:
            raise RuntimeError("connection closed before frame completed")
        data.extend(block)
    return bytes(data)


def write_frame(stream, value):
    data = json.dumps(value).encode()
    assert len(data) <= MAX_FRAME
    stream.sendall(struct.pack(">I", len(data)) + data)


class Proof:
    def __init__(self):
        self.report = {"started_at": now_utc(), "passed": False, "checks": []}

    def check(self, name, condition, detail=None):
        entry = {"name": name, "passed": bool(condition)}
        if detail is not None:
            entry["detail"] = detail
        self.report["checks"].append(entry)
        suffix = "" if condition or detail is None else f": {detail}"
        print(f"{'PASS' if condition else 'FAIL'} {name}{suffix}", flush=True)
        if not condition:
            raise AssertionError(f"{name}{suffix}")


class RawPipePair:
    """Connect two 0600 adapter_socket endpoints as a tapped raw bidirectional stream."""

    def __init__(self, sock_a, attach_a, sock_b, attach_b):
        self.captured = bytearray()
        self._lock = threading.Lock()
        self._closed = threading.Event()
        self.sa = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sb = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        try:
            self.sa.settimeout(5)
            self.sb.settimeout(5)
            self.sa.connect(str(sock_a))
            self.sb.connect(str(sock_b))
            for sock, attach in ((self.sa, attach_a), (self.sb, attach_b)):
                raw = json.dumps(attach).encode()
                sock.sendall(struct.pack(">I", len(raw)) + raw)
            self.sa.settimeout(None)
            self.sb.settimeout(None)
            self._threads = [
                threading.Thread(target=self._pump, args=(self.sa, self.sb), daemon=True),
                threading.Thread(target=self._pump, args=(self.sb, self.sa), daemon=True),
            ]
            for thread in self._threads:
                thread.start()
        except BaseException:
            self.close()
            raise

    def _pump(self, src, dst):
        try:
            while not self._closed.is_set():
                chunk = src.recv(4096)
                if not chunk:
                    break
                with self._lock:
                    self.captured.extend(chunk)
                dst.sendall(chunk)
        except OSError:
            pass
        finally:
            try:
                dst.shutdown(socket.SHUT_WR)
            except OSError:
                pass

    def bytes_captured(self):
        with self._lock:
            return bytes(self.captured)

    def close(self):
        self._closed.set()
        for sock in (self.sa, self.sb):
            try:
                sock.shutdown(socket.SHUT_RDWR)
            except OSError:
                pass
            try:
                sock.close()
            except OSError:
                pass
        for thread in getattr(self, "_threads", ()):
            thread.join(timeout=2)


class ProtectedNetwork:
    def __init__(self, binary):
        self.binary = binary
        # Keep Unix socket paths well below macOS's 104-byte SUN_LEN limit.
        self.temp = tempfile.TemporaryDirectory(prefix="pw-prot-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities, self.addresses = {}, {}, {}, {}

    def __enter__(self):
        return self

    def __exit__(self, kind, value, traceback):
        if kind:
            for name in sorted(self.logs):
                print(f"--- node {name} log ---\n{self.log_text(name)}", flush=True)
        self.close()

    def close(self):
        for name in list(self.processes):
            self.stop(name)
        for log in self.logs.values():
            try:
                log.close()
            except OSError:
                pass
        self.temp.cleanup()

    def cli_raw(self, *args, succeeds=True, timeout=20):
        result = subprocess.run(
            [str(self.binary), *map(str, args)],
            capture_output=True, text=True, timeout=timeout,
        )
        if succeeds:
            if result.returncode:
                raise AssertionError(f"CLI {' '.join(map(str, args[:3]))} failed: {result.stderr}\n{result.stdout}")
            return result.stdout.strip()
        assert result.returncode != 0, f"CLI unexpectedly succeeded: {args} -> {result.stdout}"
        return result

    def cli(self, *args, succeeds=True, timeout=20):
        out = self.cli_raw(*args, succeeds=succeeds, timeout=timeout)
        return json.loads(out) if succeeds else out

    def new_identity(self, name):
        info = self.cli("identity", "new", "--out", self.root / f"{name}.key")
        self.identities[name] = info
        return info

    def alloc_addresses(self, *names):
        for name, port in zip(names, free_ports(len(names))):
            self.addresses[name] = f"127.0.0.1:{port}"

    def start(self, name, **settings):
        if name in self.processes and self.processes[name].poll() is None:
            raise AssertionError(f"node {name} is already running")
        if name not in self.identities:
            self.new_identity(name)
        if name not in self.addresses:
            self.alloc_addresses(name)
        if name in self.logs:
            self.logs[name].close()
        config = {
            "name": name,
            "identity": f"{name}.key",
            "control_socket": f"{name}.sock",
            "listen": self.addresses[name],
            "protected_links": True,
            **settings,
        }
        cfg_path = self.root / f"{name}.json"
        cfg_path.write_text(json.dumps(config))
        log = (self.root / f"{name}.log").open("a")
        self.logs[name] = log
        self.processes[name] = subprocess.Popen(
            [str(self.binary), "node", "--config", str(cfg_path)],
            stdout=log, stderr=subprocess.STDOUT,
        )
        return self.wait_for(name, lambda status: "listen" in status)

    def stop(self, name):
        proc = self.processes.get(name)
        if proc and proc.poll() is None:
            proc.send_signal(signal.SIGINT)
            try:
                proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)

    def stop_all(self, *names):
        for name in names:
            self.stop(name)

    def request(self, name, payload):
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
            stream.settimeout(5)
            stream.connect(str(self.root / f"{name}.sock"))
            write_frame(stream, payload)
            length = struct.unpack(">I", exact(stream, 4))[0]
            assert 1 <= length <= MAX_FRAME
            reply = json.loads(exact(stream, length))
            assert reply["ok"], reply
            return reply["result"]

    def status(self, name):
        return self.request(name, {"command": "status"})

    def wait_for(self, name, predicate, timeout=15):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            if self.processes[name].poll() is not None:
                raise AssertionError(f"node {name} exited early:\n{self.log_text(name)}")
            try:
                last = self.status(name)
                if predicate(last):
                    return last
            except (OSError, RuntimeError, AssertionError) as error:
                last = repr(error)
            time.sleep(0.05)
        raise AssertionError(f"node {name} timed out waiting; last={last}\n{self.log_text(name)}")

    def until(self, description, probe, timeout=15):
        deadline = time.monotonic() + timeout
        last = None
        while time.monotonic() < deadline:
            try:
                val = probe()
                if val:
                    return val
                last = val
            except (AssertionError, KeyError, IndexError, OSError, RuntimeError, ValueError, TypeError) as err:
                last = repr(err)
            time.sleep(0.1)
        raise AssertionError(f"timed out waiting for {description}; last={last}")

    def log_text(self, name):
        if name in self.logs:
            self.logs[name].flush()
        path = self.root / f"{name}.log"
        return path.read_text() if path.exists() else ""

    def texts(self, name):
        entries = self.cli("inbox", "--socket", self.root / f"{name}.sock", "list")["entries"]
        out = []
        for entry in entries:
            out.append(
                self.cli("inbox", "--socket", self.root / f"{name}.sock", "read",
                         "--message-id", entry["message_id"])["text"]
            )
        return out

    def send(self, source, dest, message, succeeds=True, timeout_ms=4000):
        return self.cli(
            "send", "--socket", self.root / f"{source}.sock",
            "--to", self.identities[dest]["id"],
            "--message", message,
            "--timeout-ms", str(timeout_ms),
            succeeds=succeeds,
        )

    def outbox_entry(self, name, message_id):
        entries = self.request(name, {"command": "outbox"})["entries"]
        return next(entry for entry in entries if entry["message_id"] == message_id)


def demonstrate(binary, report_path=None):
    proof = Proof()
    try:
        with ProtectedNetwork(binary) as net:
            # ------------------------------------------------------------------
            # 1-3. Manual A -> B(public_relay) -> C, wrong pin, legacy downgrade
            # ------------------------------------------------------------------
            for name in ("A", "B", "C", "D", "L"):
                net.new_identity(name)
            net.alloc_addresses("A", "B", "C", "D", "L")
            pub_b = net.identities["B"]["public_key"]

            net.start("B", public_relay=True, routes=[
                {"destination": net.identities["A"]["id"], "via": net.addresses["A"]},
                {"destination": net.identities["C"]["id"], "via": net.addresses["C"]},
            ])
            net.start("A", contacts=[net.identities["C"]["public_key"]], routes=[
                {"destination": net.identities["C"]["id"], "via": net.addresses["B"], "expected_peer": pub_b},
            ])
            net.start("C", contacts=[net.identities["A"]["public_key"]], routes=[
                {"destination": net.identities["A"]["id"], "via": net.addresses["B"], "expected_peer": pub_b},
            ])

            sa, sb, sc = net.status("A"), net.status("B"), net.status("C")
            proof.check("manual_flags_correct",
                        sa["protected_links"] is True and sa["public_relay"] is False
                        and sb["protected_links"] is True and sb["public_relay"] is True
                        and sc["protected_links"] is True and sc["public_relay"] is False,
                        {"A": sa, "B": sb, "C": sc})

            msg_ac = "protected manual A->C — café"
            msg_ca = "protected manual C->A — café"
            rep_ac = net.send("A", "C", msg_ac)
            rep_ca = net.send("C", "A", msg_ca)
            proof.check("manual_bidirectional_delivery_and_receipts",
                        rep_ac["status"] == "delivered" and bool(rep_ac["receipt_id"])
                        and rep_ca["status"] == "delivered" and bool(rep_ca["receipt_id"])
                        and net.texts("C") == [msg_ac] and net.texts("A") == [msg_ca])
            sa, sb = net.status("A"), net.status("B")
            proof.check("manual_pool_and_zero_plaintext_at_relay",
                        sa["active_protected_links"] >= 1 and sa["link_auth_failures"] == 0
                        and sb["forwarded"] >= 4 and msg_ac not in net.log_text("B")
                        and msg_ca not in net.log_text("B"),
                        {"A_pool": sa["active_protected_links"], "B_fwd": sb["forwarded"]})

            # 2. Wrong expected_peer pin rejected at Msg 2
            net.start("D", contacts=[net.identities["C"]["public_key"]], routes=[
                {"destination": net.identities["C"]["id"], "via": net.addresses["B"],
                 "expected_peer": net.identities["C"]["public_key"]},
            ])
            net.send("D", "C", "blocked by wrong expected_peer", succeeds=False, timeout_ms=2500)
            sd = net.status("D")
            proof.check("wrong_expected_peer_rejected",
                        sd["link_auth_failures"] >= 1 and net.texts("C") == [msg_ac],
                        {"D_link_auth_failures": sd["link_auth_failures"]})
            net.stop("D")

            # 3. Legacy downgrade refused in both directions
            net.start("L", protected_links=False, contacts=[net.identities["A"]["public_key"],
                                                            net.identities["C"]["public_key"]],
                      routes=[{"destination": net.identities["C"]["id"], "via": net.addresses["B"]}])
            net.send("L", "C", "legacy into protected", succeeds=False, timeout_ms=2000)
            net.request("A", {"command": "add_contact", "public_key": net.identities["L"]["public_key"]})
            net.request("A", {"command": "route", "to": net.identities["L"]["id"], "via": net.addresses["L"]})
            net.send("A", "L", "protected into legacy", succeeds=False, timeout_ms=2000)
            rep_after = net.send("A", "C", "still alive after downgrade checks")
            proof.check("legacy_downgrade_refused_both_directions",
                        rep_after["status"] == "delivered" and net.texts("L") == []
                        and "legacy into protected" not in net.texts("C"))
            net.stop_all("A", "B", "C", "L")

            # ------------------------------------------------------------------
            # 4. Discovered A -> B -> C over protected_links: true
            # ------------------------------------------------------------------
            for name in ("DA", "DB", "DC"):
                net.new_identity(name)
            net.alloc_addresses("DA", "DB", "DC")
            pub_db = net.identities["DB"]["public_key"]

            net.start("DB", public_relay=True, links=[
                {"address": net.addresses["DA"], "kind": "lan"},
                {"address": net.addresses["DC"], "kind": "lan"},
            ])
            net.start("DA", contacts=[net.identities["DC"]["public_key"]], links=[
                {"address": net.addresses["DB"], "kind": "lan", "expected_peer": pub_db},
            ])
            net.start("DC", contacts=[net.identities["DA"]["public_key"]], links=[
                {"address": net.addresses["DB"], "kind": "lan", "expected_peer": pub_db},
            ])
            net.wait_for("DA", lambda s: s["discovery"]["neighbours"] >= 1)
            net.wait_for("DB", lambda s: s["discovery"]["neighbours"] >= 2)
            net.wait_for("DC", lambda s: s["discovery"]["neighbours"] >= 1)
            time.sleep(0.35)

            disc_ac = "protected discovered A->C — café"
            disc_ca = "protected discovered C->A"
            r_da = net.send("DA", "DC", disc_ac, timeout_ms=8000)
            r_dc = net.send("DC", "DA", disc_ca, timeout_ms=8000)
            sda, sdb, sdc = net.status("DA"), net.status("DB"), net.status("DC")
            relay_log_db = net.log_text("DB")
            leaked_disc = [x for x in (disc_ac, disc_ca, net.identities["DA"]["id"],
                                       net.identities["DC"]["id"], net.identities["DA"]["public_key"],
                                       net.identities["DC"]["public_key"]) if x in relay_log_db]
            proof.check("discovered_abc_protected_bidirectional_and_private_relay",
                        r_da["status"] == "delivered" and r_dc["status"] == "delivered"
                        and sda["routes"] == 0 and sdb["routes"] == 0 and sdc["routes"] == 0
                        and sda["link_auth_failures"] == 0 and sdc["link_auth_failures"] == 0
                        and net.texts("DC") == [disc_ac] and net.texts("DA") == [disc_ca]
                        and not leaked_disc,
                        {"leaked": leaked_disc, "DB_fwd": sdb["forwarded"]})
            net.stop_all("DA", "DB", "DC")

            # ------------------------------------------------------------------
            # 5. Direct PMA1 invite redeem + PWM1 deposit/pickup + impostor fail
            # ------------------------------------------------------------------
            for name in ("MB", "MA", "MC", "MFake", "MRogue"):
                net.new_identity(name)
            net.alloc_addresses("MB", "MA", "MC", "MFake", "MRogue")
            pub_mb = net.identities["MB"]["public_key"]

            net.start("MB", public_relay=True, mailbox={"trusted_wall_clock": True})
            net.start("MA", contacts=[net.identities["MC"]["public_key"]])
            net.start("MC", contacts=[net.identities["MA"]["public_key"]], routes=[
                {"destination": net.identities["MA"]["id"], "via": net.addresses["MA"]},
            ])
            inv = net.cli("mailbox", "invite", "new", "--socket", net.root / "MB.sock",
                          "--address", net.addresses["MB"], "--no-qr")
            label = net.cli("mailbox", "new-label")["label"]
            redeemed = net.cli("mailbox", "redeem", "--socket", net.root / "MC.sock",
                               "--card", inv["card"], "--label", label)
            proof.check("direct_pma1_invite_redeem_over_protected_link",
                        label in redeemed.get("labels", []))
            net.stop("MC")

            msg_mbx = "protected direct mailbox PWM1 — café"
            dep = net.cli("mailbox", "queue", "--socket", net.root / "MA.sock",
                          "--label", label, "--relay-address", net.addresses["MB"],
                          "--relay-key", pub_mb, "--to", net.identities["MC"]["id"],
                          "--message", msg_mbx)
            mbx_id = dep["message_id"]
            net.until("MA deposit stored", lambda: net.outbox_entry("MA", mbx_id)["mailbox"]["relay_result"] == "stored")
            net.wait_for("MB", lambda s: s["mailbox"]["stored"] == 1)

            mbx_file = (net.root / "MB.sock.mailbox.json").read_text()
            net.start("MC", contacts=[net.identities["MA"]["public_key"]], routes=[
                {"destination": net.identities["MA"]["id"], "via": net.addresses["MA"]},
            ])
            net.wait_for("MB", lambda s: s["mailbox"]["stored"] == 0 and s["mailbox"]["retired"] == 1)
            net.until("MA receives MC mailbox receipt",
                      lambda: net.outbox_entry("MA", mbx_id)["state"] == "delivered")
            mbx_file_after = (net.root / "MB.sock.mailbox.json").read_text()
            relay_mbx_view = mbx_file + mbx_file_after + net.log_text("MB")
            leaked_mbx = [x for x in (msg_mbx, mbx_id, net.identities["MA"]["id"], net.identities["MC"]["id"],
                                      net.identities["MA"]["public_key"], net.identities["MC"]["public_key"])
                          if x in relay_mbx_view]
            proof.check("direct_pwm1_deposit_pickup_receipt_and_privacy",
                        net.texts("MC") == [msg_mbx] and not leaked_mbx, leaked_mbx)

            # Impostor check: claim MB's public_key at MFake's address
            net.start("MFake", public_relay=True, mailbox={"trusted_wall_clock": True})
            net.start("MRogue", contacts=[net.identities["MC"]["public_key"]])
            forged = invite_card(bytes.fromhex(pub_mb), secrets.token_bytes(16), net.addresses["MFake"])
            net.cli("mailbox", "redeem", "--socket", net.root / "MRogue.sock",
                    "--card", forged, "--label", label, succeeds=False)
            failures_after_pma1 = net.status("MRogue")["link_auth_failures"]
            net.cli("mailbox", "queue", "--socket", net.root / "MRogue.sock",
                    "--label", label, "--relay-address", net.addresses["MFake"],
                    "--relay-key", pub_mb, "--to", net.identities["MC"]["id"],
                    "--message", "must never reach impostor")
            net.wait_for("MRogue", lambda s: s["link_auth_failures"] > failures_after_pma1, timeout=10)
            proof.check("impostor_pma1_and_pwm1_rejected_on_peer_mismatch",
                        failures_after_pma1 >= 1 and net.status("MFake")["mailbox"]["stored"] == 0,
                        {"pma1_failures": failures_after_pma1, "fake_stored": net.status("MFake")["mailbox"]["stored"]})
            net.stop_all("MB", "MA", "MC", "MFake", "MRogue")

            # ------------------------------------------------------------------
            # 6. Direct PWF1 feed push + startup catch-up over protected_links
            # ------------------------------------------------------------------
            for name in ("FRelay", "FSub", "FLate"):
                net.new_identity(name)
            net.alloc_addresses("FRelay", "FSub", "FLate")
            pub_dir = net.root / "pub-feeds"
            feed_meta = net.cli("feed", "new", "--dir", pub_dir, "--name", "prot-news")
            f_card = feed_meta["card"]
            f_key = f_card.split("/")[2]

            net.start("FSub", feeds={
                "dir": "FSub-feeds", "neighbours": [], "trusted_wall_clock": True,
                "serve_neighbours": False, "sync_from": [], "sync_interval_secs": 30,
            })
            net.cli("feed", "follow", "--socket", net.root / "FSub.sock", "--card", f_card)
            net.start("FRelay", public_relay=True, feeds={
                "dir": "pub-feeds", "neighbours": [net.addresses["FSub"]], "trusted_wall_clock": True,
                "serve_neighbours": True, "sync_from": [], "sync_interval_secs": 30,
            })
            net.cli_raw("feed", "post", "--socket", net.root / "FRelay.sock", "--text", "protected push 1")
            net.wait_for("FSub", lambda s: s["feeds"]["pushes_stored"] == 1)
            sub_posts = [p["text"] for p in net.cli("feed", "read", "--socket", net.root / "FSub.sock",
                                                    "--key", f_key)["posts"]]
            proof.check("direct_pwf1_push_over_protected_link", sub_posts == ["protected push 1"], sub_posts)

            net.cli_raw("feed", "post", "--socket", net.root / "FRelay.sock", "--text", "protected catchup 2")
            net.cli("feed", "follow", "--dir", net.root / "FLate-feeds", "--card", f_card)
            net.start("FLate", feeds={
                "dir": "FLate-feeds", "neighbours": [], "trusted_wall_clock": True,
                "serve_neighbours": False, "sync_from": [net.addresses["FRelay"]], "sync_interval_secs": 30,
            })
            net.wait_for("FLate", lambda s: s["feeds"]["synced_items"] == 2)
            late_posts = [p["text"] for p in net.cli("feed", "read", "--socket", net.root / "FLate.sock",
                                                     "--key", f_key)["posts"]]
            proof.check("direct_pwf1_catchup_over_protected_link",
                        late_posts == ["protected push 1", "protected catchup 2"], late_posts)
            net.stop_all("FRelay", "FSub", "FLate")

            # ------------------------------------------------------------------
            # 7. Local 0600 Unix adapter_socket raw-pipe attach, drop, reconnect
            # ------------------------------------------------------------------
            # PA (personal, pins PC) - PB (public relay: no contact, no app grant, forwards only,
            # as E-19 requires) - PC (personal, pins PA). PA and PC pin PB's key, so their links
            # come up only if PB proves it.
            for name in ("PA", "PB", "PC"):
                net.new_identity(name)
            net.alloc_addresses("PA", "PB", "PC")
            pub_pa = net.identities["PA"]["public_key"]
            pub_pb = net.identities["PB"]["public_key"]
            pub_pc = net.identities["PC"]["public_key"]
            sock_pa = net.root / "PA.adapter.sock"
            sock_pb = net.root / "PB.adapter.sock"
            sock_pc = net.root / "PC.adapter.sock"
            slot_ab = "127.0.0.1:47101"  # PA's route to PC, via PB
            slot_ba = "127.0.0.1:47102"  # PB's route to PA
            slot_cb = "127.0.0.1:47103"  # PC's route to PA, via PB
            slot_bc = "127.0.0.1:47104"  # PB's route to PC

            net.start("PB", public_relay=True, adapter_socket=sock_pb.name, routes=[
                {"destination": net.identities["PA"]["id"], "via": slot_ba},
                {"destination": net.identities["PC"]["id"], "via": slot_bc},
            ])
            net.start("PA", adapter_socket=sock_pa.name, contacts=[pub_pc], routes=[
                {"destination": net.identities["PC"]["id"], "via": slot_ab, "expected_peer": pub_pb},
            ])
            net.start("PC", adapter_socket=sock_pc.name, contacts=[pub_pa], routes=[
                {"destination": net.identities["PA"]["id"], "via": slot_cb, "expected_peer": pub_pb},
            ])
            proof.check("adapter_socket_mode_0600",
                        all((os.stat(sock).st_mode & 0o777) == 0o600
                            for sock in (sock_pa, sock_pb, sock_pc)))

            attach_a = {"adapter": 1, "role": "initiator", "kind": "ble", "slot": slot_ab, "expected_peer": pub_pb}
            attach_ba = {"adapter": 1, "role": "responder", "kind": "ble", "slot": slot_ba, "expected_peer": None}
            attach_c = {"adapter": 1, "role": "initiator", "kind": "ble", "slot": slot_cb, "expected_peer": pub_pb}
            attach_bc = {"adapter": 1, "role": "responder", "kind": "ble", "slot": slot_bc, "expected_peer": None}
            pipe_c = RawPipePair(sock_pc, attach_c, sock_pb, attach_bc)
            try:
                pipe1 = RawPipePair(sock_pa, attach_a, sock_pb, attach_ba)
                try:
                    net.wait_for("PA", lambda s: s["adapter_links"] == 1)
                    net.wait_for("PC", lambda s: s["adapter_links"] == 1)
                    net.wait_for("PB", lambda s: s["adapter_links"] == 2)
                    secret_ac = "secret raw-pipe payload A->C 42 — café"
                    secret_ca = "secret raw-pipe payload C->A 99"
                    r1 = net.send("PA", "PC", secret_ac)
                    r2 = net.send("PC", "PA", secret_ca)
                    wire = pipe1.bytes_captured() + pipe_c.bytes_captured()
                    leaked_wire = [
                        tok for tok in (secret_ac.encode(), secret_ca.encode(), b'"ciphertext"',
                                        net.identities["PA"]["id"].encode(), net.identities["PC"]["id"].encode())
                        if tok in wire
                    ]
                    sa, sb, sc = net.status("PA"), net.status("PB"), net.status("PC")
                    proof.check("adapter_socket_public_relay_forwards_both_ways_with_key_proven_and_zero_plaintext",
                                r1["status"] == "delivered" and r2["status"] == "delivered"
                                and net.texts("PC") == [secret_ac] and net.texts("PA") == [secret_ca]
                                and sb["public_relay"] is True
                                and sa["link_auth_failures"] == 0 and sb["link_auth_failures"] == 0
                                and sc["link_auth_failures"] == 0
                                and len(wire) > 0 and not leaked_wire,
                                {"wire_bytes": len(wire), "leaked": len(leaked_wire),
                                 "PB_forwarded": sb["forwarded"]})
                finally:
                    pipe1.close()

                net.wait_for("PA", lambda s: s["adapter_links"] == 0)
                net.wait_for("PB", lambda s: s["adapter_links"] == 1)
                net.send("PA", "PC", "while disconnected", succeeds=False, timeout_ms=1000)

                pipe2 = RawPipePair(sock_pa, attach_a, sock_pb, attach_ba)
                try:
                    net.wait_for("PA", lambda s: s["adapter_links"] == 1)
                    net.wait_for("PB", lambda s: s["adapter_links"] == 2)
                    r3 = net.send("PA", "PC", "reconnected raw-pipe delivery")
                    proof.check("adapter_socket_drop_and_reconnect_recovery",
                                r3["status"] == "delivered"
                                and net.texts("PC") == [secret_ac, "reconnected raw-pipe delivery"]
                                and net.status("PA")["link_auth_failures"] == 0)
                finally:
                    pipe2.close()
            finally:
                pipe_c.close()

        proof.report["passed"] = True
    finally:
        proof.report["finished_at"] = now_utc()
        if report_path:
            report_path.write_text(json.dumps(proof.report, indent=2) + "\n")
    if not proof.report["passed"]:
        raise SystemExit("FAILED protected links demo")
    print(f"PASSED: all {len(proof.report['checks'])} protected-links CLI checks succeeded.", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("--binary", type=Path, help="use an already built pathweft binary")
    parser.add_argument("--report", type=Path, help="write JSON check report here")
    args = parser.parse_args()
    if args.binary:
        binary = args.binary.resolve()
        if not binary.is_file():
            parser.error(f"--binary {binary} does not exist")
    else:
        subprocess.run(["cargo", "build", "--locked", "-p", "pathweft"], cwd=ROOT, check=True, timeout=600)
        binary = ROOT / "target/debug/pathweft"
    demonstrate(binary, args.report)


if __name__ == "__main__":
    main()
