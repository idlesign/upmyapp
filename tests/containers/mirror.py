"""Private HTTPS Simple index for the disposable test system."""

import hashlib
import secrets
import ssl
import subprocess
from base64 import b64encode
from collections.abc import Iterator
from contextlib import contextmanager
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from socket import socket
from threading import Event, Thread
from typing import BinaryIO

@contextmanager
def serve_index(
    directory: Path, wheels: list[Path], *, authenticated: bool = False, gate: Event | None = None,
) -> Iterator[str]:
    """Publish local wheels over HTTPS with optional HTTP Basic authentication."""

    if "systemd.unit=uma-tests.service" not in Path("/proc/cmdline").read_text().split():
        raise RuntimeError("Only run inside the UMA container test system")

    ca = Path("/usr/local/share/ca-certificates/uma-test.crt")
    key = directory / "server.key"
    subprocess.run([
        "openssl", "req", "-new", "-x509", "-noenc", "-newkey", "ec",
        "-pkeyopt", "ec_paramgen_curve:prime256v1", "-subj", "/CN=127.0.0.1",
        "-addext", "subjectAltName=IP:127.0.0.1", "-addext", "basicConstraints=CA:FALSE",
        "-keyout", key, "-out", ca,
    ], check=True)
    subprocess.run(["update-ca-certificates"], check=True)
    tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    tls.load_cert_chain(ca, key)
    expected = None

    if authenticated:
        password = secrets.token_hex(20)
        expected = "Basic " + b64encode(f"reader:{password}".encode()).decode()
        credentials = Path("/opt/uma/.netrc")
        credentials.touch(mode=0o600)
        credentials.write_text(f"machine 127.0.0.1 login reader password {password}\n")

    root = directory / "mirror"

    for wheel in wheels:
        name = wheel.name.split("-")[0].lower().replace("_", "-")
        project = root / "simple" / name
        project.mkdir(parents=True, exist_ok=True)
        (project / wheel.name).symlink_to(wheel)
        digest = hashlib.sha256(wheel.read_bytes()).hexdigest()

        with (project / "index.html").open("a") as listing:
            listing.write(f'<a href="{wheel.name}#sha256={digest}">{wheel.name}</a>\n')

    class Handler(SimpleHTTPRequestHandler):
        def __init__(self, request: socket, address: tuple[str, int], server: ThreadingHTTPServer) -> None:
            super().__init__(request, address, server, directory=root)

        def send_head(self) -> BinaryIO | None:

            if self.headers.get("Authorization") == expected:

                if gate is not None and not gate.wait(timeout=60):
                    self.send_error(503)
                    return None

                return super().send_head()

            self.send_response(401)
            self.send_header("WWW-Authenticate", 'Basic realm="UMA"')
            self.end_headers()
            return None

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.socket = tls.wrap_socket(server.socket, server_side=True)
        thread = Thread(target=server.serve_forever)
        thread.start()

        try:
            yield f"https://127.0.0.1:{server.server_port}/simple/"

        finally:
            server.shutdown()
            thread.join()
