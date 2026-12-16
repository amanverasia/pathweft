#!/usr/bin/env python3
"""Prove Protected Links v1 between a disposable Android 17 emulator and Linux nodes.

Runs on the Linux host that holds adb and a disposable emulator running app-debug.apk.
Two desktop `pathweft` nodes run on 127.0.0.1 only: relay R (`protected_links: true`,
`public_relay: true`, mailbox enabled) and peer P (`protected_links: true`).
The emulator reaches Linux host listeners via 10.0.2.2, and Linux nodes reach Android's
47051 listener through `adb emu redir`.

Checks:
1. Android `protected_links: true` enforces `public_relay: false` and creates 0600 `adapter.sock`.
2. Discovered A <-> P delivery over R with zero manual routes and zero plaintext at R.
3. Wrong `expected_peer` on Android fails authentication (`link_auth_failures >= 1`, `neighbours == 0`).
4. Legacy unprotected Linux node (`protected_links: false`) is refused by Android without fallback.
5. Offline mailbox deposit/pickup + receipts work in both directions over `protected_links: true`.
"""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import time

from android_demo import AndroidNode
from android_mailbox_demo import (
    ANDROID_LISTEN_PORT, DAY_MS, LOCAL_NETWORK, Proof,
    local_network_granted, phone_outgoing, start_phone,
)
from discovery_demo import free_ports
from mailbox_demo import MailboxNetwork

TO_PHONE_DISC = "protected android discovery P->A — café"
TO_PEER_DISC = "protected android discovery A->P — café"
TO_PHONE_DISC2 = "protected android recovery check"
TO_PHONE_MBX = "protected android offline mailbox P->A — café"
TO_PEER_MBX = "protected android offline mailbox A->P — café"


def now_utc():
    return datetime.now(timezone.utc).isoformat()


class ProtectedRelayNetwork(MailboxNetwork):
    """Protected relay R (`public_relay: true`) and protected peer P on 127.0.0.1."""

    def __init__(self, binary, phone_identity, phone_mailbox_key, redirect_port):
        self.binary = binary
        import tempfile
        self.temp = tempfile.TemporaryDirectory(prefix="pw-android-prot-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        self.addresses = {name: f"127.0.0.1:{port}" for name, port in zip(("R", "P", "W", "L"), free_ports(4))}
        self.phone_identity, self.phone_mailbox_key = phone_identity, phone_mailbox_key
        self.redirect_port = redirect_port
        try:
            for name in ("R", "P", "P-mailbox", "W", "L"):
                self.identities[name] = self.cli("identity", "new", "--out", self.root / f"{name}.key")
            self.relay_key = self.identities["R"]["public_key"]
            self.phone_label = self.cli("mailbox", "new-label")["label"]
            self.peer_label = self.cli("mailbox", "new-label")["label"]
            self.start_relay()
            for label, key in ((self.phone_label, phone_mailbox_key),
                               (self.peer_label, self.identities["P-mailbox"]["public_key"])):
                self.cli("mailbox", "register", "--socket", self.root / "R.sock",
                         "--label", label, "--public-key", key)
            self.start_peer()
        except BaseException:
            self.close()
            raise

    def start_relay(self):
        self.start(
            "R",
            protected_links=True,
            public_relay=True,
            mailbox={"trusted_wall_clock": True},
            links=[{"address": self.addresses["P"], "kind": "lan"},
                   {"address": f"127.0.0.1:{self.redirect_port}", "kind": "lan"}],
            mailbox_route_contacts=[self.phone_mailbox_key, self.identities["P-mailbox"]["public_key"]],
        )

    def start_peer(self):
        self.start(
            "P",
            protected_links=True,
            contacts=[self.phone_identity["public_key"]],
            links=[{"address": self.addresses["R"], "kind": "lan", "expected_peer": self.relay_key}],
            mailbox_route={"relay_key": self.relay_key, "identity": "P-mailbox.key"},
            pickup={"relay": {"public_key": self.relay_key}, "identity": "P-mailbox.key",
                    "labels": [self.peer_label]},
        )

    def status(self, name):
        return self.request(name, {"command": "status"})

    def peer_outgoing(self, message_id):
        return next(entry for entry in self.request("P", {"command": "outbox"})["entries"]
                    if entry["message_id"] == message_id)

    def relay_view(self):
        state = self.root / "R.sock.mailbox.json"
        return (state.read_text() if state.exists() else "") + self.log_text("R")


def exercise(proof, phone, binary, redirect_port, mailbox_key, clean_inbox, clean_outbox):
    android = phone.identity
    with ProtectedRelayNetwork(binary, android, mailbox_key, redirect_port) as net:
        r_port = net.addresses["R"].rsplit(":", 1)[1]
        w_port = net.addresses["W"].rsplit(":", 1)[1]
        base_settings = {
            "name": "Android",
            "listen": f"0.0.0.0:{ANDROID_LISTEN_PORT}",
            "relay": True,
            "contacts": [net.identities["P"]["public_key"]],
            "routes": [],
            "links": [{"address": f"10.0.2.2:{r_port}", "kind": "lan", "expected_peer": net.relay_key}],
            "discovery": True,
            "protected_links": True,
            "mailbox_client": {"relay": {"public_key": net.relay_key}, "pickup_labels": [net.phone_label]},
        }

        # 1. Start Android with protected_links: true; verify status & 0600 adapter.sock
        start_phone(phone, base_settings)
        st = phone.control("status")
        proof.report["android_status_initial"] = st
        proof.check("android_protected_links_on_and_public_relay_off",
                    st.get("protected_links") is True and st.get("public_relay") is False, st)
        sock_mode = phone.adb("shell", "run-as", phone.PACKAGE, "stat", "-c", "%a",
                              "files/pathweft/adapter.sock").strip()
        proof.check("android_adapter_socket_mode_0600", sock_mode == "600", sock_mode)

        proof.until("android_discovers_protected_relay",
                    lambda: phone.control("status")["discovery"]["neighbours"] >= 1, 30)
        proof.until("peer_discovers_protected_relay",
                    lambda: net.status("P")["discovery"]["neighbours"] >= 1, 30)
        time.sleep(0.4)

        # 2. Discovered P <-> Android encrypted links with zero manual routes
        sent_pa = net.cli("send", "--socket", net.root / "P.sock",
                          "--to", android["id"], "--message", TO_PHONE_DISC, "--timeout-ms", "8000")
        clean_inbox.append(sent_pa["message_id"])
        sent_ap = phone.control("send", {"to": net.identities["P"]["id"], "message": TO_PEER_DISC,
                                         "timeout_ms": 8000})

        android_read = phone.control("inbox_read", {"message_id": sent_pa["message_id"]})
        peer_inbox = net.request("P", {"command": "inbox"})["entries"]
        peer_read = net.request("P", {"command": "inbox_read", "message_id": sent_ap["message_id"]})
        st_after = phone.control("status")
        routes = {"Android": st_after["routes"], "R": net.status("R")["routes"], "P": net.status("P")["routes"]}
        relay_seen = net.relay_view()
        leaked_disc = [x for x in (TO_PHONE_DISC, TO_PEER_DISC, sent_pa["message_id"], sent_ap["message_id"],
                                   android["id"], android["public_key"],
                                   net.identities["P"]["id"], net.identities["P"]["public_key"])
                       if x in relay_seen]
        proof.check("android_discovered_protected_bidirectional_delivery",
                    sent_pa["status"] == "delivered" and sent_ap["status"] == "delivered"
                    and android_read["text"] == TO_PHONE_DISC and peer_read["text"] == TO_PEER_DISC
                    and len(peer_inbox) == 1 and all(c == 0 for c in routes.values())
                    and st_after["link_auth_failures"] == 0 and not leaked_disc,
                    {"routes": routes, "auth_failures": st_after["link_auth_failures"], "leaked": leaked_disc})

        # 3. Wrong expected_peer check on Android (using non-dialing public relay W)
        net.start("W", protected_links=True, public_relay=True)
        phone.stop()
        bad_pin_settings = {
            **base_settings,
            "links": [{"address": f"10.0.2.2:{w_port}", "kind": "lan",
                       "expected_peer": net.identities["P"]["public_key"]}],
        }
        start_phone(phone, bad_pin_settings)
        bad_st = proof.until(
            "android_rejects_wrong_expected_peer",
            lambda: (lambda s: s if s["link_auth_failures"] >= 1 and s["discovery"]["neighbours"] == 0 else None)(
                phone.control("status")
            ),
            timeout=25,
        )
        proof.report["android_wrong_pin_status"] = bad_st
        net.stop("W")

        # 4. Restore correct link pin & verify legacy unprotected Linux peer L is refused
        phone.stop()
        start_phone(phone, base_settings)
        proof.until("android_recovers_discovery_after_pin_fix",
                    lambda: phone.control("status")["discovery"]["neighbours"] >= 1
                    and net.status("R")["discovery"]["neighbours"] >= 2, 30)
        time.sleep(0.35)
        net.start("L", protected_links=False,
                  contacts=[android["public_key"]],
                  routes=[{"destination": android["id"], "via": f"127.0.0.1:{redirect_port}"}])
        net.cli("send", "--socket", net.root / "L.sock", "--to", android["id"],
                "--message", "legacy downgrade attempt", "--timeout-ms", "2000", succeeds=False)
        inbox_ids = [e["message_id"] for e in phone.control("inbox")["entries"]]
        proof.check("android_refuses_legacy_unprotected_peer", inbox_ids == [sent_pa["message_id"]], inbox_ids)
        net.stop("L")

        # Confirm healthy protected links work in both directions after restart & downgrade attempt
        # (`queue` on P also exercises stale-route RouteError invalidation & rediscovery).
        sent_rec_ap = phone.control("send", {"to": net.identities["P"]["id"],
                                             "message": "protected android A->P post-downgrade",
                                             "timeout_ms": 8000})
        queued_rec = net.cli("queue", "--socket", net.root / "P.sock",
                             "--to", android["id"], "--message", TO_PHONE_DISC2, "--ttl-seconds", "60")
        clean_inbox.append(queued_rec["message_id"])
        proof.until("peer_discovers_fresh_android_route_and_delivers",
                    lambda: net.peer_outgoing(queued_rec["message_id"])["state"] == "delivered", 30)
        proof.check("android_recovers_send_after_downgrade_attempt",
                    sent_rec_ap["status"] == "delivered"
                    and net.request("P", {"command": "inbox_read",
                                          "message_id": sent_rec_ap["message_id"]})["text"]
                    == "protected android A->P post-downgrade"
                    and phone.control("inbox_read", {"message_id": queued_rec["message_id"]})["text"]
                    == TO_PHONE_DISC2)

        # 5. Offline mailbox round-trip over protected_links: true
        phone.stop()
        queued = net.cli("mailbox", "queue", "--socket", net.root / "P.sock",
                         "--label", net.phone_label, "--relay-key", net.relay_key,
                         "--to", android["id"], "--message", TO_PHONE_MBX)
        to_phone = queued["message_id"]
        clean_inbox.append(to_phone)
        proof.until("relay_stores_protected_copy_for_android",
                    lambda: net.peer_outgoing(to_phone)["mailbox"]["relay_result"] == "stored")
        start_phone(phone)
        proof.until("relay_retires_copy_after_android_protected_pickup",
                    lambda: net.status("R")["mailbox"]["retired"] == 1)
        proof.until("peer_receives_android_mailbox_receipt",
                    lambda: net.peer_outgoing(to_phone)["state"] == "delivered")
        proof.check("android_reads_protected_mailbox_message",
                    phone.control("inbox_read", {"message_id": to_phone})["text"] == TO_PHONE_MBX)

        net.crash("P")
        reply = phone.control("queue_mailbox", {"to": net.identities["P"]["id"],
                                                "message": TO_PEER_MBX, "label": net.peer_label})
        to_peer = reply["message_id"]
        clean_outbox.append(to_peer)
        proof.check("android_mailbox_uses_24h_default", reply["expires_at_ms"] - reply["created_at_ms"] == DAY_MS)
        proof.until("relay_stores_android_protected_reply",
                    lambda: phone_outgoing(phone, to_peer)["mailbox"]["relay_result"] == "stored")
        net.start_peer()
        proof.until("peer_collects_android_protected_reply",
                    lambda: net.request("P", {"command": "inbox_read", "message_id": to_peer})["text"] == TO_PEER_MBX)
        proof.until("android_receives_peer_mailbox_receipt",
                    lambda: phone_outgoing(phone, to_peer)["state"] == "delivered")

        final_mbx = net.status("R")["mailbox"]
        proof.report["relay_mailbox_final"] = final_mbx
        relay_seen = net.relay_view()
        leaked_mbx = [v for v in (TO_PHONE_MBX, TO_PEER_MBX, to_phone, to_peer) if v in relay_seen]
        proof.check("relay_retired_both_and_logged_no_secrets",
                    final_mbx["stored"] == 0 and final_mbx["retired"] == 2 and not leaked_mbx,
                    {"final": final_mbx, "leaked": leaked_mbx})


def demonstrate(proof, adb, serial, binary):
    phone = AndroidNode({"name": "Android", "address": "127.0.0.1", "adb": adb, "adb_serial": serial})

    def prop(name):
        return phone.adb("shell", "getprop", name).strip()

    sdk = int(prop("ro.build.version.sdk"))
    proof.report["emulator"] = {
        "serial": serial, "model": prop("ro.product.model"), "api": sdk,
        "release": prop("ro.build.version.release"), "abi": prop("ro.product.cpu.abi"),
    }
    proof.check("serial_is_an_emulator", prop("ro.kernel.qemu") == "1", proof.report["emulator"])
    installed = phone.adb("shell", "pm", "list", "packages", phone.PACKAGE).split()
    proof.check("debug_app_installed", f"package:{phone.PACKAGE}" in installed, "install app-debug.apk first")

    granted, prepared, redirect_port = False, False, None
    clean_inbox, clean_outbox, cleanup_errors = [], [], []
    try:
        if sdk >= 37 and not local_network_granted(phone):
            phone.adb("shell", "pm", "grant", phone.PACKAGE, LOCAL_NETWORK)
            granted = True
        phone.prepare()
        prepared = True
        mailbox_key = phone.control("mailbox_identity")["public_key"]
        port, = free_ports(1)
        proof.check("emulator_redirect_added",
                    phone.adb("emu", "redir", "add", f"tcp:{port}:{ANDROID_LISTEN_PORT}").strip() == "OK")
        redirect_port = port
        exercise(proof, phone, binary, redirect_port, mailbox_key, clean_inbox, clean_outbox)
        proof.report["passed"] = True
    finally:
        for msg_id in clean_inbox:
            try:
                phone.control("inbox_forget", {"message_id": msg_id})
            except Exception as error:
                cleanup_errors.append(f"inbox_forget {msg_id}: {error}")
        for msg_id in clean_outbox:
            try:
                phone.control("forget", {"message_id": msg_id})
            except Exception as error:
                cleanup_errors.append(f"forget {msg_id}: {error}")
        if prepared:
            original = (phone.original_settings, phone.original_running)
            try:
                phone.cleanup()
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
    parser.add_argument("--serial", required=True, help="disposable emulator serial, e.g. emulator-5580")
    parser.add_argument("--binary", type=Path, required=True, help="desktop pathweft binary on this host")
    parser.add_argument("--report", type=Path, help="write a JSON report here")
    args = parser.parse_args()
    if not re.fullmatch(r"emulator-\d+", args.serial):
        parser.error("--serial must be an emulator serial (emulator-NNNN)")
    if not args.binary.is_file():
        parser.error(f"--binary {args.binary} does not exist")
    proof = Proof()
    try:
        demonstrate(proof, args.adb, args.serial, args.binary.resolve())
    finally:
        proof.report["finished_at"] = now_utc()
        if args.report:
            args.report.write_text(json.dumps(proof.report, indent=2) + "\n")
    if not proof.report["passed"]:
        raise SystemExit("FAILED android protected-links demo")
    print(f"PASSED: all {len(proof.report['checks'])} Android/Linux protected-links checks succeeded.", flush=True)


if __name__ == "__main__":
    main()
