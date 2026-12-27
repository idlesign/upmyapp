import errno
import fcntl
import json
import os
import pwd
import re
import select
import shutil
import socket
import subprocess
import time
from datetime import datetime
from pathlib import Path
from threading import Event
from zipfile import ZipFile

import pytest
from mirror import serve_index

pytestmark = pytest.mark.containers
APP = Path("/opt/reports")
REGISTRY = Path("/opt/uma/apps/reports")
UNIT = Path("/etc/systemd/system/reports.service")

def run(*args: str | Path, answer: str = "", error: str = "", timeout: int = 60) -> str:
    result = subprocess.run(args, input=answer, text=True, capture_output=True, timeout=timeout)

    if error:
        assert result.returncode == 1, result
        assert error in result.stderr, result.stderr

    elif result.returncode:
        journal = subprocess.check_output(["journalctl", "--no-pager", "-n", "18"], text=True)
        pytest.fail(f"{result.stderr.splitlines()[-1:]}\n{journal}")

    return result.stdout

def create_wheel(directory: Path, version: str, *, hooks: str = "", template: str = "", units: dict[str, str] | None = None) -> Path:
    path = directory / f"reports-{version}-py3-none-any.whl"
    info = f"reports-{version}.dist-info"
    assets = f"{info}/extra_metadata/uma"
    manifest = """name: reports
components:
  reports:
    cmd: serve
"""
    units = units or {}

    for unit in units:

        if unit.endswith(".service"):
            manifest += f"  {unit.removesuffix('.service')}: {{}}\n"

    manifest += """generate:
  token:
    type: secret
bootstrap: true
"""

    with ZipFile(path, "w") as archive:
        archive.write("/fixture/reports.py", "reports.py")
        archive.writestr(f"{info}/METADATA", f"Metadata-Version: 2.1\nName: reports\nVersion: {version}\nRequires-Python: >=3.12\n\n")
        archive.writestr(f"{info}/WHEEL", "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
        archive.writestr(f"{info}/entry_points.txt", "[console_scripts]\nreports = reports:main\n")
        archive.writestr(f"{assets}/uma.yml", manifest + hooks)
        archive.writestr(f"{assets}/env.template", "REPORT_MODE=default\nREPORT_TOKEN={{ token }}\n" + template)

        for unit, content in units.items():
            archive.writestr(f"{assets}/services/{unit}", content)

        archive.writestr(f"{info}/RECORD", "".join(f"{name},,\n" for name in [*archive.namelist(), f"{info}/RECORD"]))

    return path

def check_running(version: str, mode: str = "default") -> int:
    pid = int(run("systemctl", "show", "reports.service", "-p", "MainPID", "--value"))
    assert pid > 0
    report = APP / "state/running"
    deadline = time.monotonic() + 10

    while not report.exists() or json.loads(report.read_text())["pid"] != pid:

        if time.monotonic() > deadline:
            pytest.fail(run("journalctl", "--no-pager", "-u", "reports.service", "-n", "10"))

        time.sleep(0.1)

    assert json.loads(report.read_text()) == {
        "pid": pid,
        "uid": pwd.getpwnam("reports").pw_uid,
        "version": version,
        "mode": mode,
        "socket": "/run/uma/reports.sock",
    }
    return pid

@pytest.fixture
def package(tmp_path: Path) -> Path:

    if "systemd.unit=uma-tests.service" not in Path("/proc/cmdline").read_text().split():
        pytest.fail("Only run inside the UMA container test system")

    run("sh", "/fixture/install.sh", "/fixture/uma")
    assert json.loads(run("uma", "diag"))["apps"] == {}
    return create_wheel(tmp_path, "1.0")

@pytest.fixture
def installed(package: Path) -> Path:
    tools = Path("/opt/uma/bin")
    tools.mkdir()
    shutil.copy("/fixture/uv-0.13.16", tools)
    return package

def test_self_update(package: Path, tmp_path: Path) -> None:
    curl = tmp_path / "curl"
    curl.write_text("""#!/bin/sh
for url do :; done
case "$url" in
    *.sha256) sha256sum /fixture/candidate ;;
    *) cat /fixture/candidate ;;
esac
""")
    curl.chmod(0o755)
    command = [
        "systemd-run", "--quiet", "--wait", "--pipe", "--collect",
        f"--property=BindReadOnlyPaths={curl}:/usr/bin/curl", "/usr/local/bin/uma", "self-update",
    ]
    installed = Path("/opt/uma/uma")
    inode = installed.stat().st_ino
    version = run("uma", "--version").strip().removeprefix("uma ")
    candidate = Path("/fixture/candidate")

    shutil.copy("/usr/bin/true", candidate)
    run(*command, error="Invalid UMA version output")
    assert installed.stat().st_ino == inode

    shutil.copy("/fixture/uma", candidate)
    assert run(*command).strip() == f"UMA: {version} -> {version}"
    assert installed.stat().st_ino != inode
    assert run("uma", "--version").strip() == f"uma {version}"

def test_uv(package: Path, tmp_path: Path) -> None:
    curl = tmp_path / "curl"
    curl.write_text("""#!/bin/sh
for url do :; done
echo "$url" >> /fixture/requests
case "$url" in
    https://files.pythonhosted.org/*) cat /fixture/pypi-response 2>/dev/null || exit 7 ;;
    https://github.com/astral-sh/uv/releases/download/0.13.16/uv-x86_64-unknown-linux-gnu.tar.gz) cat /fixture/github-response ;;
    *) exit 7 ;;
esac
""")
    curl.chmod(0o755)
    command = [
        "systemd-run", "--quiet", "--wait", "--pipe", "--collect",
        f"--property=BindReadOnlyPaths={curl}:/usr/bin/curl", "/usr/local/bin/uma", "up", package,
    ]
    calls = Path("/fixture/requests")
    executable = Path("/opt/uma/bin/uv")

    REGISTRY.mkdir()
    local = REGISTRY / "local.yml"
    local.write_text("sources: {pypi: https://mirror.example/simple/}\n")
    run(*command, answer="y\n", error="Private PyPI download failed")
    assert calls.read_text().splitlines() == ["https://mirror.example/simple/uv/"]
    local.unlink()
    REGISTRY.rmdir()

    calls.write_text("")
    response = Path("/fixture/pypi-response")
    response.write_bytes(b"corrupted")
    run(*command, answer="y\n", error="uv checksum mismatch")
    primary, = calls.read_text().splitlines()
    assert primary.startswith("https://files.pythonhosted.org/")
    assert not executable.exists()

    calls.write_text("")
    archive = Path("/fixture/github-response")
    response.rename(archive)
    run(*command, answer="y\n", error="uv checksum mismatch")
    repeated, fallback = calls.read_text().splitlines()
    assert repeated == primary
    assert fallback.startswith("https://github.com/astral-sh/uv/releases/")
    assert not executable.exists()

    calls.write_text("")
    archive.unlink()
    archive.symlink_to("/fixture/uv.tar.gz")
    run(*command, answer="y\n", timeout=180)
    assert calls.read_text().splitlines() == [primary, fallback]
    assert run(executable, "--version").startswith("uv 0.13.16")
    check_running("1.0")

def test_accounts(installed: Path) -> None:
    # Desktop installations can have the NSS module but no configured SSSD responder.
    run("dpkg", "-i", "/fixture/libnss-sss.deb")
    command = ["uma", "up", installed]

    # A responder refusing connections is not the same as a missing socket.
    endpoint = Path("/var/lib/sss/pipes/nss")
    endpoint.parent.mkdir(parents=True, exist_ok=True)
    with socket.socket(socket.AF_UNIX) as responder:
        responder.bind(str(endpoint))
        run(*command, error="Cannot look up service user reports: ECONNREFUSED")
    endpoint.unlink()

    run("groupadd", "reports")
    run(*command, error="Account name already in use")
    run("groupdel", "reports")
    run("useradd", "--no-user-group", "--no-create-home", "reports")
    run(*command, error="Account name already in use")
    run("userdel", "reports")
    assert not APP.exists() and not REGISTRY.exists()

    run(*command, answer="y\n")
    check_running("1.0")

def test_approval(installed: Path) -> None:
    command = ["uma", "up", installed]
    # Changing the update policy requires the same terminal approval as a LAN bind.
    interactive = [*command, "--set", "update=false"]
    result = subprocess.run(interactive, input="y\n", text=True, capture_output=True, start_new_session=True, timeout=30)
    assert result.returncode == 1 and "Settings require confirmation in a terminal" in result.stderr
    assert not APP.exists() and not REGISTRY.exists()

    for prompt in (b"Confirm [y/N]", b"Approve? [y/N]"):
        master, slave = os.openpty()

        with os.fdopen(master, "r+b", buffering=0) as terminal, os.fdopen(slave, "rb") as tty:

            with subprocess.Popen(
                ["setsid", "--ctty", *interactive], stdin=tty, stdout=tty, stderr=tty, env={**os.environ, "TERM": "xterm"},
            ) as process:
                try:

                    if prompt.startswith(b"Approve"):
                        terminal.write(b"y\n")

                    output = b""

                    while prompt not in output:
                        assert select.select([terminal], [], [], 30)[0], output
                        output += terminal.read(4096)

                    assert b"\r\x1b[2K" in output and b"Validating package..." in output
                    assert b"\x1b" not in output[output.index(b"Apply settings to reports?"):]
                    assert not APP.exists() and not REGISTRY.exists()
                    run(*command, error="Another operation is in progress")
                finally:
                    process.kill()

        assert json.loads(run("uma", "diag"))["apps"] == {}
        assert not APP.exists() and not REGISTRY.exists() and not UNIT.exists()

    REGISTRY.mkdir()
    local = REGISTRY / "local.yml"
    local.write_text("update: false\n")
    run(*command, answer="n\n", error="Cancelled")
    assert list(REGISTRY.iterdir()) == [local] and local.read_text() == "update: false\n"
    assert not APP.exists()

    run(*command, answer="y\n")
    check_running("1.0")
    operation, = json.loads(run("uma", "diag", "reports"))["operations"]
    assert operation["action"] == "install" and operation["status"] == "success"

def test_restore(installed: Path, tmp_path: Path) -> None:
    backup = Path("/backup")
    backup.mkdir(mode=0o700)
    source = backup / "state"
    ledger = source / "data/ledger"
    ledger.parent.mkdir(parents=True)
    ledger.write_text("original")
    env = backup / ".env.local"
    env.write_text("REPORT_MODE=restored\n")
    generated = backup / "generated"
    generated.mkdir(mode=0o750)
    token = generated / "token"
    command = ["uma", "up", installed]

    run(*command, "--restore-env", tmp_path / "settings", error="Unprotected directory")
    env.chmod(0o666)
    run(*command, "--restore-env", env, error="not be writable by group or others")
    env.chmod(0o600)
    old_uid = 65534
    os.chown(env, old_uid, old_uid)
    run(*command, "--restore-env", env, error="owned by root")
    os.chown(env, 0, 0)
    os.chown(source, old_uid, old_uid)
    source.chmod(0o770)
    run(*command, "--restore-state", source, error="not be writable by group or others")
    source.chmod(0o700)
    os.chown(ledger, 65533, 65533)
    run(*command, "--restore-state", source, answer="y\n", error="state directory owner or root")
    os.chown(ledger, old_uid, old_uid)
    assert not APP.exists() and not REGISTRY.exists()

    unsafe = source / "unsafe"
    unsafe.symlink_to(env)
    run(*command, "--restore-state", source, answer="y\n", error="without following links")
    assert not APP.exists() and not REGISTRY.exists()
    unsafe.unlink()
    os.mkfifo(unsafe)
    run(*command, "--restore-state", source, answer="y\n", error="regular file")
    unsafe.unlink()
    unsafe.hardlink_to(env)
    run(*command, "--restore-env", env, answer="y\n", error="hard links")
    unsafe.unlink()

    os.chown(generated, old_uid, old_uid)
    run(*command, "--restore-generated", generated, error="owned by root")
    os.chown(generated, 0, 0)
    token.symlink_to(env)
    run(*command, "--restore", backup, answer="y\n", error="without following links")
    token.unlink()
    token.write_text("Ab9_" * 16 + "\n")
    token.chmod(0o640)
    run(*command, "--restore-generated", generated, answer="y\n", error="Invalid generated secret")
    token.write_text("Ab9_" * 16)
    os.chown(token, old_uid, old_uid)
    run(*command, "--restore-generated", generated, answer="y\n", error="Unsafe owner or permissions")
    assert not APP.exists() and not REGISTRY.exists()
    os.chown(token, 0, old_uid)
    (generated / ".env").write_text("REPORT_MODE=obsolete\n")
    (generated / "obsolete").symlink_to(env)
    (generated / "tls").mkdir()

    run(*command, "--restore", backup, answer="y\n")
    pid = check_running("1.0", "restored")
    restored = APP / "state/data/ledger"
    assert restored.read_text() == "original migrated"
    assert ledger.read_text() == "original" and ledger.stat().st_uid == old_uid
    assert source.stat().st_uid == old_uid and ledger.parent.stat().st_uid == 0
    assert restored.stat().st_uid == pwd.getpwnam("reports").pw_uid
    assert restored.stat().st_mode & 0o777 == 0o600
    local = APP / ".env.local"
    assert local.read_bytes() == env.read_bytes()
    assert local.stat().st_uid == 0 and local.stat().st_mode & 0o777 == 0o600
    secrets = APP / "generated"
    assert {item.name for item in secrets.iterdir()} == {".env", "token"}
    restored_token = secrets / "token"
    assert restored_token.read_bytes() == token.read_bytes()
    assert restored_token.stat().st_uid == 0 and restored_token.stat().st_gid == pwd.getpwnam("reports").pw_gid
    assert restored_token.stat().st_mode & 0o777 == 0o640
    assert (secrets / ".env").read_text() == f"REPORT_MODE=default\nREPORT_TOKEN={token.read_text()}\n"

    before = run("uma", "diag", "reports")
    run(*command, "--restore", backup, error="new installation")
    run(*command, "--restore-generated", generated, error="new installation")
    run(*command, "--restore-state", source, error="new installation")
    run("uma", "up", create_wheel(tmp_path, "2.0"), "--restore-env", env, error="new installation")
    assert check_running("1.0", "restored") == pid
    assert run("uma", "diag", "reports") == before
    run("uma", "down", "reports", answer="y\n")
    assert ledger.read_text() == "original" and env.read_text() == "REPORT_MODE=restored\n"
    assert token.read_text() == "Ab9_" * 16 and token.stat().st_gid == old_uid

    run(*command, "--restore-env", env, "--restore-state", source, "--restore-generated", generated, answer="y\n")
    check_running("1.0", "restored")
    assert restored_token.read_bytes() == token.read_bytes()
    run("uma", "down", "reports", answer="y\n")

    token.unlink()
    env.unlink()
    run(*command, "--restore-env", env, error="Missing restore source")
    run(*command, "--restore", backup, answer="y\n")
    check_running("1.0")
    assert not local.exists()
    assert len(restored_token.read_bytes()) == 64

def test_network(installed: Path) -> None:
    template = (
        "REPORT_PORT={{ network.port }}\nREPORT_BIND={{ network.bind }}\n"
        "REPORT_HOSTS={{ network.hosts }}\nREPORT_TLS={{ network.https }}\n"
        "REPORT_CERT={{ network.cert }}\nREPORT_KEY={{ network.key }}\n"
    )
    wheel = create_wheel(installed.parent, "1.0", hooks="network: {port: 8000}\n", template=template)
    local = REGISTRY / "local.yml"
    env = APP / "generated/.env"
    tls = APP / "generated/.network"
    cert = tls / "cert.pem"
    pair = ["uma", "configure", "reports"]

    run("uma", "up", wheel, answer="y\n")
    pid = check_running("1.0")
    assert (REGISTRY / "env.template").read_text().endswith(template)
    assert (REGISTRY / "env.template").stat().st_mode & 0o777 == 0o600
    assert "REPORT_BIND=127.0.0.1\n" in env.read_text()
    assert "REPORT_TLS=false\nREPORT_CERT=\nREPORT_KEY=\n" in env.read_text()
    assert not cert.exists()
    run(*pair, "--set", "network.hosts=[other.local]", error="bind IP")
    run(*pair, "--set", "network.port=8100", error="Cancelled")
    assert not local.exists() and check_running("1.0") == pid

    run(*pair, "--set", "network.port=8443", "--set", "network.https=true", answer="y\n", timeout=120)
    assert "REPORT_PORT=8443\n" in env.read_text() and "REPORT_TLS=true\n" in env.read_text()
    assert "port: 8443" in local.read_text() and local.stat().st_mode & 0o777 == 0o600
    assert run("systemctl", "is-active", "uma-renew.timer").strip() == "active"
    run("openssl", "verify", "-CAfile", "/opt/uma/pki/ca.crt", "-verify_ip", "127.0.0.1", cert)
    original = cert.read_bytes()
    updated = check_running("1.0")
    assert updated != pid
    run(*pair)
    assert check_running("1.0") == updated
    result = run("uma", "up", wheel, "--set", "network.port=8444", answer="y\n")
    assert result == "✓ Configuration updated for reports (1.0)\n"
    assert run("uma", "up", wheel, "--set", "network.port=8444") == "✓ reports is already up to date (1.0)\n"
    assert cert.read_bytes() == original and "REPORT_PORT=8444\n" in env.read_text()

    local.write_text("network: {https: true, hosts: [reports.local], port: 8445}\n")
    run(*pair, answer="y\n")
    assert cert.read_bytes() != original and "REPORT_HOSTS=reports.local\n" in env.read_text()
    run("openssl", "verify", "-CAfile", "/opt/uma/pki/ca.crt", "-verify_hostname", "reports.local", cert)
    previous = cert.read_bytes(), env.read_bytes(), local.read_bytes()
    run(*pair, "--set", "network.port=8124", "--set", "network.hosts=auto", answer="y\n", error="systemctl start")
    assert previous == (cert.read_bytes(), env.read_bytes(), local.read_bytes())
    check_running("1.0")

    run("uma", "stop", "reports")
    run("openssl", "req", "-new", "-x509", "-key", tls / "key.pem", "-subj", "/CN=reports", "-days", "1", "-out", cert)
    local.write_text("network: {port: 8010}\n")
    run("systemctl", "start", "uma-renew.service")
    run("openssl", "x509", "-in", cert, "-noout", "-checkend", "2592000")
    assert env.read_bytes() == previous[1]
    run(*pair, answer="y\n")
    assert not cert.exists() and "REPORT_PORT=8010\n" in env.read_text()
    assert run("systemctl", "show", "reports.service", "-p", "MainPID", "--value").strip() == "0"
    run("uma", "down", "reports", answer="y\n")
    run("uma", "self-remove", answer="y\n")
    assert not Path("/etc/systemd/system/uma-renew.timer").exists()

@pytest.fixture
def lan(installed: Path) -> list[str]:
    # The guest has no network interface other than loopback.
    hostname = Path("/fixture/hostname")
    hostname.write_text("#!/bin/sh\necho 192.0.2.10\n")
    hostname.chmod(0o755)
    return [
        "systemd-run", "--quiet", "--wait", "--pipe", "--collect",
        f"--property=BindReadOnlyPaths={hostname}:/usr/bin/hostname",
    ]

def simulate_conflict() -> Path:
    resolver = Path("/fixture/conflict")
    resolver.write_text("#!/bin/sh\necho reports.local 192.0.2.11\n")
    resolver.chmod(0o755)
    override = UNIT.parent / "uma-mdns@.service.d/conflict.conf"
    override.parent.mkdir()
    override.write_text(f"[Service]\nBindReadOnlyPaths={resolver}:/usr/bin/avahi-resolve-host-name\n")
    return override

def test_mdns(lan: list[str], tmp_path: Path) -> None:
    wheel = create_wheel(tmp_path, "1.0", hooks="network: {}\n", template="REPORT_HOSTS={{ network.hosts }}\n")
    run("uma", "up", wheel, answer="y\n")
    args = ["uma", "configure", "reports", "--set", "network.bind=192.0.2.10", "--set", "network.mdns=true"]
    run(*lan, *args, "--set", "network.https=false", error="requires HTTPS")
    run("systemctl", "stop", "avahi-daemon.service")
    run(*lan, *args, error="avahi-utils")
    run("systemctl", "start", "avahi-daemon.service")
    run(*lan, *args, answer="y\n", error="confirmation in a terminal")

    with pytest.raises(KeyError):
        pwd.getpwnam("uma-mdns")

    override = simulate_conflict()
    terminal = [*lan, "/usr/bin/script", "-qec", " ".join(args), "/dev/null"]
    conflict = subprocess.run(terminal, input="y\n", text=True, capture_output=True, timeout=120)
    assert conflict.returncode == 1 and "uma-mdns@reports" in conflict.stdout, conflict
    assert not (REGISTRY / "local.yml").exists() and not (REGISTRY / "mdns.env").exists()
    check_running("1.0")
    override.unlink()
    template = UNIT.parent / "uma-mdns@.service"
    template.write_text("[Service]\nExecStart=/usr/bin/false\n")
    run(*terminal, answer="y\n", timeout=120)
    publisher = "uma-mdns@reports.service"
    assert run("systemctl", "is-active", publisher).strip() == "active"
    pid = int(run("systemctl", "show", publisher, "-p", "MainPID", "--value"))
    uid = pwd.getpwnam("uma-mdns").pw_uid
    assert Path(f"/proc/{pid}").stat().st_uid == uid != 0
    assert json.loads(run("uma", "diag", "reports"))["units"][publisher]["state"] == "active"
    assert "REPORT_HOSTS=reports.local\n" in (APP / "generated/.env").read_text()
    run("openssl", "verify", "-CAfile", "/opt/uma/pki/ca.crt", "-verify_hostname", "reports.local",
        APP / "generated/.network/cert.pem")

    run("systemctl", "restart", "avahi-daemon.service")
    deadline = time.monotonic() + 20

    while run("avahi-resolve-host-name", "-4", "reports.local").split() != ["reports.local", "192.0.2.10"]:

        if time.monotonic() > deadline:
            pytest.fail(run("journalctl", "--no-pager", "-u", publisher, "-n", "10"))

        time.sleep(0.1)

    assert int(run("systemctl", "show", publisher, "-p", "MainPID", "--value")) == pid
    run("uma", "stop", "reports")
    assert run("systemctl", "show", publisher, "-p", "ActiveState", "--value").strip() == "inactive"
    run("uma", "start", "reports")
    assert run("systemctl", "is-active", publisher).strip() == "active"
    run("uma", "down", "reports", answer="y\n")
    assert not (UNIT.parent / "reports.service.wants" / publisher).is_symlink()
    assert run("systemctl", "is-active", "avahi-daemon.service").strip() == "active"
    assert pwd.getpwnam("uma-mdns").pw_uid == uid
    run("uma", "self-remove", answer="y\n")
    assert not template.exists()

    with pytest.raises(KeyError):
        pwd.getpwnam("uma-mdns")

def test_mdns_failure(lan: list[str], tmp_path: Path) -> None:
    # Fail the first installation after bootstrap, before the unit list is committed.
    wheel = create_wheel(tmp_path, "1.0", hooks="network: {}\n")
    publisher = "uma-mdns@reports.service"
    run("systemctl", "start", "avahi-daemon.service")
    simulate_conflict()
    install = f"uma up {wheel} --set network.bind=192.0.2.10 --set network.mdns=true"
    failed = subprocess.run([*lan, "/usr/bin/script", "-qec", install, "/dev/null"],
                            input="y\ny\n", text=True, capture_output=True, timeout=120)
    assert failed.returncode == 1 and publisher in failed.stdout, failed
    diag = json.loads(run("uma", "diag", "reports"))
    assert diag["version_installed"] is None
    assert "operation_recovery_required" in diag["restrictions"]["update"]
    assert diag["units"]["reports.service"]["state"] == "inactive"
    publication = diag["units"][publisher]
    assert publication["error"] == "exit-code", publication
    assert publication["msg"] == "ExecStartPost exited with status 1", publication
    assert publication["msg"] in diag["operations"][0]["result"]["msg"]
    assert any("Could not verify mDNS name" in line for line in publication["logs"]), publication

def test_lifecycle(installed: Path, tmp_path: Path) -> None:
    version = json.loads(run("uma", "diag"))["uma"]
    assert re.fullmatch(r"\d+\.\d+\.\d+\+[0-9]{10}", version)
    assert run("uma", "--version").strip() == f"uma {version}"

    assert not run("uma", "up", installed, answer="n\n", error="Cancelled")
    assert not APP.exists() and not REGISTRY.exists()

    assert run("uma", "up", installed, answer="y\n") == "✓ Installed reports 1.0\n"
    pid = check_running("1.0")
    assert (APP / "state/bootstrap").read_text() == "1.0"
    run("uma", "self-remove", error="Remove all registered applications first")
    assert run("uma", "up", installed) == "✓ reports is already up to date (1.0)\n"
    assert check_running("1.0") == pid
    unchanged = request_api("diag")
    assert unchanged["updated_at"] is None
    assert unchanged["operations"][0]["stage"] == "pkg_validate"
    assert unchanged["operations"][0]["result"] == {"version_new": None, "error": None, "msg": None}

    (APP / ".env.local").write_text("REPORT_MODE=local\n")
    token = (APP / "generated/token").stat().st_ino
    newer = create_wheel(tmp_path, "2.0", hooks="update: {after: true}\n")
    result = subprocess.run(["uma", "up", newer], text=True, capture_output=True, timeout=60, check=True)
    assert result.stdout == "✓ Updated reports: 1.0 → 2.0\n"
    assert "\x1b" not in result.stderr
    assert result.stderr.splitlines() == [
        "Validating package...", "Preparing environment...", "Installing packages...", "Stopping services...",
        "Switching release...", "Running post-update hook...", "Starting services...",
    ]
    check_running("2.0", "local")
    assert (APP / "state/update-after").read_text() == "2.0"
    assert (APP / "generated/token").stat().st_ino == token
    assert not (APP / "releases/1.0").exists()
    updated_at = request_api("diag")["updated_at"]
    datetime.strptime(updated_at, "%Y-%m-%dT%H:%M:%SZ")

    # Push the successful update out of the update history.
    for _ in range(9):
        run("uma", "up", newer)

    run("uma", "up", installed, error="Downgrade refused")
    diag = json.loads(run("uma", "diag", "reports"))
    assert diag["version_installed"] == "2.0"
    assert diag["updated_at"] == updated_at
    assert diag["units"]["reports.service"] == {"state": "active", "enabled": True, "error": None, "msg": None}
    assert diag["operations"][0]["status"] == "failed"
    assert diag["operations"][0]["result"]["error"] == "update_downgrade_refused"

    run("uma", "down", "reports", answer="y\n")
    assert not APP.exists() and not REGISTRY.exists() and not UNIT.exists()
    assert json.loads(run("uma", "diag"))["apps"] == {}
    assert not run("systemctl", "list-units", "--no-legend", "reports.service", "uma-reports.socket").strip()
    endpoint = Path("/run/uma/reports.sock")
    leftover = endpoint.exists()

    with socket.socket(socket.AF_UNIX) as connection:
        assert connection.connect_ex(f"{endpoint}") in (errno.ENOENT, errno.ECONNREFUSED)

    with pytest.raises(KeyError):
        pwd.getpwnam("reports")

    run("uma", "self-remove", answer="y\n")
    assert not Path("/opt/uma").exists()
    assert not Path("/usr/local/bin/uma").is_symlink()
    assert not leftover, f"uma down left {endpoint}"

def test_services(installed: Path) -> None:
    wheel = create_wheel(installed.parent, "1.0", units={
        "reports-job.service": (
            "[Service]\nUser=reports\nType=oneshot\n"
            "ExecStartPre=/usr/bin/echo password=hidden\nExecStartPre=/usr/bin/echo starting job\n"
            "ExecStart=/usr/bin/touch /opt/reports/state/triggered\nExecStartPost=/usr/bin/false\n"
        ),
        "reports-job.timer": "[Timer]\nOnActiveSec=1d\n[Install]\nWantedBy=timers.target\n",
        "reports-job.path": "[Path]\nPathExists=/opt/reports/state/input\n[Install]\nWantedBy=paths.target\n",
        "reports-job.socket": "[Socket]\nListenStream=/run/reports-job.sock\n[Install]\nWantedBy=sockets.target\n",
    })
    run("uma", "up", wheel, answer="y\n", timeout=120)
    check_running("1.0")
    run("systemctl", "disable", "reports.service")
    initial = json.loads(run("uma", "diag", "reports"))["units"]
    assert not initial["reports.service"]["enabled"]
    assert initial["reports-job.service"]["state"] == "inactive"
    assert all(initial[f"reports-job.{suffix}"]["state"] == "active" for suffix in ("timer", "path", "socket"))

    run("uma", "stop", "reports")
    stopped = request_api("diag")["units"]
    assert stopped == {name: {**unit, "state": "inactive"} for name, unit in initial.items()}
    assert (APP / "state/bootstrap").read_text() == "1.0"

    run("uma", "start", "reports")
    pid = check_running("1.0")
    assert request_api("diag")["units"] == initial

    (APP / ".env.local").write_text("REPORT_MODE=local\n")
    run("uma", "restart", "reports")
    assert check_running("1.0", "local") != pid
    assert request_api("diag")["units"] == initial
    assert not (APP / "state/triggered").exists()

    run("systemctl", "start", "reports-job.service", error="reports-job.service")
    job = request_api("diag")["units"]["reports-job.service"]
    assert job == {"state": "failed", "enabled": False, "error": "exit-code", "msg": "ExecStartPost exited with status 1"}
    cli = json.loads(run("uma", "diag"))["apps"]["reports"]["units"]["reports-job.service"]
    assert cli == {**job, "logs": ["starting job"]}
    assert "starting job" not in (REGISTRY / "state.json").read_text()

def test_recovery(installed: Path, tmp_path: Path) -> None:
    run("uma", "up", installed, answer="y\n")
    pid = check_running("1.0")
    rejected = create_wheel(tmp_path, "2.0", hooks="update: {check: fail}\n")

    run("uma", "up", rejected, error="Action check failed")
    assert check_running("1.0") == pid
    assert not (APP / "releases/2.0").exists()
    assert "operation_recovery_required" not in json.loads(run("uma", "diag", "reports"))["restrictions"]["update"]

    broken = create_wheel(tmp_path, "3.0", hooks="update: {before: true, after: fail}\n")
    run("uma", "up", broken, error="Action after failed")

    diag = json.loads(run("uma", "diag", "reports"))
    assert (APP / "state/update-before").read_text() == "3.0"
    assert "operation_recovery_required" in diag["restrictions"]["update"]
    assert diag["operations"][0]["stage"] == "hook_after"
    assert diag["operations"][0]["result"]["error"] == "operation_hook_failed"
    assert diag["units"]["reports.service"]["state"] == "inactive"
    run("uma", "start", "reports", error="Manual recovery required")
    run("uma", "restart", "reports", error="Manual recovery required")
    run("uma", "up", installed, error="Manual recovery required")
    run("uma", "down", "reports", answer="y\n", error="Manual recovery required before removal")

def request_api(action: str, **params: bool | str) -> dict:
    client = """
import socket
import sys

with socket.socket(socket.AF_UNIX) as connection:
    connection.settimeout(15)
    connection.connect("/run/uma/reports.sock")
    connection.sendall(sys.stdin.buffer.readline())
    sys.stdout.buffer.write(connection.makefile("rb").readline())
"""
    response = subprocess.check_output(
        ["python3", "-c", client],
        user="reports",
        group="reports",
        extra_groups=[],
        input=json.dumps({"action": action, "params": params}) + "\n",
        text=True,
        timeout=30,
    )
    return json.loads(response)

def test_api(installed: Path, tmp_path: Path) -> None:
    run("uma", "up", installed, answer="y\n")
    check_running("1.0")
    diag = request_api("diag")
    assert diag == json.loads(run("uma", "diag", "reports"))
    assert diag["source_type"] == "local" and diag["source_url"] is None
    assert "index" not in diag
    assert diag["restrictions"] == {"update": ["source_not_configured"]}
    assert diag["operations"][0]["result"] == {"version_new": "1.0", "error": None, "msg": None}
    assert request_api("unknown")["error"] == "request_invalid"
    missing_index = {
        "id": None, "error": "source_not_configured", "msg": "Local installation requires a wheel",
    }
    assert request_api("update", check_only=True) == missing_index
    assert request_api("update") == missing_index

    with Path("/run/uma/locks/reports").open() as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        assert request_api("update")["error"] == "operation_in_progress"
        run("uma", "stop", "reports", error="Another operation is in progress")

    (REGISTRY / "local.yml").write_text("update: []\n")
    assert request_api("update")["error"] == "update_invalid_policy"
    assert set(request_api("diag")["restrictions"]["update"]) == {"update_invalid_policy", "source_not_configured"}
    (REGISTRY / "local.yml").write_text("update: false\n")
    disabled = {"id": None, "error": "update_disabled", "msg": "Updates disabled by administrator"}
    assert request_api("update") == disabled
    assert request_api("update", check_only=True) == disabled
    assert request_api("diag")["operations"] == diag["operations"]

    run("systemctl", "disable", "--now", "reports.service")
    run("uma", "up", create_wheel(tmp_path, "2.0"))
    diag = request_api("diag")
    assert diag["version_installed"] == "2.0"
    assert diag["units"]["reports.service"] == {"state": "inactive", "enabled": False, "error": None, "msg": None}

def test_sources(installed: Path, tmp_path: Path) -> None:
    local = REGISTRY / "local.yml"
    REGISTRY.mkdir(parents=True)
    override = "sources:\n  pypi: https://mirror.example/simple/\nupdate: false\n"
    local.write_text(override)
    assert json.loads(run("uma", "diag"))["apps"] == {}
    wheel = create_wheel(tmp_path, "2.0", hooks="sources: {pypi: https://vendor.example/simple/}\n")
    run("uma", "up", wheel, answer="n\n", error="Cancelled")
    assert local.read_text() == override
    assert not APP.exists() and not (REGISTRY / "state.json").exists()

    run("uma", "up", wheel, answer="y\n")
    diag = request_api("diag")
    assert diag["source_type"] == "pypi" and diag["source_url"] == "https://mirror.example/simple/"
    assert "index" not in diag
    assert diag["restrictions"]["update"] == ["update_disabled"]
    assert request_api("update")["error"] == "update_disabled"

    local.unlink()
    assert request_api("diag")["restrictions"]["update"] == ["update_approval_required"]
    run("uma", "up", "reports", answer="n\n", error="Cancelled")
    cancelled = request_api("diag")["operations"][0]
    assert cancelled["status"] == "cancelled"
    assert cancelled["result"] == {"version_new": None, "error": None, "msg": None}
    assert request_api("diag")["source_url"] == diag["source_url"]
    newer = create_wheel(tmp_path, "3.0", hooks="sources: {pypi: https://vendor.example/simple/}\n")
    run("uma", "up", newer, answer="y\n")
    assert request_api("diag")["source_url"] == "https://vendor.example/simple/"

def wait_for_operation(operation_id: str) -> dict:
    deadline = time.monotonic() + 120

    while True:
        diag = json.loads(run("uma", "diag", "reports"))
        operation = diag["operations"][0]
        assert operation["id"] == operation_id and operation["origin"] == "api"

        if operation["status"] != "running":
            return diag

        assert time.monotonic() < deadline
        time.sleep(1)

def test_github(installed: Path, tmp_path: Path) -> None:
    library = tmp_path / "libdemo-1.0-py3-none-any.whl"
    info = "libdemo-1.0.dist-info"

    with ZipFile(library, "w") as archive:
        archive.writestr("libdemo.py", "value = 1\n")
        archive.writestr(f"{info}/METADATA", "Metadata-Version: 2.1\nName: libdemo\nVersion: 1.0\n\n")
        archive.writestr(f"{info}/WHEEL", "Wheel-Version: 1.0\nRoot-Is-Purelib: true\nTag: py3-none-any\n")
        archive.writestr(f"{info}/RECORD", "".join(f"{name},,\n" for name in [*archive.namelist(), f"{info}/RECORD"]))

    def publish(wheel: Path, sha: str, lock: str = "") -> None:

        with ZipFile(tmp_path / f"{sha}.zip", "w") as archive:
            archive.write(wheel, f"source/{wheel.name}")
            archive.writestr("source/pyproject.toml", '[build-system]\nrequires=[]\nbuild-backend="backend"\nbackend-path=["."]\n')
            archive.writestr("source/backend.py", """import os
import shutil
from pathlib import Path

def build_wheel(wheel_directory, *args, **kwargs):
    assert os.geteuid() != 0
    wheel = next(Path(".").glob("*.whl"))
    shutil.copy(wheel, wheel_directory)
    return wheel.name
""")

            if lock:
                archive.writestr("source/uv.lock", lock)

    main = "a" * 40
    first = "b" * 40
    second = "c" * 40
    publish(installed, main, """version = 1
revision = 5
requires-python = ">=3.12"

[[package]]
name = "reports"
version = "1.0"
source = { editable = "." }
dependencies = [{ name = "libdemo" }]

[[package]]
name = "libdemo"
version = "1.0"
source = { editable = "../libdemo" }
""")
    publish(library, first)
    publish(library, second)
    curl = tmp_path / "curl"
    curl.write_text(f"""#!/bin/sh
for url do :; done
case "$url" in
    https://api.github.com/repos/org/app/commits/HEAD) echo '{{"sha":"{main}"}}' ;;
    https://api.github.com/repos/org/lib/commits/feature%2Ftest) echo '{{"sha":"{first}"}}' ;;
    https://api.github.com/repos/org/lib/commits/{second}) echo '{{"sha":"{second}"}}' ;;
    https://codeload.github.com/org/*/zip/*) cat "{tmp_path}/${{url##*/}}.zip" ;;
    *) exit 1 ;;
esac
""")
    curl.chmod(0o755)
    command = [
        "systemd-run", "--quiet", "--wait", "--pipe", "--collect",
        f"--property=BindReadOnlyPaths={curl}:/usr/bin/curl", "/usr/local/bin/uma", "up", "gh:org/app", "--with",
    ]

    with serve_index(tmp_path, [installed]) as index:
        REGISTRY.mkdir(parents=True)
        local = REGISTRY / "local.yml"
        local.write_text(f"sources:\n  pypi: {index}\n")
        run(*command, "gh:org/lib@feature/test", answer="y\n")
        pid = check_running("1.0")
        diag = json.loads(run("uma", "diag", "reports"))
        assert diag["distribution"] == "reports" and diag["source_url"] == index
        assert diag["revisions"] == {"org/app": main, "org/lib": first}
        old = (APP / "current").resolve()
        assert run(old / "bin/python", "-c", "import libdemo; print(libdemo.value)") == "1\n"

        local.unlink()
        run(*command, "gh:org/lib@feature/test")
        assert check_running("1.0") == pid
        result = run(*command, f"gh:org/lib@{second}", answer="y\n")
        assert f"org/lib@{first[:8]}" in result and f"org/lib@{second[:8]}" in result
        assert check_running("1.0") != pid
        assert not old.exists()
        assert request_api("diag")["revisions"]["org/lib"] == second

        result = run("uma", "up", "reports")
        assert result.startswith("✓ Updated reports: 1.0 [") and result.endswith(" → 1.0\n")
        assert "revisions" not in request_api("diag")
        assert (APP / "current").resolve() == APP / "releases/1.0"
        check_running("1.0")

    run("uma", "down", "reports", answer="y\n")

def test_index(installed: Path, tmp_path: Path) -> None:
    intermediate = create_wheel(tmp_path, "1.5")
    incoming = create_wheel(tmp_path, "2.0", hooks="sources: {pypi: https://unapproved.invalid/simple/}\n")
    local = REGISTRY / "local.yml"

    with serve_index(tmp_path, [installed, intermediate, incoming]) as index:
        assert not Path("/opt/uma/.netrc").exists()
        run("uma", "up", f"pypi:{index}reports==1.0", answer="y\n")
        pid = check_running("1.0")
        check = wait_for_operation(request_api("update", check_only=True)["id"])["operations"][0]
        assert check["action"] == "update_check" and check["status"] == "success"
        assert check["result"] == {"version_new": "2.0", "error": None, "msg": None}

        rejected = wait_for_operation(request_api("update")["id"])
        assert rejected["updated_at"] is None
        failed = rejected["operations"][0]
        assert failed["status"] == "failed" and "Administrative approval required" in failed["result"]["msg"]
        assert failed["result"]["error"] == "update_approval_required"
        assert rejected["source_url"] == index and check_running("1.0") == pid

        local.write_text("sources: {pypi: https://pending.invalid/simple/}\n")
        assert request_api("diag")["restrictions"]["update"] == ["update_approval_required"]
        pending = request_api("update", check_only=True)
        assert pending["error"] == "update_approval_required" and "Source change" in pending["msg"]
        assert request_api("update") == pending

        local.write_text(f"sources:\n  pypi: {index}\n")
        check = wait_for_operation(request_api("update", check_only=True, version="1.5")["id"])
        assert check["operations"][0]["result"]["version_new"] == "1.5"
        assert check_running("1.0") == pid
        missing = wait_for_operation(request_api("update", version="1.4")["id"])
        assert missing["operations"][0]["result"]["error"] == "source_unavailable"
        assert check_running("1.0") == pid
        selected = wait_for_operation(request_api("update", version="1.5")["id"])
        assert selected["version_installed"] == "1.5"
        pid = check_running("1.5")
        refused = wait_for_operation(request_api("update", version="1.0")["id"])
        assert refused["operations"][0]["result"]["error"] == "update_downgrade_refused"
        assert check_running("1.5") == pid

        accepted = request_api("update")
        assert accepted == {"id": accepted["id"], "error": None, "msg": None}
        diag = wait_for_operation(accepted["id"])
        assert diag["operations"][0]["status"] == "success", diag
        assert diag["operations"][0]["result"] == {"version_new": "2.0", "error": None, "msg": None}
        assert diag["operations"][0]["stage"] == "svc_start"
        assert not diag["restrictions"]["update"]
        assert diag["source_url"] == index
        check_running("2.0")
        assert diag["updated_at"] is not None
        check = wait_for_operation(request_api("update", check_only=True)["id"])["operations"][0]
        assert check["result"] == {"version_new": None, "error": None, "msg": None}
        # The index still lists 2.0, but its wheel is no longer available.
        incoming.unlink()
        result = subprocess.run(["uma", "up", "reports"], text=True, capture_output=True, timeout=60, check=True)
        assert result.stdout == "✓ reports is already up to date (2.0)\n"
        assert result.stderr == "Checking for updates (installed: 2.0)...\n"
        assert run("uma", "up", "reports", "--set", "update=true") == "✓ Configuration updated for reports (2.0)\n"
        assert wait_for_operation(request_api("update")["id"])["operations"][0]["status"] == "success"
        assert request_api("diag")["updated_at"] == diag["updated_at"]

def test_index_auth(installed: Path, tmp_path: Path) -> None:
    incoming = create_wheel(tmp_path, "2.0", hooks="uma_required: '999.0.0'\nfuture_setting: true\n")
    gate = Event()

    with serve_index(tmp_path, [incoming], authenticated=True, gate=gate) as index:
        wheel = create_wheel(tmp_path, "1.0", hooks=f"sources:\n  pypi: {index}\n")
        run("uma", "up", wheel, answer="y\n")
        pid = check_running("1.0")
        assert request_api("diag")["source_url"] == index

        try:
            accepted = request_api("update", check_only=True)
            assert accepted == {"id": accepted["id"], "error": None, "msg": None}
            diag = request_api("diag")
            assert diag["restrictions"]["update"] == ["operation_in_progress"]
            pending = diag["operations"][0]
            assert pending["id"] == accepted["id"] and pending["status"] == "running"
            assert pending["action"] == "update_check" and pending["stage"] == "src_check"
            assert pending["result"] == {"version_new": None, "error": None, "msg": None}
            assert request_api("update")["error"] == "operation_in_progress"

        finally:
            gate.set()

        checked = wait_for_operation(accepted["id"])
        assert checked["operations"][0]["result"] == {"version_new": "2.0", "error": None, "msg": None}
        assert checked["version_installed"] == "1.0" and checked["updated_at"] is None
        assert check_running("1.0") == pid

        rejected = wait_for_operation(request_api("update")["id"])
        failed = rejected["operations"][0]
        assert failed["status"] == "failed" and failed["result"]["error"] == "uma_version_mismatch"
        assert "999.0.0" in failed["result"]["msg"] and "uma self-update" in failed["result"]["msg"]
        assert rejected["updated_at"] is None and check_running("1.0") == pid
        assert request_api("diag")["operations"][0] == failed

        incoming.write_bytes(b"corrupted")
        failed = wait_for_operation(request_api("update")["id"])["operations"][0]
        assert failed["stage"] == "pkg_download" and failed["result"]["error"] == "download_checksum_mismatch"
        incoming.unlink()
        failed = wait_for_operation(request_api("update")["id"])["operations"][0]
        assert failed["result"]["error"] == "download_failed"

        Path("/opt/uma/.netrc").unlink()
        failure = wait_for_operation(request_api("update", check_only=True)["id"])["operations"][0]
        assert failure["status"] == "failed" and failure["result"]["version_new"] is None
        assert failure["result"]["error"] == "source_unavailable" and "Private PyPI download failed" in failure["result"]["msg"]
        failed = wait_for_operation(request_api("update")["id"])["operations"][0]
        assert failed["result"]["error"] == failure["result"]["error"]
