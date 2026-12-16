#!/usr/bin/env python3
"""Prove Mailbox Invite Codes (PMA1) end-to-end between a disposable Android 17 emulator and a Linux relay.

Runs on the Linux host that holds adb and a disposable emulator with app-debug.apk (and
app-debug-androidTest.apk when --run-ui-test is set) installed. Starts a protected Linux
relay R (`protected_links: true`, `public_relay: true`, `mailbox: {trusted_wall_clock: true}`),
a protected Linux peer P (`protected_links: true`), and verifies:
1. Optional live instrumentation UI test (`ControlUiTest#m_mailboxDialogRedeemsLiveInviteAndManagesLabels`)
   redeeming an invite card in the Mailbox dialog, adding/removing a label, and cleaning up.
2. Invite creation on R (`mailbox invite new`), with zero raw invite secrets persisted or logged.
3. Rejection of tampered, pre-revoked, and already-consumed invite cards on Android.
4. One-time Android invite redemption (`mailbox_redeem`) over PMA1 + ProtectedStream with zero static
   `mailbox_client` config, saving 0600 `mailbox.key` and `control.sock.mailbox-client.json`.
5. Live per-contact automatic deposit label sync (`add_contact` / `configure` contact removal),
   explicit add/remove/list, and relay rejection of deposits onto removed labels.
6. Linux peer invite redemption and replay rejection from a third node U.
7. Bidirectional offline mailbox delivery + delivery receipts over `protected_links: true` with
   zero manual routes, plus app-process restart (`am force-stop`) keeping mailbox state & 1 inbox copy.
8. Relay account revocation (`mailbox accounts revoke --invite-id`) causing `mailbox_unknown`, plus
   relay privacy check (zero plaintext, message IDs, invite secrets, or endpoint IDs/keys) and clean
   emulator state restoration.
"""
import argparse
import base64
from datetime import datetime, timezone
import json
from pathlib import Path
import re
import subprocess
import tempfile
import time

from android_demo import AndroidNode
from android_mailbox_demo import (
    ANDROID_LISTEN_PORT, DAY_MS, LOCAL_NETWORK, Proof,
    local_network_granted, phone_outgoing, start_phone,
)
from discovery_demo import free_ports
from mailbox_demo import MailboxNetwork

TO_PHONE_INVITE = "invite-code offline mailbox P->A — café"
TO_PEER_INVITE = "invite-code offline mailbox A->P — café"


def now_utc():
    return datetime.now(timezone.utc).isoformat()


def redact_secrets(text, secrets):
    for secret in secrets:
        if secret:
            text = text.replace(secret, "<REDACTED_INVITE_SECRET>")
    return text


def run_as_read_b64(adb, serial, package, rel_path):
    # Pass a single string to `adb shell` so Android's /system/bin/sh keeps the inner sh -c quotes.
    remote = f"run-as {package} sh -c 'if [ -f {rel_path} ]; then echo __EXISTS__; base64 {rel_path}; else echo __ABSENT__; fi'"
    res = subprocess.run([adb, "-s", serial, "shell", remote], capture_output=True, text=True, timeout=20)
    if res.returncode != 0:
        raise RuntimeError(f"run-as read {rel_path} failed: {res.stderr} {res.stdout}")
    lines = [line.strip() for line in res.stdout.splitlines() if line.strip()]
    if not lines:
        raise RuntimeError(f"run-as read {rel_path} returned empty output: {res.stderr}")
    if lines[0] == "__ABSENT__":
        return None
    if lines[0] != "__EXISTS__":
        raise RuntimeError(f"run-as read {rel_path} unexpected output: {res.stdout} {res.stderr}")
    return base64.b64decode("".join(lines[1:]))


def run_as_restore_or_delete(adb, serial, package, rel_path, content):
    if content is None:
        res = subprocess.run(
            [adb, "-s", serial, "shell", "run-as", package, "rm", "-f", rel_path],
            capture_output=True, text=True, timeout=20,
        )
    else:
        b64 = base64.b64encode(content).decode("ascii")
        parent = rel_path.rsplit("/", 1)[0] if "/" in rel_path else "."
        remote = f"run-as {package} sh -c 'mkdir -p {parent} && echo {b64} | base64 -d > {rel_path} && chmod 600 {rel_path}'"
        res = subprocess.run([adb, "-s", serial, "shell", remote], capture_output=True, text=True, timeout=20)
    if res.returncode != 0:
        raise RuntimeError(f"run-as restore {rel_path} failed: {res.stderr} {res.stdout}")


def run_as_stat_mode(phone, rel_path):
    return phone.adb("shell", "run-as", phone.PACKAGE, "stat", "-c", "%a", rel_path).strip()


class InviteRelayNetwork(MailboxNetwork):
    """Protected relay R (`public_relay: true`) and peer P with zero static mailbox registration."""

    def __init__(self, binary, phone_identity, redirect_port):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pw-android-mbx-inv-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        self.addresses = {name: f"127.0.0.1:{port}" for name, port in zip(("R", "P", "U"), free_ports(3))}
        self.phone_identity = phone_identity
        self.redirect_port = redirect_port
        try:
            for name in ("R", "P", "D", "U"):
                self.identities[name] = self.cli("identity", "new", "--out", self.root / f"{name}.key")
            self.relay_key = self.identities["R"]["public_key"]
            self.start_relay()
            self.start_peer()
        except BaseException:
            self.close()
            raise

    def start_relay(self):
        self.start(
            "R",
            protected_links=True,
            public_relay=True,
            discovery=True,
            mailbox={"trusted_wall_clock": True},
            links=[{"address": self.addresses["P"], "kind": "lan"},
                   {"address": f"127.0.0.1:{self.redirect_port}", "kind": "lan"}],
        )

    def start_peer(self):
        self.start(
            "P",
            protected_links=True,
            discovery=True,
            contacts=[self.phone_identity["public_key"]],
            links=[{"address": self.addresses["R"], "kind": "lan", "expected_peer": self.relay_key}],
        )

    def start_third(self):
        self.start(
            "U",
            protected_links=True,
            discovery=False,
            links=[{"address": self.addresses["R"], "kind": "lan", "expected_peer": self.relay_key}],
        )

    def status(self, name):
        return self.request(name, {"command": "status"})

    def peer_outgoing(self, message_id):
        return next(entry for entry in self.request("P", {"command": "outbox"})["entries"]
                    if entry["message_id"] == message_id)

    def relay_view(self):
        state = self.root / "R.sock.mailbox.json"
        return (state.read_text() if state.exists() else "") + self.log_text("R")


def run_ui_invite_test(proof, phone, adb, serial, net, r_port, raw_secrets):
    inv_ui = net.cli(
        "mailbox", "invite", "new",
        "--socket", net.root / "R.sock",
        "--address", f"10.0.2.2:{r_port}",
        "--max-labels", "4",
        "--note", "android-ui",
        "--no-qr",
    )
    secret_ui = inv_ui["card"].split("/")[3]
    raw_secrets.extend([inv_ui["card"], secret_ui])

    proc = subprocess.run(
        [
            adb, "-s", serial, "shell", "am", "instrument", "-w",
            "-e", "class", "org.estudely.pathweft.ControlUiTest#m_mailboxDialogRedeemsLiveInviteAndManagesLabels",
            "-e", "mailbox_invite_card", inv_ui["card"],
            "-e", "mailbox_protected_links", "true",
            f"{phone.PACKAGE}.test/androidx.test.runner.AndroidJUnitRunner",
        ],
        capture_output=True, text=True, timeout=180,
    )
    combined = redact_secrets(proc.stdout + "\n" + proc.stderr, raw_secrets)
    proof.report["ui_test_tail"] = "\n".join(combined.strip().splitlines()[-15:])
    proof.check("ui_test_m_mailbox_invite_passed",
                proc.returncode == 0 and "OK (1 test)" in combined,
                proof.report["ui_test_tail"])

    accounts = net.cli("mailbox", "accounts", "list", "--socket", net.root / "R.sock")["accounts"]
    ui_acct = next((a for a in accounts if a.get("invite_id") == inv_ui["id"]), None)
    proof.check("ui_test_created_relay_account",
                ui_acct is not None and ui_acct.get("note") == "android-ui"
                and ui_acct.get("label_count") == 0 and ui_acct.get("max_labels") == 4,
                accounts)

    rev = net.cli("mailbox", "accounts", "revoke", "--socket", net.root / "R.sock", "--invite-id", inv_ui["id"])
    after = net.cli("mailbox", "accounts", "list", "--socket", net.root / "R.sock")["accounts"]
    proof.check("ui_test_relay_account_revoked_cleanly",
                rev.get("public_key") == ui_acct["public_key"]
                and rev.get("labels_removed") == 0
                and len(after) == 0,
                {"revoke": rev, "after": after})

    client_after = run_as_read_b64(adb, serial, phone.PACKAGE, "files/pathweft/control.sock.mailbox-client.json")
    proof.check("ui_test_cleaned_android_client_state", client_after is None, bool(client_after))


def exercise(proof, phone, adb, serial, binary, redirect_port, mailbox_key, run_ui_test, clean_inbox, clean_outbox):
    android = phone.identity
    raw_secrets = []
    with InviteRelayNetwork(binary, android, redirect_port) as net:
        r_port = net.addresses["R"].rsplit(":", 1)[1]

        # 1. Optional live UI instrumentation test (ControlUiTest#m_...)
        if run_ui_test:
            run_ui_invite_test(proof, phone, adb, serial, net, r_port, raw_secrets)

        # 2. Invite creation & secret hygiene on Linux relay R
        inv_android = net.cli(
            "mailbox", "invite", "new",
            "--socket", net.root / "R.sock",
            "--address", f"10.0.2.2:{r_port}",
            "--max-labels", "4",
            "--note", "android-emu",
            "--no-qr",
        )
        inv_peer = net.cli(
            "mailbox", "invite", "new",
            "--socket", net.root / "R.sock",
            "--address", net.addresses["R"],
            "--max-labels", "4",
            "--note", "linux-peer",
            "--no-qr",
        )
        inv_revoked = net.cli(
            "mailbox", "invite", "new",
            "--socket", net.root / "R.sock",
            "--address", f"10.0.2.2:{r_port}",
            "--max-labels", "2",
            "--note", "revoked-pre",
            "--no-qr",
        )
        for inv in (inv_android, inv_peer, inv_revoked):
            raw_secrets.extend([inv["card"], inv["card"].split("/")[3]])

        listed_pre = net.cli("mailbox", "invite", "list", "--socket", net.root / "R.sock")["invites"]
        listed_ids = {item["id"] for item in listed_pre}
        listed_notes = {item.get("note") for item in listed_pre}
        leaked_in_list = [s for s in raw_secrets if s in json.dumps(listed_pre)]
        proof.check("relay_invites_created_without_exposing_secrets",
                    {inv_android["id"], inv_peer["id"], inv_revoked["id"]}.issubset(listed_ids)
                    and {"android-emu", "linux-peer", "revoked-pre"}.issubset(listed_notes)
                    and not leaked_in_list,
                    {"count": len(listed_pre), "leaked": bool(leaked_in_list)})

        net.cli("mailbox", "invite", "revoke", "--socket", net.root / "R.sock", "--id", inv_revoked["id"])
        listed_post = net.cli("mailbox", "invite", "list", "--socket", net.root / "R.sock")["invites"]
        proof.check("relay_pre_revoke_removes_unused_invite",
                    {item["id"] for item in listed_post} == {inv_android["id"], inv_peer["id"]},
                    [item["id"] for item in listed_post])

        leaked_relay_initial = [s for s in raw_secrets if s in net.relay_view()]
        proof.check("relay_store_and_log_hide_raw_invite_secrets", not leaked_relay_initial, len(leaked_relay_initial))

        # 3. Start Android with ZERO static mailbox_client config
        base_settings = {
            "name": "Android",
            "listen": f"0.0.0.0:{ANDROID_LISTEN_PORT}",
            "relay": True,
            "contacts": [net.identities["P"]["public_key"]],
            "routes": [],
            "links": [{"address": f"10.0.2.2:{r_port}", "kind": "lan", "expected_peer": net.relay_key}],
            "discovery": True,
            "protected_links": True,
        }
        start_phone(phone, base_settings)
        st_init = phone.control("status")
        proof.report["android_status_initial"] = st_init
        proof.check("android_starts_unconfigured_and_protected",
                    st_init.get("protected_links") is True
                    and st_init.get("public_relay") is False
                    and st_init.get("mailbox_client", {}).get("configured") is False,
                    st_init.get("mailbox_client"))
        proof.until("protected_discovery_links_ready",
                    lambda: phone.control("status")["discovery"]["neighbours"] >= 1
                    and net.status("P")["discovery"]["neighbours"] >= 1
                    and net.status("R")["discovery"]["neighbours"] >= 2,
                    timeout=35)

        # 4. Tampered & pre-revoked invite rejection on Android
        card = inv_android["card"]
        bad_digit = "1" if card.rsplit("/", 2)[1][-1] != "1" else "0"
        parts = card.split("/")
        parts[4] = parts[4][:-1] + bad_digit
        tampered_card = "/".join(parts)
        tampered_parse = phone.control("mailbox_invite_parse", {"card": tampered_card}, succeeds=False)
        tampered_redeem = phone.control("mailbox_redeem", {"card": tampered_card}, succeeds=False)
        revoked_redeem = phone.control("mailbox_redeem", {"card": inv_revoked["card"]}, succeeds=False)
        st_after_bad = phone.control("status")
        proof.check("android_rejects_tampered_and_revoked_invites",
                    not tampered_parse["ok"] and not tampered_redeem["ok"] and not revoked_redeem["ok"]
                    and st_after_bad.get("mailbox_client", {}).get("configured") is False,
                    {
                        "tampered_parse": tampered_parse.get("error"),
                        "tampered_redeem": tampered_redeem.get("error"),
                        "revoked_redeem": revoked_redeem.get("error"),
                    })

        # 5. Android redeems inv_android over PMA1 + ProtectedStream (auto-assigns initial label for P)
        redeemed = phone.control("mailbox_redeem", {"card": inv_android["card"]})
        proof.report["android_redeem_result"] = redeemed
        labels_init = redeemed.get("labels", [])
        proof.check("android_redeems_invite_over_protected_link",
                    redeemed.get("max_labels") == 4
                    and len(labels_init) == 1
                    and redeemed.get("relay_key") == net.relay_key
                    and redeemed.get("relay_address") == f"10.0.2.2:{r_port}"
                    and redeemed.get("mailbox_key") == mailbox_key
                    and mailbox_key != android["public_key"]
                    and mailbox_key != net.relay_key
                    and "identity_path" not in redeemed,
                    redeemed)
        label_for_p = labels_init[0]

        st_redeemed = phone.control("status")["mailbox_client"]
        key_mode = run_as_stat_mode(phone, "files/pathweft/mailbox.key")
        cli_mode = run_as_stat_mode(phone, "files/pathweft/control.sock.mailbox-client.json")
        proof.check("android_persists_redeemed_client_and_0600_files",
                    st_redeemed.get("configured") is True
                    and st_redeemed.get("redeemed") is True
                    and st_redeemed.get("max_labels") == 4
                    and st_redeemed.get("labels") == [label_for_p]
                    and key_mode == "600"
                    and cli_mode == "600",
                    {"status": st_redeemed, "mailbox_key_mode": key_mode, "client_state_mode": cli_mode})

        re_redeem_android = phone.control("mailbox_redeem", {"card": inv_android["card"]}, succeeds=False)
        proof.check("android_rejects_duplicate_invite_redemption", not re_redeem_android["ok"], re_redeem_android)

        # 6. Automatic per-contact label sync + explicit add/remove + removed-label rejection
        dummy_pub = net.identities["D"]["public_key"]
        added_contact = phone.control("add_contact", {"public_key": dummy_pub})
        mbx_sync = added_contact.get("mailbox_sync", {})
        contact_labels = mbx_sync.get("contact_labels", {})
        label_for_d = contact_labels.get(dummy_pub)
        listed_two = phone.control("mailbox_list_labels")["labels"]
        proof.check("android_auto_syncs_new_contact_label",
                    mbx_sync.get("added") == 1 and mbx_sync.get("removed") == 0
                    and len(listed_two) == 2 and label_for_d is not None and label_for_d != label_for_p
                    and listed_two == sorted([label_for_p, label_for_d]),
                    {"sync": mbx_sync, "listed": listed_two})

        accts_two = net.cli("mailbox", "accounts", "list", "--socket", net.root / "R.sock")["accounts"]
        emu_acct = next((a for a in accts_two if a.get("invite_id") == inv_android["id"]), None)
        proof.check("relay_accounts_list_matches_android_account",
                    emu_acct is not None and emu_acct.get("note") == "android-emu"
                    and emu_acct.get("label_count") == 2 and emu_acct.get("max_labels") == 4,
                    accts_two)

        extra = phone.control("mailbox_add_label")
        extra_label = extra["label"]
        removed_extra = phone.control("mailbox_remove_label", {"label": extra_label})
        proof.check("android_manual_add_and_remove_label",
                    extra.get("count") == 3 and len(extra.get("labels", [])) == 3
                    and removed_extra.get("removed") is True
                    and phone.control("mailbox_list_labels")["labels"] == sorted([label_for_p, label_for_d]),
                    {"extra_count": extra.get("count"), "after_remove": removed_extra.get("labels")})

        # Remove dummy contact D via configure -> syncs removal of label_for_d automatically
        phone.control("configure", base_settings)
        proof.until("protected_discovery_reconnected_after_contact_removal",
                    lambda: phone.control("status")["discovery"]["neighbours"] >= 1
                    and net.status("R")["discovery"]["neighbours"] >= 2,
                    timeout=35)
        listed_one = phone.control("mailbox_list_labels")["labels"]
        proof.check("android_auto_syncs_removed_contact_label",
                    listed_one == [label_for_p], listed_one)

        blocked = net.cli(
            "mailbox", "queue",
            "--socket", net.root / "P.sock",
            "--to", android["id"],
            "--message", "must not deposit onto removed label",
            "--label", label_for_d,
            "--relay-address", net.addresses["R"],
            "--relay-key", net.relay_key,
            "--ttl-seconds", "3",
        )
        blocked_id = blocked["message_id"]
        proof.until(
            "relay_rejects_deposit_onto_removed_label",
            lambda: (lambda e: e["mailbox"]["relay_result"] == "rejected" or bool(e.get("last_error")))(
                net.peer_outgoing(blocked_id)
            ),
            timeout=15,
        )
        proof.check("relay_stored_zero_on_removed_label",
                    net.status("R")["mailbox"]["stored"] == 0,
                    net.status("R")["mailbox"])

        # 7. Peer P redeems inv_peer and third node U fails replay
        peer_label = net.cli("mailbox", "new-label")["label"]
        peer_redeemed = net.cli(
            "mailbox", "redeem",
            "--socket", net.root / "P.sock",
            "--card", inv_peer["card"],
            "--label", peer_label,
        )
        invites_after_both = net.cli("mailbox", "invite", "list", "--socket", net.root / "R.sock")["invites"]
        accts_both = net.cli("mailbox", "accounts", "list", "--socket", net.root / "R.sock")["accounts"]
        proof.check("peer_redeems_second_invite",
                    peer_redeemed.get("labels") == [peer_label]
                    and len(invites_after_both) == 0
                    and len(accts_both) == 2,
                    {"invites_left": len(invites_after_both), "accounts": accts_both})

        net.start_third()
        replay = net.cli("mailbox", "redeem", "--socket", net.root / "U.sock",
                         "--card", inv_peer["card"], succeeds=False)
        replay_err = replay.stderr + replay.stdout
        proof.check("third_node_rejected_on_consumed_invite",
                    "invite_invalid" in replay_err or "could not be redeemed" in replay_err,
                    replay_err.strip())
        net.stop("U")

        # 8. Bidirectional offline delivery + process restart over protected_links: true
        phone.stop()
        queued = net.cli(
            "mailbox", "queue",
            "--socket", net.root / "P.sock",
            "--label", label_for_p,
            "--relay-address", net.addresses["R"],
            "--relay-key", net.relay_key,
            "--to", android["id"],
            "--message", TO_PHONE_INVITE,
        )
        to_phone = queued["message_id"]
        clean_inbox.append(to_phone)
        proof.until("relay_stores_offline_message_for_android",
                    lambda: net.peer_outgoing(to_phone)["mailbox"]["relay_result"] == "stored"
                    and net.status("R")["mailbox"]["stored"] == 1,
                    timeout=20)
        proof.check("peer_delivery_unconfirmed_while_android_stopped",
                    net.peer_outgoing(to_phone)["state"] == "unconfirmed")

        start_phone(phone)
        st_auto = phone.control("status")["mailbox_client"]
        proof.check("android_reloads_redeemed_account_without_static_settings",
                    st_auto.get("configured") is True
                    and st_auto.get("redeemed") is True
                    and st_auto.get("labels") == [label_for_p],
                    st_auto)
        proof.until("relay_retires_copy_after_android_pickup",
                    lambda: net.status("R")["mailbox"]["retired"] == 1, timeout=45)
        proof.until("peer_receives_android_delivery_receipt",
                    lambda: net.peer_outgoing(to_phone)["state"] == "delivered", timeout=45)
        android_read = phone.control("inbox_read", {"message_id": to_phone})
        routes = {
            "Android": phone.control("status")["routes"],
            "R": net.status("R")["routes"],
            "P": net.status("P")["routes"],
        }
        proof.check("android_reads_invite_mailbox_message_with_zero_routes",
                    android_read["text"] == TO_PHONE_INVITE and all(c == 0 for c in routes.values()),
                    routes)

        # App-process restart
        phone.adb("shell", "am", "force-stop", phone.PACKAGE)
        start_phone(phone)
        st_restarted = phone.control("status")["mailbox_client"]
        inbox_matches = [e for e in phone.control("inbox")["entries"] if e["message_id"] == to_phone]
        proof.check("android_process_restart_preserves_redeemed_state_key_and_single_copy",
                    st_restarted.get("configured") is True
                    and st_restarted.get("redeemed") is True
                    and st_restarted.get("max_labels") == 4
                    and st_restarted.get("labels") == [label_for_p]
                    and phone.control("mailbox_identity")["public_key"] == mailbox_key
                    and len(inbox_matches) == 1,
                    {"mailbox_client": st_restarted, "copies": len(inbox_matches)})

        # Android -> P offline reply (uses active redeemed relay automatically; no relay arg passed)
        net.crash("P")
        reply = phone.control("queue_mailbox", {"to": net.identities["P"]["id"],
                                                "message": TO_PEER_INVITE,
                                                "label": peer_label})
        to_peer = reply["message_id"]
        clean_outbox.append(to_peer)
        proof.check("android_reply_uses_24h_default",
                    reply["expires_at_ms"] - reply["created_at_ms"] == DAY_MS,
                    reply["expires_at_ms"] - reply["created_at_ms"])
        proof.until("relay_stores_android_reply_while_peer_down",
                    lambda: phone_outgoing(phone, to_peer)["mailbox"]["relay_result"] == "stored",
                    timeout=35)

        net.start_peer()
        proof.until("peer_collects_android_reply_after_restart",
                    lambda: net.request("P", {"command": "inbox_read", "message_id": to_peer})["text"] == TO_PEER_INVITE,
                    timeout=45)
        proof.until("android_receives_peer_delivery_receipt",
                    lambda: phone_outgoing(phone, to_peer)["state"] == "delivered",
                    timeout=45)
        final_mbx = net.status("R")["mailbox"]
        proof.report["relay_mailbox_final"] = final_mbx
        proof.check("relay_retired_both_invite_mailbox_copies",
                    final_mbx["stored"] == 0 and final_mbx["retired"] == 2,
                    final_mbx)

        # 9. Relay account revocation & privacy audit
        rev_acct = net.cli("mailbox", "accounts", "revoke",
                           "--socket", net.root / "R.sock",
                           "--invite-id", inv_android["id"])
        accts_final = net.cli("mailbox", "accounts", "list", "--socket", net.root / "R.sock")["accounts"]
        proof.check("relay_revokes_android_account_by_invite_id",
                    rev_acct.get("public_key") == mailbox_key
                    and rev_acct.get("labels_removed") == 1
                    and len(accts_final) == 1
                    and accts_final[0].get("invite_id") == inv_peer["id"],
                    {"revoked": rev_acct, "remaining": accts_final})

        after_rev_list = phone.control("mailbox_list_labels", succeeds=False)
        after_rev_add = phone.control("mailbox_add_label", succeeds=False)
        proof.check("android_receives_mailbox_unknown_after_revoke",
                    "mailbox_unknown" in after_rev_list.get("error", "")
                    and "mailbox_unknown" in after_rev_add.get("error", ""),
                    {"list_err": after_rev_list.get("error"), "add_err": after_rev_add.get("error")})

        relay_seen = net.relay_view()
        forbidden = (
            TO_PHONE_INVITE, TO_PEER_INVITE, to_phone, to_peer,
            android["id"], android["public_key"],
            net.identities["P"]["id"], net.identities["P"]["public_key"],
            *raw_secrets,
        )
        leaked = [item for item in forbidden if item and item in relay_seen]
        proof.check("relay_state_and_log_leaked_zero_secrets_or_plaintext", not leaked, len(leaked))


def demonstrate(proof, adb, serial, binary, run_ui_test):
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
    if run_ui_test:
        proof.check("instrumentation_apk_installed", f"package:{phone.PACKAGE}.test" in installed,
                    "install app-debug-androidTest.apk first")

    granted, prepared, redirect_port = False, False, None
    had_client_state, client_state_backup, mapping_backup = False, None, None
    clean_inbox, clean_outbox, cleanup_errors = [], [], []
    try:
        if sdk >= 37 and not local_network_granted(phone):
            phone.adb("shell", "pm", "grant", phone.PACKAGE, LOCAL_NETWORK)
            granted = True
        phone.prepare()
        prepared = True
        client_state_backup = run_as_read_b64(adb, serial, phone.PACKAGE, "files/pathweft/control.sock.mailbox-client.json")
        had_client_state = client_state_backup is not None
        mapping_backup = run_as_read_b64(adb, serial, phone.PACKAGE, "shared_prefs/mailbox_labels.xml")
        mailbox_key = phone.control("mailbox_identity")["public_key"]
        port, = free_ports(1)
        proof.check("emulator_redirect_added",
                    phone.adb("emu", "redir", "add", f"tcp:{port}:{ANDROID_LISTEN_PORT}").strip() == "OK")
        redirect_port = port
        exercise(proof, phone, adb, serial, binary, redirect_port, mailbox_key,
                 run_ui_test, clean_inbox, clean_outbox)
        proof.report["passed"] = True
    finally:
        if prepared and (clean_inbox or clean_outbox):
            try:
                if not phone.control("status").get("running", False):
                    start_phone(phone)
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
            except Exception as error:
                cleanup_errors.append(f"cleanup messages start: {error}")

        if prepared:
            try:
                phone.control("stop")
                run_as_restore_or_delete(adb, serial, phone.PACKAGE,
                                         "files/pathweft/control.sock.mailbox-client.json", client_state_backup)
                run_as_restore_or_delete(adb, serial, phone.PACKAGE,
                                         "shared_prefs/mailbox_labels.xml", mapping_backup)
                phone.adb("shell", "am", "force-stop", phone.PACKAGE)
                original = (phone.original_settings, phone.original_running)
                phone.cleanup()
                restored_settings = phone.control("settings") == original[0]
                restored_running = bool(phone.control("status").get("running", False)) == bool(original[1])
                client_exists = run_as_read_b64(adb, serial, phone.PACKAGE,
                                                "files/pathweft/control.sock.mailbox-client.json") is not None
                if not restored_settings or not restored_running or client_exists != had_client_state:
                    cleanup_errors.append(
                        f"restored mismatch settings={restored_settings} running={restored_running} "
                        f"client_exists={client_exists} expected_client={had_client_state}"
                    )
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
    parser.add_argument("--run-ui-test", action="store_true",
                        help="also run ControlUiTest#m_mailboxDialogRedeemsLiveInviteAndManagesLabels")
    args = parser.parse_args()
    if not re.fullmatch(r"emulator-\d+", args.serial):
        parser.error("--serial must be an emulator serial (emulator-NNNN)")
    if not args.binary.is_file():
        parser.error(f"--binary {args.binary} does not exist")
    proof = Proof()
    try:
        demonstrate(proof, args.adb, args.serial, args.binary.resolve(), args.run_ui_test)
    finally:
        proof.report["finished_at"] = now_utc()
        if args.report:
            args.report.write_text(json.dumps(proof.report, indent=2) + "\n")
    if not proof.report["passed"]:
        raise SystemExit("FAILED android mailbox-invite demo")
    print(f"PASSED: all {len(proof.report['checks'])} Android/Linux mailbox-invite checks succeeded.", flush=True)


if __name__ == "__main__":
    main()
