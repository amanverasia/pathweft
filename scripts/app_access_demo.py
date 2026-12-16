#!/usr/bin/env python3
"""Verify the desktop approval flow with three local Pathweft nodes."""
import argparse
import json
from pathlib import Path
import stat
import subprocess

from demo import Network


def restart_owner(net):
    net.stop("A")
    path = net.root / "A.json"
    config = json.loads(path.read_text())
    config["listen"] = net.addresses["A"]
    config["routes"] = [{"destination": net.identities[name]["id"], "via": net.addresses["B"]}
                        for name in "BC"]
    path.write_text(json.dumps(config))
    net.logs["A"].close()
    log = (net.root / "A.log").open("a")
    net.logs["A"] = log
    net.processes["A"] = subprocess.Popen(
        [net.binary, "node", "--config", path, "--app-access"], stdout=log, stderr=subprocess.STDOUT,
    )
    net.wait_for("A", lambda value: value.get("listen") == net.addresses["A"])


def demonstrate(binary):
    channel = "org.example.chat"
    with Network(binary) as net:
        control = net.root / "A.sock"
        app_socket = net.root / "A.sock.app"
        owner = ("apps", "--socket", control)
        pass_file = net.root / "chat.pass"
        other_file = net.root / "replacement.pass"
        app = ("app", "--socket", app_socket, "--pass-file", pass_file)
        replacement = ("app", "--socket", app_socket, "--pass-file", other_file)
        assert not app_socket.exists()
        net.cli(*owner, "list", succeeds=False)
        restart_owner(net)
        pending = net.cli(*app, "request", "--channel", channel)
        request_id = pending["request_id"]
        assert pending == {"request_id": request_id, "approved": False}
        pass_text = json.loads(pass_file.read_text())
        assert len(pass_text) == 64
        for path in (app_socket, control, pass_file, net.root / "A.sock.apps.json"):
            assert stat.S_IMODE(path.stat().st_mode) == 0o600
        assert len(net.cli(*owner, "list")["apps"]) == 1
        net.cli(*app, "request", "--channel", channel, succeeds=False)
        assert len(net.cli(*owner, "list")["apps"]) == 1
        assert json.loads(pass_file.read_text()) == pass_text

        b_id, c_id = (net.identities[name]["id"] for name in "BC")
        approve = (*owner, "approve", "--request-id", request_id)
        net.cli(*app, "inbox", succeeds=False)
        net.cli(*app, "send", "--to", c_id, "--message", "pending", succeeds=False)
        net.cli("apps", "--socket", app_socket, "approve",
                "--request-id", request_id, "--contact", c_id, succeeds=False)
        net.cli("app", "--socket", control, "--pass-file", pass_file, "inbox", succeeds=False)
        net.cli(*approve, "--contact", net.identities["A"]["id"], succeeds=False)
        net.cli(*approve, "--contact", c_id)
        owner_view = net.cli(*owner, "list")
        assert owner_view["apps"] == [{
            "request_id": request_id, "channel": channel, "approved": True, "contacts": [c_id],
        }]
        assert pass_text not in (net.root / "A.sock.apps.json").read_text()

        reply = net.cli(*app, "send", "--to", c_id, "--message", "approved delivery")
        assert reply["status"] == "delivered" and reply["receipt_id"]
        inbox_c = ("inbox", "--socket", net.root / "C.sock", "--channel", channel)
        assert net.cli(*inbox_c, "read", "--message-id", reply["message_id"])["text"] == "approved delivery"
        net.cli(*app, "send", "--to", b_id, "--message", "outside grant", succeeds=False)
        assert net.cli("inbox", "--socket", net.root / "B.sock", "--channel", channel, "list")["entries"] == []

        messages = []
        for source, target in (("C", channel), ("B", channel), ("C", "org.example.notes")):
            incoming = net.cli("send", "--socket", net.root / f"{source}.sock",
                               "--to", net.identities["A"]["id"], "--channel", target, "--message", source)
            messages.append(incoming["message_id"])
        allowed, wrong_contact, wrong_channel = messages
        restart_owner(net)
        assert [row["message_id"] for row in net.cli(*app, "inbox")["entries"]] == [allowed]
        assert net.cli(*app, "read", "--message-id", allowed)["text"] == "C"
        for denied in (wrong_contact, wrong_channel):
            net.cli(*app, "read", "--message-id", denied, succeeds=False)
            net.cli(*app, "forget", "--message-id", denied, succeeds=False)
        net.cli(*app, "forget", "--message-id", allowed)
        assert net.cli(*app, "inbox")["entries"] == []

        net.cli(*approve, "--contact", b_id)
        assert net.cli(*app, "read", "--message-id", wrong_contact)["text"] == "B"
        net.cli(*app, "send", "--to", c_id, "--message", "removed contact", succeeds=False)
        next_id = net.cli(*replacement, "request", "--channel", channel)["request_id"]
        next_approval = (*owner, "approve", "--request-id", next_id, "--contact", b_id)
        net.cli(*next_approval, succeeds=False)
        net.cli(*owner, "revoke", "--request-id", request_id)
        net.cli(*app, "inbox", succeeds=False)
        net.cli(*next_approval)
        restart_owner(net)
        net.cli(*app, "send", "--to", b_id, "--message", "revoked", succeeds=False)
        assert net.cli(*replacement, "read", "--message-id", wrong_contact)["text"] == "B"
        assert pass_text not in net.log_text("A")
        assert pass_text not in json.dumps(net.cli(*owner, "list"))
        net.stop("A")
        assert not app_socket.exists() and not control.exists()
        print("PASS: app approval, contact and channel restriction, restart, replacement and revocation.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", required=True, type=Path)
    demonstrate(parser.parse_args().binary.resolve())
