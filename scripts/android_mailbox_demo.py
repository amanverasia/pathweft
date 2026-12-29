#!/usr/bin/env python3
"""Prove Android offline mailbox delivery in both directions through a Linux relay, on a disposable emulator.

See docs/android.md, "Offline mailbox setup". Run it on the Linux host that has adb and a disposable Android
emulator with the debug app (app-debug.apk) installed. Two desktop `pathweft` nodes run on this host, on
127.0.0.1 only: a relay R that hosts the mailboxes, and a peer P. The emulator reaches R as 10.0.2.2, and R
reaches the phone through an emulator TCP redirect (`adb emu redir`) to the phone's fixed listener 47051. The
phone and P each have only a discovery link to R; no node has a manual route.

1. With the phone's network service stopped, P deposits a sealed message for it at R. The phone starts,
   collects it automatically, R releases its copy and P receives the phone's delivery receipt.
2. After an app-process restart the phone still holds exactly one copy, its saved mailbox settings and the
   same mailbox key.
3. With P stopped, the phone deposits a reply at R with the 24-hour default. P restarts and collects it, and
   the phone receives P's delivery receipt.

R must never see either text or either message ID. Afterwards the script forgets the two test messages on
the phone, restores its settings and running state, removes the redirect and, on Android 17, revokes the
local-network permission if the script granted it. The phone's identity and mailbox key are kept.
"""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import tempfile
import time

from android_demo import AndroidNode
from discovery_demo import free_ports
from mailbox_demo import MailboxNetwork

ANDROID_LISTEN_PORT = 47051
LOCAL_NETWORK = "android.permission.ACCESS_LOCAL_NETWORK"
DAY_MS = 24 * 60 * 60 * 1000
TO_PHONE = "offline mailbox delivery to the phone"
TO_PEER = "offline mailbox reply from the phone"


def now():
    return datetime.now(timezone.utc).isoformat()


class Proof:
    def __init__(self):
        self.report = {"started_at": now(), "passed": False, "checks": []}

    def check(self, name, condition, detail=None):
        entry = {"name": name, "passed": bool(condition)}
        if detail is not None:
            entry["detail"] = detail
        self.report["checks"].append(entry)
        suffix = "" if condition or detail is None else f": {detail}"
        print(f"{'PASS' if condition else 'FAIL'} {name}{suffix}", flush=True)
        if not condition:
            raise AssertionError(f"{name}{suffix}")

    def until(self, name, probe, timeout=120):
        """Poll probe() until it returns a true value, then record the check."""
        deadline, last = time.monotonic() + timeout, None
        while time.monotonic() < deadline:
            try:
                value = probe()
                if value:
                    self.check(name, True)
                    return value
                last = value
            except (AssertionError, KeyError, IndexError, StopIteration, TypeError, OSError, RuntimeError,
                    ValueError) as error:
                last = repr(error)
            time.sleep(0.5)
        self.check(name, False, f"timed out after {timeout} s; last: {last}")


class RelayNetwork(MailboxNetwork):
    """Relay R and peer P on 127.0.0.1. The phone joins only through discovery links to R."""

    def __init__(self, binary, phone_identity, phone_mailbox_key, redirect_port):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pw-android-mailbox-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        self.addresses = {name: f"127.0.0.1:{port}" for name, port in zip("RP", free_ports(2))}
        self.phone_identity, self.phone_mailbox_key = phone_identity, phone_mailbox_key
        self.redirect_port = redirect_port
        try:
            for name in ("R", "P", "P-mailbox"):
                self.identities[name] = self.cli("identity", "new", "--out", self.root / f"{name}.key")
            self.relay_key = self.identities["R"]["public_key"]
            self.phone_label = self.cli("mailbox", "new-label")["label"]
            self.peer_label = self.cli("mailbox", "new-label")["label"]
            self.start_relay()
            for label, key in ((self.phone_label, phone_mailbox_key),
                               (self.peer_label, self.identities["P-mailbox"]["public_key"])):
                self.cli("mailbox", "register", "--socket", self.root / "R.sock", "--label", label, "--public-key", key)
            self.start_peer()
        except BaseException:
            self.close()
            raise

    def start_relay(self):
        self.start("R", mailbox={"trusted_wall_clock": True},
                   links=[{"address": self.addresses["P"], "kind": "lan"},
                          {"address": f"127.0.0.1:{self.redirect_port}", "kind": "lan"}],
                   mailbox_route_contacts=[self.phone_mailbox_key, self.identities["P-mailbox"]["public_key"]])

    def start_peer(self):
        self.start("P", contacts=[self.phone_identity["public_key"]],
                   links=[{"address": self.addresses["R"], "kind": "lan"}],
                   mailbox_route={"relay_key": self.relay_key, "identity": "P-mailbox.key"},
                   pickup={"relay": {"public_key": self.relay_key}, "identity": "P-mailbox.key",
                           "labels": [self.peer_label]})

    def status(self, name):
        return self.request(name, {"command": "status"})

    def peer_outgoing(self, message_id):
        return next(entry for entry in self.request("P", {"command": "outbox"})["entries"]
                    if entry["message_id"] == message_id)

    def relay_view(self):
        """Everything R keeps or logs: its mailbox state file and its event log."""
        state = self.root / "R.sock.mailbox.json"
        return (state.read_text() if state.exists() else "") + self.log_text("R")


def phone_outgoing(phone, message_id):
    return next(entry for entry in phone.control("outbox")["entries"] if entry["message_id"] == message_id)


def start_phone(phone, settings=None):
    # The foreground service may only be started while the app is in the foreground.
    phone.adb("shell", "am", "start", "-W", "-n", phone.PACKAGE + "/" + phone.SCREEN)
    phone.control("node_choices", {"on": True})  # R and P speak plain links; the app itself never does (D-129)
    if settings is not None:
        phone.control("configure", settings)
    phone.control("start")


def local_network_granted(phone):
    dump = phone.adb("shell", "dumpsys", "package", phone.PACKAGE)
    match = re.search(re.escape(LOCAL_NETWORK) + r": granted=(true|false)", dump)
    return match is not None and match.group(1) == "true"


def exercise(proof, phone, binary, redirect_port, mailbox_key, sent):
    android = phone.identity
    with RelayNetwork(binary, android, mailbox_key, redirect_port) as net:
        settings = {
            "name": "Android", "listen": f"0.0.0.0:{ANDROID_LISTEN_PORT}", "relay": True,
            "contacts": [net.identities["P"]["public_key"]], "routes": [],
            "links": [{"address": f"10.0.2.2:{net.addresses['R'].rsplit(':', 1)[1]}", "kind": "lan"}],
            "discovery": True, "protected_links": False, "forward_secrecy": False,
            "mailbox_client": {"relay": {"public_key": net.relay_key}, "pickup_labels": [net.phone_label]},
        }
        proof.until("peer_discovers_the_relay", lambda: net.status("P")["discovery"]["neighbours"] >= 1, 30)

        queued = net.cli("mailbox", "queue", "--socket", net.root / "P.sock", "--label", net.phone_label,
                         "--relay-key", net.relay_key, "--to", android["id"], "--message", TO_PHONE)
        sent["to_phone"] = to_phone = queued["message_id"]
        proof.until("relay_stores_the_peer_copy",
                    lambda: net.peer_outgoing(to_phone)["mailbox"]["relay_result"] == "stored")
        proof.check("relay_state_file_written", (net.root / "R.sock.mailbox.json").exists())
        relay_seen = net.relay_view()
        proof.check("phone_service_stopped_during_the_deposit", not phone.control("status").get("running", False))
        proof.check("relay_holds_one_copy", net.status("R")["mailbox"]["stored"] == 1, net.status("R")["mailbox"])
        proof.check("peer_delivery_unconfirmed_before_pickup", net.peer_outgoing(to_phone)["state"] == "unconfirmed")
        start_phone(phone, settings)
        proof.until("relay_releases_its_copy_after_phone_pickup", lambda: net.status("R")["mailbox"]["retired"] == 1)
        proof.until("peer_receives_the_phone_delivery_receipt",
                    lambda: net.peer_outgoing(to_phone)["state"] == "delivered")
        read = phone.control("inbox_read", {"message_id": to_phone})
        proof.check("phone_reads_the_exact_text", read["text"] == TO_PHONE, read)
        routes = {"Android": phone.control("status")["routes"], "R": net.status("R")["routes"],
                  "P": net.status("P")["routes"]}
        proof.check("no_manual_routes", all(count == 0 for count in routes.values()), routes)
        print("PASS: P deposited while the phone was stopped; the phone collected it automatically and P got its receipt.",
              flush=True)

        phone.adb("shell", "am", "force-stop", phone.PACKAGE)
        saved = phone.control("settings")
        proof.check("phone_mailbox_settings_survive_the_process_restart",
                    saved.get("mailbox_client") == settings["mailbox_client"] and saved.get("links") == settings["links"],
                    saved)
        start_phone(phone)
        copies = [entry for entry in phone.control("inbox")["entries"] if entry["message_id"] == to_phone]
        proof.check("phone_keeps_exactly_one_copy_after_restart", len(copies) == 1, len(copies))
        proof.check("phone_mailbox_key_unchanged", phone.control("mailbox_identity")["public_key"] == mailbox_key)
        print("PASS: after an app-process restart the phone kept one copy, its settings and its mailbox key.", flush=True)

        net.crash("P")
        reply = phone.control("queue_mailbox", {"to": net.identities["P"]["id"], "message": TO_PEER,
                                                "label": net.peer_label})
        sent["to_peer"] = to_peer = reply["message_id"]
        lifetime = reply["expires_at_ms"] - reply["created_at_ms"]
        proof.check("phone_deposit_uses_the_24_hour_default", lifetime == DAY_MS, lifetime)
        proof.until("relay_stores_the_phone_reply",
                    lambda: phone_outgoing(phone, to_peer)["mailbox"]["relay_result"] == "stored")
        relay_seen += net.relay_view()
        proof.check("phone_reply_unconfirmed_while_the_peer_is_down",
                    phone_outgoing(phone, to_peer)["state"] == "unconfirmed")
        net.start_peer()
        proof.until("peer_collects_the_reply_after_restart",
                    lambda: net.request("P", {"command": "inbox_read", "message_id": to_peer})["text"] == TO_PEER)
        proof.until("phone_receives_the_peer_delivery_receipt",
                    lambda: phone_outgoing(phone, to_peer)["state"] == "delivered")
        final = net.status("R")["mailbox"]
        proof.report["relay_mailbox_final"] = final
        proof.check("relay_released_both_copies", final["stored"] == 0 and final["retired"] == 2, final)
        relay_seen += net.relay_view()
        leaked = [value for value in (TO_PHONE, TO_PEER, to_phone, to_peer) if value in relay_seen]
        proof.check("relay_saw_no_text_or_message_id", not leaked, leaked)
        print("PASS: the phone deposited while P was down; P collected it after restart and the phone got its receipt.",
              flush=True)


def demonstrate(proof, adb, serial, binary):
    phone = AndroidNode({"name": "Android", "address": "127.0.0.1", "adb": adb, "adb_serial": serial})

    def prop(name):
        return phone.adb("shell", "getprop", name).strip()

    sdk = int(prop("ro.build.version.sdk"))
    proof.report["emulator"] = {"serial": serial, "model": prop("ro.product.model"), "api": sdk,
                                "release": prop("ro.build.version.release"), "abi": prop("ro.product.cpu.abi")}
    proof.check("serial_is_an_emulator", prop("ro.kernel.qemu") == "1", proof.report["emulator"])
    installed = phone.adb("shell", "pm", "list", "packages", phone.PACKAGE).split()
    proof.check("debug_app_installed", f"package:{phone.PACKAGE}" in installed, "install app-debug.apk first")
    granted, prepared, redirect_port, sent, cleanup_errors = False, False, None, {}, []
    try:
        if sdk >= 37 and not local_network_granted(phone):
            # Starting the network through the debug provider skips the app's own permission prompt.
            phone.adb("shell", "pm", "grant", phone.PACKAGE, LOCAL_NETWORK)
            granted = True
        phone.prepare()  # remembers the saved settings and running state, then stops the service
        prepared = True
        mailbox_key = phone.control("mailbox_identity")["public_key"]
        port, = free_ports(1)
        proof.check("emulator_redirect_added",
                    phone.adb("emu", "redir", "add", f"tcp:{port}:{ANDROID_LISTEN_PORT}").strip() == "OK")
        redirect_port = port
        exercise(proof, phone, binary, redirect_port, mailbox_key, sent)
        proof.report["passed"] = True
    finally:
        for operation, key in (("inbox_forget", "to_phone"), ("forget", "to_peer")):
            if key in sent:
                try:
                    phone.control(operation, {"message_id": sent[key]})
                except Exception as error:
                    cleanup_errors.append(f"{operation}: {error}")
        if prepared:
            original = (phone.original_settings, phone.original_running)
            try:
                phone.control("node_choices", {"on": False})
                phone.cleanup()  # stops the service, restores the saved settings and the original running state
                restored = phone.control("settings") == original[0]
                running = bool(phone.control("status").get("running", False))
                if not restored or running != bool(original[1]):
                    cleanup_errors.append("phone settings or running state differ from before the run")
            except Exception as error:
                cleanup_errors.append(f"restore phone: {error}")
        if redirect_port is not None:
            try:
                phone.adb("emu", "redir", "del", f"tcp:{redirect_port}")
            except Exception as error:
                cleanup_errors.append(f"remove redirect: {error}")
        if granted:
            try:
                phone.adb("shell", "pm", "revoke", phone.PACKAGE, LOCAL_NETWORK)
            except Exception as error:
                cleanup_errors.append(f"revoke {LOCAL_NETWORK}: {error}")
        proof.report["local_network_granted_by_script"] = granted
        proof.report["cleanup_errors"] = cleanup_errors
        if cleanup_errors:
            proof.report["passed"] = False
            print("CLEANUP ERRORS: " + "; ".join(cleanup_errors), flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__.strip().splitlines()[0])
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--serial", required=True, help="disposable emulator serial, such as emulator-5580")
    parser.add_argument("--binary", type=Path, required=True, help="desktop pathweft binary built on this host")
    parser.add_argument("--report", type=Path, help="write a JSON report here")
    args = parser.parse_args()
    if not re.fullmatch(r"emulator-\d+", args.serial):
        parser.error("--serial must be an emulator serial (emulator-NNNN); this proof never runs on a handset")
    if not args.binary.is_file():
        parser.error(f"--binary {args.binary} does not exist")
    proof = Proof()
    try:
        demonstrate(proof, args.adb, args.serial, args.binary.resolve())
    finally:
        proof.report["finished_at"] = now()
        if args.report:
            args.report.write_text(json.dumps(proof.report, indent=2) + "\n")
    if not proof.report["passed"]:
        raise SystemExit("FAILED: cleanup did not complete; see the messages above")
    print("PASSED: Android offline mailbox delivery in both directions through a relay, with restarts.", flush=True)


if __name__ == "__main__":
    main()
