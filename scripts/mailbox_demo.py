#!/usr/bin/env python3
"""Prove offline pickup with three Pathweft processes over loopback."""
import argparse
import json
import socket
import socketserver
import struct
import subprocess
import tempfile
import threading
from contextlib import contextmanager
from pathlib import Path

from demo import MAX_FRAME, ROOT, Network, exact
from discovery_demo import free_ports


def read_frame(stream):
    header = exact(stream, 4)
    size = struct.unpack(">I", header)[0]
    assert 1 <= size <= MAX_FRAME
    return header + exact(stream, size)


def read_record(stream):
    """One Protected Links transport record: 2-byte ciphertext length + ciphertext."""
    header = exact(stream, 2)
    size = struct.unpack(">H", header)[0]
    assert 17 <= size <= 32785, size
    return header + exact(stream, size)


def pump(src, dst):
    try:
        while True:
            chunk = src.recv(4096)
            if not chunk:
                break
            dst.sendall(chunk)
    except OSError:
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


class DropConfirmation(socketserver.StreamRequestHandler):
    """Forward the protected exchange up to the save acknowledgment, then drop it."""

    def handle(self):
        self.request.settimeout(6)
        try:
            with socket.create_connection(self.server.relay, timeout=4) as relay:
                relay.settimeout(6)
                forward = threading.Thread(target=pump, args=(relay, self.request), daemon=True)
                forward.start()
                relay.sendall(exact(self.request, 34))  # Msg 1
                relay.sendall(exact(self.request, 145))  # Msg 3
                relay.sendall(read_record(self.request))  # PWM1 hello
                relay.sendall(read_record(self.request))  # Pickup
                read_record(self.request)  # Saved acknowledgment, dropped
                self.server.dropped.set()
                self.request.close()
        except (OSError, RuntimeError):
            pass


class DropDepositReply(socketserver.StreamRequestHandler):
    """Let the relay finish storing before dropping the sender's reply."""

    def handle(self):
        self.request.settimeout(6)
        try:
            with socket.create_connection(self.server.relay, timeout=4) as relay:
                relay.settimeout(6)
                if self.server.forward_replies.is_set():
                    forward = threading.Thread(target=pump, args=(self.request, relay), daemon=True)
                    forward.start()
                    pump(relay, self.request)
                    return
                backward = threading.Thread(target=pump, args=(self.request, relay), daemon=True)
                backward.start()
                self.request.sendall(exact(relay, 178))  # Msg 2
                self.request.sendall(read_record(relay))  # Challenge
                read_record(relay)  # Deposited reply, dropped
                self.server.dropped.set()
                self.request.close()
        except (OSError, RuntimeError):
            pass


@contextmanager
def intercept(address, handler):
    host, port = address.split(":")
    with socketserver.ThreadingTCPServer(("127.0.0.1", 0), handler) as proxy:
        proxy.daemon_threads = True
        proxy.relay = (host, int(port))
        proxy.address = f"127.0.0.1:{proxy.server_address[1]}"
        proxy.dropped = threading.Event()
        proxy.forward_replies = threading.Event()
        worker = threading.Thread(target=proxy.serve_forever)
        worker.start()
        try:
            yield proxy
        finally:
            proxy.shutdown()
            worker.join()


class MailboxNetwork(Network):
    def __init__(self, binary):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pw-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        self.addresses = {node: f"127.0.0.1:{port}" for node, port in zip("AB", free_ports(2))}
        # C only dials out here. Let the OS pick its port at each start so another
        # process cannot claim a preselected port while C is offline.
        self.addresses["C"] = "127.0.0.1:0"
        try:
            for name in ("A", "B", "C", "pickup", "wrong"):
                self.identities[name] = self.cli("identity", "new", "--out", self.root / f"{name}.key")
            self.label = self.cli("mailbox", "new-label")["label"]
            self.start("A", contacts=[self.identities["C"]["public_key"]])
            self.start("B", public_relay=True, mailbox={"trusted_wall_clock": True})
            self.relay = {
                "address": self.addresses["B"], "public_key": self.identities["B"]["public_key"],
            }
            self.cli("mailbox", "register", "--socket", self.root / "B.sock", "--label", self.label,
                     "--public-key", self.identities["pickup"]["public_key"])
        except BaseException:
            self.close()
            raise

    def start(self, name, **settings):
        if name in self.logs:
            self.logs[name].close()
        config = {
            "name": name, "identity": f"{name}.key", "control_socket": f"{name}.sock",
            "listen": self.addresses[name], "forward_secrecy": False, **settings,
        }
        path = self.root / f"{name}.json"
        path.write_text(json.dumps(config))
        log = (self.root / f"{name}.log").open("a")
        self.logs[name] = log
        self.processes[name] = subprocess.Popen(
            [str(self.binary), "node", "--config", str(path)], stdout=log, stderr=subprocess.STDOUT,
        )
        self.wait_for(name, lambda value: "listen" in value)

    def start_recipient(self, identity="pickup", address=None, pin=True, receipt_route=False):
        relay = {**self.relay, "address": address or self.addresses["B"]}
        self.start(
            "C",
            pickup={"relay": relay, "identity": f"{identity}.key", "labels": [self.label]},
            contacts=[self.identities["A"]["public_key"]] if pin else [],
            routes=[{"destination": self.identities["A"]["id"], "via": self.addresses["A"]}]
            if receipt_route else [],
        )

    def start_sender(self):
        self.start("A", contacts=[self.identities["C"]["public_key"]])

    def crash(self, name):
        process = self.processes[name]
        process.kill()
        process.wait(timeout=3)

    def relay_status(self, stored, retired, timeout=5):
        return self.wait_for("B", lambda status: (
            status["mailbox"]["stored"] == stored and status["mailbox"]["retired"] == retired
        ), timeout)

    def outgoing(self, message_id):
        entries = self.request("A", {"command": "outbox"})["entries"]
        return next(entry for entry in entries if entry["message_id"] == message_id)


def demonstrate(binary):
    message = "sealed for an offline recipient — café"
    with MailboxNetwork(binary) as net:
        state_file = net.root / "B.sock.mailbox.json"
        with intercept(net.addresses["B"], DropDepositReply) as proxy:
            queued = net.cli(
                "mailbox", "queue", "--socket", net.root / "A.sock", "--label", net.label,
                "--relay-address", proxy.address, "--relay-key", net.relay["public_key"],
                "--to", net.identities["C"]["id"], "--message", message,
            )
            message_id = queued["message_id"]
            assert queued["expires_at_ms"] - queued["created_at_ms"] == 86_400_000
            assert proxy.dropped.wait(5), "relay never replied to the deposit"
            net.relay_status(stored=1, retired=0)
            assert "C" not in net.processes
            assert net.outgoing(message_id)["mailbox"]["relay_result"] is None
            print("PASS: A deposited a sealed copy while C was offline, and the relay's reply was dropped.")

            persisted = state_file.read_text()
            record = json.loads(persisted)["records"][0]
            assert record["copy"]["hops_after_deposit"] == 7
            net.crash("A")
            net.crash("B")
            net.start("B", public_relay=True, mailbox={"trusted_wall_clock": True})
            net.relay_status(stored=1, retired=0)
            proxy.forward_replies.set()
            net.start_sender()
            net.wait_for("A", lambda _: net.outgoing(message_id)["mailbox"]["relay_result"] == "stored")
            assert net.outgoing(message_id)["state"] == "unconfirmed"
            assert net.outgoing(message_id)["attempts"] >= 2
            assert json.loads(state_file.read_text())["records"] == [record]
            print("PASS: sender and relay restarted. The retry reused the copy ID, sealed bytes and deadline.")

        rejected = net.request("B", {"command": "status"})["rejected"]
        net.start_recipient(identity="wrong")
        net.wait_for("B", lambda value: value["rejected"] > rejected)
        assert net.request("C", {"command": "inbox"})["entries"] == []
        net.stop("C")
        net.relay_status(stored=1, retired=0)
        print("PASS: knowing the deposit label did not grant pickup access.")

        rejected = net.request("B", {"command": "status"})["rejected"]
        net.start_recipient(pin=False)
        net.wait_for("B", lambda value: value["rejected"] > rejected)
        assert net.request("C", {"command": "inbox"})["entries"] == []
        net.stop("C")
        net.relay_status(stored=1, retired=0)
        print("PASS: C declined to save text from an unpinned sender. The relay kept its copy.")

        with intercept(net.addresses["B"], DropConfirmation) as proxy:
            net.start_recipient(address=proxy.address)
            assert proxy.dropped.wait(5), "recipient never sent a save acknowledgment"
            net.relay_status(stored=1, retired=0)
            saved = net.request("C", {"command": "inbox_read", "message_id": message_id})
            assert saved["text"] == message
            assert net.outgoing(message_id)["state"] == "unconfirmed"
            net.crash("C")
        print("PASS: automatic pickup saved the message even though the save acknowledgment was lost.")

        net.start_recipient(receipt_route=True)
        net.relay_status(stored=0, retired=1)
        net.wait_for("A", lambda _: net.outgoing(message_id)["state"] == "delivered")
        assert net.outgoing(message_id)["receipt_id"]
        assert len(net.request("C", {"command": "inbox"})["entries"]) == 1
        assert net.request("C", {"command": "status"})["duplicates"] == 1
        assert net.log_text("C").count('"event":"text_received"') == 1
        assert json.loads(state_file.read_text())["records"][0]["copy"] is None
        print("PASS: C re-picked up the same copy after restart, saved no duplicate, and confirmed deletion.")
        print("PASS: A marked delivery only after receiving C's end-to-end receipt on a return path.")

        relay_view = persisted + state_file.read_text() + net.log_text("B")
        for value in (message, message_id, net.identities["A"]["id"], net.identities["C"]["id"],
                      net.identities["A"]["public_key"], net.identities["C"]["public_key"]):
            assert value not in relay_view
        print("PASS: relay storage and logs contained neither message text nor personal endpoint IDs or keys.")


class DiscoveredMailboxNetwork(MailboxNetwork):
    def __init__(self, binary):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pw-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        topology = "AXBYC"
        self.addresses = {
            node: f"127.0.0.1:{port}" for node, port in zip(topology, free_ports(len(topology)))
        }
        self.links = {
            node: [
                {"address": self.addresses[peer], "kind": "lan"}
                for peer in topology[max(0, at - 1):at + 2] if peer != node
            ]
            for at, node in enumerate(topology)
        }
        try:
            for name in (*topology, "sender-route", "pickup"):
                self.identities[name] = self.cli("identity", "new", "--out", self.root / f"{name}.key")
            self.label = self.cli("mailbox", "new-label")["label"]
            self.relay = {"public_key": self.identities["B"]["public_key"]}
            self.start("X", links=self.links["X"])
            self.start("Y", links=self.links["Y"])
            self.start_relay()
            self.start("A", links=self.links["A"], contacts=[self.identities["C"]["public_key"]],
                       mailbox_route={"relay_key": self.relay["public_key"], "identity": "sender-route.key"})
            self.cli("mailbox", "register", "--socket", self.root / "B.sock", "--label", self.label,
                     "--public-key", self.identities["pickup"]["public_key"])
            self.wait_for("A", lambda status: status["discovery"]["neighbours"] == 1)
        except BaseException:
            self.close()
            raise

    def start_relay(self):
        self.start("B", public_relay=True, links=self.links["B"], mailbox={"trusted_wall_clock": True},
                   mailbox_route_contacts=[self.identities[key]["public_key"] for key in ("sender-route", "pickup")])

    def start_discovered_recipient(self):
        self.start("C", links=self.links["C"], contacts=[self.identities["A"]["public_key"]],
                   mailbox_route={"relay_key": self.relay["public_key"], "identity": "pickup.key"},
                   pickup={"relay": self.relay, "identity": "pickup.key", "labels": [self.label]})
        self.wait_for("C", lambda status: status["discovery"]["neighbours"] == 1)


def demonstrate_discovery(binary):
    message = "offline delivery over four discovered hops"
    with DiscoveredMailboxNetwork(binary) as net:
        queued = net.cli("mailbox", "queue", "--socket", net.root / "A.sock", "--label", net.label,
                         "--relay-key", net.relay["public_key"], "--to", net.identities["C"]["id"],
                         "--message", message)
        identifier = queued["message_id"]
        net.wait_for("A", lambda _: net.outgoing(identifier)["mailbox"]["relay_result"] == "stored")
        assert net.outgoing(identifier)["state"] == "unconfirmed"
        assert "C" not in net.processes
        state_file = net.root / "B.sock.mailbox.json"
        persisted = state_file.read_text()
        record = json.loads(persisted)["records"][0]
        assert record["deposit_hops"] == 2
        assert net.request("X", {"command": "status"})["forwarded"] > 0
        print("PASS: A discovered B through X and deposited over two handoffs while C was offline.")

        net.crash("B")
        net.start_relay()
        net.relay_status(stored=1, retired=0)
        net.start_discovered_recipient()
        # C's first pickup can run before discovery finds the relay; the retries come 4 s and then 8 s later
        # (pickup_delay), so allow 15 s (E-29).
        net.relay_status(stored=0, retired=1, timeout=15)
        assert net.request("C", {"command": "inbox_read", "message_id": identifier})["text"] == message
        inbox = json.loads((net.root / "C.sock.inbox.json").read_text())
        assert len(inbox["messages"]) == 1
        assert inbox["messages"][0]["packet"]["remaining_hops"] == 4
        assert net.request("Y", {"command": "status"})["forwarded"] > 0
        print("PASS: B restarted and C collected through Y. Four handoffs consumed four of eight hops.")

        net.wait_for("A", lambda _: net.outgoing(identifier)["state"] == "delivered")
        for name in "AXBYC":
            assert net.request(name, {"command": "status"})["routes"] == 0
        print("PASS: A received C's delivery receipt over a discovered path with zero manual routes.")

        relay_view = persisted + state_file.read_text() + "".join(net.log_text(n) for n in "XBY")
        for value in (message, identifier, *(net.identities[n][key] for n in "AC" for key in ("id", "public_key"))):
            assert value not in relay_view
        print("PASS: the mailbox host and both intermediate relays logged no endpoint IDs, keys or text.")


def demonstrate_channels(binary):
    chat = "org.example.chat"
    notes = "org.example." + "n" * 52
    chat_text = "private chat — café"
    queued_text = "queued app notes"
    offline_text = "\x01" * 512  # Largest text after JSON escaping.
    with DiscoveredMailboxNetwork(binary) as net:
        net.start_discovered_recipient()
        send = ("--socket", net.root / "A.sock", "--to", net.identities["C"]["id"])
        plain = net.cli("send", *send, "--message", "legacy text", "--timeout-ms", "8000")
        delivered = net.cli(
            "send", *send, "--message", chat_text, "--channel", chat, "--timeout-ms", "8000",
        )
        assert delivered["receipt_id"]
        queued = net.cli("queue", *send, "--message", queued_text, "--channel", notes)
        net.wait_for("A", lambda _: net.outgoing(queued["message_id"])["state"] == "delivered")
        net.stop("C")

        mail = net.cli(
            "mailbox", "queue", *send, "--message", offline_text, "--channel", notes,
            "--label", net.label, "--relay-key", net.relay["public_key"],
        )
        mail_id = mail["message_id"]
        net.wait_for("A", lambda _: net.outgoing(mail_id)["mailbox"]["relay_result"] == "stored")
        net.relay_status(stored=1, retired=0)
        relay_storage = (net.root / "B.sock.mailbox.json").read_text()
        net.start_discovered_recipient()
        # C's first pickup can run before discovery finds the relay; the retries come 4 s and then 8 s later
        # (pickup_delay), so allow 15 s (E-29).
        net.relay_status(stored=0, retired=1, timeout=15)
        net.wait_for("A", lambda _: net.outgoing(mail_id)["state"] == "delivered")
        assert net.outgoing(mail_id)["receipt_id"]

        inbox = ("inbox", "--socket", net.root / "C.sock")
        chat_inbox = (*inbox, "--channel", chat)
        notes_inbox = (*inbox, "--channel", notes)
        for args, expected in (
            (inbox, [plain["message_id"]]),
            (chat_inbox, [delivered["message_id"]]),
            (notes_inbox, [queued["message_id"], mail_id]),
        ):
            assert [entry["message_id"] for entry in net.cli(*args, "list")["entries"]] == expected
        for args in (inbox, chat_inbox):
            net.cli(*args, "read", "--message-id", mail_id, succeeds=False)
            net.cli(*args, "forget", "--message-id", mail_id, succeeds=False)
        assert net.cli(*chat_inbox, "read", "--message-id", delivered["message_id"])["text"] == chat_text
        read = net.cli(*notes_inbox, "read", "--message-id", mail_id)
        assert read["text"] == offline_text and read["channel"] == notes
        net.cli(*notes_inbox, "forget", "--message-id", mail_id)
        assert len(net.cli(*notes_inbox, "list")["entries"]) == 1

        inbox_storage = (net.root / "C.sock.inbox.json").read_text()
        relay_logs = "".join(net.log_text(name) for name in "XBY")
        for value in (chat, notes, chat_text, queued_text):
            assert value not in relay_storage + relay_logs + inbox_storage + net.log_text("C")
        print("PASS: two app channels and legacy text stayed separate across delivery, storage and restart.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, help="use an already built executable")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--discovered", action="store_true", help="test five nodes with discovered paths")
    mode.add_argument("--channels", action="store_true", help="test app channels and offline pickup")
    args = parser.parse_args()
    if args.binary:
        binary = args.binary.resolve()
    else:
        subprocess.run(["cargo", "build", "--locked", "-p", "pathweft"],
                       cwd=ROOT, check=True, timeout=600)
        binary = ROOT / "target/debug/pathweft"
    if args.channels:
        demonstrate_channels(binary)
    elif args.discovered:
        demonstrate_discovery(binary)
    else:
        demonstrate(binary)
