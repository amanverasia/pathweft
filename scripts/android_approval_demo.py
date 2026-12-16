#!/usr/bin/env python3
"""Run the app approval proof on a fresh emulator, or with the isolated APKs on a handset or an emulator."""
import argparse
from contextlib import ExitStack
import json
from ipaddress import IPv4Address
from pathlib import Path
import re
import subprocess
import tempfile
import time

from android_demo import AndroidNode
from discovery_demo import free_ports
from mailbox_demo import MailboxNetwork

TEST_CLASS = "org.estudely.pathweft.AppApprovalUiTest"


class IsolatedAndroidNode(AndroidNode):
    PACKAGE = "com.pathweft.app.approvaltest"


class ApprovalPeers(MailboxNetwork):
    def __init__(self, binary, host="127.0.0.1"):
        self.binary = binary
        self.temp = tempfile.TemporaryDirectory(prefix="pw-appr-", dir="/tmp")
        self.root = Path(self.temp.name)
        self.processes, self.logs, self.identities = {}, {}, {}
        self.addresses = {name: f"{host}:{port}" for name, port in zip("AB", free_ports(2, host))}


def instrumentation(package, method, phase, **args):
    command = ["shell", "am", "instrument", "-w", "-r", "-e", "approval_phase", phase]
    command.extend(["-e", "class", f"{TEST_CLASS}#{method}"])
    for name, value in args.items():
        command.extend(["-e", name, value])
    return [*command, f"{package}.test/androidx.test.runner.AndroidJUnitRunner"]


def verify_runner(output):
    print(output.strip(), flush=True)
    assert re.search(r"^OK \(1 test\)", output, re.MULTILINE), "Android test did not pass"


def demonstrate(adb, serial, binary, handset_lan=None, isolated=False):
    # The handset run always uses the isolated APKs. On an emulator they rehearse that run.
    isolated = isolated or handset_lan is not None
    node_class = IsolatedAndroidNode if isolated else AndroidNode
    phone = node_class({"name": "Android", "address": "127.0.0.1",
                        "adb": adb, "adb_serial": serial})
    is_emulator = phone.adb("shell", "getprop", "ro.kernel.qemu").strip() == "1"
    sdk = int(phone.adb("shell", "getprop", "ro.build.version.sdk").strip())
    if handset_lan:
        assert not is_emulator and sdk >= 36, "select the intended handset explicitly"
    else:
        assert re.fullmatch(r"emulator-[0-9]+", serial) and is_emulator and sdk >= 37, (
            "select a disposable Android 17 emulator explicitly"
        )
    probe_prefix = "org.estudely.approvalprobe" + (".isolated" if isolated else "")
    first, second = f"{probe_prefix}.first", f"{probe_prefix}.second"
    prepared = phone.adb(*instrumentation(phone.PACKAGE, "prepareSyntheticIdentity", "prepare"))
    identity = re.search(r"^INSTRUMENTATION_STATUS: pathweft_test_identity=(\{[^\n]+\})", prepared, re.MULTILINE)
    assert identity and re.search(r"^OK \(1 test\)", prepared, re.MULTILINE), prepared
    android = json.loads(identity.group(1))
    with ExitStack() as mappings:
        if handset_lan:
            host, handset = map(str, handset_lan)
            android_route = f"{handset}:47051"
        else:
            host = "127.0.0.1"
            redirect_port, = free_ports(1)
            assert phone.adb("emu", "redir", "add", f"tcp:{redirect_port}:47051").strip() == "OK"
            mappings.callback(phone.adb, "emu", "redir", "del", f"tcp:{redirect_port}")
            android_route = f"{host}:{redirect_port}"
        with ApprovalPeers(binary, host) as net:
            for name in "AB":
                net.identities[name] = net.cli("identity", "new", "--out", net.root / f"{name}.key")
                net.start(name, contacts=[android["public_key"]], routes=[
                    {"destination": android["id"], "via": android_route},
                ])
            options = {}
            if handset_lan:
                options["listen"] = android_route
            elif isolated:
                options["listen"] = "0.0.0.0:47051"  # the isolated test build needs one; the emulator redirect lands here
            for name in "AB":
                options[f"peer_{name.lower()}_key"] = net.identities[name]["public_key"]
                host_port = net.addresses[name].rsplit(":", 1)[1]
                if handset_lan:
                    route = net.addresses[name]
                else:
                    route = f"10.0.2.2:{host_port}"
                options[f"peer_{name.lower()}_route"] = route
            method = "requestsUseTheCallingPackageAndGrantOnlySelectedContacts"
            args = instrumentation(phone.PACKAGE, method, "exercise", **options)
            log_path = net.root / "instrumentation.log"
            with log_path.open("w+") as log, subprocess.Popen(
                [adb, "-s", serial, *args], stdout=log, stderr=subprocess.STDOUT,
            ) as runner:
                try:
                    deadline = time.monotonic() + 30
                    while "INSTRUMENTATION_STATUS: pathweft_test_listening=true" not in log_path.read_text():
                        assert runner.poll() is None and time.monotonic() < deadline, "Android node did not start"
                        time.sleep(0.25)
                    for peer, channel, message in (
                        ("A", first, "allowed inbound"), ("B", first, "different contact"),
                        ("A", second, "different channel"),
                    ):
                        result = net.cli("send", "--socket", net.root / f"{peer}.sock",
                                         "--to", android["id"], "--channel", channel, "--message", message)
                        assert result["receipt_id"]
                    assert runner.wait(timeout=160) == 0
                finally:
                    if runner.poll() is None:
                        runner.terminate()
                        runner.wait(timeout=5)
                    log.seek(0)
                    output = log.read()
                    print(output.strip(), flush=True)
                assert re.search(r"^OK \(1 test\)", output, re.MULTILINE), "Android approval test did not pass"
            cli_inbox = ("inbox", "--socket", net.root / "A.sock", "--channel", first)
            listed = net.cli(*cli_inbox, "list")["entries"]
            assert len(listed) == 1
            received = net.cli(*cli_inbox, "read", "--message-id", listed[0]["message_id"])
            assert received["text"] == "approved by Pathweft"
            phone.adb("shell", "am", "force-stop", phone.PACKAGE)
            args = instrumentation(phone.PACKAGE, "pendingAndRevokedStateSurviveAProcessRestart", "verify")
            verify_runner(phone.adb(*args))
            print("PASS: two Android callers, real scoped delivery, owner edits, revocation and restart.", flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--adb", default="adb")
    parser.add_argument("--serial", required=True)
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--handset-lan", nargs=2, type=IPv4Address, metavar=("HOST_IP", "HANDSET_IP"),
                        help="use isolated handset APKs with direct LAN sockets")
    parser.add_argument("--isolated", action="store_true",
                        help="use the isolated APKs on a disposable Android 17 emulator, to rehearse a handset run")
    args = parser.parse_args()
    demonstrate(args.adb, args.serial, args.binary.resolve(), args.handset_lan, args.isolated)
