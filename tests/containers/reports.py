import json
import os
import signal
import socket
import sys
from importlib.metadata import version
from pathlib import Path

def main() -> None:
    action = sys.argv[1]
    state = Path("state")

    if action == "serve":

        if os.environ.get("REPORT_PORT") == "8124":
            raise SystemExit(1)

        report = {
            "uid": os.getuid(),
            "pid": os.getpid(),
            "version": version("reports"),
            "mode": os.environ["REPORT_MODE"],
            "socket": os.environ["UMA_SOCKET"],
        }
        temporary = state / "starting"
        temporary.write_text(json.dumps(report))
        temporary.replace(state / "running")
        address = os.environ["NOTIFY_SOCKET"]

        if address.startswith("@"):
            address = "\0" + address[1:]

        with socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM) as notifier:
            notifier.sendto(b"READY=1", address)

        signal.pause()

    elif action == "bootstrap" and os.environ["REPORT_MODE"] == "restored":

        if os.environ["REPORT_TOKEN"] != "Ab9_" * 16:
            raise SystemExit(1)

        data = state / "data/ledger"
        data.write_text(data.read_text() + " migrated")

    elif action == "fail":
        raise SystemExit(1)

    else:
        (state / action).write_text(version("reports"))
