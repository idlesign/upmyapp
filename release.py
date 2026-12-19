"""Build UMA natively on Linux x86-64 or ARM64. Publish both builds from the same CI run."""

import argparse
import hashlib
import logging
import re
import shutil
import subprocess
import tomllib
from pathlib import Path
from tempfile import TemporaryDirectory

ROOT = Path(__file__).resolve().parent
TARGET_DIR = ROOT / "target"
OUTPUT = TARGET_DIR / "dist"
REPOSITORY = "idlesign/upmyapp"
ELF_MACHINES = {"x86_64": 62, "aarch64": 183}
logger = logging.getLogger(__name__)

def run_command(*args: str, capture: bool = False) -> str:
    """Run a command from the project root."""
    result = subprocess.run(args, cwd=ROOT, check=True, text=True, stdout=subprocess.PIPE if capture else None)
    return result.stdout or ""

def get_clean_commit() -> str:
    """Return HEAD only if the checkout is clean."""
    commit = run_command("git", "rev-parse", "--verify", "HEAD", capture=True).strip()

    if run_command("git", "status", "--porcelain", "--untracked-files=normal", capture=True):
        raise ValueError("Commit all changes before publishing.")

    return commit

def get_checksum(binary: Path) -> str:
    """Return a sha256sum-compatible entry."""

    with binary.open("rb") as stream:
        digest = hashlib.file_digest(stream, "sha256").hexdigest()

    return f"{digest}  {binary.name}\n"

def build_release(version: str, directory: Path) -> list[Path]:
    """Run the tests and package the native Linux executable."""
    target = run_command("rustc", "--print", "host-tuple", capture=True).strip()
    arch, _, platform = target.partition("-")

    if arch not in ELF_MACHINES or platform != "unknown-linux-gnu":
        raise ValueError("Build UMA releases on Linux x86-64 or ARM64 with glibc.")

    flags = ("--locked", "--release", "--target", target, "--target-dir", f"{TARGET_DIR}")
    run_command("cargo", "test", *flags)
    run_command("cargo", "build", *flags, "--bin", "uma")
    binary = shutil.copy(TARGET_DIR / target / "release" / "uma", directory / f"uma-linux-{arch}")

    reported = run_command(f"{binary}", "--version", capture=True).strip()

    if not re.fullmatch(rf"uma {re.escape(version)}\+[0-9]{{10}}", reported):
        raise ValueError("Expected the Cargo.toml version followed by +YYMMDDHHMM.")

    checksum = binary.with_suffix(".sha256")
    checksum.write_text(get_checksum(binary), encoding="ascii")
    return [binary, checksum]

def download_builds(commit: str, directory: Path) -> list[Path]:
    """Use only the two native builds tested together on main at HEAD."""
    repo = f"github.com/{REPOSITORY}"
    run_id = run_command(
        "gh", "run", "list", "--repo", repo, "--workflow", "ci.yml", "--branch", "main",
        "--event", "push", "--commit", commit, "--status", "success", "--limit", "1",
        "--json", "databaseId", "--jq", ".[0].databaseId // empty", capture=True,
    ).strip()

    if not run_id.isdecimal():
        raise ValueError(f"No successful main CI build for {commit}.")

    assets = []

    for arch, machine in ELF_MACHINES.items():
        binary = directory / arch / f"uma-linux-{arch}"
        checksum = binary.with_suffix(".sha256")
        run_command("gh", "run", "download", run_id, "--repo", repo, "--name", binary.name, "--dir", f"{binary.parent}")

        with binary.open("rb") as stream:
            header = stream.read(64)

        if (len(header) != 64 or not header.startswith(b"\x7fELF\x02\x01\x01")
                or int.from_bytes(header[16:18], "little") not in (2, 3)
                or int.from_bytes(header[18:20], "little") != machine):
            raise ValueError(f"Expected a Linux {arch} executable.")

        if checksum.read_text(encoding="ascii") != get_checksum(binary):
            raise ValueError(f"Invalid checksum for {binary.name}.")

        assets.extend([binary, checksum])

    return assets

def publish_release(assets: list[Path], *, version: str, commit: str) -> None:
    """Create a new remote tag without moving an existing one, then upload the files."""
    tag = f"v{version}"
    run_command(
        "gh", "api", "--hostname", "github.com", "--method", "POST", f"repos/{REPOSITORY}/git/refs",
        "--raw-field", f"ref=refs/tags/{tag}", "--raw-field", f"sha={commit}", "--silent",
    )
    run_command(
        "gh", "release", "create", tag, "--repo", f"github.com/{REPOSITORY}",
        "--verify-tag", "--latest", "--title", f"UMA {version}", "--generate-notes",
        *(f"{asset.relative_to(ROOT)}" for asset in assets),
    )

def main() -> int:
    """Publish only when explicitly requested and the checkout has not changed."""
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--publish", action="store_true", help="Tag HEAD and publish both native CI builds.")
    options = parser.parse_args()
    logging.basicConfig(format="%(levelname)s: %(message)s")

    try:
        commit = get_clean_commit() if options.publish else None
        version = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))["package"]["version"]

        if not re.fullmatch(r"[0-9]+\.[0-9]+\.[0-9]+", version):
            raise ValueError("Expected an X.Y.Z version in Cargo.toml.")

        OUTPUT.mkdir(parents=True, exist_ok=True)

        with TemporaryDirectory(dir=OUTPUT) as directory:
            staging = Path(directory)
            installer = shutil.copy(ROOT / "install.sh", staging / "install.sh")
            run_command("sh", "-n", f"{installer}")

            if commit is None:
                assets = build_release(version, staging)

                for asset in [*assets, installer]:
                    print(asset.replace(OUTPUT / asset.name))

                return 0

            assets = download_builds(commit, staging)

            if get_clean_commit() != commit:
                raise ValueError("HEAD changed during download. Publication cancelled.")

            publish_release([*assets, installer], version=version, commit=commit)

    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        logger.error("%s", error)
        return 1

    return 0

if __name__ == "__main__":
    raise SystemExit(main())
